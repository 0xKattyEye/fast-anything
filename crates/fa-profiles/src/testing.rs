//! What the backend tests share: a whole scan, without the checkout the worker makes for it.

use crate::hotspot::{self, Hotspot};
use crate::measurement::{Ctx, attribution_notes, collect};
use anyhow::Result;
use std::path::Path;

pub struct Scanned {
    pub hotspots: Vec<Hotspot>,
    pub notes: Vec<String>,
}

/// Profiles and ranks `command` in `root`, stopping it after `duration` seconds if given.
pub fn scan(root: &Path, command: Vec<String>, duration: Option<f64>) -> Result<Scanned> {
    run(root, command, duration, false)
}

/// [`scan`] that ranks a run even when the app fails (Python).
pub fn scan_keeping_failed(root: &Path, command: Vec<String>) -> Result<Scanned> {
    run(root, command, None, true)
}

fn run(root: &Path, command: Vec<String>, duration: Option<f64>, keep_failed: bool) -> Result<Scanned> {
    let mut ctx = Ctx::new(root)?;
    let (lang, _, profile) = collect(&mut ctx, command, duration, keep_failed)?;
    let hotspots = hotspot::rank(profile.functions, profile.wall);
    let mut notes = profile.notes;
    notes.extend(attribution_notes(lang, &hotspots));
    Ok(Scanned { hotspots, notes })
}
