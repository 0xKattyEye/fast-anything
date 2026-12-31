//! R backend: apps run as  Rscript app.R. Base R only, no R headers or libR to link: the port is
//! the same C entry point + JSON crate as Ruby's, with two extra functions R's .C() can call, and
//! its reply comes back as R source that R's own parser reads. Profiled with Rprof, recorded and
//! verified by R scripts that R loads through R_PROFILE_USER, so the app keeps its command line.

use crate::backend::Profile;
use crate::measurement::Ctx;
use crate::util::{combined, output, tail};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

const RUNNER: &str = include_str!("r/runner.R");
const STARTUP: &str = include_str!("r/startup.R");
const BRIDGE: &str = include_str!("r/bridge.R");

pub fn is_r(program: &str) -> bool {
    crate::util::program_stem(program) == "rscript"
}

pub fn resolve(program: &str, root: &Path) -> Result<String> {
    let prog = if program.contains(['/', '\\']) { root.join(program) } else { PathBuf::from(program) };
    let script = "cat(file.path(R.home('bin'), if (.Platform$OS.type == 'windows') 'Rscript.exe' else 'Rscript'), \
                  paste(R.version$major, R.version$minor, sep = '.'), sep = '\\n')";
    let out = output(Command::new(&prog).args(["-e", script]).current_dir(root), "Rscript")?;
    ensure!(out.status.success(), "{program} failed:\n{}", tail(&combined(&out), 5));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut lines = text.lines();
    let exe = lines.next().unwrap_or_default().trim().to_string();
    let version: Vec<u32> = lines.next().unwrap_or_default().split('.').filter_map(|s| s.parse().ok()).collect();
    ensure!(version.as_slice() >= &[4, 0][..], "R 4.0 or newer is needed (found {version:?})");
    Ok(exe)
}

/// The script in "Rscript [options] app.R args".
fn entry(args: &[String]) -> Result<&String> {
    for a in args {
        ensure!(
            a != "--vanilla" && a != "--no-init-file",
            "{a} stops R from loading fast-anything's startup file: leave it out while fast-anything profiles or records"
        );
        ensure!(a != "-e", "Rscript -e isn't supported; point it at a script, e.g.  fast scan -- Rscript app.R");
        if !a.starts_with('-') {
            return Ok(a);
        }
    }
    bail!("name the script to run, e.g.  fast scan -- Rscript app.R")
}

/// A JSON value as an R literal (for the job files, so the R side needs no JSON parser).
fn r_literal(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Bool(b) => (if *b { "TRUE" } else { "FALSE" }).into(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => r_string(s),
        Value::Array(items) => format!("list({})", items.iter().map(r_literal).collect::<Vec<_>>().join(", ")),
        Value::Object(map) => format!(
            "list({})",
            map.iter().map(|(k, x)| format!("{} = {}", r_string(k), r_literal(x))).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// An R string literal, ASCII only.
fn r_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_ascii() && !c.is_ascii_control() => out.push(c),
            c => out.push_str(&format!("\\U{{{:x}}}", c as u32)),
        }
    }
    out.push('"');
    out
}

fn write_scripts(ctx: &Ctx) -> Result<()> {
    fs::write(ctx.fast.join("runner.R"), RUNNER)?;
    fs::write(ctx.fast.join("startup.R"), STARTUP)?;
    fs::write(ctx.fast.join("bridge.R"), BRIDGE)?;
    Ok(())
}

fn runner(ctx: &Ctx, rscript: &str, mode: &str, job: Value) -> Result<Output> {
    write_scripts(ctx)?;
    let job_path = ctx.fast.join(format!("job-{mode}.R"));
    fs::write(&job_path, format!("job <- {}\n", r_literal(&job)))?;
    let out = output(
        Command::new(rscript)
            .arg(ctx.fast.join("runner.R"))
            .arg(mode)
            .arg(&job_path)
            .current_dir(&ctx.root)
            .stdin(Stdio::null()),
        "Rscript",
    )?;
    if !out.status.success() {
        bail!("the R {mode} step failed ({}):\n{}", out.status, tail(&combined(&out), 30));
    }
    Ok(out)
}

/// run_app, ending the app after `duration` seconds (and stopping it from outside 15s later).
fn run_app_for(
    ctx: &Ctx,
    rscript: &str,
    args: &[String],
    mode: &str,
    env: &[(&str, &Path)],
    duration: Option<f64>,
) -> Result<(Output, bool)> {
    write_scripts(ctx)?;
    let mut cmd = Command::new(rscript);
    if let Some(d) = duration {
        cmd.env("FAST_ANYTHING_STOP_AFTER", d.to_string());
    }
    cmd.args(args)
        .current_dir(&ctx.root)
        .env("R_PROFILE_USER", ctx.fast.join("startup.R"))
        .env("FAST_ANYTHING_MODE", mode)
        .env("FAST_ANYTHING_BRIDGE", ctx.fast.join("bridge.R"))
        .stdin(Stdio::null());
    if let Some(user) = std::env::var_os("R_PROFILE_USER") {
        cmd.env("FAST_ANYTHING_USER_RPROFILE", user);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    // R stops on Ctrl+C even in a blocking call, and its error handler (startup.R) then quits cleanly
    crate::util::output_signalling(
        &mut cmd,
        "Rscript",
        duration.map(Duration::from_secs_f64),
        Duration::from_secs(15),
        "INT",
    )
}

/// `duration`: end the app after that many seconds (servers that run until closed).
pub fn profile(ctx: &Ctx, rscript: &str, args: &[String], duration: Option<f64>) -> Result<Profile> {
    let script = entry(args)?.clone();
    let rprof = ctx.fast.join("Rprof.out");
    let (run, stopped) = run_app_for(ctx, rscript, args, "profile", &[("FAST_ANYTHING_OUT", &rprof)], duration)?;
    ensure!(run.status.success(), "the app failed ({}):\n{}", run.status, tail(&combined(&run), 30));
    ensure!(!stopped || rprof.exists(), "the app didn't stop on Ctrl+C after --duration");
    let result = ctx.fast.join("profile.json");
    let job = json!({ "root": ctx.root, "rprof": rprof, "entry": ctx.root.join(script), "out": result });
    runner(ctx, rscript, "report", job)?;
    let profile: Profile = serde_json::from_str(&fs::read_to_string(&result)?).context("reading the profile")?;
    Ok(profile)
}

// ------------------------------------------------------------------ the crate

// ------------------------------------------------------------------ the shim

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)] // scan interrupts R with SIGINT, which Windows doesn't have
    #[test]
    fn duration_ends_an_app_that_runs_until_closed() {
        if !Command::new("Rscript").arg("--version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no Rscript on PATH, skipping");
            return;
        }
        let tmp = std::env::temp_dir();
        // macOS's temp folder is behind a symlink; the profile has the real paths
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-r-duration-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // a server's shape: some work, then a long blocking wait
        let app = "work <- function(n) {\n  s <- 0\n  for (i in seq_len(n)) s <- s + i * i %% 7\n  s\n}\n\nif (sys.nframe() == 0) {\n  for (k in 1:3) work(400000)\n  Sys.sleep(3600)\n}\n";
        fs::write(dir.join("app.R"), app).unwrap();
        let ctx = Ctx::new(&dir).unwrap();
        let p = profile(&ctx, "Rscript", &["app.R".into()], Some(2.0));
        let _ = fs::remove_dir_all(&dir);
        let p = p.unwrap();
        assert!(p.functions.iter().any(|f| f.name == "work"), "{:?}", p.functions);
        assert!((1.5..12.0).contains(&p.wall), "{}", p.wall);
    }

    #[test]
    fn spots_r_and_its_script() {
        assert!(is_r("Rscript") && is_r("/usr/bin/Rscript") && is_r("C:\\R\\bin\\Rscript.exe") && !is_r("R"));
        let args = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        assert_eq!(entry(&args("--no-save app.R data.csv")).unwrap(), "app.R");
        assert!(entry(&args("--vanilla app.R")).unwrap_err().to_string().contains("startup file"));
        assert!(entry(&args("-e 1")).is_err());
    }

    #[test]
    fn bridge_encodes_and_compares_like_r() {
        if !Command::new("Rscript").arg("--version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no Rscript on PATH, skipping");
            return;
        }
        let bridge = std::env::temp_dir().join(format!("fa-bridge-test-{}.R", std::process::id()));
        fs::write(&bridge, BRIDGE).unwrap();
        let check = r#"
            fa <- new.env(); sys.source(commandArgs(TRUE)[1], envir = fa)
            stopifnot(
              fa$.fa_json(2) == "2", fa$.fa_json(c(1.5, 2)) == "[1.5,2]", fa$.fa_json(0.1) == "0.1",
              fa$.fa_json(5L) == "5", fa$.fa_json(c(TRUE, NA)) == "[true,null]", fa$.fa_json(NULL) == "null",
              fa$.fa_json(c(NaN, Inf, -Inf)) == '[{"$num":"NaN"},{"$num":"Inf"},{"$num":"-Inf"}]',
              fa$.fa_json(c(a = 1, b = 2)) == '{"a":1,"b":2}', fa$.fa_json(character(0)) == "[]",
              fa$.fa_json(list(1, "x\n\"")) == '[1,"x\\n\\""]', fa$.fa_json("\u00e9") == '"\u00e9"',
              fa$.fa_json(list(a = list(1, 2))) == '{"a":[1,2]}'
            )
            stopifnot(inherits(tryCatch(fa$.fa_json(factor("a")), error = function(e) e), "fa_unsupported"))
            stopifnot(
              fa$.fa_same(5L, 5), fa$.fa_same(c(a = 1), c(a = 1 + 1e-12)), !fa$.fa_same(c(a = 1), c(b = 1)),
              fa$.fa_same(NA_real_, NA), fa$.fa_same(NA_character_, NA), !fa$.fa_same(NA, 1),
              fa$.fa_same(Inf, Inf), !fa$.fa_same(Inf, -Inf), fa$.fa_same(character(0), NULL),
              !fa$.fa_same(list(1), 1), fa$.fa_same(list(c(1L, 2L)), list(c(1, 2))), !fa$.fa_same("a", "b"),
              !fa$.fa_same(4.2441e-19, 4.2441e-28), !fa$.fa_same(-0, 0), !fa$.fa_same(0L, -0), fa$.fa_same(-0, -0),
              fa$.fa_same(c(1, 2, 5.551115123125783e-17), c(1, 2, 0)), !fa$.fa_same(list(1, 5.551115123125783e-17), list(1, 0)),
              fa$.fa_same(1, 1 + 5e-10), !fa$.fa_same(1, 1 + 2e-9), fa$.fa_same(NaN, NaN), !fa$.fa_same(NaN, NA_real_),
              !fa$.fa_same(c(1e10, 3), c(1e10, 4)), !fa$.fa_same(c(1e308, Inf), c(1e308, 1e308))
            )
        "#;
        let script = bridge.with_extension("check.R");
        fs::write(&script, check).unwrap();
        let out = Command::new("Rscript").arg(&script).arg(&bridge).output().unwrap();
        let _ = fs::remove_file(&bridge);
        let _ = fs::remove_file(&script);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
}
