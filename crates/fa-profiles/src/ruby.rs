//! Ruby backend. No Ruby headers or libclang needed: the port is a plain Rust library with a
//! C entry point that takes and returns JSON, called through Ruby's built-in Fiddle.
//! The same bridge works for any language that can call C.

use crate::backend::Profile;
use crate::measurement::Ctx;
use crate::util::{combined, output, tail};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

const RUNNER: &str = include_str!("ruby/runner.rb");
const RECORDER: &str = include_str!("ruby/recorder.rb");

pub fn is_ruby(program: &str) -> bool {
    let stem = crate::util::program_stem(program);
    stem == "ruby"
}

pub fn resolve(program: &str, root: &Path) -> Result<String> {
    let prog = if program.contains(['/', '\\']) { root.join(program) } else { PathBuf::from(program) };
    let out = output(Command::new(&prog).args(["-e", "puts RbConfig.ruby, RUBY_VERSION"]).current_dir(root), "ruby")?;
    ensure!(out.status.success(), "{program} failed:\n{}", tail(&combined(&out), 5));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut lines = text.lines();
    let exe = lines.next().unwrap_or_default().trim().to_string();
    let version: Vec<u32> = lines.next().unwrap_or_default().split('.').filter_map(|s| s.parse().ok()).collect();
    ensure!(version.as_slice() >= &[3, 3][..], "Ruby 3.3 or newer is needed (found {version:?})");
    Ok(exe)
}

/// runner, stopping the run from outside after `limit` (the app may not stop on Interrupt).
fn runner_for(
    ctx: &Ctx,
    ruby: &str,
    mode: &str,
    job: Value,
    app_args: &[String],
    limit: Option<Duration>,
) -> Result<Output> {
    let script = ctx.fast.join("runner.rb");
    fs::write(&script, RUNNER)?;
    fs::write(ctx.fast.join("recorder.rb"), RECORDER)?;
    let job_path = ctx.fast.join(format!("job-{mode}.json"));
    fs::write(&job_path, serde_json::to_vec_pretty(&job)?)?;
    let (out, killed) = crate::util::output_for(
        Command::new(ruby)
            .arg(&script)
            .arg(mode)
            .arg(&job_path)
            .arg("--")
            .args(app_args)
            .current_dir(&ctx.root)
            .stdin(Stdio::null()),
        "ruby",
        limit,
        Duration::from_secs(10),
    )?;
    ensure!(!killed, "the app was still running 15s after --duration: does it stop on Ctrl+C?");
    if !out.status.success() {
        bail!("the ruby {mode} step failed ({}):\n{}", out.status, tail(&combined(&out), 30));
    }
    Ok(out)
}

/// `duration`: interrupt the app after that many seconds (servers and GUIs that run until closed).
pub fn profile(ctx: &Ctx, ruby: &str, args: &[String], duration: Option<f64>) -> Result<Profile> {
    let result = ctx.fast.join("profile.json");
    let job = json!({ "root": ctx.root, "out": result, "duration": duration });
    runner_for(ctx, ruby, "profile", job, args, duration.map(|d| Duration::from_secs_f64(d + 15.0)))?;
    let profile: Profile = serde_json::from_str(&fs::read_to_string(&result)?).context("reading the profile")?;
    Ok(profile)
}

// ------------------------------------------------------------------ the crate (C ABI, JSON in/out)

// ------------------------------------------------------------------ the shim

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn duration_stops_an_app_that_runs_until_closed() {
        if !Command::new("ruby").arg("-v").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no ruby on PATH, skipping");
            return;
        }
        let tmp = std::env::temp_dir();
        // macOS's temp folder is behind a symlink; the profile has the real paths
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-ruby-duration-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // a server's shape: some work, then a long blocking wait
        let app = "def work(n)\n  (0...n).sum { |i| i * i % 7 }\nend\n\nif __FILE__ == $0\n  3.times { work(200_000) }\n  sleep 3600\nend\n";
        fs::write(dir.join("app.rb"), app).unwrap();
        let ctx = Ctx::new(&dir).unwrap();
        let p = profile(&ctx, "ruby", &["app.rb".into()], Some(1.0));
        let _ = fs::remove_dir_all(&dir);
        let p = p.unwrap();
        assert!(p.functions.iter().any(|f| f.name == "work" && f.ncalls == 3), "{:?}", p.functions);
        assert!((0.9..10.0).contains(&p.wall), "{}", p.wall);
    }

    #[test]
    fn same_named_methods_in_one_file_are_profiled_apart() {
        let Ok(ruby) = resolve("ruby", Path::new(".")) else {
            eprintln!("no Ruby 3.3+ on PATH, skipping");
            return;
        };
        let tmp = std::env::temp_dir();
        // macOS's temp folder is behind a symlink; the profile has the real paths
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-rb-samename-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let lib = "module Fast\n  def self.call(x)\n    x + 1\n  end\nend\n\nclass Slow\n  def call(n)\n    (0...n).sum { |i| i * i % 7 }\n  end\nend\n";
        let app = "require_relative \"lib\"\n\nt = 0\n200.times { |i| t += Fast.call(i) }\n20.times { t += Slow.new.call(20_000) }\nputs t\n";
        fs::write(dir.join("lib.rb"), lib).unwrap();
        fs::write(dir.join("app.rb"), app).unwrap();
        let ctx = Ctx::new(&dir).unwrap();
        let p = profile(&ctx, &ruby, &["app.rb".into()], None);
        let _ = fs::remove_dir_all(&dir);
        let p = p.unwrap();
        let mut calls: Vec<_> = p
            .functions
            .iter()
            .filter(|f| f.name == "call")
            .map(|f| (f.line, f.ncalls, f.blockers.is_empty()))
            .collect();
        calls.sort();
        // Fast.call (portable) and Slow#call (an instance method) are two rows, not one
        assert_eq!(calls, [(2, 200, true), (8, 20, false)], "{:?}", p.functions);
    }

    #[test]
    fn scan_applies_the_ruby_options_that_change_what_loads() {
        let Ok(ruby) = resolve("ruby", Path::new(".")) else {
            eprintln!("no Ruby 3.3+ on PATH, skipping");
            return;
        };
        let tmp = std::env::temp_dir();
        // macOS's temp folder is behind a symlink; the profile has the real paths
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-rb-options-test-{}", std::process::id()));
        fs::create_dir_all(dir.join("lib")).unwrap();
        fs::create_dir_all(dir.join("sub")).unwrap();
        let util = "module Util\n  def self.sq(x)\n    x * x\n  end\nend\n";
        let loop_sq = "t = 0\n300.times { |i| t += Util.sq(i) }\nputs t\n";
        fs::write(dir.join("lib/util.rb"), util).unwrap();
        fs::write(dir.join("app.rb"), format!("require \"util\"\n\n{loop_sq}")).unwrap();
        fs::write(dir.join("bare.rb"), loop_sq).unwrap();
        fs::write(
            dir.join("sub/app.rb"),
            "def twice(x)\n  x * 2\nend\n\nt = 0\n300.times { |i| t += twice(i) }\nputs t\n",
        )
        .unwrap();
        let ctx = Ctx::new(&dir).unwrap();
        let run = |args: &[&str], func: &str| {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            let p = profile(&ctx, &ruby, &args, None).map_err(|e| format!("{args:?}: {e:#}"))?;
            p.functions
                .iter()
                .find(|f| f.name == func && f.ncalls == 300)
                .map(|f| f.file.clone())
                .ok_or(format!("{args:?}: {:?}", p.functions))
        };
        let results = [
            run(&["-I", "lib", "app.rb"], "sq"),
            run(&["-Ilib", "app.rb"], "sq"),
            // -r loads the library before the script, which doesn't require it
            run(&["-I", "lib", "-r", "util", "bare.rb"], "sq"),
            run(&["-Ilib", "-rutil", "bare.rb"], "sq"),
            run(&["-C", "sub", "app.rb"], "twice"),
        ];
        let _ = fs::remove_dir_all(&dir);
        let files: Vec<String> = results.into_iter().map(|r| r.unwrap()).collect();
        assert_eq!(files, ["lib/util.rb", "lib/util.rb", "lib/util.rb", "lib/util.rb", "sub/app.rb"]);
    }
}
