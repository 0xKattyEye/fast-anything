//! The bridge shared by every language that calls its port through a C entry point (Ruby, Go,
//! PHP, Java, C#): the crate (JSON in, JSON out), the replay check, temporary edits that always get
//! undone, and the blocks fast-anything puts inside a function's body.
//!
//! Go, PHP and Java record differently from Python and Node: a few lines at the top of the hot
//! function hand each call to a recorder, which also answers the shrunk "derived" inputs at exit.
//! Verifying then needs no interpreter at all: fast-anything loads the port itself and replays
//! the file, in a child process so a crashing port can't take it down.

use crate::backend::{self};
use crate::measurement::Ctx;
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::{Path, PathBuf};

// ------------------------------------------------------------------ the crate

// ------------------------------------------------------------------ replay

// ------------------------------------------------------------------ temporary edits

/// Files changed (or created) for one run. Everything goes back on restore() or drop, and a copy
/// sits in .fast/backup until then, so even a killed run is undone by the next one.
pub struct Patches {
    dir: PathBuf,
    files: Vec<(usize, PathBuf, Option<Vec<u8>>)>,
    next: usize,
    lock: fs::File,
}

fn remove_if_present(path: &Path) -> std::io::Result<()> {
    fs::remove_file(path).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
}

impl Patches {
    pub fn new(ctx: &Ctx) -> Result<Patches> {
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(ctx.fast.join("backup.lock"))?;
        fs2::FileExt::try_lock_exclusive(&lock)
            .context("another Fast Anything run is temporarily editing this project")?;
        let dir = ctx.fast.join("backup");
        restore_leftovers(&dir)?;
        fs::create_dir_all(&dir)?;
        Ok(Patches { dir, files: Vec::new(), next: 0, lock })
    }

    /// Also used for files a tool rewrites itself, such as a Cargo workspace's lockfile.
    pub(crate) fn track(&mut self, path: &Path) -> Result<()> {
        if self.files.iter().any(|(_, p, _)| p == path) {
            return Ok(());
        }
        // bytes: source may not be UTF-8 (PHP Latin-1 comments, etc.)
        let original = if path.exists() {
            Some(fs::read(path).with_context(|| format!("reading {}", path.display()))?)
        } else {
            None
        };
        let n = self.next;
        if let Some(bytes) = &original {
            fs::write(self.dir.join(format!("{n}.orig")), bytes)?;
        }
        let pending = self.dir.join(format!("{n}.pending"));
        fs::write(&pending, path.to_string_lossy().as_bytes())?;
        fs::rename(pending, self.dir.join(format!("{n}.path")))?;
        self.files.push((n, path.to_path_buf(), original));
        self.next += 1;
        Ok(())
    }

    pub fn write(&mut self, path: &Path, text: &str) -> Result<()> {
        self.write_bytes(path, text.as_bytes())
    }

    pub fn write_bytes(&mut self, path: &Path, bytes: &[u8]) -> Result<()> {
        self.track(path)?;
        fs::write(path, bytes).with_context(|| format!("writing {}", path.display()))
    }

    pub fn restore(&mut self) -> Result<()> {
        let mut first_err = None;
        let mut retry = Vec::new();
        for (n, path, original) in self.files.drain(..).rev() {
            let r = match &original {
                Some(bytes) => fs::write(&path, bytes),
                None => remove_if_present(&path),
            };
            let r = r.and_then(|()| remove_if_present(&self.dir.join(format!("{n}.path"))));
            if let Err(e) = r {
                first_err.get_or_insert(anyhow::anyhow!(
                    "restoring {}: {e} (a copy is in {})",
                    path.display(),
                    self.dir.display()
                ));
                retry.push((n, path, original));
            } else {
                let _ = fs::remove_file(self.dir.join(format!("{n}.orig")));
            }
        }
        if let Some(e) = first_err {
            retry.reverse();
            self.files = retry;
            return Err(e);
        }
        let _ = fs::remove_dir_all(&self.dir);
        self.next = 0;
        Ok(())
    }
}

impl Drop for Patches {
    fn drop(&mut self) {
        let _ = self.restore();
        let _ = fs2::FileExt::unlock(&self.lock);
    }
}

fn restore_leftovers(dir: &Path) -> Result<()> {
    let Ok(entries) = fs::read_dir(dir) else { return Ok(()) };
    for e in entries.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "path") {
            let target = PathBuf::from(fs::read_to_string(&p)?);
            let orig = p.with_extension("orig");
            if orig.exists() {
                fs::copy(&orig, &target).with_context(|| format!("restoring {}", target.display()))?;
            } else {
                remove_if_present(&target).with_context(|| format!("removing {}", target.display()))?;
            }
            remove_if_present(&p)?;
            let _ = remove_if_present(&orig);
        }
    }
    let _ = fs::remove_dir_all(dir);
    Ok(())
}

// ------------------------------------------------------------------ blocks inside a function body

fn code_part(line: &str) -> &str {
    let line = line.split("//").next().unwrap_or(line);
    line.trim_end()
}

/// 0-based index of the line whose last code character is the { that opens the function's body.
/// The function is the header line nearest to hint (1-based) that is_header accepts.
pub fn body_line(text: &str, hint: u32, is_header: impl Fn(&str) -> bool) -> Option<usize> {
    let lines: Vec<&str> = text.lines().collect();
    let header =
        (0..lines.len()).filter(|&i| is_header(lines[i])).min_by_key(|&i| (i as i64 + 1 - hint as i64).abs())?;
    for (j, line) in lines.iter().enumerate().skip(header).take(40) {
        let code = code_part(line);
        if code.ends_with('{') {
            return Some(j);
        }
        if code.ends_with(';') || (j > header && code.ends_with('}')) {
            return None;
        }
    }
    None
}

/// Insert (or replace) the block for id right after the body's opening line, indented like the body.
pub fn insert_in_body(
    text: &str,
    comment: &str,
    id: &str,
    body: &str,
    find: impl Fn(&str) -> Option<usize>,
) -> Result<String> {
    let text = strip_in_body(text, comment, id);
    let Some(at) = find(&text) else {
        bail!("couldn't find where the function's body starts (its {{ must end a line)")
    };
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let indent_of = |l: &str| l.chars().take_while(|c| *c == ' ' || *c == '\t').collect::<String>();
    let open = indent_of(lines[at]);
    let next = lines[at + 1..].iter().find(|l| !l.trim().is_empty()).map(|l| indent_of(l)).unwrap_or_default();
    let indent = if next.len() > open.len() { next } else { format!("{open}    ") };
    let (begin, end) = backend::markers(comment, id);
    let mut block = format!("{indent}{begin}{nl}");
    for line in body.lines() {
        block.push_str(&format!("{indent}{line}{nl}"));
    }
    block.push_str(&format!("{indent}{end}{nl}"));
    let offset: usize = lines[..=at].iter().map(|l| l.len()).sum();
    let mut head = text[..offset].to_string();
    if !head.ends_with('\n') {
        head.push_str(nl);
    }
    Ok(format!("{head}{block}{}", &text[offset..]))
}

/// Remove the block for id; the rest comes back byte for byte.
pub fn strip_in_body(text: &str, comment: &str, id: &str) -> String {
    let (begin, end) = backend::markers(comment, id);
    let Some(b) = text.find(&begin) else { return text.to_string() };
    let Some(e) = text[b..].find(&end).map(|e| b + e + end.len()) else { return text.to_string() };
    let start = text[..b].rfind('\n').map(|p| p + 1).unwrap_or(0);
    let stop = text[e..].find('\n').map(|p| e + p + 1).unwrap_or(text.len());
    format!("{}{}", &text[..start], &text[stop..])
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn another_editor_cannot_restore_an_active_patch() {
        let root = std::env::temp_dir().join(format!("fa-patch-lock-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let file = root.join("original.txt");
        fs::write(&file, "original").unwrap();
        let ctx = Ctx::new(&root).unwrap();
        let mut patches = Patches::new(&ctx).unwrap();
        patches.write(&file, "temporary").unwrap();
        assert!(Patches::new(&ctx).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "temporary");
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        assert!(patches.restore().is_err());
        assert_eq!(fs::read(ctx.fast.join("backup/0.orig")).unwrap(), b"original");
        fs::remove_dir(&file).unwrap();
        patches.restore().unwrap();
        drop(patches);
        assert_eq!(fs::read_to_string(&file).unwrap(), "original");
        drop(Patches::new(&ctx).expect("reopen the project after the first editor releases its lock"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn body_blocks_come_out_byte_for_byte() {
        let header = |l: &str| l.contains("func lev(");
        for original in [
            "package main\n\nfunc lev(a, b string) int {\n\treturn 1\n}\n",
            "package main\r\n\r\nfunc lev(a, b string) int { // the distance\r\n\treturn 1\r\n}\r\n",
            "x\nfunc lev(a string,\n    b string) int\n{\n    return 1;\n}\n",
        ] {
            let find = |t: &str| body_line(t, 3, header);
            let patched = insert_in_body(original, "//", "main.lev", "if fast() {\n\treturn 2\n}", find).unwrap();
            assert!(patched.contains("// >>> fast-anything: main.lev >>>"));
            assert_eq!(
                insert_in_body(&patched, "//", "main.lev", "if fast() {\n\treturn 2\n}", find).unwrap(),
                patched
            );
            assert_eq!(strip_in_body(&patched, "//", "main.lev"), original);
        }
        assert!(body_line("abstract int lev(int a);\n", 1, |l| l.contains("lev(")).is_none());
    }
}

#[cfg(test)]
mod replay_exe_tests {}
