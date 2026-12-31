//! The two folders of a `tsconfig.json` that say where its JavaScript goes, with `extends` followed.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};
use serde_json::Value;

use super::npm::re;
use super::{normalize, text};

#[derive(Debug, Default)]
pub(crate) struct Folders {
    pub root_dir: Option<PathBuf>,
    pub out_dir: Option<PathBuf>,
}

/// JSON with comments and trailing commas.
fn jsonc(source: &str) -> Result<Value> {
    let comments = re!(r#"(?s)("(?:\\.|[^"\\])*")|//[^\n]*|/\*.*?\*/"#).context("pattern")?;
    let commas = re!(r#"("(?:\\.|[^"\\])*")|,(\s*[}\]])"#).context("pattern")?;
    let plain = comments.replace_all(source, "$1");
    Ok(serde_json::from_str(&commas.replace_all(&plain, "$1$2"))?)
}

fn file_at(path: PathBuf) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path);
    }
    let mut with = path.into_os_string();
    with.push(".json");
    Some(PathBuf::from(with)).filter(|p| p.is_file())
}

/// The file `extends` names: a path, or a file of an installed package.
fn base(dir: &Path, name: &str) -> Option<PathBuf> {
    if name.starts_with('.') || Path::new(name).has_root() {
        return file_at(normalize(&dir.join(name)));
    }
    dir.ancestors().find_map(|folder| {
        let found = folder.join("node_modules").join(name);
        if !found.is_dir() {
            return file_at(found);
        }
        let manifest = text(&found.join("package.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
        let entry = manifest.as_ref().and_then(|m| m.get("tsconfig")?.as_str()).unwrap_or("tsconfig.json");
        file_at(normalize(&found.join(entry)))
    })
}

/// The settings of `file` over those it extends. `top` is the folder `${configDir}` stands for.
fn merge(file: &Path, top: &Path, depth: u32) -> Result<Folders> {
    ensure!(depth < 16, "tsconfig extends itself");
    let config = jsonc(&text(file)?)?;
    let dir = file.parent().unwrap_or(file);
    let parents = match config.get("extends") {
        Some(Value::String(one)) => vec![one.as_str()],
        Some(Value::Array(list)) => list.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    let mut found = Folders::default();
    for name in parents {
        let parent = base(dir, name).with_context(|| format!("No such tsconfig: {name}"))?;
        let parent = merge(&parent, top, depth + 1)?;
        found.root_dir = parent.root_dir.or(found.root_dir);
        found.out_dir = parent.out_dir.or(found.out_dir);
    }
    let own = |key: &str| {
        let value = config.get("compilerOptions")?.get(key)?.as_str()?;
        Some(normalize(&dir.join(value.replace("${configDir}", &top.to_string_lossy()))))
    };
    found.root_dir = own("rootDir").or(found.root_dir);
    found.out_dir = own("outDir").or(found.out_dir);
    Ok(found)
}

pub(crate) fn read(file: &Path) -> Result<Folders> {
    merge(file, file.parent().unwrap_or(file), 0)
}

/// The nearest `tsconfig.json` at or above `dir`.
pub(crate) fn nearest(dir: &Path) -> Option<PathBuf> {
    dir.ancestors().map(|folder| folder.join("tsconfig.json")).find(|file| file.is_file())
}
