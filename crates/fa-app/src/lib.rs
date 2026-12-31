//! Fast Anything: finds slow code, explains it with evidence, and measures whether an edit helped.

pub mod answer;
pub mod built;
pub mod cause;
pub mod check;
pub mod cli;
pub mod code;
pub mod command;
pub mod commands;
pub mod dependencies;
pub mod emitted;
pub mod engine;
pub mod environment;
pub mod findings;
pub mod git;
pub mod help;
pub mod ignored;
pub mod kinds;
pub mod languages;
pub mod leaks;
pub mod libraries;
pub mod limits;
pub mod lock;
pub mod mcp;
pub mod measure;
pub mod options;
pub mod page;
pub mod paths;
pub mod private;
pub mod problems;
pub mod profile;
pub mod progress;
pub mod project;
pub mod scale;
pub mod scan;
pub mod service;
pub mod session;
pub mod sha256;
pub mod snapshot;
pub mod terminal;
pub mod vault;
pub mod views;
pub mod words;
pub mod worker;

/// Says what is going on now, in a few words.
pub type Progress<'a> = &'a (dyn Fn(&str) + Sync);
