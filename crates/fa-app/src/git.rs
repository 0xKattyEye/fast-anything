//! Git, only for the private copies and for reading what a project holds.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use fa_sys::proc::{Command, Completed, End};

const SETTINGS: &[&str] = &[
    "core.autocrlf=false",
    "core.longpaths=true",
    if cfg!(windows) { "core.hooksPath=NUL" } else { "core.hooksPath=/dev/null" },
    "core.safecrlf=false",
    "core.fsmonitor=false",
    "core.quotePath=false",
    "commit.gpgsign=false",
    // The copies share their objects through a branch that is one file.
    "init.defaultRefFormat=files",
    "user.name=Fast Anything",
    "user.email=local@fast.invalid",
];

fn program() -> Result<&'static Path> {
    static GIT: OnceLock<Option<PathBuf>> = OnceLock::new();
    GIT.get_or_init(|| crate::paths::tool("git", crate::paths::PROGRAMS))
        .as_deref()
        .context("Git was not found on PATH. Fast Anything needs Git to keep its private copies.")
}

/// Variables that would point Git at another repository. A hook of the user's repository sets them.
pub fn redirects(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    name.strip_prefix("GIT_").is_some_and(|rest| {
        rest.starts_with("CONFIG")
            || matches!(
                rest,
                "DIR"
                    | "INDEX_FILE"
                    | "WORK_TREE"
                    | "COMMON_DIR"
                    | "PREFIX"
                    | "OBJECT_DIRECTORY"
                    | "ALTERNATE_OBJECT_DIRECTORIES"
                    | "QUARANTINE_PATH"
                    | "DEFAULT_REF_FORMAT"
            )
    })
}

pub fn command<S: AsRef<str>>(cwd: &Path, args: &[S]) -> Result<Command> {
    let mut command = Command::new(program()?, cwd)
        .args(SETTINGS.iter().flat_map(|setting| ["-c", setting]))
        .args(args.iter().map(AsRef::as_ref))
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .timeout(Duration::from_secs(120))
        .keep_tail(usize::MAX);
    for (name, _) in std::env::vars_os() {
        if redirects(&name.to_string_lossy()) {
            command = command.env_remove(name);
        }
    }
    Ok(command)
}

/// The output of a finished Git command, or its failure in Git's own words.
pub fn output(cwd: &Path, done: Completed) -> Result<String> {
    ensure!(!fa_sys::proc::cancelled(), "Operation cancelled.");
    match done.end {
        End::Exited(0) => Ok(done.stdout),
        End::TimedOut => bail!("Git took too long in {} and was stopped.", cwd.display()),
        _ => {
            let said = done.stderr.trim();
            let start = said.char_indices().rev().nth(899).map_or(0, |(at, _)| at);
            bail!("Git failed in {}. {}", cwd.display(), &said[start..])
        }
    }
}

pub fn run<S: AsRef<str>>(cwd: &Path, args: &[S]) -> Result<String> {
    output(cwd, command(cwd, args)?.run()?)
}
