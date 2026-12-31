//! What a change touches, and what it may touch.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffStat {
    pub files: u32,
    pub insertions: u32,
    pub deletions: u32,
    /// Paths changed, relative to the project root.
    pub paths: Vec<String>,
}

/// What an edit may touch.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Scope {
    /// Globs an edit may change or create. Empty means anywhere not protected.
    pub editable: Vec<String>,
    /// Globs the referee restores before judging: tests, `fast.toml`, lock files, the recordings.
    pub protected: Vec<String>,
}
