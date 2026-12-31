//! Waiting seen by the profilers of other languages. Their timers or samples say where the time is, the
//! source says which lines only wait. What no line timing shows is marked as inferred.

use fa_core::graph::Graph;
use serde_json::{Value, json};
use std::path::Path;

/// A function below this share of the run is not named.
const MIN_SHARE: f64 = 0.05;
/// Waiting that no function explains is reported only when it is this much of the run, and this long.
const MIN_RUN_SHARE: f64 = 0.2;
const MIN_RUN_SECONDS: f64 = 0.2;
/// The most functions named as candidates.
const MAX_CANDIDATES: usize = 5;

/// How a language writes a sleep and a lock, and where its comments begin.
struct Words {
    sleeps: &'static [&'static str],
    locks: &'static [&'static str],
    comment: &'static str,
}

fn words(file: &str) -> Option<Words> {
    let ext = Path::new(file).extension()?.to_str()?.to_ascii_lowercase();
    let w = |sleeps, locks, comment| Some(Words { sleeps, locks, comment });
    match ext.as_str() {
        "go" => w(&["time.Sleep("], &[".Lock()", ".RLock()"], "//"),
        "rs" => w(&["sleep("], &[".lock()"], "//"),
        "cs" => w(&["Thread.Sleep(", "Task.Delay("], &["lock (", "lock("], "//"),
        "java" | "kt" => w(&["Thread.sleep("], &["synchronized"], "//"),
        "ps1" | "psm1" => w(&["Start-Sleep", "Thread]::Sleep("], &[], "#"),
        "sh" | "bash" => w(&["sleep "], &[], "#"),
        "rb" => w(&["sleep ", "sleep("], &[".synchronize"], "#"),
        "php" => w(&["sleep(", "usleep("], &[], "//"),
        "c" | "cpp" | "cc" | "h" | "hpp" => {
            w(&["sleep(", "usleep(", "Sleep(", "sleep_for("], &[".lock()", "_lock("], "//")
        }
        "swift" => w(&["Thread.sleep(", "Task.sleep(", "sleep("], &[".lock()"], "//"),
        _ => None,
    }
}

/// The code of a line: without its strings and without its comment.
fn code(line: &str, comment: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut quote = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == '\\' && q != '\'' => {
                chars.next();
            }
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None => out.push(c),
        }
        // `$#` and `${#x}` are not comments in a shell.
        if quote.is_none() && out.ends_with(comment) && !out.ends_with("$#") && !out.ends_with("{#") {
            out.truncate(out.len() - comment.len());
            break;
        }
    }
    out
}

/// Whether `line` calls one of `names`, not merely a longer name that ends in one.
fn calls(line: &str, names: &[&str]) -> bool {
    names.iter().any(|name| {
        line.match_indices(name).any(|(at, _)| {
            !line[..at].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-')
                || !name.starts_with(|c: char| c.is_alphanumeric())
        })
    })
}

/// A function of the project with the lines of its body as code.
struct Body {
    file: String,
    name: String,
    line: u32,
    /// (line number, code)
    lines: Vec<(u32, String)>,
}

fn loop_word(statement: &str) -> Option<&'static str> {
    let first =
        statement.trim_start().trim_start_matches(['(', '{', ' ']).split(|c: char| !c.is_alphanumeric()).next()?;
    ["for", "foreach", "while", "until", "loop", "do"].into_iter().find(|w| w.eq_ignore_ascii_case(first))
}

/// Whether nothing is done in the body but waiting and counting the loop that waits.
fn only_waits(body: &Body, words: &Words) -> bool {
    let text: Vec<&str> = body.lines.iter().map(|(_, l)| l.as_str()).collect();
    let text = text.join("\n");
    // The signature ends at the first brace.
    let Some((_, inside)) = text.split_once('{') else { return false };
    let mut waited = false;
    for statement in inside.split([';', '\n', '{', '}']) {
        let s = statement.trim().trim_start_matches("do ").trim_matches(['(', ')', ' ']);
        if calls(&format!("{s} "), words.sleeps) {
            waited = true;
            // Only the sleep itself: a call around it or beside it is work.
            if s.matches('(').count() > 1 || s.contains(['=', '|', '&']) {
                return false;
            }
            continue;
        }
        let counter =
            s.ends_with("++") || s.ends_with("--") || s.contains("+=") || s.contains(" -lt ") || s.contains('<');
        let scaffold = s.is_empty()
            || loop_word(s).is_some()
            || ["done", "then", "fi", "return", "break", "continue", "else", "end"].contains(&s)
            || s.starts_with("local ")
            || s.starts_with("param")
            || s.starts_with('[')
            || ((counter || s.contains('=')) && !s.contains('(') && !s.contains("$("));
        if !scaffold {
            return false;
        }
    }
    waited
}

/// Whether the sleep on `at` sits in a loop that waits for a condition.
fn polls(body: &Body, at: u32) -> bool {
    let Some((_, header)) =
        body.lines.iter().rev().filter(|(n, _)| *n <= at).find_map(|(n, l)| loop_word(l).map(|_| (n, l)))
    else {
        return false;
    };
    let header = header.trim_start().trim_start_matches(['{', ' ']);
    let go_condition = body.file.ends_with(".go")
        && header.starts_with("for ")
        && !header.contains(';')
        && !header.contains("range")
        && header.trim_end_matches(['{', ' ']) != "for";
    let leaves =
        body.lines.iter().any(|(_, l)| l.split(|c: char| !c.is_alphanumeric()).any(|w| w == "break" || w == "return"));
    matches!(loop_word(header), Some("while" | "until" | "loop")) || go_condition || leaves
}

fn issue(
    kind: &str,
    id: String,
    title: String,
    targets: &[&Body],
    share: f64,
    locations: Vec<Value>,
    (seconds, certainty): (f64, &str),
) -> Value {
    let targets: Vec<Value> = targets.iter().map(|b| json!({"file": b.file, "name": b.name, "line": b.line})).collect();
    json!({"id": id, "kind": kind, "title": title, "targets": targets, "share": share.clamp(0.0, 1.0),
        "strategies": ["concurrency"], "portable": false, "locations": locations,
        "evidence": [{"label": "time waiting", "value": format!("{seconds:.3}s")}],
        "risk": "medium", "blockers": [], "certainty": certainty})
}

/// The functions of the project in the files the profile names.
fn bodies(base: &Path, graph: &Graph, rows: &[Value]) -> Vec<Body> {
    let mut out = Vec::new();
    for file in &graph.files {
        let Some(words) = words(&file.path) else { continue };
        if !rows.iter().any(|r| r["file"].as_str() == Some(&file.path)) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(base.join(&file.path)) else { continue };
        let source: Vec<&str> = text.lines().collect();
        for s in file.symbols.iter().filter(|s| s.is_callable()) {
            let lines = (s.line..=s.end_line)
                .filter_map(|n| source.get(n.checked_sub(1)? as usize).map(|l| (n, code(l, words.comment))))
                .collect();
            out.push(Body { file: file.path.clone(), name: s.name.clone(), line: s.line, lines });
        }
    }
    out
}

/// The row of the profile that stands for `body`.
fn row<'a>(rows: &'a [Value], body: &Body) -> Option<&'a Value> {
    let last = |name: &str| name.rsplit(['.', ':']).next().unwrap_or(name).to_owned();
    rows.iter().find(|r| {
        r["file"].as_str() == Some(&body.file)
            && r["name"].as_str().is_some_and(|n| last(n) == last(&body.name))
            && r["line"].as_u64().is_none_or(|n| n == 0 || body.lines.iter().any(|(l, _)| u64::from(*l) == n))
    })
}

/// The waiting findings of a profiled run. `wall` and `cpu` are of the plain run; `profiled` is the
/// time the shares of the rows are parts of.
pub(super) fn find(
    base: &Path,
    graph: &Graph,
    rows: &[Value],
    wall: f64,
    cpu: Option<f64>,
    profiled: f64,
) -> Vec<Value> {
    let bodies = bodies(base, graph, rows);
    let mut out = Vec::new();
    let mut candidates: Vec<(&Body, Vec<u32>)> = Vec::new();
    for body in &bodies {
        let Some(words) = words(&body.file) else { continue };
        let lines = |names: &[&str]| -> Vec<u32> {
            body.lines.iter().filter(|(_, l)| calls(&format!("{l} "), names)).map(|(n, _)| *n).collect()
        };
        let sleeps = lines(words.sleeps);
        let locks = lines(words.locks);
        if sleeps.is_empty() && locks.is_empty() {
            continue;
        }
        let row = row(rows, body);
        let share = row.map_or(0.0, |r| {
            r["share"].as_f64().unwrap_or_else(|| {
                let self_s = r["self"].as_f64().unwrap_or(0.0);
                if wall > 0.0 { self_s / wall } else { 0.0 }
            })
        });
        let timed: Vec<(u64, f64)> = row
            .and_then(|r| r["lines"].as_array())
            .into_iter()
            .flatten()
            .filter_map(|l| Some((l[0].as_u64()?, l[1].as_f64()?)))
            .collect();
        let on = |at: &[u32]| {
            timed.iter().filter(|(l, _)| at.iter().any(|a| u64::from(*a) == *l)).map(|(_, s)| s).sum::<f64>()
        };
        let held = |part: f64| part >= MIN_SHARE && part >= 0.5 * share;
        let (slept, locked) = (on(&sleeps), on(&locks));
        let found = if held(locked) {
            Some(("lock-wait", locked, locks[0], "measured"))
        } else if held(slept) {
            Some((if polls(body, sleeps[0]) { "polling" } else { "idle-wait" }, slept, sleeps[0], "measured"))
        } else if share >= MIN_SHARE && !sleeps.is_empty() && only_waits(body, &words) {
            Some((if polls(body, sleeps[0]) { "polling" } else { "idle-wait" }, share, sleeps[0], "inferred"))
        } else {
            None
        };
        if let Some((kind, share, at, certainty)) = found {
            let what = match kind {
                "lock-wait" => "waiting for a lock",
                "polling" => "sleeping in a loop that waits",
                _ => "asleep",
            };
            let title = format!("{} · {:.1}% of the run {what}", body.name, share.min(1.0) * 100.0);
            let note = match (kind, certainty) {
                ("lock-wait", _) => "waits here for the lock",
                (_, "measured") => "the time of this line is spent asleep",
                _ => "the function does nothing but this wait",
            };
            out.push(issue(
                kind,
                format!("{kind}:{}::{}", body.file, body.name),
                title,
                &[body],
                share,
                vec![json!({"file": body.file, "line": at, "end_line": at, "note": note})],
                (share * profiled, certainty),
            ));
        } else if !sleeps.is_empty() {
            candidates.push((body, sleeps));
        }
    }
    // A sampler of the processor sees nothing while the program sleeps: what the plain run spent off the
    // processor is waiting, and the functions with a wait in them are where it can come from.
    let waiting = cpu.map_or(0.0, |cpu| (wall - cpu).max(0.0));
    if out.is_empty() && !candidates.is_empty() && waiting >= MIN_RUN_SECONDS && waiting >= MIN_RUN_SHARE * wall {
        candidates.truncate(MAX_CANDIDATES);
        let share = waiting / wall;
        let names: Vec<String> = candidates.iter().map(|(b, _)| format!("`{}`", b.name)).collect();
        let locations = candidates
            .iter()
            .map(|(b, at)| {
                json!({"file": b.file, "line": at[0], "end_line": at[0],
                    "note": "contains a wait call (inferred from source, not timed)"})
            })
            .collect();
        let targets: Vec<&Body> = candidates.iter().map(|(b, _)| *b).collect();
        out.push(issue(
            "idle-wait",
            "idle-wait:run".to_owned(),
            format!(
                "{:.0}% of the run is waiting, not timed per function. May come from (inferred from source): {}",
                share * 100.0,
                names.join(", ")
            ),
            &targets,
            share,
            locations,
            (waiting, "inferred"),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use fa_core::Language;

    fn scan(file: &str, language: Language, source: &str, rows: Value, cpu: f64) -> Vec<(String, String, String)> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(file), source).unwrap();
        let graph = Graph { files: vec![fa_graph::index_file(file, source, language)] };
        find(dir.path(), &graph, rows.as_array().unwrap(), 1.0, Some(cpu), 1.0)
            .iter()
            .map(|i| {
                let text = |v: &Value| v.as_str().unwrap().to_owned();
                (text(&i["kind"]), text(&i["targets"][0]["name"]), text(&i["certainty"]))
            })
            .collect()
    }

    fn found(kind: &str, name: &str, certainty: &str) -> Vec<(String, String, String)> {
        vec![(kind.into(), name.into(), certainty.into())]
    }

    #[test]
    fn a_line_timed_asleep_is_measured() {
        let source = "fn pause() {\n    for _ in 0..10 {\n        sleep(Duration::from_millis(50));\n    }\n}\n";
        let rows = json!([{"file": "a.rs", "name": "pause", "line": 1, "share": 0.35, "lines": [[3, 0.35]]}]);
        assert_eq!(scan("a.rs", Language::Rust, source, rows, 0.5), found("idle-wait", "pause", "measured"));
    }

    #[test]
    fn functions_that_only_sleep_are_inferred_without_line_times() {
        for (file, language, source, name) in [
            ("a.sh", Language::Shell, "pause() { local i; for ((i=0;i<10;i++)); do sleep 0.05; done; }\n", "pause"),
            (
                "a.ps1",
                Language::PowerShell,
                "function Wait-Work { for ($i = 0; $i -lt 10; $i++) { Start-Sleep -Milliseconds 50 } }\n",
                "Wait-Work",
            ),
        ] {
            let rows = json!([{"file": file, "name": name, "line": 1, "share": 0.6}]);
            assert_eq!(scan(file, language, source, rows, 0.9), found("idle-wait", name, "inferred"), "{file}");
        }
    }

    #[test]
    fn a_function_that_also_works_stays_what_the_profile_says() {
        let source = "work() { local i; for ((i=0;i<10;i++)); do grep x file.txt; sleep 0.05; done; }\n";
        let rows = json!([{"file": "a.sh", "name": "work", "line": 1, "share": 0.6}]);
        assert!(scan("a.sh", Language::Shell, source, rows, 0.9).is_empty());
    }

    #[test]
    fn a_sleep_that_waits_for_something_is_polling() {
        let source = "package main\nfunc wait() {\n\tfor !ready() {\n\t\ttime.Sleep(time.Second)\n\t}\n}\n";
        let rows = json!([{"file": "a.go", "name": "wait", "line": 2, "share": 0.5, "lines": [[4, 0.5]]}]);
        assert_eq!(scan("a.go", Language::Go, source, rows, 0.1), found("polling", "wait", "measured"));
    }

    #[test]
    fn time_off_the_processor_is_put_to_the_run() {
        let source = "package main\nfunc busy() {}\nfunc pause() {\n\ttime.Sleep(time.Second)\n}\n";
        let rows = json!([{"file": "a.go", "name": "busy", "line": 2, "self": 0.4}]);
        assert_eq!(scan("a.go", Language::Go, source, rows.clone(), 0.4), found("idle-wait", "pause", "inferred"));
        // The processor was busy all along.
        assert!(scan("a.go", Language::Go, source, rows, 0.95).is_empty());
    }

    #[test]
    fn words_in_strings_and_comments_are_not_calls() {
        let source = "pause() { echo \"sleep 5\"; } # sleep 1\n";
        let rows = json!([{"file": "a.sh", "name": "pause", "line": 1, "share": 0.9}]);
        assert!(scan("a.sh", Language::Shell, source, rows, 0.0).is_empty());
    }
}
