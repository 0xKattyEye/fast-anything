//! The read-only inventory of a project. It never starts a package manager or installs anything.

use std::collections::VecDeque;
use std::path::Path;

use anyhow::{Context as _, Result, anyhow, bail};
use globset::{GlobBuilder, GlobMatcher};
use serde::de::{Deserializer, MapAccess, Visitor};
use serde::{Deserialize, Serialize};

use super::npm::{Manager, is_script_name, matches, persistent, re};
use super::{Kind, Saved, normalize, text, tsconfig};
use crate::paths;

pub(super) const TEST_WARNING: &str = "Skipped a placeholder test script that only prints an error and exits. Supply an explicit test command or set checks.test in fast.toml.";

/// The scripts of a `package.json`, in the order the file lists them.
#[derive(Default)]
struct Scripts(Vec<(String, String)>);

impl<'de> Deserialize<'de> for Scripts {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Ordered;
        impl<'de> Visitor<'de> for Ordered {
            type Value = Scripts;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("string scripts")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Scripts, A::Error> {
                let mut found: Vec<(String, String)> = Vec::new();
                while let Some((name, body)) = map.next_entry::<String, String>()? {
                    match found.iter_mut().find(|(known, _)| *known == name) {
                        Some(entry) => entry.1 = body,
                        None => found.push((name, body)),
                    }
                }
                Ok(Scripts(found))
            }
        }
        from.deserialize_map(Ordered)
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Workspaces {
    List(Vec<String>),
    Object { packages: Vec<String> },
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Manifest {
    name: Option<String>,
    pub package_manager: Option<String>,
    #[serde(default)]
    scripts: Scripts,
    workspaces: Option<Workspaces>,
}

impl Manifest {
    /// The `package.json` of a folder, or an empty one when it has none.
    pub fn read(dir: &Path) -> Result<Manifest> {
        let file = dir.join("package.json");
        if !file.exists() {
            return Ok(Manifest::default());
        }
        let source = text(&file)?;
        // Serde would also take an array for a struct.
        let parsed = source.trim_start().starts_with('{').then(|| serde_json::from_str(&source).ok()).flatten();
        parsed.ok_or_else(|| {
            anyhow!(
                "Cannot read {}. Check that package.json contains valid JSON and string-valued scripts.",
                file.display()
            )
        })
    }

    pub fn script(&self, name: &str) -> Option<&str> {
        self.scripts.0.iter().find(|(known, _)| known == name).map(|(_, body)| body.as_str())
    }
}

/// The scripts of a package that build or check it.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Checks {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub typecheck: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test: Option<String>,
}

impl Checks {
    pub(super) fn get(&self, kind: Kind) -> Option<&str> {
        match kind {
            Kind::Build => &self.build,
            Kind::Typecheck => &self.typecheck,
            Kind::Test => &self.test,
        }
        .as_deref()
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Package {
    pub name: String,
    pub dir: String,
    pub scripts: Vec<String>,
    pub benchmarks: Vec<String>,
    pub checks: Checks,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub placeholder_test: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub out_dir: Option<String>,
    pub dependencies: bool,
    #[serde(skip)]
    bodies: Vec<(String, String)>,
}

impl Package {
    pub(super) fn body(&self, script: &str) -> Option<&str> {
        self.bodies.iter().find(|(name, _)| name == script).map(|(_, body)| body.as_str())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Suggestion {
    pub workspace: String,
    pub script: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Inspection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub leaks: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scenario: Option<&'static str>,
    pub manager: Manager,
    pub configured: bool,
    pub packages: Vec<Package>,
    pub workloads: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<Suggestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub benchmark: Option<Vec<String>>,
    pub warnings: Vec<String>,
}

pub(super) fn manager(root: &Path, declared: Option<&str>) -> Manager {
    let has = |files: &[&str]| files.iter().any(|file| root.join(file).exists());
    declared.and_then(|d| Manager::named(d.split('@').next().unwrap_or(d))).unwrap_or_else(|| {
        if has(&["pnpm-workspace.yaml", "pnpm-lock.yaml"]) {
            Manager::Pnpm
        } else if has(&["yarn.lock"]) {
            Manager::Yarn
        } else if has(&["bun.lock", "bun.lockb"]) {
            Manager::Bun
        } else {
            Manager::Npm
        }
    })
}

fn is_bench(script: &str) -> bool {
    matches(re!(r"^(?:bench(?:mark)?s?|perf(?:ormance)?|profile)(?:[:/-]|$)"), script)
}

/// A test script that only says there are no tests. Only literal messages count, since a shell may
/// expand what is in quotes, and a `pre` or `post` script can run a real suite.
fn placeholder_test(manifest: &Manifest, name: &str) -> bool {
    let hook = |prefix| manifest.script(&format!("{prefix}{name}")).is_some_and(|body| !body.trim().is_empty());
    let command = manifest.script(name).unwrap_or_default().trim();
    !hook("pre")
        && !hook("post")
        && (command == r#"echo "Error: no test specified" && exit 1"#
            || (matches(re!(r"(?i)\('(please )?(run|use|choose|select)\b[^']*\btests?\b"), command)
                && matches(
                    re!(
                        r#"^node[ \t]+-e[ \t]+"console\.error\('[0-9A-Za-z_ .,:<>/-]+'\);[ \t]*process\.exit\(1\);?"$"#
                    ),
                    command,
                )))
}

fn describe(root: &Path, dir: &str, manifest: &Manifest, warnings: &mut Vec<String>) -> Package {
    let abs = if dir == "." { root.to_path_buf() } else { root.join(dir) };
    let scripts: Vec<String> = manifest
        .scripts
        .0
        .iter()
        .filter(|(name, body)| is_script_name(name) && !body.trim().is_empty())
        .map(|(name, _)| name.clone())
        .collect();
    let runs = |script: &str, test: bool| {
        scripts.iter().any(|s| s == script)
            && manifest.script(script).is_some_and(|body| {
                !persistent(body) && (test || !body.to_ascii_lowercase().contains("no test specified"))
            })
    };
    let first = |names: &[&str]| names.iter().find(|s| runs(s, false)).map(|s| (*s).to_owned());
    let mut skipped = false;
    let test = ["test:ci", "test", "test:unit"].into_iter().find(|s| {
        let placeholder = runs(s, true) && placeholder_test(manifest, s);
        skipped |= placeholder;
        runs(s, true) && !placeholder
    });
    let checks = Checks {
        build: first(&["build", "compile"]),
        typecheck: first(&["typecheck", "type-check", "check:types", "types:check", "test:types"]),
        test: test.map(str::to_owned),
    };
    let relative = |path: &Path| paths::slashes(path.strip_prefix(root).unwrap_or(path));
    let file = abs.join("tsconfig.json");
    let (mut config, mut out_dir) = (None, None);
    if file.exists() {
        let name = relative(&file);
        match tsconfig::read(&file) {
            Ok(found) => out_dir = found.out_dir.map(|out| relative(&out)),
            Err(_) => warnings.push(format!("Could not resolve {name}. Check extends and installed dependencies.")),
        }
        config = Some(name);
    }
    Package {
        name: manifest.name.clone().unwrap_or_else(|| dir.to_owned()),
        dir: dir.to_owned(),
        benchmarks: scripts.iter().filter(|s| is_bench(s) && runs(s, false)).cloned().collect(),
        placeholder_test: skipped && checks.test.is_none(),
        checks,
        config,
        out_dir,
        dependencies: abs.join("node_modules").exists() || root.join("node_modules").exists(),
        bodies: manifest.scripts.0.clone(),
        scripts,
    }
}

pub(super) fn root_package(root: &Path, manifest: &Manifest, warnings: &mut Vec<String>) -> Option<Package> {
    (root.join("package.json").exists() || root.join("tsconfig.json").exists())
        .then(|| describe(root, ".", manifest, warnings))
}

fn glob(pattern: &str) -> Option<GlobMatcher> {
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .case_insensitive(cfg!(any(windows, target_os = "macos")))
        .build()
        .ok()
        .map(|glob| glob.compile_matcher())
}

/// The folders below `root` that hold `manifest` and match the workspace patterns. Only real folders
/// under the root are walked, so a pattern cannot reach outside it.
pub(super) fn member_dirs(
    root: &Path,
    include: &[String],
    exclude: &[String],
    warnings: &mut Vec<String>,
    manifest: &str,
) -> Vec<String> {
    if include.is_empty() {
        return Vec::new();
    }
    let cargo = manifest == "Cargo.toml";
    let clean = |pattern: &String| {
        if cargo {
            paths::slashes(&normalize(Path::new(&pattern.replace('\\', "/"))))
        } else {
            let pattern = pattern.strip_prefix("./").unwrap_or(pattern);
            pattern.strip_suffix('/').unwrap_or(pattern).to_owned()
        }
    };
    let include: Vec<String> = include.iter().map(clean).collect();
    let exclude: Vec<String> = exclude.iter().map(clean).collect();
    let globs = |patterns: &[String]| patterns.iter().filter_map(|p| glob(p)).collect::<Vec<_>>();
    let (included, excluded) = (globs(&include), globs(&exclude));
    // For Cargo an exclude entry is a folder tree, and a member named in full wins over it.
    let skips = |dir: &str| {
        if cargo {
            !include.iter().any(|m| m == dir)
                && exclude.iter().any(|path| {
                    path == "." || dir == path || dir.strip_prefix(path.as_str()).is_some_and(|r| r.starts_with('/'))
                })
        } else {
            excluded.iter().any(|glob| glob.is_match(dir))
        }
    };
    let ignored: &[&str] = if cargo {
        &["node_modules", "target", "vendor", "testdata"]
    } else {
        &["node_modules", "target", "dist", "build", "coverage", "__pycache__"]
    };
    // How deep the patterns reach: nothing below that is walked.
    let reach = include.iter().map(|p| if p.contains("**") { usize::MAX } else { p.split('/').count() }).max();
    let mut found = Vec::new();
    let mut queue = VecDeque::from([String::new()]);
    let mut walked = 0;
    while let Some(dir) = queue.pop_front() {
        walked += 1;
        if walked > 10_000 {
            warnings.push("Workspace discovery reached 10,000 folders. Choose a narrower root.".to_owned());
            break;
        }
        let Ok(entries) = std::fs::read_dir(root.join(&dir)) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) || name.eq_ignore_ascii_case(".git") {
                continue;
            }
            let rel = if dir.is_empty() { name.clone() } else { format!("{dir}/{name}") };
            let skip = skips(&rel);
            if (skip || name.starts_with('.') || ignored.contains(&name.as_str()))
                && !(cargo && include.iter().any(|path| path == &rel || path.starts_with(&format!("{rel}/"))))
            {
                continue;
            }
            if !skip
                && included.iter().any(|glob| glob.is_match(&rel))
                && (cargo || root.join(&rel).join(manifest).exists())
            {
                found.push(rel.clone());
            }
            if reach.is_some_and(|reach| rel.split('/').count() < reach) {
                queue.push_back(rel);
            }
        }
    }
    found.sort();
    found
}

/// The `packages:` list of `pnpm-workspace.yaml`, the only part of it that is needed. `Ok(None)` when
/// there is no such list, `Err` when it holds something other than text.
fn pnpm_packages(source: &str) -> Result<Option<Vec<String>>, ()> {
    // A comment starts at `#` after a space, outside quotes.
    fn bare(line: &str) -> &str {
        let (mut quote, mut before) = (None, ' ');
        for (at, c) in line.char_indices() {
            match quote {
                Some(open) if c == open => quote = None,
                Some(_) => {}
                None if c == '#' && before.is_whitespace() => return line[..at].trim_end(),
                None if (c == '"' || c == '\'') && !before.is_alphanumeric() => quote = Some(c),
                None => {}
            }
            before = c;
        }
        line.trim_end()
    }
    fn item(value: &str) -> Result<String, ()> {
        let value = value.trim();
        for quote in ['"', '\''] {
            if let Some(inside) = value.strip_prefix(quote).and_then(|v| v.strip_suffix(quote)) {
                return Ok(inside.to_owned());
            }
        }
        let other = value.is_empty() || value.starts_with(['{', '[', '-', '&']) || value.contains(": ");
        if other { Err(()) } else { Ok(value.to_owned()) }
    }
    let mut lines = source.lines().map(bare);
    let Some(value) = lines.find_map(|line| line.strip_prefix("packages:")) else { return Ok(None) };
    let value = value.trim();
    if value.starts_with('[') {
        let mut all = value.to_owned();
        while !all.ends_with(']') {
            all.push_str(lines.next().ok_or(())?.trim());
        }
        let inner = &all[1..all.len() - 1];
        // Braces in a pattern hold commas of their own.
        let mut parts = vec![String::new()];
        let mut depth = 0i32;
        for c in inner.chars() {
            depth += i32::from(c == '{') - i32::from(c == '}');
            match parts.last_mut() {
                Some(part) if c != ',' || depth > 0 => part.push(c),
                _ => parts.push(String::new()),
            }
        }
        return parts
            .iter()
            .filter(|part| !part.trim().is_empty())
            .map(|part| item(part))
            .collect::<Result<_, _>>()
            .map(Some);
    }
    if !value.is_empty() {
        return Ok(None);
    }
    let mut found = Vec::new();
    for line in lines.filter(|line| !line.trim().is_empty()) {
        match line.trim_start().strip_prefix("- ") {
            Some(value) => found.push(item(value)?),
            None => break,
        }
    }
    Ok((!found.is_empty()).then_some(found))
}

pub(super) fn inventory(root: &Path, manifest: &Manifest, saved: Option<&Saved>) -> Result<Inspection> {
    let mut warnings = Vec::new();
    let manager = manager(root, manifest.package_manager.as_deref());
    let mut patterns = match &manifest.workspaces {
        Some(Workspaces::List(list) | Workspaces::Object { packages: list }) => list.clone(),
        None => Vec::new(),
    };
    let pnpm = root.join("pnpm-workspace.yaml");
    if manager == Manager::Pnpm && pnpm.exists() {
        match pnpm_packages(&text(&pnpm)?) {
            Ok(Some(list)) => patterns = list,
            Ok(None) => {}
            Err(()) => bail!("Cannot read {}. Its packages must be a list of folder patterns.", pnpm.display()),
        }
    }
    let mut packages: Vec<Package> = root_package(root, manifest, &mut warnings).into_iter().collect();
    let (exclude, include): (Vec<String>, Vec<String>) = patterns.into_iter().partition(|p| p.starts_with('!'));
    let exclude: Vec<String> = exclude.iter().map(|p| p[1..].to_owned()).collect();
    for dir in member_dirs(root, &include, &exclude, &mut warnings, "package.json") {
        let member = Manifest::read(&root.join(&dir)).context("A workspace package is broken")?;
        packages.push(describe(root, &dir, &member, &mut warnings));
    }
    let tested = saved.is_some_and(|s| s.check("test").is_some());
    if !tested && packages.iter().any(|p| p.placeholder_test) {
        warnings.push(TEST_WARNING.to_owned());
    }
    // A benchmark of the root wins over those of its workspaces.
    let mut candidates: Vec<&Package> = packages.iter().filter(|p| !p.benchmarks.is_empty()).collect();
    if let Some(&own) = candidates.iter().find(|p| p.dir == ".") {
        candidates = vec![own];
    }
    let suggestion = match candidates.as_slice() {
        [one] if one.benchmarks.len() == 1 => {
            Some(Suggestion { workspace: one.dir.clone(), script: one.benchmarks[0].clone() })
        }
        _ => None,
    };
    let scripted = packages.iter().any(|p| p.scripts.iter().any(|s| is_bench(s)));
    let benchmark = if saved.is_none() && !scripted { super::programs::standalone(root, &mut warnings) } else { None };
    if !candidates.is_empty() && suggestion.is_none() {
        warnings.push("Several benchmarks are available. Choose --workspace and --script explicitly.".to_owned());
    }
    if root.join(".pnp.cjs").exists() {
        warnings.push("Yarn Plug’n’Play may require a project-specific loader. Verify that every import resolves inside the snapshot.".to_owned());
    }
    if !root.join("node_modules").exists() && packages.iter().any(|p| !p.dependencies && !p.scripts.is_empty()) {
        warnings.push(
            "No installed dependencies detected. If needed, install them in the project before scanning.".to_owned(),
        );
    }
    Ok(Inspection {
        leaks: root.join("fast-leaks.json").exists().then_some("fast-leaks.json"),
        scenario: root.join("fast-service.json").exists().then_some("fast-service.json"),
        manager,
        configured: saved.is_some(),
        workloads: saved.map(Saved::names).unwrap_or_default(),
        packages,
        suggestion,
        benchmark,
        warnings,
    })
}

/// What a project can run, without running anything.
pub fn inspect(root: &Path) -> Result<Inspection> {
    inventory(root, &Manifest::read(root)?, Saved::read(root)?.as_ref())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_pnpm_package_list_is_read() {
        let list = |source| pnpm_packages(source).unwrap().unwrap_or_default();
        assert_eq!(
            list(
                "# all\npackages:\n  - 'apps/*' # apps\n\n  # more\n  - \"packages/#x\"\n  - '!a'\ncatalog:\n  - no\n"
            ),
            ["apps/*", "packages/#x", "!a"]
        );
        assert_eq!(list("packages:\n- a\n- b/{c,d}\n"), ["a", "b/{c,d}"]);
        assert_eq!(list("packages: [a, 'b/{c,d}',\n  e]\nx: 1\n"), ["a", "b/{c,d}", "e"]);
        assert!(list("catalog:\n  a: 1\n").is_empty());
        assert!(pnpm_packages("packages:\n  - name: a\n").is_err());
    }
}
