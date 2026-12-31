//! What one memory check repeats: a function with its inputs, or the requests of a service scenario.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use fa_sys::proc::Command;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Request;
use crate::{paths, service};

/// The function and inputs of a project, when they are not given on the command line.
pub const FILE: &str = "fast-leaks.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    Node,
    Python,
    /// Only the memory the operating system counts for the server's process.
    Resident,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    pub file: String,
    pub name: String,
    pub inputs: Vec<Vec<Value>>,
    #[serde(default = "five")]
    pub iterations: usize,
}

fn five() -> usize {
    5
}

#[derive(Debug)]
pub(super) enum Work {
    Function { target: Target, program: PathBuf },
    Service(Box<service::Scenario>),
}

#[derive(Debug)]
pub(super) struct Job {
    pub runtime: Runtime,
    /// Calls or requests in one batch.
    pub calls: usize,
    pub work: Work,
}

/// Whether `file` and `name` can be a function to check.
pub fn is_target(file: &str, name: &str) -> bool {
    let kinds = [".js", ".cjs", ".mjs", ".ts", ".cts", ".mts", ".py"];
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    (1..=1000).contains(&file.len())
        && kinds.iter().any(|kind| file.ends_with(kind))
        && (1..=250).contains(&name.len())
        && name.bytes().all(word)
        && !name.starts_with(|c: char| c.is_ascii_digit())
}

fn clean(path: &str) -> String {
    let path = path.replace('\\', "/");
    path.trim_start_matches("./").to_string()
}

fn small_json(tree: &Path, file: &str) -> Result<Value> {
    let read = || -> Option<Value> {
        let path = paths::safe(tree, file).ok()?;
        let found = std::fs::metadata(&path).ok()?;
        if !found.is_file() || found.len() > 136 * 1024 {
            return None;
        }
        let bytes = std::fs::read(path).ok()?;
        serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).ok()
    };
    read().with_context(|| format!("Expected a small JSON file inside the project. Check {file}."))
}

/// The program's name without folders and `.exe`, in lower case.
fn base_name(runner: &str) -> String {
    let name = runner.rsplit(['/', '\\']).next().unwrap_or_default().to_ascii_lowercase();
    name.strip_suffix(".exe").map(String::from).unwrap_or(name)
}

pub(super) fn is_python(runner: &str) -> bool {
    match base_name(runner).strip_prefix("python") {
        Some("" | "3") => true,
        Some(rest) => rest.strip_prefix("3.").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
        None => false,
    }
}

/// A launcher can stay flat while the server it starts grows.
const LAUNCHERS: &str = " npm npx pnpm yarn yarnpkg bunx corepack nodemon pm2 tsx ts-node-dev go cargo make \
    cmake gradle gradlew mvn mvnw sbt env sudo nohup sh bash dash zsh fish cmd powershell pwsh py uv poetry \
    pipenv bundle gunicorn supervisord ";

fn service_runtime(start: &[String], resident: bool) -> Result<Runtime> {
    let part = |i: usize| start.get(i).map_or("", String::as_str);
    let (bin, entry) = (base_name(part(0)), part(1));
    let python = is_python(part(0));
    let module = if python && entry == "-m" { part(2) } else { "" };
    let script = base_name(entry);
    let launcher = LAUNCHERS.split_ascii_whitespace().any(|name| name == bin)
        || [".cmd", ".bat", ".ps1", ".sh"].iter().any(|kind| bin.ends_with(kind))
        || (matches!(bin.as_str(), "dotnet" | "bun" | "dart") && matches!(entry, "run" | "watch"))
        || (bin == "node"
            && script.split_once('.').is_some_and(|(name, kind)| {
                matches!(name, "npm-cli" | "npx-cli" | "yarn" | "nodemon") && matches!(kind, "js" | "cjs" | "mjs")
            }))
        || matches!(module.split('.').next(), Some("gunicorn" | "poetry" | "pipenv" | "uv"));
    let flag = |arg: &String| matches!(arg.split('=').next(), Some("--reload" | "--watch" | "--workers"));
    let php_workers = || std::env::var("PHP_CLI_SERVER_WORKERS").is_ok_and(|n| n.parse::<u32>().is_ok_and(|n| n > 1));
    let many = start.iter().any(flag) || (bin == "php" && php_workers());
    ensure!(
        !bin.is_empty() && !launcher && !many,
        "Start a single server directly. Use the actual server executable instead of a shell, package \
         runner, build command or reloader."
    );
    if (python || bin == "node")
        && (entry.is_empty() || (entry.starts_with('-') && (module.is_empty() || module.starts_with('-'))))
    {
        bail!("Start a single server directly. Use node server.mjs, python server.py or python -m package.server.");
    }
    Ok(match bin.as_str() {
        _ if resident => Runtime::Resident,
        _ if python => Runtime::Python,
        "node" => Runtime::Node,
        _ => Runtime::Resident,
    })
}

fn python(cwd: &Path) -> Result<PathBuf> {
    let names = if cfg!(windows) { ["python", "python3"] } else { ["python3", "python"] };
    names
        .iter()
        .filter_map(|name| paths::tool(name, paths::PROGRAMS))
        .find(|program| {
            let probe = ["-I", "-c", "import sys; sys.exit(sys.version_info < (3, 9))"];
            Command::new(program, cwd)
                .args(probe)
                .timeout(Duration::from_secs(10))
                .run()
                .is_ok_and(|done| done.success())
        })
        .ok_or_else(|| anyhow!("Install Python 3.9 or later and activate the environment used by the project."))
}

/// Reads and validates what to repeat from the private copy `tree`.
pub(super) fn load(tree: &Path, request: &Request) -> Result<Job> {
    let has = |file: &str| tree.join(file).exists();
    let defaulted = request.focus.is_none() && !has(FILE) && has(service::FILE);
    if request.scenario.is_some() || defaulted {
        let scenario = service::read(tree, request.scenario.unwrap_or(service::FILE))?;
        let runtime = service_runtime(&scenario.start, request.resident)?;
        let routes = scenario.requests.len();
        ensure!(
            (scenario.warmup + 11 * scenario.iterations) * routes <= 10_000,
            "Reduce scenario iterations for leaks. Warmup and 11 batches must fit in 10,000 requests per run."
        );
        return Ok(Job { runtime, calls: scenario.iterations * routes, work: Work::Service(Box::new(scenario)) });
    }
    ensure!(!request.resident, "Use --resident with a service scenario. Pass --scenario fast-service.json.");
    let value = match (request.focus, request.inputs) {
        (Some(focus), Some(inputs)) => {
            let (file, name) = focus
                .split_once("::")
                .filter(|(file, name)| !file.is_empty() && !name.is_empty() && !name.contains("::"))
                .context("Use --focus file::function with --inputs cases.json.")?;
            serde_json::json!({"file": clean(file), "name": name, "inputs": small_json(tree, &clean(inputs))?})
        }
        _ if has(FILE) => small_json(tree, FILE)?,
        _ => {
            bail!("Add fast-leaks.json, use --focus file::function --inputs cases.json, or provide a local --scenario.")
        }
    };
    let target = serde_json::from_value::<Target>(value)
        .ok()
        .filter(|t| {
            is_target(&t.file, &t.name)
                && (1..=16).contains(&t.inputs.len())
                && t.inputs.iter().all(|args| args.len() <= 32)
                && (1..=1000).contains(&t.iterations)
        })
        .context(
            "Expected file, name, 1–16 distinct inputs as arrays of arguments and optional iterations in \
             fast-leaks.json.",
        )?;
    let calls = target.iterations * target.inputs.len();
    let written: Vec<String> = target.inputs.iter().map(|args| Value::from(args.clone()).to_string()).collect();
    ensure!(
        calls <= 1000
            && written.iter().collect::<HashSet<_>>().len() == written.len()
            && written.iter().map(String::len).sum::<usize>() <= 128 * 1024,
        "Use distinct inputs up to 128 KiB and at most 1,000 calls per batch."
    );
    let source = paths::safe(tree, &target.file)?;
    let installed = target.file.split('/').any(|part| part.eq_ignore_ascii_case("node_modules"));
    ensure!(source.is_file() && !installed, "The function source is missing from the snapshot.");
    let (runtime, program) = if target.file.ends_with(".py") {
        (Runtime::Python, python(tree)?)
    } else {
        let node = paths::tool("node", paths::PROGRAMS).context("Install Node.js and put it on PATH.")?;
        (Runtime::Node, node)
    };
    Ok(Job { runtime, calls, work: Work::Function { target, program } })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn only_a_server_started_directly_can_be_measured() {
        let select = |line: &str, resident| {
            service_runtime(&line.split(' ').map(String::from).collect::<Vec<_>>(), resident).ok()
        };
        assert_eq!(select("node server.mjs", false), Some(Runtime::Node));
        assert_eq!(select("node server.mjs", true), Some(Runtime::Resident));
        assert_eq!(select("C:\\Python\\python3.12.exe -m app.server", false), Some(Runtime::Python));
        assert_eq!(select("./server", false), Some(Runtime::Resident));
        assert_eq!(select("java -jar app.jar", false), Some(Runtime::Resident));
        for bad in [
            "npm start",
            "go run .",
            "dotnet run",
            "sh serve.sh",
            "node --inspect server.js",
            "node /usr/lib/npm-cli.js start",
            "python -m gunicorn app:api",
            "python -c pass",
            "python",
            "./server --workers=4",
            "./start.cmd",
        ] {
            assert_eq!(select(bad, false), None, "{bad}");
            assert_eq!(select(bad, true), None, "{bad}");
        }
    }
}
