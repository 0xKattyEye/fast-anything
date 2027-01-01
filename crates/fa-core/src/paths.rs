//! Where fast-anything keeps things.
//!
//! Inside the project, everything lives under `.fast/` (never committed):
//!
//! ```text
//! .fast/fast.db            the store
//! .fast/rt/<adapter>/      probe and harness scripts, rewritten when the version changes
//! .fast/runs/<run>/        what a measurement run produced (probe reports, output)
//! .fast/captures/<task>/   recorded calls: visible.jsonl, held-out.jsonl
//! .fast/tasks/<task>/      proofs, agent logs, the write-up
//! .fast/report/            the generated dashboard and reports
//! ```
//!
//! Isolated copies of the project (git worktrees) live outside it, so the project's own tools
//! (test collectors, linters, watchers) never see them:
//! `<home>/work/<project key>/<task>-a<n>`, where `<home>` is `$FAST_ANYTHING_HOME`, or the
//! platform's cache folder plus `fast-anything`.

use std::path::PathBuf;

pub const FAST_DIR: &str = ".fast";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    root: PathBuf,
}

impl Layout {
    /// `root` is the project root (where `fast.toml` is), absolute.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Layout { root: root.into() }
    }

    pub fn fast_dir(&self) -> PathBuf {
        self.root.join(FAST_DIR)
    }

    /// Runtime support files of one adapter (`python`, `node`).
    pub fn rt_dir(&self, adapter: &str) -> PathBuf {
        self.fast_dir().join("rt").join(adapter)
    }

    pub fn run_dir(&self, run: &str) -> PathBuf {
        self.fast_dir().join("runs").join(run)
    }

    pub fn capture_dir(&self, task: &str) -> PathBuf {
        self.fast_dir().join("captures").join(task)
    }
}

#[cfg(test)]
mod tests {}
