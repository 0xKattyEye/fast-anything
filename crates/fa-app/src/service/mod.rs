//! Local HTTP scenarios: start a server, send it the requests of `fast-service.json`, check the answers
//! and time them.

use std::path::Path;
use std::time::Instant;

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};

mod http;
mod scenario;
mod server;

pub(crate) use http::{Client, Failure};
pub use scenario::{Expect, FILE, Route, Scenario, read};
pub(crate) use server::{Launch, Live, with_server};

use crate::{Progress, sha256};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Latencies {
    pub requests: usize,
    pub median_ms: f64,
    pub p95_ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteReport {
    pub name: String,
    pub method: String,
    pub status: u16,
    #[serde(flatten)]
    pub latencies: Latencies,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    #[serde(flatten)]
    pub latencies: Latencies,
    pub startup_ms: f64,
    pub elapsed_ms: f64,
    pub warmup: usize,
    pub iterations: usize,
    pub concurrency: usize,
    pub requests_per_second: f64,
    pub checksum: String,
    pub routes: Vec<RouteReport>,
}

fn summarize(mut samples: Vec<f64>) -> Latencies {
    samples.sort_by(f64::total_cmp);
    let n = samples.len();
    // The nearest rank, so that p95 is a time that was measured.
    let p95_ms = samples.get((n * 95).div_ceil(100).saturating_sub(1)).copied().unwrap_or_default();
    Latencies { requests: n, median_ms: fa_stats::median(&samples), p95_ms }
}

fn measure(root: &Path, file: &str, progress: Progress, supervised: bool) -> Result<Report> {
    let scenario = read(root, file)?;
    progress("Starting the local service");
    let started = Instant::now();
    let launch = Launch { root, scenario: &scenario, env: &[], supervised, until: None };
    with_server(launch, |live| {
        let mut client = Client::new(&scenario, live.port);
        client.ready(live)?;
        let startup_ms = started.elapsed().as_secs_f64() * 1000.0;
        let failed = |phase: &str, f: Failure| anyhow!("{phase} {} · {} · {}", f.round, f.route, f.message);
        if scenario.warmup > 0 {
            progress("Warming up the local service");
            client.phase(scenario.warmup, live).map_err(|f| failed("Warmup", f))?;
        }
        live.check()?;
        progress(&format!("Measuring {} local requests", scenario.iterations * scenario.requests.len()));
        let start = Instant::now();
        let samples = client.phase(scenario.iterations, live).map_err(|f| failed("Iteration", f))?;
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        live.check()?;
        let totals = summarize(samples.concat());
        // The whole scenario is part of the checksum: fewer requests or a weaker check must change it.
        let evidence = format!("fast-anything/service-v1\n{}{}", serde_json::to_string(&scenario)?, client.signature());
        Ok(Report {
            startup_ms,
            elapsed_ms,
            warmup: scenario.warmup,
            iterations: scenario.iterations,
            concurrency: scenario.concurrency,
            requests_per_second: totals.requests as f64 * 1000.0 / elapsed_ms,
            checksum: sha256::hex(evidence.as_bytes()),
            routes: scenario
                .requests
                .iter()
                .zip(samples)
                .map(|(route, samples)| RouteReport {
                    name: route.name.clone(),
                    method: route.method.clone(),
                    status: route.expect.status,
                    latencies: summarize(samples),
                })
                .collect(),
            latencies: totals,
        })
    })
}

/// Measures the scenario in `file` of the project.
pub fn run(root: &Path, file: &str, progress: Progress) -> Result<Report> {
    measure(root, file, progress, false)
}

/// The command that runs the scenario as a workload of its own. `program` is `fast` itself.
pub fn argv(program: &Path, file: &str) -> Vec<String> {
    vec![program.to_string_lossy().into_owned(), "--service-driver".into(), file.into()]
}

/// `fast --service-driver <scenario>`, in the project folder. It prints one line that only the scenario
/// and the answers decide: no times, ports, paths or server output.
pub fn driver(args: &[String]) -> i32 {
    let file = args.first().map_or(FILE, String::as_str);
    let report = std::env::current_dir().map_err(Into::into).and_then(|root| measure(&root, file, &|_| {}, true));
    match report {
        Ok(report) => {
            println!("service-sha256 {}", report.checksum);
            0
        }
        Err(error) => {
            eprintln!("{error}");
            if fa_sys::proc::cancelled() { 130 } else { 1 }
        }
    }
}

/// The report as text. `details` adds the checksum.
pub fn render(report: &Report, details: bool) -> String {
    let times = |l: &Latencies| format!("median {:.2} ms · p95 {:.2} ms", l.median_ms, l.p95_ms);
    let mut lines = vec![
        format!(
            "Local service · {} checked requests · {:.1} req/s",
            report.latencies.requests, report.requests_per_second
        ),
        format!("{} · {} concurrent", times(&report.latencies), report.concurrency),
        format!(
            "Ready in {:.0} ms · {} warmup iterations · {} measured",
            report.startup_ms, report.warmup, report.iterations
        ),
    ];
    lines.extend(
        report
            .routes
            .iter()
            .map(|r| format!("  {} {} · HTTP {} · {}", r.method, r.name, r.status, times(&r.latencies))),
    );
    if details {
        lines.push(format!("SHA-256 {}", report.checksum));
    }
    lines.join("\n")
}
