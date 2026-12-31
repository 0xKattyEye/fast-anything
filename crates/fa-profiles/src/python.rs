//! Python backend: profile with cProfile, record real calls, scaffold a PyO3 crate, build it,
//! replay the recordings against it, and swap it in with a small reversible shim.

use crate::backend::Profile;
use crate::measurement::Ctx;
use crate::util::{combined, output, tail};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

const RUNNER: &str = include_str!("python/runner.py");
const HOOK: &str = include_str!("python/sitecustomize.py");
pub const DISABLE_ENV: &str = "FAST_ANYTHING_DISABLE";

pub fn is_python(program: &str) -> bool {
    let stem = crate::util::program_stem(program);
    stem == "py" || stem.starts_with("python") || stem.starts_with("pypy")
}

/// Tools that run a command inside a project's virtualenv: `uv run app.py`, `poetry run python app.py`.
const ENV_RUNNERS: &[&str] = &["uv", "poetry", "pipenv", "pdm", "hatch", "rye"];

/// `uv run [python] app.py ...` (and the other ENV_RUNNERS) as `<the env's python> app.py ...`, so
/// every later run uses the same interpreter and packages. `query` runs the runner's own python
/// and returns what it prints. None when the command doesn't start with a runner.
pub fn unwrap_env_runner(command: &[String], query: impl Fn(&[&str]) -> Result<String>) -> Result<Option<Vec<String>>> {
    let runner = crate::util::program_stem(command.first().map(String::as_str).unwrap_or_default());
    if !ENV_RUNNERS.contains(&runner.as_str()) || command.get(1).map(String::as_str) != Some("run") {
        return Ok(None);
    }
    let mut rest = &command[2..];
    if rest.first().is_some_and(|a| is_python(a)) {
        rest = &rest[1..];
    }
    let shown = command[..2].join(" ");
    match rest.first().map(String::as_str) {
        None => bail!("name the script after {shown}, e.g.  fast scan -- {shown} app.py"),
        Some(a) if a.starts_with('-') && a != "-m" => bail!(
            "fast-anything can't pass options to {shown}. Get its interpreter with  {shown} python -c \"import sys; print(sys.executable)\"  and scan with that: fast scan -- <that python> app.py"
        ),
        Some(a) if a != "-m" && !a.ends_with(".py") => bail!(
            "{a} isn't a .py script. Run the code it starts as  {shown} python -m <module>  or  {shown} python <script>.py"
        ),
        _ => {}
    }
    let mut ask = command[..2].iter().map(String::as_str).collect::<Vec<_>>();
    // -X utf8: a piped stdout is in the ANSI code page on Windows, and the path is read back as UTF-8
    ask.extend(["python", "-X", "utf8", "-c", "import sys; print(sys.executable)"]);
    let exe = query(&ask)?.trim().to_string();
    ensure!(!exe.is_empty(), "{shown} didn't say which python it uses");
    Ok(Some(std::iter::once(exe).chain(rest.iter().cloned()).collect()))
}

/// Whether `arg` is a Windows Python Launcher (`py`) version selector such as `-3`, `-3.13`,
/// `-3.13.1`, `-3.13t`, `-3.13t-64`, `-3-arm64`, `-V:3.13`, `-V:`, or `--version:3.13`.
/// Excludes `-0`/`-0p` (`--list`), `-V`, and plain Python flags.
fn is_py_version_selector(arg: &str) -> bool {
    if arg.starts_with("-V:") || arg.starts_with("--version:") {
        return true;
    }
    let Some(rest) = arg.strip_prefix('-') else {
        return false;
    };
    let (ver, suffix) = match rest.find('-') {
        Some(i) => (&rest[..i], Some(&rest[i + 1..])),
        None => (rest, None),
    };
    // Free-threaded builds (PEP 703) allow a trailing `t`/`T` before any arch suffix (e.g. `-3.13t-64`).
    let ver = ver.strip_suffix(['t', 'T']).unwrap_or(ver);
    let mut parts = ver.split('.');
    let valid_ver = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        // py.exe only treats single-digit major versions 2 and 3 as short selectors (`-2...`, `-3...`).
        (Some("2" | "3"), min, micro, None) => {
            let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
            min.is_none_or(digits) && micro.is_none_or(digits)
        }
        _ => false,
    };
    let valid_suffix = match suffix {
        None => true,
        Some(s) => !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()),
    };
    valid_ver && valid_suffix
}

/// Split off a leading Windows Python Launcher (`py`) version selector.
/// Only applies when `program` is `py`; `python`/`python3` and `py` without a selector are untouched.
fn split_py_launcher_selector<'a>(program: &str, args: &'a [String]) -> (Option<&'a str>, &'a [String]) {
    if crate::util::program_stem(program) == "py"
        && let Some((first, rest)) = args.split_first()
        && is_py_version_selector(first)
    {
        return (Some(first.as_str()), rest);
    }
    (None, args)
}

/// The absolute interpreter path behind python, python3, py, .venv/bin/python, ...
pub fn resolve(program: &str, args: &[String], root: &Path) -> Result<String> {
    if !is_python(program) {
        bail!(
            "fast-anything v0.1 speaks Python. Start the command with python, e.g.\n    fast scan -- python app.py\n  (Node/TypeScript is next on the roadmap)"
        );
    }
    let prog = if program.contains(['/', '\\']) { root.join(program) } else { PathBuf::from(program) };
    let selector = if cfg!(windows) { split_py_launcher_selector(program, args).0 } else { None };
    let mut cmd = Command::new(&prog);
    if let Some(sel) = selector {
        cmd.arg(sel);
    }
    let out = output(
        utf8_output(cmd.args(["-c", "import sys; print(sys.executable); print(*sys.version_info[:2])"]))
            .current_dir(root),
        "python",
    )?;
    ensure!(out.status.success(), "{program} failed:\n{}", tail(&combined(&out), 5));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut lines = text.lines();
    let exe = lines.next().unwrap_or_default().trim().to_string();
    let version: Vec<u32> =
        lines.next().unwrap_or_default().split_whitespace().filter_map(|s| s.parse().ok()).collect();
    ensure!(!exe.is_empty(), "couldn't find the interpreter behind {program}");
    ensure!(version.as_slice() >= &[3, 10][..], "Python 3.10 or newer is needed (found {version:?})");
    Ok(exe)
}

/// Drop a leading Windows `py` launcher version selector when `ctx.command` started with `py`.
/// Shared by `profile`, `record` (via `helper`), and `bench` so the resolved `python.exe` and
/// `runner.py` never receive launcher-only flags like `-3`, `-3.13`, or `-V:3.13`.
fn strip_launcher_selector<'a>(ctx: &Ctx, args: &'a [String]) -> &'a [String] {
    if cfg!(windows) {
        let program = ctx.command.first().map(String::as_str).unwrap_or_default();
        split_py_launcher_selector(program, args).1
    } else {
        args
    }
}

/// Make Python write UTF-8 to a pipe: on Windows (before Python 3.15) that is the ANSI code page, which
/// mangles a path like `C:\Users\Dánièle\venv` once it's read back as UTF-8.
fn utf8_output(cmd: &mut Command) -> &mut Command {
    cmd.env("PYTHONIOENCODING", "utf-8").env("PYTHONUTF8", "1")
}

fn helper_command(ctx: &Ctx, python: &str, runner: &Path, mode: &str, job_path: &Path, app_args: &[String]) -> Command {
    let app_args = strip_launcher_selector(ctx, app_args);
    let mut cmd = Command::new(python);
    cmd.arg(runner).arg(mode).arg(job_path).arg("--").args(app_args).current_dir(&ctx.root).stdin(Stdio::null());
    utf8_output(&mut cmd);
    cmd
}

/// helper, stopping the run from outside after `limit` (the app may ignore the runner's Ctrl+C).
fn helper_for(
    ctx: &Ctx,
    python: &str,
    mode: &str,
    job: Value,
    app_args: &[String],
    limit: Option<Duration>,
) -> Result<Output> {
    let runner = ctx.fast.join("runner.py");
    fs::write(&runner, RUNNER)?;
    let job_path = ctx.fast.join("job-profile.json");
    fs::write(&job_path, serde_json::to_vec_pretty(&job)?)?;
    let mut cmd = helper_command(ctx, python, &runner, mode, &job_path, app_args);
    if mode != "verify" {
        watch_workers(ctx, &mut cmd, &runner, &job_path, mode)?;
    }
    let (out, killed) = crate::util::output_for(&mut cmd, "python", limit, Duration::from_secs(10))?;
    if killed {
        bail!(
            "the app was still running {}s after --duration: does it stop on Ctrl+C?",
            limit.unwrap_or_default().as_secs()
        );
    }
    if !out.status.success() {
        bail!("the python profile run failed ({}):\n{}", out.status, tail(&combined(&out), 30));
    }
    Ok(out)
}

/// Let the app's multiprocessing workers profile or record too: a sitecustomize first on PYTHONPATH
/// wraps each worker (see python/sitecustomize.py), which leaves its results in .fast/children.
fn watch_workers(ctx: &Ctx, cmd: &mut Command, runner: &Path, job: &Path, mode: &str) -> Result<()> {
    let hook = ctx.fast.join("hook");
    fs::create_dir_all(&hook)?;
    fs::write(hook.join("sitecustomize.py"), HOOK)?;
    let children = ctx.fast.join("children");
    let _ = fs::remove_dir_all(&children);
    fs::create_dir_all(&children)?;
    let mut paths = vec![hook];
    if let Some(existing) = std::env::var_os("PYTHONPATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    // A project path with the separator in it (legal on Linux: `/work/x:a`) can't go on PYTHONPATH,
    // so the main process is still profiled or recorded, and its worker processes aren't (#212).
    let joined = match crate::util::join_search_path(paths) {
        Ok(joined) => joined,
        // only the main process is covered then
        Err(_) => return Ok(()),
    };
    cmd.env("PYTHONPATH", joined)
        .env("FAST_ANYTHING_CHILDREN", &children)
        .env("FAST_ANYTHING_RUNNER", runner)
        .env("FAST_ANYTHING_JOB", job)
        .env("FAST_ANYTHING_MODE", mode);
    Ok(())
}

/// `duration`: stop the app after that many seconds (as Ctrl+C would), for servers and GUIs.
/// `keep_failed`: rank the profile even when the app exits non-zero or raises (the runner adds a note).
pub fn profile(
    ctx: &Ctx,
    python: &str,
    app_args: &[String],
    duration: Option<f64>,
    keep_failed: bool,
) -> Result<Profile> {
    let out = ctx.fast.join("profile.json");
    let job = json!({ "root": ctx.root, "out": out, "max": 40, "duration": duration, "keep_failed": keep_failed });
    let limit = duration.map(|d| Duration::from_secs_f64(d + 15.0));
    helper_for(ctx, python, "profile", job, app_args, limit)?;
    let profile: Profile = serde_json::from_str(&fs::read_to_string(&out)?).context("reading the profile")?;
    Ok(profile)
}

// ------------------------------------------------------------------ the Rust crate

// ------------------------------------------------------------------ verify

// ------------------------------------------------------------------ the shim

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn py_launcher_version_selectors_split_and_strip_for_profile() {
        let argv = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        for (prog, raw, want_sel, want_rest) in [
            ("py", "-3 app.py", Some("-3"), vec!["app.py"]),
            ("py", "-3.13 app.py arg1", Some("-3.13"), vec!["app.py", "arg1"]),
            ("py", "-3.13.1 app.py", Some("-3.13.1"), vec!["app.py"]),
            ("py", "-3t app.py", Some("-3t"), vec!["app.py"]),
            ("py", "-3.13t-64 app.py", Some("-3.13t-64"), vec!["app.py"]),
            ("py", "-V:3.13 -u app.py", Some("-V:3.13"), vec!["-u", "app.py"]),
            ("py", "--version:3.13 app.py", Some("--version:3.13"), vec!["app.py"]),
            ("py", "-V: app.py", Some("-V:"), vec!["app.py"]),
            ("py", "--version: app.py", Some("--version:"), vec!["app.py"]),
            ("py", "-3.13-64 app.py", Some("-3.13-64"), vec!["app.py"]),
            ("C:\\Windows\\py.exe", "-V:PythonCore/3.13 app.py", Some("-V:PythonCore/3.13"), vec!["app.py"]),
            ("py", "app.py", None, vec!["app.py"]),
            ("py", "-u app.py", None, vec!["-u", "app.py"]),
            ("py", "-0 app.py", None, vec!["-0", "app.py"]),
            ("py", "-1 app.py", None, vec!["-1", "app.py"]),
            ("py", "-10 app.py", None, vec!["-10", "app.py"]),
            ("py", "-V app.py", None, vec!["-V", "app.py"]),
            ("py", "--VERSION:3.13 app.py", None, vec!["--VERSION:3.13", "app.py"]),
            ("python", "-3 app.py", None, vec!["-3", "app.py"]),
            ("python", "app.py", None, vec!["app.py"]),
            ("python3", "-V:3.13 app.py", None, vec!["-V:3.13", "app.py"]),
        ] {
            let args = argv(raw);
            let (sel, rest) = split_py_launcher_selector(prog, &args);
            assert_eq!(sel, want_sel, "{prog} {raw}");
            assert_eq!(rest, want_rest.as_slice(), "{prog} {raw}");
        }

        // The profiled command loses the selector on Windows and leaves non-Windows untouched.
        let dir = std::env::temp_dir().join(format!("fa-py-launcher-cmd-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut ctx = Ctx::new(&dir).unwrap();
        for (cmd, win_want, non_win_want) in [
            (argv("py -3 app.py"), argv("app.py"), argv("-3 app.py")),
            (argv("py -3.13 app.py --flag"), argv("app.py --flag"), argv("-3.13 app.py --flag")),
            (argv("py -V:3.13 -u app.py"), argv("-u app.py"), argv("-V:3.13 -u app.py")),
            (argv("py app.py"), argv("app.py"), argv("app.py")),
            (argv("python app.py"), argv("app.py"), argv("app.py")),
        ] {
            ctx.command = cmd.clone();
            let want = if cfg!(windows) { win_want } else { non_win_want };
            // runner.py gets the stripped args (no selector after --).
            let helper_cmd = helper_command(
                &ctx,
                "C:\\Python313\\python.exe",
                Path::new("runner.py"),
                "profile",
                Path::new("job.json"),
                &cmd[1..],
            );
            let passed: Vec<String> = helper_cmd
                .get_args()
                .skip_while(|a| *a != "--")
                .skip(1)
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert_eq!(passed, want, "profile runner args for {cmd:?}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn py_launcher_scan_works_with_version_selectors() {
        if !cfg!(windows) || !Command::new("py").arg("--version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no Windows py launcher on PATH, skipping");
            return;
        }
        let ver_out = Command::new("py")
            .args(["-c", "import sys; print(f'{sys.version_info[0]}.{sys.version_info[1]}')"])
            .output()
            .unwrap();
        assert!(ver_out.status.success());
        let xy = String::from_utf8_lossy(&ver_out.stdout).trim().to_string();
        let dir = std::env::temp_dir().join(format!("fa-py-launcher-e2e-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("work.py"), "def crunch(n: int) -> int:\n    return sum(i * i for i in range(n))\n")
            .unwrap();
        fs::write(
            dir.join("app.py"),
            "import sys\nfrom work import crunch\nif __name__ == '__main__':\n\
             \x20   for bad in ('-3', '-V:', '--version:'):\n\
             \x20       assert not any(a.startswith(bad) for a in sys.orig_argv), sys.orig_argv\n\
             \x20   print(sum(crunch(500) for _ in range(50)))\n",
        )
        .unwrap();
        // Verify resolve forwards the selector to py.exe (a nonexistent version must fail instead of falling back).
        assert!(
            resolve("py", &[String::from("-V:fast-anything-nonexistent/3.99"), String::from("app.py")], &dir).is_err(),
            "nonexistent py launcher selector must fail resolve"
        );
        for cmd in [
            vec!["py".into(), "-3".into(), "app.py".into()],
            vec!["py".into(), format!("-{xy}"), "app.py".into()],
            vec!["py".into(), format!("-V:{xy}"), "app.py".into()],
            vec!["py".into(), "app.py".into()],
            vec!["python".into(), "app.py".into()],
        ] {
            crate::testing::scan(&dir, cmd.clone(), None).unwrap_or_else(|e| panic!("scan {cmd:?} failed: {e:#}"));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn duration_stops_an_app_that_runs_until_closed() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let tmp = std::env::temp_dir();
        // macOS's temp folder is behind a symlink; the profile has the real paths
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-py-duration-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // a server's shape: some work, then a long blocking wait
        let app = "import time\n\ndef work(n):\n    return sum(i * i for i in range(n))\n\nif __name__ == '__main__':\n    while True:\n        work(20000)\n        time.sleep(0.05)\n        if work(1) > 0:\n            time.sleep(3600)\n";
        fs::write(dir.join("app.py"), app.replace("work(1) > 0", "time.time() < 0")).unwrap();
        fs::write(dir.join("slow.py"), app).unwrap();
        let ctx = Ctx::new(&dir).unwrap();
        let started = std::time::Instant::now();
        let looping = profile(&ctx, python, &["app.py".into()], Some(1.0), false);
        let blocked = profile(&ctx, python, &["slow.py".into()], Some(1.0), false);
        let took = started.elapsed().as_secs_f64();
        let _ = fs::remove_dir_all(&dir);
        for p in [looping.unwrap(), blocked.unwrap()] {
            assert!(p.functions.iter().any(|f| f.name == "work"), "{:?}", p.functions);
            assert!((0.9..5.0).contains(&p.wall), "{}", p.wall);
        }
        assert!(took < 12.0, "{took}");
    }

    #[test]
    fn reading_the_environment_or_argv_blocks() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("fa-environ-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("runner.py"), RUNNER).unwrap();
        fs::write(
            dir.join("work.py"),
            "import json\nimport os\nimport sys\n\n\
             def subscript(x):\n    return x * int(os.environ['SCALE'])\n\n\
             def chained(x):\n    return os.environ['PATHS'].split(':') + [x]\n\n\
             def member(x):\n    return x if 'CI' in os.environ else -x\n\n\
             def argv(x):\n    return len(sys.argv[1]) + x\n\n\
             def getenv(x):\n    return x * int(os.environ.get('SCALE', 1))\n\n\
             def constants(x):\n    return x + len(os.sep) + sys.maxsize\n\n\
             def keys(x):\n    return [k for k in os.environb] + [x]\n\n\
             def orig(x):\n    return sys.orig_argv[0] + x\n\n\
             def load():\n    return json.load(sys.stdin)\n\n\
             def write(x):\n    sys.stdout.write(x)\n",
        )
        .unwrap();
        let check = "import runpy, sys, os\n\
                     d = sys.argv[1]\n\
                     describe = runpy.run_path(os.path.join(d, 'runner.py'))['describe']\n\
                     f = os.path.join(d, 'work.py')\n\
                     want = {5: ('subscript', ['does I/O: os.environ']), 8: ('chained', ['does I/O: os.environ']),\n\
                             11: ('member', ['does I/O: os.environ']), 14: ('argv', ['does I/O: sys.argv']),\n\
                             17: ('getenv', ['does I/O: os.environ.get']), 20: ('constants', []),\n\
                             23: ('keys', ['does I/O: os.environb']), 26: ('orig', ['does I/O: sys.orig_argv']),\n\
                             29: ('load', ['does I/O: sys.stdin']), 32: ('write', ['does I/O: sys.stdout.write'])}\n\
                     for line, (name, blockers) in want.items():\n\
                     \x20   got = describe(f, line, name, None, d)['blockers']\n\
                     \x20   assert got == blockers, (name, got)\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn class_methods_that_dont_use_cls_are_portable() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("fa-classmethod-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("runner.py"), RUNNER).unwrap();
        fs::write(
            dir.join("text.py"),
            "class Text:\n    LIMIT = 3\n\n    @classmethod\n    def lev(cls, a: str, b: str = 'x') -> int:\n        return len(a) + len(b)\n\n    @classmethod\n    def capped(cls, a: str) -> int:\n        return min(len(a), cls.LIMIT)\n",
        )
        .unwrap();
        let check = "import runpy, sys, os\n\
                     d = sys.argv[1]\n\
                     describe = runpy.run_path(os.path.join(d, 'runner.py'))['describe']\n\
                     f = os.path.join(d, 'text.py')\n\
                     info = describe(f, 5, 'lev', None, d)\n\
                     assert info['owner'] == 'Text' and info['blockers'] == [], info\n\
                     assert [(p['name'], p['default']) for p in info['params']] == [('a', None), ('b', \"'x'\")], info['params']\n\
                     info = describe(f, 9, 'capped', None, d)\n\
                     assert info['blockers'] == ['classmethod that uses cls (one that doesn\\'t can move)'], info\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn star_args_and_kwargs_are_parameters() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("fa-varargs-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("runner.py"), RUNNER).unwrap();
        fs::write(
            dir.join("v.py"),
            "def both(a: int, *args: int, scale: int = 2, **kw: int) -> int:\n    return a\n\n\
             def only_kw(a: int, **kw) -> int:\n    return a\n\n\
             def bare(a: int, *, b: int = 1) -> int:\n    return a\n\n\
             class C:\n    @classmethod\n    def make(cls, *args: int) -> int:\n        return len(args)\n",
        )
        .unwrap();
        let check = "import runpy, sys, os\n\
                     d = sys.argv[1]\n\
                     describe = runpy.run_path(os.path.join(d, 'runner.py'))['describe']\n\
                     f = os.path.join(d, 'v.py')\n\
                     def shape(line, name):\n    \
                         info = describe(f, line, name, None, d)\n    \
                         assert info['blockers'] == [], info\n    \
                         assert not any('missing type hints' in w for w in info['warnings']), info['warnings']\n    \
                         return [(p['name'], bool(p.get('splat')), bool(p.get('kwsplat')), bool(p.get('kwonly'))) for p in info['params']]\n\
                     assert shape(1, 'both') == [('a', False, False, False), ('args', True, False, False), ('scale', False, False, True), ('kw', False, True, False)]\n\
                     assert shape(4, 'only_kw') == [('a', False, False, False), ('kw', False, True, False)]\n\
                     assert shape(7, 'bare') == [('a', False, False, False), ('b', False, False, True)]\n\
                     assert shape(11, 'make') == [('args', True, False, False)]\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn static_methods_are_portable() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("fa-static-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("runner.py"), RUNNER).unwrap();
        fs::write(
            dir.join("text.py"),
            "class Text:\n    @staticmethod\n    def lev(a: str, b: str) -> int:\n        return 0\n\n    def size(self) -> int:\n        return 0\n",
        )
        .unwrap();
        let check = "import runpy, sys, os\n\
                     d = sys.argv[1]\n\
                     describe = runpy.run_path(os.path.join(d, 'runner.py'))['describe']\n\
                     f = os.path.join(d, 'text.py')\n\
                     info = describe(f, 3, 'lev', None, d)\n\
                     assert info['owner'] == 'Text' and info['blockers'] == [], info\n\
                     info = describe(f, 6, 'size', None, d)\n\
                     assert info['owner'] is None and info['blockers'], info\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    /// Calls reached through an import: `sp.run` after `import subprocess as sp`, `system` after
    /// `from os import system`. Each case says what `describe` must block, and what it must leave alone
    /// (shadowed names, imports in another function, pure calls, the checks that worked without imports).
    const IMPORT_CASES: &str = r#"import ast, os, runpy, sys
runner, d = sys.argv[1], sys.argv[2]
describe = runpy.run_path(runner)["describe"]
CASES = [
    # (name, source, function, expected blockers)
    ("alias", "import subprocess as sp\ndef f(x):\n    sp.run(['true'])\n    return x\n", "f", ["does I/O: subprocess.run"]),
    ("from", "from os import system\ndef f(x):\n    system('true')\n    return x\n", "f", ["does I/O: os.system"]),
    ("path", "from pathlib import Path\ndef f(x, p):\n    Path(p).write_text(str(x))\n    return x\n", "f", ["does I/O: pathlib.Path"]),
    ("random", "from random import random\ndef f(x):\n    return x + random()\n", "f", ["not deterministic: random.random"]),
    ("local import", "def f(x):\n    from time import sleep\n    sleep(0)\n    return x\n", "f", ["not deterministic: time.sleep"]),
    ("gzip open (regression)", "from gzip import open\ndef f(p):\n    return open(p).read()\n", "f", ["does I/O: open"]),
    ("rich print (regression)", "from rich import print\ndef f(x):\n    print(x)\n    return x\n", "f", ["does I/O: print"]),
    ("builtins alias", "import builtins as b\ndef f(p):\n    return b.open(p)\n", "f", ["does I/O: open"]),
    ("numpy random (regression)", "from numpy import random\ndef f():\n    return random.random()\n", "f", ["not deterministic: random.random"]),
    ("local leak FP", "def other():\n    import random as r\n    return r.random()\n\ndef pure(r):\n    return r.get('k')\n", "pure", []),
    ("local overwrite FN", "import random as r\ndef impure():\n    return r.random()\ndef other():\n    import math as r\n    return r.sqrt(4)\n", "impure", ["not deterministic: random.random"]),
    ("local overwrite FP", "import math as m\ndef pure(x):\n    return m.sqrt(x)\ndef other():\n    import random as m\n    return m.random()\n", "pure", []),
    ("main leak FP", "def parse(p):\n    return p.split('/')\n\nif __name__ == '__main__':\n    import pathlib as p\n    p.Path('x').write_text('hi')\n", "parse", []),
    ("param shadow", "from os import path\ndef f(path):\n    return path.strip()\n", "f", []),
    ("local assign shadow", "from os import system\ndef f(x):\n    system = lambda v: v + 1\n    return system(x)\n", "f", []),
    ("nested def shadow", "from os import system\ndef f(x):\n    def system(y):\n        return y + 1\n    return system(x)\n", "f", []),
    ("class shadow", "from pathlib import Path\nclass Path:\n    pass\ndef f(x):\n    return Path(x)\n", "f", []),
    ("local import beats top", "def run(x):\n    return x + 1\ndef danger(cmd):\n    from subprocess import run\n    run(cmd)\n    return 0\n", "danger", ["does I/O: subprocess.run"]),
    ("top beats module import", "from subprocess import run\ndef run(x):\n    return x + 1\ndef f(x):\n    return run(x)\n", "f", []),
    ("try/except both", "try:\n    import subprocess as sp\nexcept ImportError:\n    import my_stub as sp\ndef f(x):\n    sp.run(['true'])\n    return x\n", "f", ["does I/O: subprocess.run"]),
    ("relative shadows", "import random as helper\ndef f():\n    from . import helper\n    return helper.compute()\n", "f", []),
    ("urlparse pure", "from urllib.parse import urlparse\ndef f(u):\n    return urlparse(u).netloc\n", "f", []),
    ("timedelta pure", "from datetime import date, timedelta\ndef f(y):\n    return date(y, 1, 1) + timedelta(days=1)\n", "f", []),
    ("datetime.now nondet", "from datetime import datetime\ndef f():\n    return datetime.now()\n", "f", ["not deterministic: datetime.now"]),
    ("os.path.join pure", "from os.path import join\ndef f(a, b):\n    return join(a, b)\n", "f", []),
    ("os.path.exists io", "from os.path import exists\ndef f(p):\n    return exists(p)\n", "f", ["does I/O: os.path.exists"]),
    ("StringIO pure", "from io import StringIO\ndef f(s):\n    return StringIO(s).read()\n", "f", []),
    ("math pure", "from math import sqrt\ndef f(x):\n    return sqrt(x)\n", "f", []),
    ("future", "from __future__ import annotations\ndef f(x: int) -> int:\n    return x\n", "f", []),
    ("dotted alias", "import os.path as osp\ndef f(p):\n    return osp.getsize(p)\n", "f", ["does I/O: os.path.getsize"]),
    ("plain dotted import", "import os.path\ndef f(p):\n    return os.path.getsize(p)\n", "f", ["does I/O: os.path.getsize"]),
    ("pl alias is pathlib", "import pathlib as pl\ndef f(p, x):\n    pl.Path(p).write_text(str(x))\n    return x\n", "f", ["does I/O: pathlib.Path"]),
    ("numpy random alias", "from numpy import random as rng\ndef f():\n    return rng.random()\n", "f", ["not deterministic: numpy.random.random"]),
    ("comprehension target", "import pathlib as p\ndef f(items):\n    xs = [p.strip() for p in items]\n    p.Path('o').write_text('x')\n    return xs\n", "f", ["does I/O: pathlib.Path"]),
    ("nested def binding", "from os import system\ndef f(x):\n    def inner():\n        system = 1\n    return system(x)\n", "f", ["does I/O: os.system"]),
    ("nested def import", "import random as r\ndef f():\n    def inner():\n        import math as r\n    return r.random()\n", "f", ["not deterministic: random.random"]),
    ("nested import stays inside", "import math as m\ndef f(x):\n    def inner():\n        import subprocess as m\n    return m.sqrt(x)\n", "f", []),
    ("lambda param", "from os import path\ndef f(items):\n    return sorted(items, key=lambda path: path.lower())\n", "f", []),
    ("nested def param", "from os import path\ndef f(items):\n    def norm(path):\n        return path.strip()\n    return [norm(i) for i in items]\n", "f", []),
    ("main guard import counts", "def f(x):\n    return p.Path(x).read_text()\nif __name__ == '__main__':\n    import pathlib as p\n    f('x')\n", "f", ["does I/O: pathlib.Path"]),
    ("polyfill def", "try:\n    from subprocess import run\nexcept ImportError:\n    def run(cmd):\n        return None\ndef f(cmd):\n    run(cmd)\n    return 0\n", "f", ["does I/O: subprocess.run"]),
    ("import after def", "def run(x):\n    return x + 1\nfrom subprocess import run\ndef f(x):\n    return run(x)\n", "f", ["does I/O: subprocess.run"]),
    ("module reassign", "from os import path\npath = {'a': 1}\ndef f(k):\n    return path.get(k)\n", "f", []),
    ("module relative after", "import random as helper\nfrom . import helper\ndef f():\n    return helper.compute()\n", "f", []),
    ("match capture", "from os import path\ndef f(x):\n    match x:\n        case str() as path:\n            return path.strip()\n    return x\n", "f", []),
    ("builtins param", "def f(builtins, x):\n    return builtins.open(x)\n", "f", []),
    ("plain builtins import", "import builtins\ndef f(x):\n    return builtins.open(x)\n", "f", ["does I/O: open"]),
    ("fromisoformat pure", "from datetime import date\ndef f(s):\n    return date.fromisoformat(s)\n", "f", []),
    ("datetime alias now", "from datetime import datetime as dt\ndef f():\n    return dt.now()\n", "f", ["not deterministic: datetime.datetime.now"]),
    ("uuid5 pure", "from uuid import uuid5, NAMESPACE_DNS\ndef f(s):\n    return uuid5(NAMESPACE_DNS, s)\n", "f", []),
    ("class method scope", "import subprocess as sp\nclass C:\n    sp = 1\n    @staticmethod\n    def f(x):\n        sp.run(['true'])\n        return x\n", "f", ["does I/O: subprocess.run"]),
    ("np.random", "import numpy as np\ndef f(n):\n    return np.random.rand(n)\n", "f", ["not deterministic: numpy.random.rand"]),
    ("local import then reassign", "def f(k):\n    from os import path\n    path = {'a': 1}\n    return path.get(k)\n", "f", []),
    ("two local imports", "def f(x):\n    import subprocess as m\n    import math as m\n    return m.sqrt(x)\n", "f", []),
    ("local import then relative", "def f():\n    import random as helper\n    from . import helper\n    return helper.compute()\n", "f", []),
    ("param then later import", "def f(p):\n    s = p.strip()\n    import pathlib as p\n    return p.PurePath(s)\n", "f", []),
    ("comprehension first iterable", "from pathlib import Path\ndef f():\n    return [Path.name for Path in Path('.').iterdir()]\n", "f", ["does I/O: pathlib.Path"]),
    ("nested default", "import random as r\ndef f():\n    def inner(r=r.random()):\n        return r\n    return inner()\n", "f", ["not deterministic: random.random"]),
    ("nested decorator", "import random as r\nfrom functools import lru_cache\ndef f():\n    @lru_cache(maxsize=r.randint(1, 9))\n    def g(r):\n        return r\n    return g(1)\n", "f", ["not deterministic: random.randint"]),
    ("own default", "from os import getcwd\ndef f(getcwd=getcwd()):\n    return getcwd\n", "f", ["does I/O: os.getcwd"]),
    ("class body is no scope for methods", "import subprocess as sp\ndef f(x):\n    class C:\n        sp = 1\n        def m(self):\n            sp.run(['true'])\n    C().m()\n    return x\n", "f", ["does I/O: subprocess.run"]),
    ("class import stays in class", "import math as m\ndef f(x):\n    class C:\n        import subprocess as m\n        def g(self):\n            return m.sqrt(x)\n    return C().g()\n", "f", []),
    ("bare annotation", "from pathlib import Path\nPath: object\ndef f(p):\n    Path(p).write_text('hi')\n", "f", ["does I/O: pathlib.Path"]),
    ("module for target", "import subprocess as sp\nfor sp in []:\n    pass\ndef f():\n    sp.run(['true'])\n", "f", ["does I/O: subprocess.run"]),
    ("rebound module name", "import time\nFLAG = True\nif FLAG:\n    time = lambda x: x + 1\ndef f(x):\n    return time(x)\n", "f", []),
    ("if-branch local binding", "from os import path\ndef f(x):\n    if x:\n        path = x\n    return path.strip()\n", "f", []),
    ("rebind from own value", "def f():\n    import subprocess as sp\n    sp = sp.run(['true'])\n    return sp\n", "f", ["does I/O: subprocess.run"]),
    ("with target from own call", "def f():\n    from pathlib import Path\n    with Path('x').open() as Path:\n        pass\n", "f", ["does I/O: pathlib.Path"]),
    ("class in class", "import subprocess as sp\ndef f():\n    class C:\n        sp = 1\n        class D:\n            y = sp.run(['true'])\n    return C\n", "f", ["does I/O: subprocess.run"]),
    ("recursion limit query", "import sys\ndef f(x):\n    return min(x, sys.getrecursionlimit())\n", "f", []),
    ("recursion limit change", "import sys\ndef f(x):\n    sys.setrecursionlimit(5000)\n    return x\n", "f", ["changes interpreter state: sys.setrecursionlimit"]),
    ("recursion limit imported", "from sys import setrecursionlimit\ndef f(x):\n    setrecursionlimit(5000)\n    return x\n", "f", ["changes interpreter state: sys.setrecursionlimit"]),
    ("direct os.path.join pure", "import os\ndef f(a, b):\n    return os.path.join(a, b)\n", "f", []),
    ("direct timedelta pure", "import datetime\ndef f(n):\n    return datetime.timedelta(seconds=n)\n", "f", []),
    ("direct urllib.parse.quote pure", "import urllib.parse\ndef f(s):\n    return urllib.parse.quote(s)\n", "f", []),
    ("direct StringIO pure", "import io\ndef f(s):\n    return io.StringIO(s).getvalue()\n", "f", []),
    ("direct PurePosixPath pure", "import pathlib\ndef f(a, b):\n    return str(pathlib.PurePosixPath(a, b))\n", "f", []),
    ("direct uuid5 pure", "import uuid\ndef f(s):\n    return str(uuid.uuid5(uuid.NAMESPACE_DNS, s))\n", "f", []),
    ("direct os.path.exists io", "import os\ndef f(p):\n    return os.path.exists(p)\n", "f", ["does I/O: os.path.exists"]),
    ("direct os.listdir io", "import os\ndef f(p):\n    return os.listdir(p)\n", "f", ["does I/O: os.listdir"]),
    ("direct datetime.now nondet", "import datetime\ndef f():\n    return datetime.datetime.now()\n", "f", ["not deterministic: datetime.datetime.now"]),
    ("direct uuid4 nondet", "import uuid\ndef f():\n    return uuid.uuid4()\n", "f", ["not deterministic: uuid.uuid4"]),
    ("direct urlopen io", "import urllib.request\ndef f(u):\n    return urllib.request.urlopen(u)\n", "f", ["does I/O: urllib.request.urlopen"]),
    ("aliased time as datetime nondet", "import time as datetime\ndef f():\n    return datetime.time()\n", "f", ["not deterministic: time.time"]),
    ("param named time shadows module", "def f(time: str) -> list[str]:\n    return time.split(':')\n", "f", []),
    ("param named time with import time", "import time\ndef f(time: str) -> list[str]:\n    return time.split(':')\n", "f", []),
    ("param named os shadows module", "import os\ndef f(os: str) -> str:\n    return os.strip().lower()\n", "f", []),
    ("param named uuid shadows module", "def f(uuid: str) -> str:\n    return uuid.replace('-', '')\n", "f", []),
    ("comprehension var named time", "import time\ndef f(items):\n    return [time.strip() for time in items]\n", "f", []),
    ("local var named os", "def f(s):\n    os = s.strip()\n    return os.lower()\n", "f", []),
    ("param named open shadows builtin", "def f(open, x):\n    return open(x)\n", "f", []),
    ("module def open shadows builtin", "def open(x):\n    return x + 1\ndef f(x):\n    return open(x)\n", "f", []),
    ("import math as time is pure", "import math as time\ndef f(x):\n    return time.sqrt(x)\n", "f", []),
    ("param named os shadows os.environ", "import os\ndef f(os):\n    return os.environ\n", "f", []),
    ("param named time then local import time still blocks", "def f(time):\n    s = time.strip()\n    import time\n    return time.time() + len(s)\n", "f", ["not deterministic: time.time"]),
    ("unbound os.listdir still blocks", "def f(p):\n    return os.listdir(p)\n", "f", ["does I/O: os.listdir"]),
    ("unbound os.environ still blocks", "def f():\n    return os.environ['X']\n", "f", ["does I/O: os.environ"]),
    ("aliased os.environ still blocks", "import os as _os\ndef f():\n    return _os.environ['X']\n", "f", ["does I/O: os.environ"]),
    ("conditional main print does not shadow builtin", "def f(x):\n    print(x)\nif __name__ == '__main__':\n    print = lambda *a: None\n", "f", ["does I/O: print"]),
    ("conditional module def open does not shadow builtin", "import sys\nif sys.version_info < (3, 9):\n    def open(p):\n        return p\ndef f(p):\n    return open(p)\n", "f", ["does I/O: open"]),
    ("conditional module os assignment does not shadow unbound os", "if False:\n    os = 'linux'\ndef f():\n    return os.listdir('.')\n", "f", ["does I/O: os.listdir"]),
    ("module del open does not shadow builtin", "open = lambda p: p\ndel open\ndef f(p):\n    return open(p)\n", "f", ["does I/O: open"]),
    ("class body rhs reads outer os before binding", "import os\ndef f():\n    class C:\n        os = os.listdir('.')\n    return C\n", "f", ["does I/O: os.listdir"]),
    ("class body reads outer os.environ before later binding", "import os\ndef f():\n    class C:\n        x = os.environ['PATH']\n        os = 'x'\n    return C\n", "f", ["does I/O: os.environ"]),
    ("class body rhs reads builtin open before binding", "def f(p):\n    class C:\n        open = open(p).read()\n    return C\n", "f", ["does I/O: open"]),
    ("class body conditional binding does not shadow outer os", "import os\ndef f(cond):\n    class C:\n        if cond:\n            os = 'x'\n        x = os.listdir('.')\n    return C\n", "f", ["does I/O: os.listdir"]),
    ("class body unconditional binding shadows later use", "import os\ndef f():\n    class C:\n        os = 'x'\n        y = os.strip()\n    return C\n", "f", []),
    ("nested param annotation evaluated in outer scope", "import time\ndef f():\n    def inner(time: time.time()):\n        return 1\n    return inner(1)\n", "f", ["not deterministic: time.time"]),
]
fails = 0
for i, (label, src, func, want) in enumerate(CASES):
    f = os.path.join(d, f"case{i}.py")
    open(f, "w").write(src)
    line = next(n.lineno for n in ast.walk(ast.parse(src)) if isinstance(n, ast.FunctionDef) and n.name == func)
    info = describe(f, line, func, None, d)
    got = info["blockers"] if info else None
    ok = got == want and info["module"] == f"case{i}"
    fails += not ok
    if not ok:
        print("FAIL", label, f"got={got} want={want}", file=sys.stderr)
# array-library warning kept when imported, skipped when shadowed by parameter
src = "import numpy as np\ndef f(x):\n    return np.sum(x)\ndef g(np):\n    return np.strip()\n"
f = os.path.join(d, "arr.py"); open(f, "w").write(src)
w = describe(f, 2, "f", None, d)["warnings"]
ok = any(x.startswith("already uses np,") for x in w); fails += not ok
if not ok:
    print("FAIL numpy warning", w, file=sys.stderr)
w2 = describe(f, 4, "g", None, d)["warnings"]
ok2 = not any(x.startswith("already uses np,") for x in w2); fails += not ok2
if not ok2:
    print("FAIL shadowed numpy warning", w2, file=sys.stderr)
# local parameter shadowing a top-level helper should not report it as a helper call
src = "def open(x):\n    return x + 1\ndef f(open, x):\n    return open(x)\ndef g(x):\n    return open(x)\n"
f = os.path.join(d, "hlp.py"); open(f, "w").write(src)
wf = describe(f, 3, "f", None, d)["warnings"]
wg = describe(f, 5, "g", None, d)["warnings"]
if any(x.startswith("calls open,") for x in wf) or not any(x.startswith("calls open,") for x in wg):
    fails += 1
    print("FAIL helpers shadow", wf, wg, file=sys.stderr)
sys.exit(1 if fails else 0)
"#;

    #[test]
    fn io_through_an_import_is_seen() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("fa-import-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("runner.py"), RUNNER).unwrap();
        let out = Command::new(python)
            .args(["-I", "-c", IMPORT_CASES])
            .arg(dir.join("runner.py"))
            .arg(&dir)
            .output()
            .unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn direct_pure_stdlib_call_is_portable_in_scan() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let tmp = std::env::temp_dir();
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-pure-direct-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("work.py"),
            "import os\n\n\
             def join_all(items: list[tuple[str, str]]) -> int:\n\
             \x20   total = 0\n\
             \x20   for a, b in items:\n\
             \x20       total += len(os.path.join(a, b))\n\
             \x20   return total\n",
        )
        .unwrap();
        fs::write(
            dir.join("app.py"),
            "import work\n\n\
             if __name__ == '__main__':\n\
             \x20   pairs = [('dir', f'file_{i}.txt') for i in range(200)]\n\
             \x20   total = 0\n\
             \x20   for _ in range(300):\n\
             \x20       total += work.join_all(pairs)\n\
             \x20   print(total)\n",
        )
        .unwrap();
        let scanned = crate::testing::scan(&dir, vec![python.into(), "app.py".into()], None);
        let _ = fs::remove_dir_all(&dir);
        let scanned = scanned.unwrap();
        let h = scanned
            .hotspots
            .iter()
            .find(|h| h.name == "join_all")
            .unwrap_or_else(|| panic!("missing hotspot join_all; got {:?}", scanned.hotspots));
        assert!(h.portable() && h.blockers.is_empty(), "join_all should be portable, got {:?}", h.blockers);
    }

    #[test]
    fn keep_failed_ranks_a_run_that_exits_non_zero() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let tmp = std::env::temp_dir();
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-py-keep-failed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("work.py"), "def crunch(n: int) -> int:\n    return sum(i * i for i in range(n))\n")
            .unwrap();
        fs::write(
            dir.join("app.py"),
            "import sys\nfrom work import crunch\n\n\
             if __name__ == '__main__':\n\
             \x20   print(sum(crunch(2000) for _ in range(300)))\n\
             \x20   sys.exit(3)\n",
        )
        .unwrap();
        let cmd: Vec<String> = vec![python.into(), "app.py".into()];
        let default = crate::testing::scan(&dir, cmd.clone(), None);
        let kept = crate::testing::scan_keeping_failed(&dir, cmd);
        // a raised exception is kept too
        fs::write(dir.join("boom.py"), "from work import crunch\ncrunch(2000)\nraise ValueError('boom')\n").unwrap();
        let raised = crate::testing::scan_keeping_failed(&dir, vec![python.into(), "boom.py".into()]);
        let _ = fs::remove_dir_all(&dir);
        assert!(default.is_err(), "without --keep-failed a failing run still aborts the scan");
        let kept = kept.unwrap();
        assert!(kept.hotspots.iter().any(|h| h.name == "crunch"), "{:?}", kept.hotspots);
        assert!(
            kept.notes.iter().any(|n| n.contains("exited with status 3") && n.contains("--keep-failed")),
            "{:?}",
            kept.notes
        );
        let raised = raised.unwrap();
        assert!(raised.notes.iter().any(|n| n.contains("raised ValueError")), "{:?}", raised.notes);
    }

    #[test]
    fn shadowed_stdlib_param_is_portable_in_scan() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let tmp = std::env::temp_dir();
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-py-shadow-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("work.py"),
            "import time\n\n\
             def parse_clock(time: str, os: str) -> int:\n\
             \x20   total = 0\n\
             \x20   for _ in range(400):\n\
             \x20       h, m, s = time.split(':')\n\
             \x20       total += int(h) * 3600 + int(m) * 60 + int(s) + len(os.strip())\n\
             \x20   return total\n",
        )
        .unwrap();
        fs::write(
            dir.join("app.py"),
            "from work import parse_clock\n\n\
             if __name__ == '__main__':\n\
             \x20   print(sum(parse_clock('12:34:56', ' win ') for _ in range(300)))\n",
        )
        .unwrap();
        let scanned = crate::testing::scan(&dir, vec![python.into(), "app.py".into()], None);
        let _ = fs::remove_dir_all(&dir);
        let scanned = scanned.unwrap();
        let h = scanned
            .hotspots
            .iter()
            .find(|h| h.name == "parse_clock")
            .unwrap_or_else(|| panic!("missing hotspot parse_clock; got {:?}", scanned.hotspots));
        assert!(h.portable() && h.blockers.is_empty(), "parse_clock should be portable, got {:?}", h.blockers);
    }

    #[test]
    fn a_project_path_with_the_separator_skips_worker_hooks_instead_of_failing() {
        let sep = if cfg!(windows) { ';' } else { ':' };
        let has_path = |cmd: &Command| cmd.get_envs().any(|(k, v)| k == "PYTHONPATH" && v.is_some());
        for (name, hooked) in [("plain", true), (&format!("with{sep}sep"), false)] {
            let dir = std::env::temp_dir().join(format!("fa-py-workers-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let ctx = Ctx::new(&dir).unwrap();
            let mut cmd = Command::new("python3");
            watch_workers(&ctx, &mut cmd, Path::new("runner.py"), Path::new("job.json"), "scan").unwrap();
            assert_eq!(has_path(&cmd), hooked, "{name}");
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn verify_tells_ints_from_floats() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let runner = std::env::temp_dir().join(format!("fa-runner-test-{}.py", std::process::id()));
        fs::write(&runner, RUNNER).unwrap();
        let check = "import math, runpy, sys\n\
                     same = runpy.run_path(sys.argv[1])['same']\n\
                     assert not same(3.0, 3) and not same(3, 3.0)\n\
                     assert not same([1.5, 2.0], [1.5, 2])\n\
                     assert not same({'k': 2.0}, {'k': 2})\n\
                     assert same(3.0, 3.0 + 1e-12) and same(3, 3) and same((1.0, 2), (1.0, 2))\n\
                     assert not same((1, 2), [1, 2]) and not same([(1, 2)], [[1, 2]])\n\
                     assert same(float('nan'), float('nan')) and not same(True, 1)\n\
                     assert not same(4.2441e-19, 4.2441e-28) and not same(-0.0, 0.0) and same(-0.0, -0.0)\n\
                     assert same([1.0, 2.0, 5.551115123125783e-17], [1.0, 2.0, 0.0])\n\
                     assert same((1, 5.551115123125783e-17), (1, 0.0)) and not same([[1.0], 5.551115123125783e-17], [[1.0], 0.0])\n\
                     assert not same({'a': 1.0, 'b': 5.551115123125783e-17}, {'a': 1.0, 'b': 0.0})\n\
                     assert same({'a': 1, 'b': 2}, {'a': 1, 'b': 2}) and not same({'a': 1, 'b': 2}, {'b': 2, 'a': 1})\n\
                     assert not same([{'a': 1, 'b': 2}], [{'b': 2, 'a': 1}]) and not same({'a': 1}, {'a': 1, 'b': 2})\n\
                     assert same(1.0, 1.0 + 5e-10) and not same(1.0, 1.0 + 2e-9)\n\
                     assert not same(math.inf, -math.inf) and not same([1e308, math.inf], [1e308, 1e308])\n\
                     assert same([10 ** 400, 1.0], [10 ** 400, 1.0]) and not same([10 ** 400, 1.0], [10 ** 400 + 1, 1.0])\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&runner).output().unwrap();
        let _ = fs::remove_file(&runner);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn verify_wants_the_same_exception_not_a_panic() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let runner = std::env::temp_dir().join(format!("fa-runner-raises-{}.py", std::process::id()));
        fs::write(&runner, RUNNER).unwrap();
        let check = "import runpy, sys\n\
                     ns = runpy.run_path(sys.argv[1])\n\
                     raises_like, best_pass = ns['raises_like'], ns['best_pass']\n\
                     class PanicException(BaseException): pass\n\
                     assert raises_like(ValueError('x'), 'ValueError')\n\
                     assert not raises_like(KeyError('x'), 'ValueError')\n\
                     assert not raises_like(PanicException('index out of bounds'), 'ValueError')\n\
                     assert not raises_like(None, 'ValueError')\n\
                     def panics(*a):\n    raise PanicException('boom')\n\
                     assert best_pass(panics, [((), {})], 0.0) >= 0\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&runner).output().unwrap();
        let _ = fs::remove_file(&runner);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn env_runners_resolve_to_their_python() {
        let cmd = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        let query = |argv: &[&str]| -> Result<String> {
            // -X utf8: the path comes back through a pipe, which is in the ANSI code page on Windows
            assert_eq!(&argv[1..], ["run", "python", "-X", "utf8", "-c", "import sys; print(sys.executable)"]);
            Ok(format!("/proj/.venv-{}/bin/python\n", argv[0]))
        };
        let got = |s: &str| unwrap_env_runner(&cmd(s), query);
        assert_eq!(got("uv run app.py data.txt").unwrap().unwrap(), cmd("/proj/.venv-uv/bin/python app.py data.txt"));
        assert_eq!(got("poetry run python app.py").unwrap().unwrap(), cmd("/proj/.venv-poetry/bin/python app.py"));
        assert_eq!(got("pdm run python3 -m pkg").unwrap().unwrap(), cmd("/proj/.venv-pdm/bin/python -m pkg"));
        assert!(got("python app.py").unwrap().is_none());
        assert!(got("uv pip list").unwrap().is_none());
        assert!(got("uv run --with numpy app.py").unwrap_err().to_string().contains("can't pass options"));
        assert!(got("uv run pytest").unwrap_err().to_string().contains("isn't a .py script"));
        assert!(got("uv run").is_err());
    }

    #[test]
    fn records_round_trip_in_the_runner() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("fa-records-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("runner.py"), RUNNER).unwrap();
        fs::write(
            dir.join("geo.py"),
            "from dataclasses import dataclass, field\nfrom typing import NamedTuple\n\n\
             @dataclass(frozen=True)\nclass P:\n    x: float\n    y: float\n\n\
             class B(NamedTuple):\n    lo: float\n    hi: float\n\n\
             @dataclass\nclass C:\n    n: int\n    seen: int = field(init=False, default=0)\n\n\
             def f(ps: list[P], b: B) -> C:\n    return C(len(ps))\n",
        )
        .unwrap();
        let check = "import runpy, sys, os, json\n\
                     d = sys.argv[1]; sys.path.insert(0, d)\n\
                     ns = runpy.run_path(os.path.join(d, 'runner.py'))\n\
                     enc, dec, same, edges, small, variants, describe = (ns[k] for k in ('enc', 'dec', 'same', 'edges', 'small', 'variants', 'describe'))\n\
                     import geo, random\n\
                     c = geo.C(3); object.__setattr__(c, 'seen', 7)\n\
                     for v in (geo.P(1.0, 2.0), geo.B(0.0, 5.0), c, [geo.P(1.0, 2.0)]):\n\
                     \x20   back = dec(json.loads(json.dumps(enc(v))))\n\
                     \x20   assert same(v, back) and type(back) is type(v), (v, back)\n\
                     assert enc(geo.B(0.0, 5.0))['$obj'][:2] == ['geo', 'B']\n\
                     assert not same(geo.B(0.0, 5.0), (0.0, 5.0)) and not same(geo.P(1.0, 2.0), geo.P(1.0, 3.0))\n\
                     b = geo.B(0.0, 5.0)\n\
                     assert edges(b) == [] and small(b) is b and variants(b, random.Random(0)) == []\n\
                     info = describe(os.path.join(d, 'geo.py'), 18, 'f', None, d)\n\
                     assert set(info['records']) == {'P', 'B', 'C'}, info['records']\n\
                     assert info['records']['C'] == [{'name': 'n', 'annotation': 'int'}, {'name': 'seen', 'annotation': 'int'}]\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn numpy_values_in_the_runner() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).args(["-c", "import numpy"]).output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python with numpy on PATH, skipping");
            return;
        };
        let runner = std::env::temp_dir().join(format!("fa-runner-numpy-{}.py", std::process::id()));
        fs::write(&runner, RUNNER).unwrap();
        let check = "import runpy, sys, json, math, os\n\
                     import numpy as np\n\
                     ns = runpy.run_path(sys.argv[1])\n\
                     enc, dec, same, edges, bigger, variants = (ns[k] for k in ('enc', 'dec', 'same', 'edges', 'bigger', 'variants'))\n\
                     Unsupported = ns['Unsupported']\n\
                     a = np.array([[1.5, -2.0, 3.0], [0.0, 4.0, 5.0]])\n\
                     arrays = (a, a[:, ::-1], np.array(7), np.arange(5, dtype=np.int16), np.array([True, False]))\n\
                     for v in (*arrays, np.float64(2.5), np.int32(7), [a[0], a[1]]):\n\
                     \x20   back = dec(json.loads(json.dumps(enc(v))))\n\
                     \x20   assert same(v, back), (v, back)\n\
                     assert type(dec(json.loads(json.dumps(enc(np.int32(7)))))) is np.int32\n\
                     assert not same(a, a.astype(np.float32)) and not same(a, a.tolist()) and not same(a, a[0])\n\
                     assert same(np.array([math.nan, 1.0]), np.array([math.nan, 1.0 + 1e-12]))\n\
                     assert not same(np.array([1.0, -0.0]), np.array([1.0, 0.0])) and same(np.array([-0.0]), np.array([-0.0]))\n\
                     assert not same(np.array([4.2441e-19, 5e-19]), np.array([4.2441e-28, 5e-28])) and same(np.array([4.2441e-19, 0.0]), np.array([4.2441e-19, 1e-30]))\n\
                     assert same(np.array([[1.0, 2.0], [5.551115123125783e-17, math.inf]]), np.array([[1.0, 2.0], [0.0, math.inf]]))\n\
                     assert not same(np.array([math.inf, 1.0]), np.array([-math.inf, 1.0])) and not same(np.array([math.inf]), np.array([1e308]))\n\
                     assert not same(np.array([1.0, 1.0]), np.array([1.0, 1.0 + 2e-9])) and same(np.zeros((0, 2)), np.zeros((0, 2)))\n\
                     assert same(np.float64(0.5), 0.5) and not same(np.int64(3), 3.0)\n\
                     x = np.array([1.0, 2.0, 3.0])\n\
                     e = edges(x); assert len(e[0]) == 0 and math.isnan(e[1][0]) and x[0] == 1.0\n\
                     assert edges(np.array([1, 2], dtype=np.uint8))[1][0] == 0\n\
                     assert list(bigger(x, 2)) == [1.0, 2.0, 3.0, 1.0, 2.0, 3.0]\n\
                     import random; assert all(isinstance(v, np.ndarray) for v in variants(x, random.Random(0)))\n\
                     try:\n    enc(np.zeros(1 << 18)); raise SystemExit('big array recorded')\nexcept Unsupported: pass\n\
                     try:\n    enc(np.array(['a'])); raise SystemExit('str array recorded')\nexcept Unsupported: pass\n\
                     # NaN and infinity in a NumPy scalar are written like any float's, as valid JSON\n\
                     for odd in (np.float64('nan'), np.float32('inf'), np.float64('-inf')):\n\
                     \x20   back = dec(json.loads(json.dumps(enc(odd), allow_nan=False)))\n\
                     \x20   assert type(back) is type(odd) and same(odd, back), (odd, back)\n\
                     assert enc(np.float64('nan')) == {'$npscalar': ['<f8', {'$float': 'nan'}]} == enc(np.float64('nan'))\n\
                     assert enc(np.float64(2.5)) == {'$npscalar': ['<f8', 2.5]} and dec({'$npscalar': ['<f8', 2.5]}) == 2.5\n\
                     Recorder = ns['Recorder']\n\
                     rec = Recorder(5, 0)\n\
                     double = rec.wrap(lambda x: x * 2)\n\
                     double(np.float64('nan')); double(np.float32('inf')); double(np.float64(1.5))\n\
                     assert not rec.mutates and rec.skipped == 0 and len(rec.kept) == 3, (rec.mutates, rec.skipped, rec.unsupported)\n\
                     import tempfile, shutil\n\
                     tmp = tempfile.mkdtemp()\n\
                     try:\n\
                     \x20   out, meta = os.path.join(tmp, 'rec.jsonl'), os.path.join(tmp, 'rec.meta.json')\n\
                     \x20   rec.write(out, meta)\n\
                     \x20   def strict(c):\n\
                     \x20       raise ValueError('not JSON: ' + c)\n\
                     \x20   with open(out, encoding='utf-8') as f:\n\
                     \x20       assert len([json.loads(l, parse_constant=strict) for l in f]) == 3\n\
                     finally:\n\
                     \x20   shutil.rmtree(tmp, ignore_errors=True)\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&runner).output().unwrap();
        let _ = fs::remove_file(&runner);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn verify_gives_up_on_edge_inputs_the_original_never_returns_on() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("fa-hang-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("lib")).unwrap();
        fs::write(dir.join("runner.py"), RUNNER).unwrap();
        // -1 // 10 is -1: the made-up edge input -1 sends this loop round forever
        fs::write(
            dir.join("work.py"),
            "def digit_sum(n: int) -> int:\n    s = 0\n    while n:\n        s += n % 10\n        n //= 10\n    return s\n",
        )
        .unwrap();
        fs::write(dir.join("lib/fa_digit_sum.py"), "def digit_sum(n):\n    return sum(int(c) for c in str(n))\n")
            .unwrap();
        fs::write(
            dir.join("cases.jsonl"),
            "{\"args\": [123], \"kwargs\": {}, \"result\": 6}\n{\"args\": [4567], \"kwargs\": {}, \"result\": 22}\n",
        )
        .unwrap();
        let job = json!({
            "base": dir, "libdir": dir.join("lib"), "ext": "fa_digit_sum", "module": "work",
            "module_file": dir.join("work.py"), "func": "digit_sum", "owner": null,
            "cases": dir.join("cases.jsonl"), "held_out": 0, "out": dir.join("verify.json"), "budget": 0.1,
        });
        fs::write(dir.join("job.json"), job.to_string()).unwrap();
        let mut cmd = Command::new(python);
        cmd.arg(dir.join("runner.py")).arg("verify").arg(dir.join("job.json")).current_dir(&dir).stdin(Stdio::null());
        let started = std::time::Instant::now();
        let ran = crate::util::output_for(&mut cmd, "python", Some(Duration::from_secs(90)), Duration::from_secs(5));
        let took = started.elapsed().as_secs_f64();
        let report = fs::read_to_string(dir.join("verify.json"));
        let _ = fs::remove_dir_all(&dir);
        let (out, killed) = ran.unwrap();
        assert!(!killed, "verify was still running after 90s: an edge input the original never returns on hung it");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let report: Value = serde_json::from_str(&report.unwrap()).unwrap();
        assert_eq!(report["failed"], 0, "{report}");
        assert_eq!(report["edges"], 2, "0 and 1 are kept, -1 is given up on: {report}");
        assert!(took < 30.0, "{took}");
    }

    #[test]
    fn recording_never_breaks_the_app() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("fa-recording-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("runner.py"), RUNNER).unwrap();
        fs::write(
            dir.join("tree.py"),
            "from dataclasses import dataclass, field\nfrom typing import Optional\n\n\
             @dataclass\nclass Node:\n    value: int\n    parent: Optional['Node']\n    children: list\n\n\
             @dataclass\nclass P:\n    a: int\n    b: int = field(init=False)\n\n\
             def total(n):\n    return n.value + sum(total(c) for c in n.children)\n",
        )
        .unwrap();
        let check = "import runpy, sys, os, json, tempfile, shutil\n\
                     d = sys.argv[1]; sys.path.insert(0, d)\n\
                     ns = runpy.run_path(os.path.join(d, 'runner.py'))\n\
                     Recorder, enc, Unsupported = ns['Recorder'], ns['enc'], ns['Unsupported']\n\
                     import tree\n\
                     rec = Recorder(10, 0)\n\
                     root = tree.Node(1, None, []); root.children.append(tree.Node(2, root, []))\n\
                     assert rec.wrap(tree.total)(root) == 3, 'a parent back-pointer made the wrapper raise'\n\
                     cyc = []; cyc.append(cyc)\n\
                     assert rec.wrap(len)(cyc) == 1, 'a list that holds itself'\n\
                     deep = []\n\
                     for _ in range(5000): deep = [deep]\n\
                     assert rec.wrap(lambda x: 1)(deep) == 1, 'nested deeper than the recursion limit'\n\
                     assert rec.wrap(lambda x: 7)(tree.P.__new__(tree.P)) == 7, 'a dataclass field that was never set'\n\
                     assert rec.wrap(len)('\\ud800x') == 2, 'a str with a lone surrogate'\n\
                     assert list(rec.wrap(lambda: {'\\ud800': 1})()) == ['\\ud800'], 'one as a result'\n\
                     assert rec.wrap(lambda x: x + 1)(1) == 2\n\
                     assert (rec.calls, rec.skipped, len(rec.kept)) == (7, 6, 1), (rec.calls, rec.skipped, rec.unsupported)\n\
                     for odd in ('\\ud800', cyc, tree.P.__new__(tree.P)):\n\
                     \x20   try:\n\
                     \x20       enc(odd); raise SystemExit('recorded %r' % (odd,))\n\
                     \x20   except (Unsupported, RecursionError): pass\n\
                     rec.kept.append({'args': [float('nan')], 'kwargs': {}, 'result': 1})  # not valid JSON\n\
                     tmp = tempfile.mkdtemp()\n\
                     try:\n\
                     \x20   out, meta = os.path.join(tmp, 'rec.jsonl'), os.path.join(tmp, 'rec.meta.json')\n\
                     \x20   rec.write(out, meta)\n\
                     \x20   with open(out, encoding='utf-8') as f:\n\
                     \x20       assert len([json.loads(l) for l in f]) == 1\n\
                     \x20   with open(meta, encoding='utf-8') as f:\n\
                     \x20       m = json.load(f)\n\
                     finally:\n\
                     \x20   shutil.rmtree(tmp, ignore_errors=True)\n\
                     assert (m['calls'], m['kept'], m['skipped']) == (7, 1, 7), m\n\
                     for why in ('str with lone surrogates', 'dataclass with an unset field', 'value nested too deeply or containing itself'):\n\
                     \x20   assert why in m['unsupported'], m['unsupported']\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn bytearrays_are_replayed_as_bytearrays() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let runner = std::env::temp_dir().join(format!("fa-runner-bytearray-{}.py", std::process::id()));
        fs::write(&runner, RUNNER).unwrap();
        let check = "import json, random, runpy, sys\n\
                     ns = runpy.run_path(sys.argv[1])\n\
                     enc, dec, edges, small, bigger, variants = (ns[k] for k in ('enc', 'dec', 'edges', 'small', 'bigger', 'variants'))\n\
                     b = bytearray(b'abc')\n\
                     assert enc(b) == {'$bytearray': 'YWJj'} and enc(b'abc') == {'$bytes': 'YWJj'}\n\
                     back = dec(json.loads(json.dumps(enc(b))))\n\
                     assert type(back) is bytearray and back == b, back\n\
                     assert type(dec(json.loads(json.dumps(enc(b'abc'))))) is bytes\n\
                     assert [type(e) for e in edges(b)] == [bytearray] * 3 and edges(b)[1:] == [b'abc\\x00', b'\\xffabc']\n\
                     assert type(small(bytearray(100))) is bytearray and len(small(bytearray(100))) == 64\n\
                     assert type(bigger(b, 4)) is bytearray and len(bigger(b, 4)) == 12\n\
                     assert variants(b, random.Random(0)) and all(type(v) is bytearray for v in variants(b, random.Random(0)))\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&runner).output().unwrap();
        let _ = fs::remove_file(&runner);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn decorated_functions_are_blocked_and_still_recorded() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("fa-decorated-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("runner.py"), RUNNER).unwrap();
        fs::write(
            dir.join("deco.py"),
            "import functools\nfrom functools import lru_cache\n\n\
             @lru_cache(maxsize=None)\ndef cached(n: int) -> int:\n    return n * 2\n\n\
             @functools.cache\ndef cached2(n: int) -> int:\n    return n * 3\n\n\
             def timed(f):\n    @functools.wraps(f)\n    def inner(*a, **k):\n        return f(*a, **k)\n    return inner\n\n\
             @timed\ndef logged(n: int) -> int:\n    return n + 1\n\n\
             def plain(n: int) -> int:\n    return n - 1\n\n\
             class Text:\n    @staticmethod\n    def lev(a: str) -> int:\n        return len(a)\n\n\
             \x20   @classmethod\n    def make(cls, a: str) -> int:\n        return len(a)\n",
        )
        .unwrap();
        let check = "import ast, runpy, sys, os\n\
                     d = sys.argv[1]; sys.path.insert(0, d)\n\
                     ns = runpy.run_path(os.path.join(d, 'runner.py'))\n\
                     describe, Recorder = ns['describe'], ns['Recorder']\n\
                     f = os.path.join(d, 'deco.py')\n\
                     lines = {n.name: n.lineno for n in ast.walk(ast.parse(open(f).read())) if isinstance(n, ast.FunctionDef)}\n\
                     why = ': the port would replace the decorator too'\n\
                     for name, deco in (('cached', 'lru_cache(maxsize=None)'), ('cached2', 'functools.cache'), ('logged', 'timed')):\n\
                     \x20   info = describe(f, lines[name], name, None, d)\n\
                     \x20   assert info['blockers'] == ['decorated with @' + deco + why] and info['portability'] == 0.0, (name, info['blockers'])\n\
                     for name in ('plain', 'lev', 'make'):\n\
                     \x20   info = describe(f, lines[name], name, None, d)\n\
                     \x20   assert info['blockers'] == [], (name, info['blockers'])\n\
                     import deco\n\
                     rec = Recorder(5, 0)\n\
                     job = {'module': 'deco', 'func': 'cached', 'owner': None}\n\
                     rec.install(job)\n\
                     assert deco.cached(2) == 4 and deco.cached(2) == 4 and rec.calls == 2, 'an lru_cache was not recorded'\n\
                     rec.install(job)  # already wrapped: not twice\n\
                     assert deco.cached(3) == 6 and rec.calls == 3 and len(rec.kept) == 3, (rec.calls, len(rec.kept))\n\
                     rec2 = Recorder(5, 0)\n\
                     rec2.install({'module': 'deco', 'func': 'logged', 'owner': None})\n\
                     assert deco.logged(1) == 2 and rec2.calls == 1, 'a functools.wraps decorator was not recorded'\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn resolve_reads_a_non_ascii_interpreter_path_whatever_the_console_encoding() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let base = std::env::temp_dir().join(format!("fa-resolve-{}", std::process::id()));
        let venv = base.join("Dánièle").join("venv");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let made = Command::new(python).args(["-m", "venv", "--without-pip"]).arg(&venv).output();
        if !made.is_ok_and(|o| o.status.success()) {
            eprintln!("can't make a virtualenv here, skipping");
            let _ = fs::remove_dir_all(&base);
            return;
        }
        let venv_python = venv.join(if cfg!(windows) { "Scripts" } else { "bin" }).join(if cfg!(windows) {
            "python.exe"
        } else {
            "python"
        });
        let site = Command::new(&venv_python)
            .args(["-X", "utf8", "-c", "import sysconfig; print(sysconfig.get_path('purelib'))"])
            .output()
            .unwrap();
        let site = PathBuf::from(String::from_utf8_lossy(&site.stdout).trim());
        assert!(site.is_dir(), "no site-packages in the virtualenv: {site:?}");
        // this machine's console is in the ANSI code page, unless Python is told to write UTF-8: the
        // default of a Windows pipe before Python 3.15
        fs::write(
            site.join("sitecustomize.py"),
            "import os, sys\nif not os.environ.get('PYTHONIOENCODING') and os.environ.get('PYTHONUTF8') != '1':\n    sys.stdout.reconfigure(encoding='cp1252')\n",
        )
        .unwrap();
        let resolved = resolve(&venv_python.to_string_lossy(), &[], &base);
        let _ = fs::remove_dir_all(&base);
        let exe = resolved.unwrap();
        assert!(exe.contains("Dánièle"), "the interpreter path came back as {exe}");
    }

    #[test]
    fn spots_python() {
        assert!(is_python("python"));
        assert!(is_python("python3.12"));
        assert!(is_python(".venv/bin/python"));
        assert!(is_python("C:\\Python313\\python.exe"));
        assert!(is_python("py"));
        assert!(!is_python("node"));
    }

    #[test]
    fn utf8_bom_python_file_is_profiled() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let tmp = std::env::temp_dir();
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-py-bom-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let work_bytes = b"\xef\xbb\xbfdef crunch(n: int) -> int:\r\n    t = 0\r\n    for i in range(n):\r\n        t += (i * i) % 97\r\n    return t\r\n";
        fs::write(dir.join("work.py"), work_bytes).unwrap();
        fs::write(
            dir.join("app.py"),
            b"\xef\xbb\xbffrom work import crunch\r\nif __name__ == '__main__':\r\n    print(sum(crunch(500) for _ in range(50)))\r\n",
        )
        .unwrap();
        let scanned = crate::testing::scan(&dir, vec![python.into(), "app.py".into()], None).unwrap();
        let h = scanned.hotspots.iter().find(|h| h.name == "crunch").expect("BOM python file should appear in scan");
        assert!(h.portable(), "crunch should be portable, got {:?}", h.blockers);
        assert_eq!(fs::read(dir.join("work.py")).unwrap(), work_bytes, "a scan leaves the source alone");
        let _ = fs::remove_dir_all(&dir);
    }

    struct WorkerEnv {
        python: &'static str,
        dir: PathBuf,
    }

    impl WorkerEnv {
        fn new(tag: &str, files: &[(&str, &str)]) -> Option<Self> {
            let python = ["python3", "python"]
                .into_iter()
                .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()));
            let Some(python) = python else {
                eprintln!("no python on PATH, skipping");
                return None;
            };
            // macOS's temp folder is a symlink and Python reports the files' real paths; on Windows,
            // canonicalize() would give a \\?\ path Python doesn't use
            let tmp = std::env::temp_dir();
            let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
            let dir = tmp.join(format!("fa-{tag}-{}", std::process::id()));
            fs::create_dir_all(dir.join("hook")).unwrap();
            fs::create_dir_all(dir.join("children")).unwrap();
            fs::write(dir.join("hook/sitecustomize.py"), HOOK).unwrap();
            fs::write(dir.join("runner.py"), RUNNER).unwrap();
            for (name, body) in files {
                fs::write(dir.join(name), body).unwrap();
            }
            Some(Self { python, dir })
        }

        fn run(&self, mode: &str, job: Value, extra: &[&str]) {
            let job_path = self.dir.join("job-profile.json");
            let children = self.dir.join("children");
            fs::write(&job_path, job.to_string()).unwrap();
            let _ = fs::remove_dir_all(&children);
            fs::create_dir_all(&children).unwrap();
            let mut cmd = Command::new(self.python);
            cmd.args([
                self.dir.join("runner.py").as_os_str(),
                mode.as_ref(),
                job_path.as_os_str(),
                "--".as_ref(),
                "app.py".as_ref(),
            ])
            .args(extra)
            .current_dir(&self.dir)
            .env("PYTHONPATH", self.dir.join("hook"))
            .env("FAST_ANYTHING_CHILDREN", &children)
            .env("FAST_ANYTHING_RUNNER", self.dir.join("runner.py"))
            .env("FAST_ANYTHING_JOB", &job_path)
            .env("FAST_ANYTHING_MODE", mode);
            let out = cmd.output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        }
    }

    impl Drop for WorkerEnv {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn assert_workers_profiled_and_recorded(tag: &str, app: &str) {
        let Some(env) =
            WorkerEnv::new(tag, &[("work.py", "def sq(x: int) -> int:\n    return x * x\n"), ("app.py", app)])
        else {
            return;
        };
        env.run("profile", json!({ "root": env.dir, "out": env.dir.join("profile.json"), "max": 40 }), &[]);
        let profile: Value = serde_json::from_str(&fs::read_to_string(env.dir.join("profile.json")).unwrap()).unwrap();
        let sq = profile["functions"].as_array().unwrap().iter().find(|f| f["name"] == "sq").cloned();
        env.run(
            "record",
            json!({ "module": "work", "func": "sq", "owner": null, "limit": 500,
                    "out": env.dir.join("rec.jsonl"), "meta": env.dir.join("rec.meta.json") }),
            &[],
        );
        let meta: Value = serde_json::from_str(&fs::read_to_string(env.dir.join("rec.meta.json")).unwrap()).unwrap();
        let recorded = fs::read_to_string(env.dir.join("rec.jsonl")).unwrap().lines().count();
        assert_eq!(sq.map(|f| f["ncalls"].clone()), Some(json!(20)), "sq ran 20 times in the workers");
        assert_eq!((meta["calls"].clone(), recorded), (json!(20), 20));
    }

    #[test]
    fn workers_are_profiled_and_recorded() {
        assert_workers_profiled_and_recorded(
            "workers-test",
            "from concurrent.futures import ProcessPoolExecutor\nfrom multiprocessing import get_context\n\
             from work import sq\n\nif __name__ == \"__main__\":\n\
             \x20   with ProcessPoolExecutor(2, mp_context=get_context(\"spawn\")) as pool:\n\
             \x20       print(sum(pool.map(sq, range(20))))\n",
        );
    }

    #[test]
    fn pool_context_manager_workers_are_profiled_and_recorded() {
        assert_workers_profiled_and_recorded(
            "pool-with-test",
            "from multiprocessing import Pool\nfrom work import sq\n\nif __name__ == \"__main__\":\n\
             \x20   with Pool(2) as pool:\n\
             \x20       print(sum(pool.map(sq, range(20))))\n",
        );
    }

    #[cfg(unix)]
    #[test]
    fn forked_pool_workers_are_profiled_and_recorded() {
        // a forked worker starts with the parent's profiler still on (fork isn't the default
        // everywhere: macOS and Python 3.14 use spawn or forkserver)
        assert_workers_profiled_and_recorded(
            "pool-fork-test",
            "from multiprocessing import get_context\nfrom work import sq\n\nif __name__ == \"__main__\":\n\
             \x20   with get_context(\"fork\").Pool(2) as pool:\n\
             \x20       print(sum(pool.map(sq, range(20))))\n",
        );
    }

    #[test]
    fn pool_terminate_does_not_run_queued_tasks_or_hang() {
        let tasks = "import pathlib, time\n\n\
             def sq(x: int) -> int:\n    return x * x\n\n\
             def hold(started_path: str) -> None:\n\
             \x20   pathlib.Path(started_path).write_text('1', encoding='utf-8')\n\
             \x20   time.sleep(1.0)\n\n\
             def side_effect(marker_path: str) -> None:\n\
             \x20   pathlib.Path(marker_path).write_text('ran', encoding='utf-8')\n";
        let app = "import pathlib, sys, time\n\
             from multiprocessing import Pool\n\
             from multiprocessing.pool import Pool as PoolClass, ThreadPool\n\
             from tasks import hold, side_effect, sq\n\n\
             class TrackedPool(PoolClass):\n\
             \x20   close_calls = 0\n\
             \x20   def close(self):\n\
             \x20       TrackedPool.close_calls += 1\n\
             \x20       super().close()\n\n\
             if __name__ == \"__main__\":\n\
             \x20   started, marker = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])\n\
             \x20   with Pool(1) as pool:\n\
             \x20       pool.apply_async(hold, (str(started),))\n\
             \x20       pool.apply_async(side_effect, (str(marker),))\n\
             \x20       deadline = time.monotonic() + 10\n\
             \x20       while not started.exists() and time.monotonic() < deadline:\n\
             \x20           time.sleep(0.02)\n\
             \x20       assert started.exists(), 'worker did not start blocking task'\n\
             \x20   assert not marker.exists(), 'queued task ran after terminate'\n\
             \x20   with TrackedPool(2) as pool:\n\
             \x20       assert pool.map(sq, range(4)) == [0, 1, 4, 9]\n\
             \x20   assert TrackedPool.close_calls == 0, 'terminate must not call subclass close()'\n\
             \x20   with ThreadPool(2) as pool:\n\
             \x20       assert pool.map(sq, range(4)) == [0, 1, 4, 9]\n\
             \x20   with Pool(2) as pool:\n\
             \x20       res = pool.apply_async(sq, (5,))\n\
             \x20       pool.close()\n\
             \x20       assert res.get() == 25\n\
             \x20   t1 = time.monotonic()\n\
             \x20   with Pool(1, initializer=time.sleep, initargs=(30,)) as pool:\n\
             \x20       pass\n\
             \x20   assert time.monotonic() - t1 < 10, 'terminate hung on stuck initializer'\n";
        let Some(env) = WorkerEnv::new("pool-term-test", &[("tasks.py", tasks), ("app.py", app)]) else {
            return;
        };
        let started = env.dir.join("started.txt");
        let marker = env.dir.join("marker.txt");
        env.run(
            "profile",
            json!({ "root": env.dir, "out": env.dir.join("profile.json"), "max": 40 }),
            &[started.to_str().unwrap(), marker.to_str().unwrap()],
        );
        assert!(!marker.exists(), "queued task must not execute after terminate");
    }
}
