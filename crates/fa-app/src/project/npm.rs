//! How npm, pnpm, yarn and bun command lines are read and written.

use anyhow::{Result, bail, ensure};
use regex::Regex;
use serde::Serialize;

use super::{Kind, Package, owned};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Manager {
    #[default]
    Npm,
    Pnpm,
    Yarn,
    Bun,
}

impl Manager {
    pub(crate) fn named(name: &str) -> Option<Manager> {
        match name {
            "npm" => Some(Manager::Npm),
            "pnpm" => Some(Manager::Pnpm),
            "yarn" => Some(Manager::Yarn),
            "bun" => Some(Manager::Bun),
            _ => None,
        }
    }

    /// The options that choose a folder or workspace.
    fn options(self) -> &'static [&'static str] {
        match self {
            Manager::Npm => &["--workspace", "-w"],
            Manager::Pnpm => &["--dir", "-C"],
            Manager::Yarn | Manager::Bun => &["--cwd"],
        }
    }
}

/// A pattern written in this file, so it always compiles.
macro_rules! re {
    ($pattern:expr) => {{
        static FOUND: std::sync::LazyLock<Option<regex::Regex>> =
            std::sync::LazyLock::new(|| regex::Regex::new($pattern).ok());
        FOUND.as_ref()
    }};
}
pub(crate) use re;

pub(super) fn matches(pattern: Option<&Regex>, text: &str) -> bool {
    pattern.is_some_and(|found| found.is_match(text))
}

pub(super) fn is_script_name(name: &str) -> bool {
    matches(re!(r"^[0-9A-Za-z_][0-9A-Za-z_:./-]*$"), name)
}

#[derive(Default)]
pub(super) struct Launched {
    pub manager: Option<Manager>,
    pub script: Option<String>,
    pub workspaces: Vec<String>,
}

/// The script and workspaces a package manager command names. `in_script` also reads `npm test` as
/// `npm run test`; a typed `npm test` stays a direct command.
pub(super) fn launcher(argv: &[String], in_script: bool) -> Launched {
    let first = argv.first().map(|a| a.to_ascii_lowercase()).unwrap_or_default();
    let tool = first.strip_suffix(".cmd").or_else(|| first.strip_suffix(".exe")).unwrap_or(&first);
    let Some(manager) = Manager::named(tool) else { return Launched::default() };
    let mut workspaces = Vec::new();
    let mut script = None;
    let mut running = false;
    // What follows `--` belongs to the script.
    let mut args = argv.iter().skip(1).take_while(|a| *a != "--");
    while let Some(arg) = args.next() {
        let value = manager.options().iter().find_map(|option| {
            // `-C` takes its folder as the next word only.
            (*option != "-C").then(|| arg.strip_prefix(option)?.strip_prefix('=')).flatten()
        });
        if let Some(value) = value {
            workspaces.extend((!value.is_empty()).then(|| value.to_owned()));
        } else if manager.options().contains(&arg.as_str())
            || (!running && manager == Manager::Yarn && arg == "workspace")
        {
            workspaces.extend(args.next().cloned());
        } else if arg.starts_with('-') {
        } else if !running {
            if in_script && arg == "test" {
                script = Some(arg.clone());
            } else if arg != "run" && arg != "run-script" {
                return Launched::default();
            }
            running = true;
        } else {
            script.get_or_insert_with(|| arg.clone());
            if manager != Manager::Npm {
                break;
            }
        }
    }
    match script {
        Some(script) => Launched { manager: Some(manager), script: Some(script), workspaces },
        None => Launched::default(),
    }
}

/// The workspaces a plain `npm run` or `npm test` script selects with `-w`. Nothing is guessed about
/// shell syntax, and an option after `--` is the script's own.
pub(super) fn forwarded_workspaces(command: &str) -> Option<Vec<String>> {
    if !matches(re!(r"(?i)^\s*npm(?:\.cmd|\.exe)?[ \t]"), command) || matches(re!(r"[^0-9A-Za-z_@./:= \t-]"), command) {
        return None;
    }
    let argv = super::words(command);
    let stop = argv.iter().position(|a| a == "--").unwrap_or(argv.len());
    for (at, arg) in argv.iter().enumerate() {
        let value = match arg.strip_prefix("-w=") {
            Some(value) => Some(value),
            None if arg == "-w" => argv.get(at + 1).map(String::as_str),
            None => continue,
        };
        if at > stop || value.is_none_or(|v| v.is_empty() || v.starts_with('-')) {
            return None;
        }
    }
    Some(launcher(&argv, true).workspaces).filter(|found| !found.is_empty())
}

/// Whether a script watches or serves, and so never ends.
pub(super) fn persistent(command: &str) -> bool {
    matches(re!(r"(?:^|\s)(?:--watch(?:=|\s|$)|watch(?:\s|$)|--ui(?:\s|$))"), command)
        || (matches(re!(r"(?:^|\s)-w(?:=|\s|$)"), command) && forwarded_workspaces(command).is_none())
}

/// Whether a command starts a file from a folder that builds write to.
pub(super) fn runs_output(command: &str) -> bool {
    matches(re!(r"(?:^|[\s/\\])(?:dist|lib|out|build)[/\\]"), command)
}

/// The loaders a command gives Node.
pub(super) fn loaders(command: &str) -> Vec<String> {
    let has = |pattern| matches(pattern, command);
    let tsx = if has(re!(r"(?:^|[\s/\\])tsx(?:\.cmd)?(?:\s|$)|--import(?:=|\s+)tsx(?:\s|$)")) {
        Some("tsx")
    } else if has(re!(r"(?:^|\s)tsx/esm(?:\s|$)")) {
        Some("tsx/esm")
    } else {
        has(re!(r"(?:^|\s)tsx/cjs(?:\s|$)")).then_some("tsx/cjs")
    };
    let ts_node = if has(re!(r"\bts-node/esm\b|\bts-node-esm\b")) {
        Some("ts-node/esm")
    } else {
        has(re!(r"\bts-node(?:/register)?\b")).then_some("ts-node/register")
    };
    let paths = has(re!(r"\btsconfig-paths/register\b")).then_some("tsconfig-paths/register");
    [tsx, ts_node, paths].into_iter().flatten().map(str::to_owned).collect()
}

pub(super) fn script_command(manager: Manager, package: &Package, script: &str) -> Result<Vec<String>> {
    ensure!(
        is_script_name(script) && package.scripts.iter().any(|s| s == script),
        "No script {script} in {}. Available scripts: {}",
        package.name,
        package.scripts.join(", ")
    );
    let nested = package.dir != ".";
    let folder = format!("./{}", package.dir);
    Ok(match manager {
        Manager::Npm if nested => owned(&["npm", "--silent", &format!("--workspace={folder}"), "run", script]),
        Manager::Npm => owned(&["npm", "--silent", "run", script]),
        Manager::Pnpm if nested => owned(&["pnpm", "--dir", &folder, "--silent", "run", script]),
        Manager::Pnpm => owned(&["pnpm", "--silent", "run", script]),
        Manager::Yarn if nested => owned(&["yarn", "workspace", &package.name, "run", script]),
        Manager::Yarn => owned(&["yarn", "run", script]),
        Manager::Bun if nested => owned(&["bun", "--cwd", &folder, "run", script]),
        Manager::Bun => owned(&["bun", "run", script]),
    })
}

/// One npm command for a check in several workspaces. Using only the first could pass a change that
/// breaks another one.
pub(super) fn group_check(packages: &[&Package], kind: Kind, script: Option<&str>) -> Result<Option<Vec<String>>> {
    let checked: Vec<(&Package, &str)> = packages
        .iter()
        .filter_map(|p| Some((*p, p.checks.get(kind)?)))
        .filter(|(_, name)| Some(*name) != script)
        .collect();
    let Some(&(_, name)) = checked.first() else { return Ok(None) };
    if checked.iter().any(|(_, other)| *other != name) {
        bail!(
            "Selected npm workspaces use different {} scripts. Define a shared check in fast.toml or select one workspace.",
            format!("{kind:?}").to_lowercase()
        );
    }
    let mut command = owned(&["npm", "--silent"]);
    command.extend(checked.iter().map(|(p, _)| format!("--workspace=./{}", p.dir)));
    command.extend(owned(&["run", name]));
    Ok(Some(command))
}
