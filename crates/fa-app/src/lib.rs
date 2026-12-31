//! Fast Anything: finds slow code, explains it with evidence, and measures whether an edit helped.

pub mod cause;
pub mod dependencies;
pub mod findings;
pub mod git;
pub mod kinds;
pub mod languages;
pub mod leaks;
pub mod lock;
pub mod paths;
pub mod private;
pub mod scan;
pub mod service;
pub mod session;
pub mod sha256;
pub mod snapshot;
pub mod vault;
pub mod words;

/// Says what is going on now, in a few words.
pub type Progress<'a> = &'a (dyn Fn(&str) + Sync);
