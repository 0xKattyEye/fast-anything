//! Fast Anything: finds slow code, explains it with evidence, and measures whether an edit helped.

pub mod dependencies;
pub mod git;
pub mod lock;
pub mod paths;
pub mod private;
pub mod session;
pub mod sha256;
pub mod snapshot;
pub mod vault;

/// Says what is going on now, in a few words.
pub type Progress<'a> = &'a (dyn Fn(&str) + Sync);
