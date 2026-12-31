//! Node.js backend (JavaScript and TypeScript): V8 CPU profile, call recording through a temporary
//! block appended to the module, a napi-rs crate, and a reversible shim that rebinds the function.

use crate::backend::Profile;
use crate::measurement::Ctx;
use crate::util::{combined, output, tail};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

const RUNNER: &str = include_str!("node/runner.mjs");
const STOP: &str = include_str!("node/stop.cjs");

pub fn is_node(program: &str) -> bool {
    Runtime::of(program).is_some()
}

/// The JavaScript runtime the app runs on. Bun and Deno run the same ports: they load Node-API
/// addons, and write the same .cpuprofile files as Node with --cpu-prof.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Runtime {
    Node,
    Bun,
    Deno,
}

impl Runtime {
    pub fn of(program: &str) -> Option<Runtime> {
        match crate::util::program_stem(program).as_str() {
            "node" | "nodejs" => Some(Runtime::Node),
            "bun" => Some(Runtime::Bun),
            "deno" => Some(Runtime::Deno),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Runtime::Node => "node",
            Runtime::Bun => "bun",
            Runtime::Deno => "deno",
        }
    }

    /// The app's own arguments: without the "run" of  bun run app.ts  or  deno run -A app.ts.
    fn app_args(self, args: &[String]) -> &[String] {
        match args.first() {
            Some(a) if a == "run" && self != Runtime::Node => &args[1..],
            _ => args,
        }
    }

    /// Arguments that run the app with fast-anything's options first.
    fn with(self, options: &[&str], args: &[String]) -> Vec<String> {
        let mut out: Vec<String> = if self == Runtime::Deno { vec!["run".into()] } else { vec![] };
        out.extend(options.iter().map(|o| o.to_string()));
        out.extend(self.app_args(args).iter().cloned());
        out
    }

    /// Arguments that run a script of fast-anything's (it needs files, env vars and the addon).
    fn script(self, script: &Path) -> Vec<String> {
        let mut out: Vec<String> = if self == Runtime::Deno { vec!["run".into(), "-A".into()] } else { vec![] };
        out.push(script.to_string_lossy().into_owned());
        out
    }
}

/// The runtime behind a resolved executable (node unless it's bun or deno).
fn runtime_of(exe: &str) -> Runtime {
    Runtime::of(exe).unwrap_or(Runtime::Node)
}

pub fn resolve(program: &str, root: &Path) -> Result<String> {
    let prog = if program.contains(['/', '\\']) { root.join(program) } else { PathBuf::from(program) };
    let runtime = Runtime::of(program).unwrap_or(Runtime::Node);
    let (args, minimum): (&[&str], u32) = match runtime {
        Runtime::Node => (&["-p", "process.execPath + '\\n' + process.versions.node"], 22),
        Runtime::Bun => (&["-p", "process.execPath + '\\n' + Bun.version"], 1),
        Runtime::Deno => (&["eval", "-p", "Deno.execPath() + '\\n' + Deno.version.deno"], 2),
    };
    let out = output(Command::new(&prog).args(args).current_dir(root), runtime.name())?;
    ensure!(out.status.success(), "{program} failed:\n{}", tail(&combined(&out), 5));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut lines = text.lines();
    let exe = lines.next().unwrap_or_default().trim().to_string();
    let major: u32 = lines.next().unwrap_or_default().split('.').next().and_then(|m| m.parse().ok()).unwrap_or(0);
    let label = match runtime {
        Runtime::Node => "Node.js",
        Runtime::Bun => "Bun",
        Runtime::Deno => "Deno",
    };
    ensure!(major >= minimum, "{label} {minimum} or newer is needed (found {major})");
    Ok(exe)
}

/// Options of the command that take their value as the next argument.
const VALUE_FLAGS: &[&str] =
    &["-r", "--require", "--import", "--loader", "--experimental-loader", "-C", "--conditions"];

/// The script in "node [flags] script.js args" (or "bun run ...", "deno run ...").
fn entry(args: &[String]) -> Option<&String> {
    let args = if args.first().is_some_and(|a| a == "run") { &args[1..] } else { args };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if VALUE_FLAGS.contains(&a.as_str()) {
            it.next();
        } else if !a.starts_with('-') {
            return Some(a);
        }
    }
    None
}

/// Runs a mode of runner.mjs. `flags` go to the runtime before the script.
fn runner(ctx: &Ctx, node: &str, mode: &str, flags: &[String], job: Value) -> Result<Output> {
    let script = ctx.fast.join("runner.mjs");
    fs::write(&script, RUNNER)?;
    let job_path = ctx.fast.join(format!("job-{mode}.json"));
    fs::write(&job_path, serde_json::to_vec_pretty(&job)?)?;
    let runtime = runtime_of(node);
    let out = output(
        Command::new(node)
            .args(flags)
            .args(runtime.script(&script))
            .arg(mode)
            .arg(&job_path)
            .current_dir(&ctx.root)
            .stdin(Stdio::null()),
        runtime.name(),
    )?;
    if !out.status.success() {
        bail!("the {} {mode} step failed ({}):\n{}", runtime.name(), out.status, tail(&combined(&out), 30));
    }
    Ok(out)
}

/// `duration`: end the app after that many seconds (servers and GUIs that run until closed).
pub fn profile(ctx: &Ctx, node: &str, args: &[String], duration: Option<f64>) -> Result<Profile> {
    let script = entry(args).context("name the script to run, e.g.  fast scan -- node app.js")?;
    let dir = ctx.fast.join("cpuprof");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    let runtime = runtime_of(node);
    let dir_text = dir.to_string_lossy().into_owned();
    let stop = ctx.fast.join("stop.cjs");
    let stop_text = stop.to_string_lossy().into_owned();
    let mut options = vec!["--cpu-prof", "--cpu-prof-interval", "250", "--cpu-prof-dir", &dir_text];
    let mut cmd = Command::new(node);
    if let Some(d) = duration {
        // the app ends itself (process.exit), so the profile is written as on a normal exit
        fs::write(&stop, STOP)?;
        options.extend([if runtime == Runtime::Node { "--require" } else { "--preload" }, &stop_text]);
        cmd.env("FAST_ANYTHING_STOP_AFTER_MS", ((d * 1000.0) as u64).to_string());
    }
    let (out, killed) = crate::util::output_for(
        cmd.args(runtime.with(&options, args)).current_dir(&ctx.root).stdin(Stdio::null()),
        runtime.name(),
        duration.map(|d| Duration::from_secs_f64(d + 15.0)),
        Duration::from_secs(10),
    )?;
    ensure!(!killed, "the app was still running 15s after --duration: does it call process.exit?");
    ensure!(out.status.success(), "the app failed ({}):\n{}", out.status, tail(&combined(&out), 30));
    let result = ctx.fast.join("profile.json");
    let job = json!({ "root": ctx.root, "dir": dir, "entry": ctx.root.join(script), "out": result });
    runner(ctx, node, "profile", &[], job)?;
    let profile: Profile = serde_json::from_str(&fs::read_to_string(&result)?).context("reading the profile")?;
    Ok(profile)
}

// ------------------------------------------------------------------ the napi-rs crate

// ------------------------------------------------------------------ the shim

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn file_urls_keep_literal_fragments() {
        assert_eq!(profile_url(Path::new("/a #b%20?.js")), "file:///a%20%23b%2520%3F.js");
    }

    fn profile_url(path: &Path) -> String {
        let s = path
            .to_string_lossy()
            .replace('\\', "/")
            .replace('%', "%25")
            .replace('#', "%23")
            .replace('?', "%3F")
            .replace(' ', "%20");
        if s.starts_with('/') { format!("file://{s}") } else { format!("file:///{s}") }
    }

    #[test]
    fn utf8_bom_node_file_is_profiled() {
        if !Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no node on PATH, skipping");
            return;
        }
        let cases = [
            (
                "func",
                b"\xef\xbb\xbfexport function crunch(n) {\r\n  let t = 0;\r\n  for (let i = 0; i < n; i++) t += (i * i) % 97;\r\n  return t;\r\n}\r\n"
                    .as_slice(),
            ),
            (
                "const",
                b"\xef\xbb\xbfexport const crunch = (n) => {\r\n  let t = 0;\r\n  for (let i = 0; i < n; i++) t += (i * i) % 97;\r\n  return t;\r\n};\r\n"
                    .as_slice(),
            ),
        ];
        let tmp = std::env::temp_dir();
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let base = tmp.join(format!("fa-node-bom-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        for (name, work_bytes) in cases {
            let dir = base.join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("work.mjs"), work_bytes).unwrap();
            fs::write(
                dir.join("app.mjs"),
                b"\xef\xbb\xbfimport { crunch } from './work.mjs';\r\nlet s = 0;\r\nfor (let r = 0; r < 200; r++) s += crunch(100000);\r\nconsole.log(s);\r\n",
            )
            .unwrap();
            let scanned = crate::testing::scan(&dir, vec!["node".into(), "app.mjs".into()], None).unwrap();
            let h =
                scanned.hotspots.iter().find(|h| h.name == "crunch").unwrap_or_else(|| {
                    panic!("{name}: BOM node file should appear in scan, got {:?}", scanned.hotspots)
                });
            assert!(h.portable(), "{name}: crunch should be portable, got {:?}", h.blockers);
            let _ = fs::remove_dir_all(&dir);
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn scan_blocks_a_function_taking_a_runtime_handle_as_a_typed_parameter() {
        if !Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no node on PATH, skipping");
            return;
        }
        let tmp = std::env::temp_dir();
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-node-opaque-param-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("work.ts"),
            "import type { Stats } from 'node:fs';\n\
             export function size(st: Stats, n: number): number {\n\
             \x20 let t = 0;\n\
             \x20 for (let i = 0; i < n; i++) t += (i * i) % 7;\n\
             \x20 return t + st.size * 0;\n\
             }\n\
             export function plain(n: number): number {\n\
             \x20 let t = 0;\n\
             \x20 for (let i = 0; i < n; i++) t += (i * i) % 7;\n\
             \x20 return t;\n\
             }\n",
        )
        .unwrap();
        fs::write(
            dir.join("app.ts"),
            "import { statSync } from 'node:fs';\n\
             import { size, plain } from './work.ts';\n\
             const st = statSync('.');\n\
             let total = 0;\n\
             for (let r = 0; r < 50; r++) total += size(st, 400000) + plain(400000);\n\
             console.log(total);\n",
        )
        .unwrap();
        let scanned = crate::testing::scan(&dir, vec!["node".into(), "app.ts".into()], None);
        let _ = fs::remove_dir_all(&dir);
        let scanned = scanned.unwrap();
        let find =
            |name: &str| scanned.hotspots.iter().find(|h| h.name == name).unwrap_or_else(|| panic!("missing {name}"));
        assert!(
            find("size").blockers.iter().any(|b| b.contains("takes Stats from node:fs")),
            "size should be blocked, got {:?}",
            find("size").blockers
        );
        assert!(find("plain").portable(), "plain should stay portable, got {:?}", find("plain").blockers);
    }

    #[test]
    fn scan_handles_regex_literals_and_division_ambiguity() {
        if !Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no node on PATH, skipping");
            return;
        }
        let tmp = std::env::temp_dir();
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-node-regex-lexer-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // Put regexes with quotes, character-class slashes, and return-regex above a single hot
        // function so V8 sampling reliably captures it even on fast CI runners.
        fs::write(
            dir.join("work.mjs"),
            "export function stripQuotes(s) {\n\
             \x20 return s.replace(/['\"]/g, \"\").replace(/[/']/g, \"-\");\n\
             }\n\n\
             export function hasQuote(s) {\n\
             \x20 return /'/.test(s);\n\
             }\n\n\
             export function afterRegex(n) {\n\
             \x20 let t = 0;\n\
             \x20 for (let i = 0; i < n; i++) t += (i * i) % 97;\n\
             \x20 return t;\n\
             }\n",
        )
        .unwrap();
        fs::write(
            dir.join("app.mjs"),
            "import { stripQuotes, hasQuote, afterRegex } from './work.mjs';\n\
             let s = stripQuotes(\"a/b'c\") + hasQuote(\"'\");\n\
             let total = 0;\n\
             for (let r = 0; r < 200; r++) total += afterRegex(100000);\n\
             console.log(s, total);\n",
        )
        .unwrap();
        let scanned = crate::testing::scan(&dir, vec!["node".into(), "app.mjs".into()], None);
        let _ = fs::remove_dir_all(&dir);
        let scanned = scanned.unwrap();
        let h = scanned.hotspots.iter().find(|h| h.name == "afterRegex").unwrap_or_else(|| {
            panic!("missing hotspot afterRegex; got {:?}", scanned.hotspots.iter().map(|h| &h.name).collect::<Vec<_>>())
        });
        assert!(h.portable(), "afterRegex should be portable, got blockers {:?}", h.blockers);
    }

    #[test]
    fn code_only_handles_regex_and_division_deterministically() {
        if !Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no node on PATH, skipping");
            return;
        }
        let tmp = std::env::temp_dir();
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-node-codeonly-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // Export codeOnly/describe from a temporary copy of runner.mjs to assert exact blanking on tricky tokens
        // (and verify linear time on adversarial unterminated-slash lines).
        let stripped = RUNNER.split("const [mode, jobPath]").next().unwrap();
        fs::write(dir.join("lib.mjs"), format!("{stripped}\nexport {{ codeOnly, describe }};\n")).unwrap();
        fs::write(
            dir.join("check.mjs"),
            r#"import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { codeOnly, describe } from "./lib.mjs";

const root = path.dirname(fileURLToPath(import.meta.url));

// Division preserved intact (two slashes on the same line pin every guard against regex misreads)
for (const line of [
  "const r = a / b / c;",
  "const r = (a + b) / 2 / arr[0];",
  "const r = arr[0] / 2 / 3;",
  "const r = obj.return / 2 / 3;",
  "const r = i++ / 2 / 3;",
  "const r = i-- / 2 / 3;",
  "const r = 10 / 2 / 3;",
  "const r = 1.5 / 2 / 3;",
  'const r = "10" / 2 / 3;',
  "const r = of / 2 / 3;",
  "const r = { a: 1 } / 2 / 3;",
  "return { a: 1 } / 2 / 3;",
  "const r = { a: () => { return 1; } } / 2 / 3;",
  "const r = π / 2 / 3;",
  "const r = 数量 / 2 / 3;",
  "const r = a! / console.log(1) / 2;",
  "const r = a!! / 2 / 3;",
]) {
  assert.equal(codeOnly(line), line.replace('"10"', '"  "'), `division misread: ${line}`);
}
assert.equal(codeOnly("const r = /a/ / 2 / 3;"), "const r = / / / 2 / 3;");

// Division followed by a quoted line comment (must not pair `/` with `//`)
for (const prefix of [
  "const x = y / 2",
  "const x = obj.return / 2",
  "const x = i++ / 2",
  "const x = of / 2",
  "const x = { a: 1 } / 2",
  "const x = π / 2",
  "const x = m.get('a')! / 2",
]) {
  const src = `${prefix}; // don't "break"\nconst z = 1;`;
  const res = codeOnly(src);
  assert.equal(res.length, src.length, `length drift for ${prefix}`);
  assert.ok(res.startsWith(`${prefix.replace("'a'", "' '")}; `), `prefix damaged: ${res}`);
  assert.ok(res.endsWith("\nconst z = 1;"), `next line swallowed for ${prefix}: ${res}`);
}

// Regex literals: start-of-file, quotes, char-class slashes, escapes, flags, keywords, blocks, prefix `!`
assert.equal(codeOnly("/'/.test(s);"), "/ /.test(s);");
assert.equal(codeOnly("/>/.test(s);"), "/ /.test(s);");
assert.equal(codeOnly("a < /'/.source.length;"), "a < / /.source.length;");
assert.equal(codeOnly("s.replace(/['\"]/g, \"\")"), "s.replace(/    /g, \"\")");
assert.equal(codeOnly("s.replace(/[/]/g, \"-\")"), "s.replace(/   /g, \" \")");
assert.equal(codeOnly("return /https?:\\/\\//.test(s);"), "return /           /.test(s);");
assert.equal(codeOnly("const t = `a / b / 'c'`;\nconst ok = 1;"), "const t = `           `;\nconst ok = 1;");

for (const [src, expected] of [
  ["return /'/.test(s);", "return / /.test(s);"],
  ["case /'/: break;", "case / /: break;"],
  ["throw /'/;", "throw / /;"],
  ["typeof /'/", "typeof / /"],
  ["void /'/", "void / /"],
  ["delete /'/", "delete / /"],
  ["new /'/", "new / /"],
  ["yield /'/", "yield / /"],
  ["await /'/", "await / /"],
  ["if (a) b(); else /'/.test(s);", "if (a) b(); else / /.test(s);"],
  ["do /'/.test(s); while (0);", "do / /.test(s); while (0);"],
  ["x in /'/", "x in / /"],
  ["function foo() {} /'/.test(s);", "function foo() {} / /.test(s);"],
  ["if (ok) { a(); } /'/.test(s);", "if (ok) { a(); } / /.test(s);"],
  ["const f = () => { return 1; } /'/.test(s);", "const f = () => { return 1; } / /.test(s);"],
  ["class C {} /'/.test(s);", "class C {} / /.test(s);"],
  ["class C extends ns.Base {} /'/.test(s);", "class C extends ns.Base {} / /.test(s);"],
  ["if (!/'/.test(s)) {}", "if (!/ /.test(s)) {}"],
  ["foo()\n!/'/.test(s);", "foo()\n!/ /.test(s);"],
  ["foo() /*\n*/ !/'/.test(s);", "foo()   \n   !/ /.test(s);"],
  ["a != /'/.source;", "a != / /.source;"],
  ["a !== /'/.source;", "a !== / /.source;"],
]) {
  assert.equal(codeOnly(src), expected, `regex misread: ${src}`);
}

// Unterminated `/` on a line never crosses LF, CRLF, or trailing backslash before newline
assert.equal(codeOnly("x = /a\nconst b = 1 / 2;"), "x = /a\nconst b = 1 / 2;");
assert.equal(codeOnly("x = /a\r\nconst b = 1 / 2;"), "x = /a\r\nconst b = 1 / 2;");
assert.equal(codeOnly("x = /a\\\nconst b = /'/;"), "x = /a\\\nconst b = / /;");

// Escaped quotes inside regex and comments don't leak into later functions
const modFile = path.join(root, "sample.mjs");
const sample = [
  "export function f1(s) { return s.replace(/['\"]/g, ''); }",
  "export function f2(s) { return s.replace(/[/]/g, '-'); }",
  "export function f3(s) { return /'/.test(s); }",
  "export function f4(a, b, c) { return a / b / c; }",
  "export function f5(y) { const x = y / 2; // don't break\n  return x; }",
  "export function f6(s) { const t = `a / b`; return t + s; }",
].join("\n") + "\n";
fs.writeFileSync(modFile, sample);
for (const [line0, name] of [[0, "f1"], [1, "f2"], [2, "f3"], [3, "f4"], [4, "f5"], [6, "f6"]]) {
  const info = describe(modFile, line0, name, null, root);
  assert.ok(info, `describe missed ${name}`);
  assert.deepEqual(info.blockers, [], `${name} had unexpected blockers: ${info.blockers}`);
}

// JSX closing tags (`</tag>`, `</>`) and self-closing tags (`/>`) must not be misread as regex
const jsxFile = path.join(root, "sample.jsx");
const jsxSample = [
  'export function ViewA() { return <span>Home</span><a href="/about">About</a>; }',
  "export function afterA(x) { return x + 1; }",
  "export function ViewB() { return <span>a</span><span>{console.log(1)}</span>; }",
  "export function ViewC(a) { return <div><span>a</span>{a && <span>b</span>}</div>; }",
  "export function ViewD() { return <Icon size={16} /><button onClick={() => console.log(1)}>ok</button>; }",
  "export function ViewFrag() { return <><span>a</span></>; }",
  "export function afterFrag(x) { return x + 2; }",
].join("\n") + "\n";
fs.writeFileSync(jsxFile, jsxSample);
for (const [line0, name] of [[1, "afterA"], [3, "ViewC"], [6, "afterFrag"]]) {
  const info = describe(jsxFile, line0, name, null, root);
  assert.ok(info, `describe missed JSX ${name}`);
  assert.deepEqual(info.blockers, [], `JSX ${name} had unexpected blockers: ${info.blockers}`);
}
for (const [line0, name] of [[2, "ViewB"], [4, "ViewD"]]) {
  const info = describe(jsxFile, line0, name, null, root);
  assert.ok(info, `describe missed JSX ${name}`);
  assert.ok(info.blockers.some((b) => b.includes("console")), `JSX ${name} lost console blocker: ${info.blockers}`);
}

// TypeScript postfix non-null assertion `!` before `/` must not swallow following functions or console I/O
const tsxFile = path.join(root, "sample.tsx");
const tsxSample = [
  "export function tsDiv(m) { const x = m.get('a')! / 2; // don't break",
  "  return x; }",
  "export function afterTs(x) { return x + 1; }",
  "export function tsConsole(a) { return a! / console.log(1) / 2; }",
].join("\n") + "\n";
fs.writeFileSync(tsxFile, tsxSample);
const afterTs = describe(tsxFile, 2, "afterTs", null, root);
assert.ok(afterTs, "describe missed afterTs");
assert.deepEqual(afterTs.blockers, [], `afterTs had unexpected blockers: ${afterTs.blockers}`);
const tsConsole = describe(tsxFile, 3, "tsConsole", null, root);
assert.ok(tsConsole, "describe missed tsConsole");
assert.ok(tsConsole.blockers.some((b) => b.includes("console")), `tsConsole lost console blocker: ${tsConsole.blockers}`);

// Adversarial inputs with unterminated slashes (odd repeat count prevents even-pairing false passes)
for (const worst of [
  "x = /a\n".repeat(5001) + "const ok = 1;",
  "x = /[".repeat(10000) + "\nconst ok = 1;",
]) {
  const res = codeOnly(worst);
  assert.equal(res, worst);
}
"#,
        )
        .unwrap();
        let out = Command::new("node").arg("check.mjs").current_dir(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", combined(&out));
    }

    #[test]
    fn numbers_match_to_their_size_or_their_arrays() {
        if !Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no node on PATH, skipping");
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-node-same-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let stripped = RUNNER.split("const [mode, jobPath]").next().unwrap();
        fs::write(dir.join("lib.mjs"), format!("{stripped}\nexport {{ same }};\n")).unwrap();
        fs::write(
            dir.join("check.mjs"),
            r#"import assert from "node:assert/strict";
import { same } from "./lib.mjs";

assert.ok(!same(4.2441e-19, 4.2441e-28));
assert.ok(!same(-0, 0) && !same(0, -0) && same(-0, -0) && same(0, 0));
assert.ok(same([1.0, 2.0, 5.551115123125783e-17], [1.0, 2.0, 0.0]));
assert.ok(same(new Float64Array([1, 5.551115123125783e-17]), new Float64Array([1, 0])));
assert.ok(!same({ a: 1, b: 5.551115123125783e-17 }, { a: 1, b: 0 }));
assert.ok(!same([1e10, 3], [1e10, 4]));
assert.ok(same(1.0, 1.0 + 5e-10) && !same(1.0, 1.0 + 2e-9));
assert.ok(same(NaN, NaN) && !same(NaN, 0) && same(Infinity, Infinity) && !same(Infinity, -Infinity));
assert.ok(!same([Number.MAX_VALUE, Infinity], [Number.MAX_VALUE, Number.MAX_VALUE]));
"#,
        )
        .unwrap();
        let out = Command::new("node").arg("check.mjs").current_dir(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", combined(&out));
    }

    #[test]
    fn results_must_be_the_same_kind_of_value() {
        if !Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no node on PATH, skipping");
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-node-same-kind-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let stripped = RUNNER.split("const [mode, jobPath]").next().unwrap();
        fs::write(dir.join("lib.mjs"), format!("{stripped}\nexport {{ same }};\n")).unwrap();
        fs::write(
            dir.join("check.mjs"),
            r#"import assert from "node:assert/strict";
import { same } from "./lib.mjs";

// a BigInt only matches a BigInt: a port returning a number would break `a + 1n` in the app
assert.ok(same(1n, 1n) && !same(1n, 2n));
for (const other of [1, "1", true, [], 1.5]) assert.ok(!same(1n, other) && !same(other, 1n));
assert.ok(!same(0n, []) && !same(0n, 0));
assert.ok(same(new BigInt64Array([1n, 2n]), new BigInt64Array([1n, 2n])) && !same(new BigInt64Array([1n]), new BigInt64Array([2n])));

// so does the kind of container
assert.ok(!same(new Float64Array([1, 2]), [1, 2]) && !same([1, 2], new Float64Array([1, 2])));
assert.ok(!same(new Int32Array([1]), new Uint8Array([1])) && same(new Int32Array([1]), new Int32Array([1])));
assert.ok(!same(new Set([1]), {}) && !same({}, new Set([1])) && !same(new Map([[1, 2]]), {}) && !same({}, new Map()));
assert.ok(!same(new Set(), new Map()) && !same([1, 2], { 0: 1, 1: 2 }) && !same({ 0: 1, 1: 2 }, [1, 2]));
assert.ok(same(new Set([1, 2]), new Set([2, 1])) && same(new Map([[1, 2]]), new Map([[1, 2]])));
assert.ok(same({ a: [1, { b: 2 }], c: null }, { a: [1, { b: 2 }], c: null }) && same(Object.create(null), {}));

// whole numbers in the exact range are exact, with no 1e-9 slack; above 2^53 every number is whole and has it
assert.ok(!same(4000000000, 4000000003) && !same(2 ** 40, 2 ** 40 + 1000) && !same(1e15, 1e15 + 1));
assert.ok(same(2 ** 60, 2 ** 60 + 256) && !same(2 ** 60, 2 ** 61));
assert.ok(same(1.0, 1.0 + 5e-10) && same(4e9, 4e9 + 4e-9) && !same(4e9, 4e9 + 1));
"#,
        )
        .unwrap();
        let out = Command::new("node").arg("check.mjs").current_dir(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", combined(&out));
    }

    #[test]
    fn describe_takes_the_whole_body_of_arrows_and_of_functions_with_object_return_types() {
        if !Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no node on PATH, skipping");
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-node-describe-body-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let stripped = RUNNER.split("const [mode, jobPath]").next().unwrap();
        fs::write(dir.join("lib.mjs"), format!("{stripped}\nexport {{ describe }};\n")).unwrap();
        fs::write(
            dir.join("check.mjs"),
            r#"import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { describe } from "./lib.mjs";

const root = process.cwd();
// CRLF, as on Windows
const lines = [
  "export const score = (xs) =>",
  "  xs.reduce((a, x) => a + Math.random() * x, 0);",
  "export const make = (a, b) => ({",
  "  a,",
  "  b: Date.now(),",
  "});",
  "export const stamp = (xs) => xs.reduce((a, x) => { a += x; return a + Date.now(); }, 0);",
  "export function stats(xs: number[]): { sum: number; n: number } {",
  "  console.log('hi');",
  "  return { sum: 0, n: xs.length };",
  "}",
  "export const typed = (x: number): { a: number } => ({ a: Math.random() * x });",
  "export const gen = (xs: number[]) => new Map<string, number>(xs.map((x) => [String(x), x] as [string, number]));",
  "export const tern = (x: number): number =>",
  "  x > 0",
  "    ? 1",
  "    : 2;",
  "export const noSemi = (x: number) => x + 1",
  "export const after = (x: number) => x * 2;",
  "export function listed(xs: Array<{ a: number }>): Array<{ b: number }> {",
  "  return xs.map((x) => ({ b: x.a }));",
  "}",
  "export function hot({ a, b }, n) {",
  "  return a + b + n;",
  "}",
  "export function hot2({ a: x, b }, n) {",
  "  return x + b + n;",
  "}",
  "export function hot3([a, b]: number[], { c }: { c: number }) {",
  "  return a + b + c;",
  "}",
];
const file = path.join(root, "work.ts");
fs.writeFileSync(file, lines.join("\r\n") + "\r\n");
const info = (name) => {
  const line0 = lines.findIndex((l) => l.startsWith("export function " + name + "(") || l.startsWith("export const " + name + " ="));
  const hs = describe(file, line0, name, null, root);
  assert.ok(hs, name + " wasn't described");
  return hs;
};
const has = (hs, what) => hs.blockers.some((b) => b.includes(what));

// an arrow whose body takes several lines is all there: its blockers are found and its source is whole
const score = info("score");
assert.ok(has(score, "Math.random"), `${score.blockers}`);
assert.ok(score.source.includes("xs.reduce") && score.source.endsWith("0);"), score.source);
assert.equal(score.end_line, 2);
const make = info("make");
assert.ok(has(make, "Date.now"), `${make.blockers}`);
assert.equal(make.end_line, 6);
assert.ok(make.source.endsWith("});"), make.source);
// a `;` inside a block in the body doesn't end it
const stamp = info("stamp");
assert.ok(has(stamp, "Date.now") && stamp.source.endsWith("}, 0);"), `${stamp.blockers} ${stamp.source}`);
// nor does the comma in type arguments, nor a ternary's `:`
assert.ok(info("gen").source.endsWith("]));"), info("gen").source);
const tern = info("tern");
assert.ok(tern.source.endsWith("2;") && tern.end_line === 17, `${tern.end_line} ${tern.source}`);
// no `;`: the expression ends with its line, and the next function isn't part of it
const noSemi = info("noSemi");
assert.ok(noSemi.source.endsWith("x + 1") && noSemi.end_line === 18, `${noSemi.end_line} ${noSemi.source}`);

// an object type as the return type isn't the body
const stats = info("stats");
assert.ok(has(stats, "console"), `${stats.blockers}`);
assert.ok(stats.source.includes("n: xs.length") && stats.source.endsWith("}") && stats.end_line === 11, stats.source);
assert.ok(has(info("typed"), "Math.random"), `${info("typed").blockers}`);
const listed = info("listed");
assert.deepEqual(listed.blockers, []);
assert.ok(listed.source.includes("xs.map") && listed.end_line === 22, listed.source);

// destructured parameters keep their whole pattern as the name, annotation apart
const names = (name) => info(name).params.map((p) => [p.name, p.annotation]);
assert.deepEqual(names("hot"), [["{ a, b }", null], ["n", null]]);
assert.deepEqual(names("hot2"), [["{ a: x, b }", null], ["n", null]]);
assert.deepEqual(names("hot3"), [["[a, b]", "number[]"], ["{ c }", "{ c: number }"]]);
"#,
        )
        .unwrap();
        let out = Command::new("node").arg("check.mjs").current_dir(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", combined(&out));
    }

    #[test]
    fn bun_and_deno_get_their_own_command_lines() {
        let args = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        assert_eq!(Runtime::of("/usr/local/bin/bun"), Some(Runtime::Bun));
        assert_eq!(Runtime::of("C:\\deno\\deno.exe"), Some(Runtime::Deno));
        assert!(is_node("bun") && is_node("deno") && !is_node("python"));
        assert_eq!(Runtime::Node.with(&["--require", "r.cjs"], &args("app.js x")), args("--require r.cjs app.js x"));
        assert_eq!(Runtime::Bun.with(&["--preload", "r.cjs"], &args("run app.ts")), args("--preload r.cjs app.ts"));
        assert_eq!(Runtime::Deno.with(&["--cpu-prof"], &args("run -A app.ts x")), args("run --cpu-prof -A app.ts x"));
        assert_eq!(Runtime::Deno.with(&["--cpu-prof"], &args("app.ts")), args("run --cpu-prof app.ts"));
        assert_eq!(Runtime::Deno.script(Path::new("runner.mjs")), args("run -A runner.mjs"));
        assert_eq!(entry(&args("run -A --allow-ffi app.ts data.txt")).map(String::as_str), Some("app.ts"));
        assert_eq!(entry(&args("run app.ts")).map(String::as_str), Some("app.ts"));
    }

    #[test]
    fn duration_ends_an_app_that_runs_until_closed() {
        if !Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no node on PATH, skipping");
            return;
        }
        let tmp = std::env::temp_dir();
        // macOS's temp folder is behind a symlink; the profile has the real paths
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-node-duration-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // a server's shape: work on a timer, forever
        let app = "function work(n) {\n  let s = 0;\n  for (let i = 0; i < n; i++) s += i * i;\n  return s;\n}\nsetInterval(() => work(3e6), 5);\n";
        fs::write(dir.join("app.js"), app).unwrap();
        let ctx = Ctx::new(&dir).unwrap();
        let started = std::time::Instant::now();
        let p = profile(&ctx, "node", &["app.js".into()], Some(1.5));
        let took = started.elapsed().as_secs_f64();
        let _ = fs::remove_dir_all(&dir);
        let p = p.unwrap();
        assert!(p.functions.iter().any(|f| f.name == "work"), "{:?}", p.functions);
        assert!(took < 12.0, "{took}");
    }

    /// Calls reached through an import: `readFileSync` after `import { readFileSync } from "node:fs"`,
    /// `cp.spawnSync` after `const cp = require("child_process")`. Each case says what scan must block,
    /// and what it must leave alone (pure members, shadowed names, the app's own modules, comments).
    const IMPORT_CASES: &[(&str, &str, &str, &[&str])] = &[
        (
            "named",
            "import { readFileSync } from \"node:fs\";\nexport function f(p) {\n  return readFileSync(p, \"utf8\").length;\n}\n",
            "f",
            &["does I/O: fs.readFileSync"],
        ),
        (
            "alias",
            "import { execSync as run } from \"child_process\";\nexport function f(x) {\n  run(\"true\");\n  return x;\n}\n",
            "f",
            &["does I/O: child_process.execSync"],
        ),
        (
            "namespace",
            "import * as files from \"node:fs\";\nexport function f(p) {\n  return files.statSync(p).size;\n}\n",
            "f",
            &["does I/O: fs.statSync"],
        ),
        (
            "default",
            "import disk from \"fs\";\nexport function f(p, x) {\n  disk.writeFileSync(p, String(x));\n  return x;\n}\n",
            "f",
            &["does I/O: fs.writeFileSync"],
        ),
        (
            "promises member",
            "import { promises as fsp } from \"fs\";\nexport function f(p) {\n  return fsp.stat(p);\n}\n",
            "f",
            &["does I/O: fs.promises"],
        ),
        (
            "fs/promises",
            "import { readFile } from \"node:fs/promises\";\nexport function f(p) {\n  return readFile(p);\n}\n",
            "f",
            &["does I/O: fs.readFile"],
        ),
        (
            "multi-line",
            "import {\n  readFileSync,\n  statSync,\n} from \"node:fs\";\nexport function f(p) {\n  return statSync(p).size;\n}\n",
            "f",
            &["does I/O: fs.statSync"],
        ),
        (
            "random",
            "import { randomInt } from \"node:crypto\";\nexport function f(x) {\n  return x + randomInt(10);\n}\n",
            "f",
            &["not deterministic: crypto.randomInt"],
        ),
        (
            "perf alias",
            "import { performance as perf } from \"node:perf_hooks\";\nexport function f(x) {\n  return x + perf.now();\n}\n",
            "f",
            &["not deterministic: perf_hooks.performance"],
        ),
        (
            "process member",
            "import { env } from \"node:process\";\nexport function f(x) {\n  return env.HOME ?? x;\n}\n",
            "f",
            &["does I/O: process.env"],
        ),
        (
            "require destructure",
            "const { readFileSync: rd } = require(\"fs\");\nfunction f(p) {\n  return rd(p).length;\n}\nmodule.exports = { f };\n",
            "f",
            &["does I/O: fs.readFileSync"],
        ),
        (
            "require module",
            "const cp = require(\"node:child_process\");\nfunction f(x) {\n  cp.spawnSync(\"true\");\n  return x;\n}\nmodule.exports = { f };\n",
            "f",
            &["does I/O: child_process.spawnSync"],
        ),
        (
            "require member",
            "const fsp = require(\"fs\").promises;\nfunction f(p) {\n  return fsp.readFile(p);\n}\nmodule.exports = { f };\n",
            "f",
            &["does I/O: fs.promises"],
        ),
        (
            "fs as fs, once",
            "import fs from \"node:fs\";\nexport function f(p) {\n  return fs.readFileSync(p).length;\n}\n",
            "f",
            &["does I/O: fs"],
        ),
        (
            "hash pure",
            "import { createHash } from \"node:crypto\";\nexport function f(s) {\n  return createHash(\"sha1\").update(s).digest(\"hex\");\n}\n",
            "f",
            &[],
        ),
        (
            "path pure",
            "import { join } from \"node:path\";\nexport function f(a, b) {\n  return join(a, b);\n}\n",
            "f",
            &[],
        ),
        (
            "fs.constants pure",
            "import { constants } from \"node:fs\";\nexport function f(x) {\n  return constants.F_OK + x;\n}\n",
            "f",
            &[],
        ),
        (
            "net.isIP pure",
            "import * as net from \"node:net\";\nexport function f(s) {\n  return net.isIP(s) === 4;\n}\n",
            "f",
            &[],
        ),
        (
            "param shadow",
            "import { env } from \"node:process\";\nexport function f(env) {\n  return env.k;\n}\n",
            "f",
            &[],
        ),
        (
            "local shadow",
            "import { readFileSync } from \"fs\";\nexport function f(x) {\n  const readFileSync = (v) => v + 1;\n  return readFileSync(x);\n}\n",
            "f",
            &[],
        ),
        (
            "arrow param shadow",
            "import * as os from \"node:os\";\nexport function f(items) {\n  return items.map((os) => os.name);\n}\n",
            "f",
            &[],
        ),
        (
            "object key",
            "import { env } from \"node:process\";\nexport function f(x) {\n  return { env: x };\n}\n",
            "f",
            &[],
        ),
        (
            "commented import",
            "/*\nimport { statSync } from \"fs\";\n*/\nfunction statSync(x) {\n  return { size: x };\n}\nexport function f(x) {\n  return statSync(x).size;\n}\n",
            "f",
            &[],
        ),
        ("own module", "import { load } from \"./io.mjs\";\nexport function f(x) {\n  return load(x);\n}\n", "f", &[]),
        (
            "other function",
            "import { readFileSync } from \"fs\";\nexport function load(p) {\n  return readFileSync(p);\n}\nexport function f(x) {\n  return x * 2;\n}\n",
            "f",
            &[],
        ),
        (
            "type import",
            "import type { Stats } from \"node:fs\";\nexport function f(s: Stats): number {\n  return s.size;\n}\n",
            "f",
            &[],
        ),
        // a name taken over in one place still counts everywhere else
        (
            "arrow shadow, used outside it",
            "import * as os from \"node:os\";\nexport function f(items) {\n  const host = os.hostname();\n  return items.map((os) => os.name).concat(host);\n}\n",
            "f",
            &["does I/O: os.hostname"],
        ),
        (
            "used in a default",
            "import { readFileSync } from \"node:fs\";\nexport function f(p, fallback = readFileSync(\"/x\", \"utf8\")) {\n  return readFileSync(p, \"utf8\") || fallback;\n}\n",
            "f",
            &["does I/O: fs.readFileSync"],
        ),
        (
            "used in an arrow's default",
            "import { env } from \"node:process\";\nexport function f(xs) {\n  return xs.map((x = env.DEFAULT) => x);\n}\n",
            "f",
            &["does I/O: process.env"],
        ),
        (
            "destructured key",
            "import { env } from \"node:process\";\nexport function f(cfg) {\n  const { env: mode } = cfg;\n  return mode + env.HOME;\n}\n",
            "f",
            &["does I/O: process.env"],
        ),
        (
            "computed key",
            "import { env } from \"node:process\";\nexport function f(cfg) {\n  const { [env.KEY]: val } = cfg;\n  return val;\n}\n",
            "f",
            &["does I/O: process.env"],
        ),
        (
            "parameter pattern key",
            "import { env } from \"node:process\";\nexport function f({ env: mode }) {\n  return mode + env.HOME;\n}\n",
            "f",
            &["does I/O: process.env"],
        ),
        (
            "for-of pattern",
            "import { env } from \"node:process\";\nexport function f(items, t) {\n  for (const { a } of items) t[env.HOME] = a;\n  return t;\n}\n",
            "f",
            &["does I/O: process.env"],
        ),
        // import forms
        (
            "comment in an import",
            "import {\n  // sync read\n  readFileSync,\n} from \"node:fs\";\nexport function f(p) {\n  return readFileSync(p, \"utf8\").length;\n}\n",
            "f",
            &["does I/O: fs.readFileSync"],
        ),
        (
            "require, comment inside",
            "const {\n  readFileSync, // reads\n  statSync,\n} = require(\"node:fs\");\nfunction f(p) {\n  return statSync(p).size;\n}\nmodule.exports = { f };\n",
            "f",
            &["does I/O: fs.statSync"],
        ),
        (
            "require, defaults",
            "const { fn = () => 1, readFileSync } = require(\"node:fs\");\nfunction f(p) {\n  return readFileSync(p).length;\n}\nmodule.exports = { f };\n",
            "f",
            &["does I/O: fs.readFileSync"],
        ),
        (
            "require, nested",
            "const { promises: { readFile } } = require(\"node:fs\");\nfunction f(p) {\n  return readFile(p);\n}\nmodule.exports = { f };\n",
            "f",
            &["does I/O: fs.promises"],
        ),
        (
            "require, .default",
            "const { randomBytes } = require(\"node:crypto\").default;\nfunction f() {\n  return randomBytes(16).toString(\"hex\");\n}\nmodule.exports = { f };\n",
            "f",
            &["not deterministic: crypto.randomBytes"],
        ),
        (
            "require, .default pure",
            "const { isIP } = require(\"node:net\").default;\nfunction f(s) {\n  return isIP(s);\n}\nmodule.exports = { f };\n",
            "f",
            &[],
        ),
        (
            "require in a function keeps the top one",
            "const { readFileSync: run } = require(\"node:fs\");\nfunction helper() {\n  const run = require(\"node:path\").join;\n  return run(\"a\", \"b\");\n}\nfunction f(p) {\n  return run(p, \"utf8\").length;\n}\nmodule.exports = { helper, f };\n",
            "f",
            &["does I/O: fs.readFileSync"],
        ),
        (
            "require in a function stays there",
            "const env = { scale: 2 };\nfunction readHome() {\n  const { env } = require(\"node:process\");\n  return env.HOME;\n}\nfunction f(x) {\n  return x * env.scale;\n}\nmodule.exports = { readHome, f };\n",
            "f",
            &[],
        ),
        (
            "compact import",
            "import{readFileSync}from\"node:fs\";\nexport function f(p) {\n  return readFileSync(p).length;\n}\n",
            "f",
            &["does I/O: fs.readFileSync"],
        ),
        (
            "type: import = require",
            "import cp = require(\"node:child_process\");\nexport function f(x: number): number {\n  cp.spawnSync(\"true\");\n  return x;\n}\n",
            "f",
            &["does I/O: child_process.spawnSync"],
        ),
        (
            "top-level alias",
            "import fs from \"node:fs\";\nconst { readFileSync } = fs;\nexport function f(p) {\n  return readFileSync(p).length;\n}\n",
            "f",
            &["does I/O: fs.readFileSync"],
        ),
        (
            "member named type",
            "import { type as osType } from \"node:os\";\nexport function f() {\n  return osType();\n}\n",
            "f",
            &["does I/O: os.type"],
        ),
        // modules and members
        (
            "console",
            "import { log } from \"node:console\";\nexport function f(x) {\n  log(x);\n  return x * 2;\n}\n",
            "f",
            &["does I/O: console.log"],
        ),
        (
            "pseudoRandomBytes",
            "import { pseudoRandomBytes } from \"node:crypto\";\nexport function f() {\n  return pseudoRandomBytes(16).toString(\"hex\");\n}\n",
            "f",
            &["not deterministic: crypto.pseudoRandomBytes"],
        ),
        (
            "crypto destructured",
            "import * as c from \"node:crypto\";\nexport function f() {\n  const { randomUUID } = c;\n  return randomUUID();\n}\n",
            "f",
            &["not deterministic: crypto"],
        ),
        // names that aren't the import
        (
            "method shorthand",
            "import { env } from \"node:process\";\nexport function f(x) {\n  return { env(v) { return v + 1; } }.env(x);\n}\n",
            "f",
            &[],
        ),
        (
            "function expression param",
            "import * as os from \"node:os\";\nexport function f(items) {\n  return items.map(function (os) {\n    return os.name;\n  });\n}\n",
            "f",
            &[],
        ),
        (
            "nested function param",
            "import { env } from \"node:process\";\nexport function f() {\n  function getK(env) {\n    return env.k;\n  }\n  return getK({ k: 1 });\n}\n",
            "f",
            &[],
        ),
        (
            "second declarator",
            "import { readFileSync } from \"node:fs\";\nexport function f(x) {\n  const a = 1, readFileSync = (v) => v + 1;\n  return readFileSync(x) + a;\n}\n",
            "f",
            &[],
        ),
        (
            "type: optional key",
            "import { env } from \"node:process\";\nexport function f(x: string): string {\n  const cfg: { env?: string } = { env: x };\n  return cfg.env;\n}\n",
            "f",
            &[],
        ),
        // scopes that end where JavaScript ends them
        (
            "for-of loop variable",
            "import { env } from \"node:process\";\nexport function f(items) {\n  for (const env of items) {\n    if (env.stop) break;\n  }\n  return env.HOME;\n}\n",
            "f",
            &["does I/O: process.env"],
        ),
        (
            "var in a nested function",
            "import { env } from \"node:process\";\nexport function f() {\n  function helper() {\n    var env = { HOME: \"x\" };\n    return env.HOME;\n  }\n  return env.HOME + helper();\n}\n",
            "f",
            &["does I/O: process.env"],
        ),
        (
            "var in an arrow",
            "import { env } from \"node:process\";\nexport function f(items) {\n  const xs = items.map((x) => { var env = x; return env; });\n  return env.HOME + xs;\n}\n",
            "f",
            &["does I/O: process.env"],
        ),
        (
            "named function expression",
            "import { readFileSync } from \"node:fs\";\nexport function f(p) {\n  const g = function readFileSync(x) { return x; };\n  return readFileSync(p).length + g(1);\n}\n",
            "f",
            &["does I/O: fs.readFileSync"],
        ),
        (
            "arrow without semicolons",
            "import * as os from \"node:os\";\nexport function f() {\n  const getName = (os) => os.name\n  return os.hostname() + getName({ name: 1 })\n}\n",
            "f",
            &["does I/O: os.hostname"],
        ),
        (
            "arrow in a ternary",
            "import * as os from \"node:os\";\nexport function f(x) {\n  return x ? (os) => os.name : os.hostname();\n}\n",
            "f",
            &["does I/O: os.hostname"],
        ),
        (
            "arrow with a ternary body",
            "import * as os from \"node:os\";\nexport function f(items, c) {\n  return items.map((os) => (c ? os.a : os.b));\n}\n",
            "f",
            &[],
        ),
        (
            "call in a ternary",
            "import { readFileSync } from \"node:fs\";\nexport function f(cond, p) {\n  return cond ? JSON.parse(readFileSync(p, \"utf8\")) : { empty: true };\n}\n",
            "f",
            &["does I/O: fs.readFileSync"],
        ),
        (
            "type: function type annotation",
            "import { env } from \"node:process\";\nexport function f(): number {\n  const fn: (env: string) => number = () => env.HOME.length;\n  return fn(\"a\");\n}\n",
            "f",
            &["does I/O: process.env"],
        ),
        (
            "type: arrow return type",
            "import * as os from \"node:os\";\nexport function f(items: Array<{ name: string }>): string[] {\n  return items.map((os): string => os.name);\n}\n",
            "f",
            &[],
        ),
        (
            "type: generic nested function",
            "import { env } from \"node:process\";\nexport function f(): number {\n  function id<T>(env: T): T {\n    return env;\n  }\n  return id(1);\n}\n",
            "f",
            &[],
        ),
        (
            "type: key after a semicolon",
            "import { env } from \"node:process\";\nexport function f(x: string): string {\n  const cfg: { a: number; env?: string } = { a: 1, env: x };\n  return cfg.env ?? \"\";\n}\n",
            "f",
            &[],
        ),
        (
            "type: import type{",
            "import type{ Stats } from \"node:fs\";\nexport function f(x: unknown): boolean {\n  const s = x as Stats;\n  return s.size > 0;\n}\n",
            "f",
            &[],
        ),
        (
            "comparison before a binding",
            "import { env } from \"node:process\";\nexport function f(x) {\n  const ok = x < 10, env = { k: x };\n  return env.k + ok;\n}\n",
            "f",
            &[],
        ),
        (
            "declaration over two lines",
            "import { readFileSync } from \"node:fs\";\nexport function f(x) {\n  const a = x +\n    1, readFileSync = (v) => v;\n  return readFileSync(a);\n}\n",
            "f",
            &[],
        ),
        (
            "property on the next line",
            "import { exec } from \"node:child_process\";\nexport function f(re, s) {\n  return re\n    .exec(s);\n}\n",
            "f",
            &[],
        ),
        (
            "import in a template string",
            "const doc = `\nimport { readFileSync } from \"fs\";\n`;\nfunction readFileSync(x) {\n  return x;\n}\nexport function f(x) {\n  return readFileSync(x) + doc;\n}\n",
            "f",
            &[],
        ),
        // more import forms
        (
            "require, no semicolons",
            "const { a } = getConfig()\nconst { readFileSync } = require(\"node:fs\")\nfunction f(p) {\n  return readFileSync(p, \"utf8\").length\n}\nfunction getConfig() {\n  return { a: 1 }\n}\nmodule.exports = { f, a }\n",
            "f",
            &["does I/O: fs.readFileSync"],
        ),
        (
            "require, rest",
            "const { createHash, ...rest } = require(\"node:crypto\");\nfunction f() {\n  return rest.randomInt(10);\n}\nmodule.exports = { f, createHash };\n",
            "f",
            &["not deterministic: crypto.randomInt"],
        ),
        (
            "require, after a regex with a brace",
            "const OPEN = /\\{/;\nconst { readFileSync } = require(\"node:fs\");\nfunction f(p) {\n  return readFileSync(p, \"utf8\").length + OPEN.source.length;\n}\nmodule.exports = { f };\n",
            "f",
            &["does I/O: fs.readFileSync"],
        ),
        (
            "require, .default.member pure",
            "const isIP = require(\"node:net\").default.isIP;\nfunction f(s) {\n  return isIP(s) === 4;\n}\nmodule.exports = { f };\n",
            "f",
            &[],
        ),
        (
            "chained alias",
            "import fs from \"node:fs\";\nconst read = fs.promises.readFile;\nexport function f(p) {\n  return read(p);\n}\n",
            "f",
            &["does I/O: fs.promises"],
        ),
        (
            "exported alias",
            "import fs from \"node:fs\";\nexport const { readFileSync } = fs;\nexport function f(p) {\n  return readFileSync(p).length;\n}\n",
            "f",
            &["does I/O: fs.readFileSync"],
        ),
        (
            "type: as const without semicolons",
            "import { writeFileSync } from \"node:fs\";\nexport function f(p: string) {\n  const opts = { encoding: \"utf8\" } as const\n  writeFileSync(p, \"hi\", opts)\n  return 1\n}\n",
            "f",
            &["does I/O: fs.writeFileSync"],
        ),
        (
            "type: a function type's parameter",
            "import { env } from \"node:process\";\nexport function f(): number {\n  const fn: (env: string) => number = (s) => s.length;\n  return fn(\"a\");\n}\n",
            "f",
            &[],
        ),
        (
            "param named document and window",
            "export function f(document, window) {\n  return document.length + window;\n}\n",
            "f",
            &[],
        ),
        (
            "local const named window and fs",
            "export function f(xs) {\n  const window = 4, fs = 44100;\n  return xs.length + window + fs;\n}\n",
            "f",
            &[],
        ),
        (
            "property access named process and fetch",
            "export function f(row) {\n  return row.process + row.fetch + row.document;\n}\n",
            "f",
            &[],
        ),
        (
            "object key named document and window",
            "export function f(x) {\n  return { document: x, window: x + 1 };\n}\n",
            "f",
            &[],
        ),
        (
            "method shorthand named fetch and process",
            "export function f(x) {\n  return { fetch(v) { return v + 1; }, process(v) { return v * 2; } }.fetch(x);\n}\n",
            "f",
            &[],
        ),
        (
            "crypto.createHash through default crypto import",
            "import crypto from \"node:crypto\";\nexport function f(s) {\n  return crypto.createHash(\"sha256\").update(s).digest(\"hex\");\n}\n",
            "f",
            &[],
        ),
        (
            "crypto.randomUUID through default crypto import still blocks",
            "import crypto from \"node:crypto\";\nexport function f() {\n  return crypto.randomUUID();\n}\n",
            "f",
            &["not deterministic: crypto.randomUUID"],
        ),
        (
            "global crypto.getRandomValues still blocks",
            "export function f(buf) {\n  return crypto.getRandomValues(buf);\n}\n",
            "f",
            &["not deterministic: crypto.getRandomValues"],
        ),
        (
            "fs.constants through default fs import is pure",
            "import fs from \"node:fs\";\nexport function f(mode) {\n  return (mode & fs.constants.R_OK) !== 0;\n}\n",
            "f",
            &[],
        ),
        (
            "globalThis.fetch still blocks",
            "export function f(url) {\n  return globalThis.fetch(url);\n}\n",
            "f",
            &["does I/O: fetch"],
        ),
        (
            "shadowed in nested arrow, real global outside still blocks",
            "export function f(xs) {\n  const a = xs.map((window) => window + 1);\n  return a.length + process.pid;\n}\n",
            "f",
            &["does I/O: process"],
        ),
        ("param named Date shadows new Date", "export function f(Date) {\n  return new Date(1);\n}\n", "f", &[]),
        ("property import does not block", "export function f(obj) {\n  return obj.import(1);\n}\n", "f", &[]),
        (
            "method shorthand named import does not block",
            "export function f(x) {\n  return { import(v) { return v + 1; } }.import(x);\n}\n",
            "f",
            &[],
        ),
        (
            "dollar-prefixed $import is not dynamic import",
            "export function f(p) {\n  return $import(p);\n}\n",
            "f",
            &[],
        ),
        (
            "real dynamic import still blocks",
            "export function f(p) {\n  return import(p);\n}\n",
            "f",
            &["does I/O: import("],
        ),
        (
            "spread of process.env still blocks",
            "export function f() {\n  return { ...process.env };\n}\n",
            "f",
            &["does I/O: process"],
        ),
        (
            "spread of crypto.getRandomValues still blocks",
            "export function f(a) {\n  return [...crypto.getRandomValues(a)];\n}\n",
            "f",
            &["not deterministic: crypto.getRandomValues"],
        ),
        (
            "spread of fs.readdirSync still blocks",
            "import fs from \"node:fs\";\nexport function f() {\n  return [...fs.readdirSync(\".\")];\n}\n",
            "f",
            &["does I/O: fs"],
        ),
        (
            "spread of imported env still blocks",
            "import { env } from \"node:process\";\nexport function f() {\n  return { ...env };\n}\n",
            "f",
            &["does I/O: process.env"],
        ),
        (
            "optional chain globalThis?.fetch still blocks",
            "export function f(url) {\n  return globalThis?.fetch(url);\n}\n",
            "f",
            &["does I/O: fetch"],
        ),
        (
            "optional chain global?.process still blocks",
            "export function f() {\n  return global?.process.pid;\n}\n",
            "f",
            &["does I/O: process"],
        ),
        (
            "optional chain globalThis?.crypto.randomUUID still blocks",
            "export function f() {\n  return globalThis?.crypto.randomUUID();\n}\n",
            "f",
            &["not deterministic: crypto.randomUUID"],
        ),
        (
            "globalThis.fetch bypasses param named fetch",
            "export function f(fetch, url) {\n  return globalThis.fetch(url) + fetch;\n}\n",
            "f",
            &["does I/O: fetch"],
        ),
        (
            "globalThis.fetch bypasses local const named fetch",
            "export function f(url) {\n  const fetch = 1;\n  return globalThis.fetch(url) + fetch;\n}\n",
            "f",
            &["does I/O: fetch"],
        ),
        (
            "globalThis.fetch bypasses pure import aliased as fetch",
            "import { join as fetch } from \"node:path\";\nexport function f(url) {\n  return globalThis.fetch(url);\n}\n",
            "f",
            &["does I/O: fetch"],
        ),
        (
            "globalThis.crypto.randomUUID bypasses param named crypto",
            "export function f(crypto) {\n  return globalThis.crypto.randomUUID();\n}\n",
            "f",
            &["not deterministic: crypto.randomUUID"],
        ),
        (
            "multiline property x.globalThis.fetch is not global",
            "export function f(x) {\n  return x.\n    globalThis.fetch(1);\n}\n",
            "f",
            &[],
        ),
        (
            "pure module imported as fs is not I/O",
            "import fs from \"node:path\";\nexport function f(a, b) {\n  return fs.join(a, b);\n}\n",
            "f",
            &[],
        ),
        (
            "node:crypto imported as fs reports crypto.randomUUID",
            "import fs from \"node:crypto\";\nexport function f() {\n  return fs.randomUUID();\n}\n",
            "f",
            &["not deterministic: crypto.randomUUID"],
        ),
        (
            "non-builtin package imported as crypto is not nondet",
            "import crypto from \"my-pure-lib\";\nexport function f(x) {\n  return crypto.sign(x);\n}\n",
            "f",
            &[],
        ),
        (
            "ASI after obj.const does not shadow next-line fetch",
            "export function f(obj, url) {\n  const a = obj.const\n  fetch(url)\n  return a\n}\n",
            "f",
            &["does I/O: fetch"],
        ),
        (
            "mixed fs.constants and fs.readFileSync still blocks",
            "import fs from \"node:fs\";\nexport function f(p) {\n  return fs.constants.R_OK + fs.readFileSync(p).length;\n}\n",
            "f",
            &["does I/O: fs"],
        ),
        (
            "mixed crypto.createHash and crypto.randomUUID still blocks",
            "import crypto from \"node:crypto\";\nexport function f(s) {\n  return crypto.createHash(\"sha256\").update(s).digest(\"hex\") + crypto.randomUUID();\n}\n",
            "f",
            &["not deterministic: crypto.randomUUID"],
        ),
    ];

    #[test]
    fn scan_sees_io_reached_through_an_import() {
        if !Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no node on PATH, skipping");
            return;
        }
        // the profile step describes the 40 hottest functions: 30 cases a run
        for (chunk, cases) in IMPORT_CASES.chunks(30).enumerate() {
            let dir = std::env::temp_dir().join(format!("fa-node-imports-{}-{chunk}", std::process::id()));
            let prof = dir.join("cpuprof");
            fs::create_dir_all(&prof).unwrap();
            // a made-up profile with one sample in each case's function
            let root = json!({ "functionName": "(root)", "url": "", "lineNumber": -1, "columnNumber": -1 });
            let mut nodes = vec![json!({ "id": 1, "callFrame": root, "children": [] })];
            for (i, (name, src, func, _)) in cases.iter().enumerate() {
                let ext = if name.starts_with("require") {
                    "cjs"
                } else if name.starts_with("type") {
                    "ts"
                } else {
                    "mjs"
                };
                let file = dir.join(format!("case{i}.{ext}"));
                fs::write(&file, src).unwrap();
                let line = src.lines().position(|l| l.contains(&format!("function {func}("))).unwrap();
                let url = profile_url(&file);
                let frame = json!({ "functionName": func, "url": url, "lineNumber": line, "columnNumber": 0 });
                nodes.push(json!({ "id": i + 2, "callFrame": frame, "children": [] }));
            }
            let ids: Vec<usize> = (2..cases.len() + 2).collect();
            nodes[0]["children"] = json!(ids);
            let deltas = vec![1000; ids.len()];
            let profile =
                json!({ "nodes": nodes, "startTime": 0, "endTime": 1_000_000, "samples": ids, "timeDeltas": deltas });
            fs::write(prof.join("a.cpuprofile"), profile.to_string()).unwrap();
            fs::write(dir.join("runner.mjs"), RUNNER).unwrap();
            let result = dir.join("profile.json");
            let job = json!({ "root": dir, "dir": prof, "entry": dir.join("main.mjs"), "out": result });
            fs::write(dir.join("job.json"), job.to_string()).unwrap();
            let out =
                Command::new("node").args(["runner.mjs", "profile", "job.json"]).current_dir(&dir).output().unwrap();
            let result = fs::read_to_string(&result).unwrap_or_default();
            let _ = fs::remove_dir_all(&dir);
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            let result: Value = serde_json::from_str(&result).unwrap();
            let functions = result["functions"].as_array().unwrap();
            for (i, (name, _, _, expected)) in cases.iter().enumerate() {
                let prefix = format!("case{i}.");
                let f = functions
                    .iter()
                    .find(|f| f["file"].as_str().is_some_and(|p| p.starts_with(&prefix)))
                    .unwrap_or_else(|| panic!("{name}: not described"));
                let got: Vec<&str> = f["blockers"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|b| b.starts_with("does I/O") || b.starts_with("not deterministic"))
                    .collect();
                assert_eq!(got, *expected, "{name}");
            }
        }
    }

    #[test]
    fn finds_the_script() {
        let args: Vec<String> =
            ["--require", "x.cjs", "--no-warnings", "app.mjs", "data.txt"].map(String::from).to_vec();
        assert_eq!(entry(&args).map(String::as_str), Some("app.mjs"));
        assert!(is_node("node") && is_node("/usr/bin/node") && is_node("C:\\nodejs\\node.exe") && !is_node("python"));
    }

    #[test]
    fn shadowed_io_names_and_pure_crypto_are_portable_in_scan() {
        if !Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no node on PATH, skipping");
            return;
        }
        let tmp = std::env::temp_dir();
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-node-io-shadow-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("work.mjs"),
            "import crypto from \"node:crypto\";\n\
             import fs from \"node:fs\";\n\n\
             export function scoreDoc(document, window, row) {\n\
               let total = 0;\n\
               for (let i = 0; i < 4000; i++) {\n\
                 total += (document.length + window + row.process + (i & fs.constants.R_OK)) % 97;\n\
               }\n\
               return crypto.createHash(\"sha256\").update(String(total)).digest(\"hex\");\n\
             }\n",
        )
        .unwrap();
        fs::write(
            dir.join("app.mjs"),
            "import { scoreDoc } from \"./work.mjs\";\n\
             let acc = 0;\n\
             for (let r = 0; r < 1500; r++) acc += scoreDoc(\"hello\", 8, { process: 3 }).length;\n\
             console.log(acc);\n",
        )
        .unwrap();
        let scanned = crate::testing::scan(&dir, vec!["node".into(), "app.mjs".into()], None);
        let _ = fs::remove_dir_all(&dir);
        let scanned = scanned.unwrap();
        let h = scanned
            .hotspots
            .iter()
            .find(|h| h.name == "scoreDoc")
            .unwrap_or_else(|| panic!("missing hotspot scoreDoc; got {:?}", scanned.hotspots));
        assert!(h.portable() && h.blockers.is_empty(), "scoreDoc should be portable, got {:?}", h.blockers);
    }

    #[test]
    fn profile_warns_when_most_samples_land_outside_named_project_functions() {
        if !Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no node on PATH, skipping");
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-node-low-attr-{}", std::process::id()));
        let prof = dir.join("cpuprof");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&prof).unwrap();
        let app_file = dir.join("app.mjs");
        fs::write(&app_file, "export function work(x) {\n  return x + 1;\n}\n").unwrap();
        let pkg_file = dir.join("node_modules/fast-glob/index.js");
        fs::create_dir_all(pkg_file.parent().unwrap()).unwrap();
        fs::write(&pkg_file, "module.exports = {};\n").unwrap();

        let app_url = profile_url(&app_file);
        let pkg_url = profile_url(&pkg_file);
        let nodes = json!([
            { "id": 1, "callFrame": { "functionName": "(root)", "url": "", "lineNumber": -1, "columnNumber": -1 }, "children": [2, 3, 4, 5] },
            { "id": 2, "callFrame": { "functionName": "work", "url": app_url, "lineNumber": 0, "columnNumber": 0 }, "children": [] },
            { "id": 3, "callFrame": { "functionName": "compile", "url": "node:vm", "lineNumber": 10, "columnNumber": 0 }, "children": [] },
            { "id": 4, "callFrame": { "functionName": "scan", "url": pkg_url, "lineNumber": 0, "columnNumber": 0 }, "children": [] },
            { "id": 5, "callFrame": { "functionName": "", "url": app_url, "lineNumber": 0, "columnNumber": 0 }, "children": [] }
        ]);
        // 200ms in app.mjs:work (20%), 500ms in node:vm (50%), 200ms in fast-glob (20%), 100ms in top-level anonymous (10%)
        let low_prof = json!({
            "nodes": nodes,
            "startTime": 0,
            "endTime": 1_000_000,
            "samples": [2, 3, 4, 5],
            "timeDeltas": [200_000, 500_000, 200_000, 100_000]
        });
        fs::write(prof.join("low.cpuprofile"), low_prof.to_string()).unwrap();
        fs::write(dir.join("runner.mjs"), RUNNER).unwrap();
        let result = dir.join("profile.json");
        let job = json!({ "root": dir, "dir": prof, "entry": app_file, "out": result });
        fs::write(dir.join("job.json"), job.to_string()).unwrap();
        let out = Command::new("node").args(["runner.mjs", "profile", "job.json"]).current_dir(&dir).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let parsed: Value = serde_json::from_str(&fs::read_to_string(&result).unwrap()).unwrap();
        let notes = parsed["notes"].as_array().unwrap();
        assert_eq!(notes.len(), 1, "expected low-attribution note, got {notes:?}");
        let note = notes[0].as_str().unwrap();
        assert!(
            note.starts_with("only 20.0% of the run is in your own named functions; the rest went to node:vm 50%")
                && note.contains("fast-glob 20%")
                && note.contains("top-level / anonymous code 10%"),
            "unexpected note: {note}"
        );

        // When >= 50% of the run lands in named project functions, no low-attribution warning is emitted.
        let high_prof = json!({
            "nodes": nodes,
            "startTime": 0,
            "endTime": 1_000_000,
            "samples": [2, 3],
            "timeDeltas": [800_000, 200_000]
        });
        fs::remove_file(prof.join("low.cpuprofile")).unwrap();
        fs::write(prof.join("high.cpuprofile"), high_prof.to_string()).unwrap();
        let out = Command::new("node").args(["runner.mjs", "profile", "job.json"]).current_dir(&dir).output().unwrap();
        let parsed: Value = serde_json::from_str(&fs::read_to_string(&result).unwrap()).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(parsed["notes"].as_array().unwrap().is_empty(), "expected no note when attribution is high");
    }
}
