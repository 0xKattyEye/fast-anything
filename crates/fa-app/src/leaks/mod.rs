//! Does memory keep growing when the same work repeats? Two fresh processes each run a warmup and ten
//! identical batches. Node and Python are read by a small probe inside them, any other server by the
//! operating system's counters.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};

mod analysis;
mod job;
mod probe;

pub use analysis::{Analysis, BATCHES, Status, analyze, threshold_bytes};
pub use job::{FILE, Runtime, is_target};

use crate::Progress;
use crate::session::Session;
use crate::vault::{Taken, Vault};

#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// `--focus file::function`, together with `inputs`.
    pub focus: Option<&'a str>,
    /// A JSON file of the project: a list of argument lists.
    pub inputs: Option<&'a str>,
    /// A service scenario of the project.
    pub scenario: Option<&'a str>,
    /// Seconds for the whole check, 120 when not given.
    pub timeout: Option<u64>,
    /// Read the server's process counters, even for Node and Python.
    pub resident: bool,
    /// The program that has `--resident`.
    pub worker: &'a Path,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Site {
    pub file: String,
    pub line: u64,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Point {
    pub bytes: u64,
    pub rss: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pass {
    #[serde(flatten)]
    pub analysis: Analysis,
    pub sites: Vec<Site>,
    pub checkpoints: Vec<Point>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Function,
    Service,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub mode: Mode,
    pub runtime: Runtime,
    pub status: Status,
    pub calls_per_batch: usize,
    pub growth_bytes: i64,
    pub bytes_per_call: f64,
    pub threshold_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counter: Option<String>,
    pub reason: String,
    /// Places seen in both runs, only next to a growth verdict.
    pub sites: Vec<Site>,
    pub passes: Vec<Pass>,
}

pub fn run(vault: &Vault, request: &Request, progress: Progress) -> Result<Report> {
    ensure!(
        request.inputs.is_some() == request.focus.is_some()
            && !(request.inputs.is_some() && request.scenario.is_some()),
        "Use --focus file::function with --inputs cases.json, or --scenario for a service."
    );
    let until = Instant::now() + Duration::from_secs(request.timeout.unwrap_or(120));
    progress("Snapshotting project");
    let taken = vault.snapshot(progress)?;
    let report = measure(vault, &taken, request, until, progress);
    // Nothing refers to the copy, and a file still locked must not hide the outcome.
    let _ = vault.discard(&taken.id);
    report.map_err(|error| {
        if fa_sys::proc::cancelled() {
            anyhow::anyhow!("Operation cancelled.")
        } else if Instant::now() >= until {
            anyhow::anyhow!("Memory check timed out. Use smaller batches or raise --timeout in seconds.")
        } else {
            error
        }
    })
}

fn measure(vault: &Vault, taken: &Taken, request: &Request, until: Instant, progress: Progress) -> Result<Report> {
    let job = job::load(&taken.base, request)?;
    let resident = job.runtime == Runtime::Resident;
    let session = Session {
        engine: None,
        id: taken.id.clone(),
        root: vault.root.clone(),
        created: String::new(),
        commit: taken.commit.clone(),
        tree: taken.tree.clone(),
        modules: Some(taken.modules.clone()),
        request: serde_json::Value::Null,
        execution: None,
        scan: serde_json::Value::Null,
        attempts: Vec::new(),
    };
    let label = if resident { "Checking process memory" } else { "Checking retained memory" };
    let mut passes = Vec::new();
    let mut first: Option<(String, Option<String>)> = None;
    for i in 1..=2 {
        ensure!(Instant::now() < until, "Memory check timed out.");
        progress(&format!("{label} · fresh process {i} / 2"));
        let tree = vault.copy(&session, &format!("pass-{i}"))?;
        let run = probe::run(&job, request, &taken.state, &tree, until, progress)?;
        let (signature, counter) = first.get_or_insert_with(|| (run.signature.clone(), run.counter.clone()));
        if *signature != run.signature {
            bail!("Results changed across fresh processes. Use the same deterministic workload for both runs.");
        }
        ensure!(*counter == run.counter, "Missing or inconsistent service memory counter.");
        let bytes: Vec<u64> = run.samples.iter().map(|s| s.bytes).collect();
        let analysis = analyze(&bytes, job.calls, resident);
        let mut sites = Vec::new();
        let checkpoints = run
            .samples
            .into_iter()
            .map(|sample| {
                // Allocation places only explain a growth.
                if analysis.status == Status::Growth && sample.seq == BATCHES {
                    sites = sample.sites;
                    sites.sort_by_key(|s| std::cmp::Reverse(s.bytes));
                }
                Point { bytes: sample.bytes, rss: sample.rss }
            })
            .collect();
        passes.push(Pass { analysis, sites, checkpoints });
    }
    let mode = if matches!(job.work, job::Work::Service(_)) { Mode::Service } else { Mode::Function };
    let counter = first.and_then(|(_, counter)| counter);
    Ok(combine(mode, job.runtime, job.calls, counter, passes))
}

/// `1.5 KiB`
fn size(bytes: f64) -> String {
    let abs = bytes.abs();
    if abs < 1024.0 {
        format!("{bytes:.0} B")
    } else if abs < f64::from(1 << 20) {
        format!("{:.1} KiB", bytes / 1024.0)
    } else if abs < f64::from(1 << 30) {
        format!("{:.1} MiB", bytes / f64::from(1 << 20))
    } else {
        format!("{:.2} GiB", bytes / f64::from(1 << 30))
    }
}

fn unit(mode: Mode) -> &'static str {
    match mode {
        Mode::Function => "call",
        Mode::Service => "request",
    }
}

/// The verdict of both runs together.
fn combine(mode: Mode, runtime: Runtime, calls: usize, counter: Option<String>, passes: Vec<Pass>) -> Report {
    let (a, b) = (&passes[0], &passes[1]);
    let status = if a.analysis.status == b.analysis.status { a.analysis.status } else { Status::Inconclusive };
    let resident = runtime == Runtime::Resident;
    let floor = threshold_bytes(resident);
    let reason = match status {
        Status::Growth if resident => {
            "Process memory rose consistently in both runs. Caches and allocator behavior can also cause this \
             pattern. Investigate before attributing it to a leak."
                .to_string()
        }
        Status::Growth => "Retained memory kept growing after garbage collection in both runs. Check long-lived \
                           references and caches."
            .to_string(),
        Status::Stable => format!(
            "Neither run showed sustained growth for these inputs. Detection requires at least {} over {BATCHES} \
             batches (about {} per {}). Smaller or slower growth may go undetected.",
            size(floor as f64).replace(".0 ", " "),
            size(floor as f64 / (BATCHES * calls) as f64),
            unit(mode),
        ),
        Status::Inconclusive => "The two runs did not establish a clear trend. Try a longer batch or more \
                                 representative inputs."
            .to_string(),
    };
    // Sampling can miss a place or name its caller, so only what both runs saw is a lead.
    let mut sites = Vec::new();
    if status == Status::Growth {
        for site in &a.sites {
            let same = |other: &&Site| (&other.file, other.line, &other.name) == (&site.file, site.line, &site.name);
            if let Some(other) = b.sites.iter().find(same) {
                sites.push(Site { bytes: site.bytes.min(other.bytes), ..site.clone() });
            }
        }
        sites.sort_by_key(|s| std::cmp::Reverse(s.bytes));
    }
    Report {
        mode,
        runtime,
        status,
        calls_per_batch: calls,
        growth_bytes: i64::midpoint(a.analysis.growth_bytes, b.analysis.growth_bytes),
        bytes_per_call: f64::midpoint(a.analysis.bytes_per_call, b.analysis.bytes_per_call),
        threshold_bytes: floor,
        counter,
        reason,
        sites,
        passes,
    }
}

/// The report as text.
pub fn render(report: &Report) -> String {
    let resident = report.runtime == Runtime::Resident;
    let measure = match report.runtime {
        Runtime::Resident if report.counter.as_deref() == Some("private") => "Current private committed memory",
        Runtime::Resident => "Current resident memory (RSS)",
        Runtime::Node => "JS heap and external memory after garbage collection",
        Runtime::Python => "Python traced allocations after garbage collection",
    };
    let unit = unit(report.mode);
    let calls = report.calls_per_batch;
    let mut lines = vec![
        match report.status {
            Status::Growth if resident => "Process memory growth",
            Status::Growth => "Possible memory leak",
            Status::Stable => "No sustained growth observed",
            Status::Inconclusive => "Memory trend uncertain",
        }
        .to_string(),
        report.reason.clone(),
        format!(
            "2 fresh processes · 10 measured batches each · {calls} {unit}{} per batch",
            if calls == 1 { "" } else { "s" }
        ),
        measure.to_string(),
    ];
    for (i, pass) in report.passes.iter().enumerate() {
        let at = |point: Option<&Point>| size(point.map_or(0.0, |p| p.bytes as f64));
        let status = format!("{:?}", pass.analysis.status).to_lowercase();
        lines.push(format!(
            "Run {}   {} → {}   {status}",
            i + 1,
            at(pass.checkpoints.first()),
            at(pass.checkpoints.last())
        ));
    }
    if report.status == Status::Growth {
        lines.push(format!("Estimated growth per {unit}   {}", size(report.bytes_per_call)));
        if !report.sites.is_empty() {
            lines.push("Allocation sites seen in both runs".to_string());
            let places = report.sites.iter().take(4);
            lines.extend(places.map(|s| format!("  {}:{}   {}", s.file, s.line, size(s.bytes as f64))));
        } else if !resident {
            lines
                .push("No common allocation site was captured. Inspect retained references in the tested path.".into());
        }
    }
    lines.join("\n")
}
