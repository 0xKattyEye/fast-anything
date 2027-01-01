//! Bash: its own trace of every command, turned into time per function and line, and what lines
//! waited for.

use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

/// Code outside any function, named as other languages name it.
const TOP: &str = "<module>";

/// Words that start no program.
const BUILTINS: &str = ". : [ [[ (( { } ! alias bg bind break builtin caller case cd command compgen complete compopt \
    continue coproc declare dirs disown do done echo elif else enable esac eval exec exit export false fc fg fi for \
    function getopts hash help history if jobs kill let local logout mapfile popd printf pushd pwd read readarray \
    readonly return select set shift shopt source suspend test then time times trap true type typeset ulimit umask \
    unalias unset until wait while";

/// Programs that mostly work on what another program of their pipeline gives them.
const FILTERS: [&str; 12] = ["cat", "grep", "sed", "awk", "head", "tail", "wc", "sort", "uniq", "tr", "cut", "tee"];

/// The most that writing a line of the trace is taken to cost, in seconds.
const MOST_TRACED: f64 = 0.0002;

/// One traced command.
struct Event<'a> {
    at: f64,
    pid: &'a str,
    /// The last background job the shell had started.
    job: &'a str,
    /// How deep in substitutions it runs.
    depth: usize,
    file: &'a str,
    /// The functions it runs in, innermost first, each with the line it stands at.
    frames: Vec<(&'a str, u32)>,
    command: &'a str,
}

fn parse(line: &str) -> Option<Event<'_>> {
    // Bash repeats the first mark for each level of substitution.
    let rest = line.trim_start_matches('+');
    let mut parts = rest.splitn(10, '\t').skip(1);
    (parts.next()? == "fa").then_some(())?;
    let at = parts.next()?.replace(',', ".").parse().ok()?;
    let (pid, job, file) = (parts.next()?, parts.next()?, parts.next()?);
    let mut number: u32 = parts.next()?.parse().ok()?;
    let mut names: Vec<&str> = parts.next()?.split_whitespace().collect();
    let mut callers = parts.next()?.split_whitespace();
    // The outermost frame is the script itself.
    if names.last() == Some(&"main") {
        names.pop();
    }
    names.push(TOP);
    let mut frames = Vec::new();
    for name in names {
        // What a sourced file does outside functions counts for the line that sourced it.
        if name != "source" {
            frames.push((name, number));
        }
        number = callers.next().and_then(|line| line.parse().ok()).unwrap_or(number);
    }
    Some(Event { at, pid, job, depth: line.len() - rest.len(), file, frames, command: parts.next()? })
}

/// The words of a command as Bash wrote it in the trace, without their quotes.
fn words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let (mut word, mut quote, mut any) = (String::new(), None, false);
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => word.push(c),
            (None, '\'' | '"') => (quote, any) = (Some(c), true),
            (None, '\\') => word.extend(chars.next()),
            (None, c) if c.is_whitespace() => {
                if any || !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
                any = false;
            }
            (None, c) => word.push(c),
        }
    }
    if any || !word.is_empty() {
        words.push(word);
    }
    words
}

/// What a command waits for, if it does: the kind, the program it started and what it asked for.
struct Asked {
    /// As `waits` names it in the answer.
    kind: &'static str,
    program: String,
    what: Option<String>,
    distinct: Vec<String>,
}

fn asked(command: &str, functions: &HashSet<&str>, root: &Path) -> Option<Asked> {
    let words = words(command);
    let mut words = &words[..];
    while matches!(words.first().map(String::as_str), Some("command" | "exec" | "time" | "builtin")) {
        words = &words[1..];
    }
    let (first, args) = words.split_first()?;
    let assigns = first.split_once('=').is_some_and(|(name, _)| {
        name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || "_[]+".contains(c))
    });
    let program = first.rsplit(['/', '\\']).next().unwrap_or(first).trim_end_matches(".exe").to_owned();
    let mut distinct = vec![args.join("\u{1f}")];
    let kind = match program.as_str() {
        "sleep" => "sleep",
        "wait" => "join",
        _ if assigns || functions.contains(first.as_str()) || BUILTINS.split_whitespace().any(|b| b == first) => {
            return None;
        }
        "flock" => "lock",
        "curl" | "wget" | "ssh" | "nc" => "net",
        "psql" | "mysql" | "sqlite3" => "query",
        name => {
            // The first word of grep, sed and awk that is no option is what to look for.
            let skip = usize::from(matches!(name, "grep" | "sed" | "awk"));
            let files: Vec<String> = args
                .iter()
                .filter(|arg| !arg.starts_with('-'))
                .skip(skip)
                .filter(|arg| root.join(within(arg, root)).is_file())
                .cloned()
                .collect();
            if matches!(name, "cat" | "grep" | "sed" | "awk" | "head" | "tail" | "wc") && !files.is_empty() {
                distinct = files;
                "read"
            } else {
                "process"
            }
        }
    };
    let what = (kind == "process").then(|| program.clone());
    Some(Asked { kind, program, what, distinct })
}

/// One command, or the commands of one pipeline: they run together, so one of them gets the time.
struct Step<'a> {
    at: f64,
    event: Event<'a>,
    asked: Option<Asked>,
}

/// How much a command of a pipeline says about what the pipeline waits for.
fn weight(asked: Option<&Asked>) -> u8 {
    match asked {
        None => 0,
        Some(a) if FILTERS.contains(&a.program.as_str()) => 1,
        Some(_) => 2,
    }
}

#[derive(Default)]
struct Function {
    file: String,
    line: u32,
    own: f64,
    total: f64,
    lines: BTreeMap<u32, f64>,
}

#[derive(Default)]
struct Waited {
    /// From when to when it was waited for, each time.
    spans: Vec<(f64, f64)>,
    distinct: HashSet<String>,
}

/// The time that spans cover, where they overlap counted once.
fn covered(mut spans: Vec<(f64, f64)>) -> f64 {
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (mut seconds, mut until) = (0.0, f64::MIN);
    for (from, to) in spans {
        seconds += (to - from.max(until)).max(0.0);
        until = until.max(to);
    }
    seconds
}

/// What writing one line of the trace takes: the time of the quickest commands, which do next to
/// nothing. A loop of small steps would look many times slower than it is beside a program.
fn traced(events: &[Event]) -> f64 {
    let mut steps: Vec<f64> = events.windows(2).map(|pair| (pair[1].at - pair[0].at).max(0.0)).collect();
    if steps.len() < 200 {
        return 0.0;
    }
    steps.sort_by(f64::total_cmp);
    steps[steps.len() / 10].min(MOST_TRACED)
}

/// The trace is one line a command: the time it started and where. The time to the next command of
/// the script is the command's, its own for the innermost function and part of all the others. A
/// background job runs beside the script, so its commands are timed against each other.
pub(super) fn rows(trace: &str, root: &Path) -> Value {
    let events: Vec<Event> = trace.lines().filter_map(parse).collect();
    let cost = traced(&events);
    let wall = match (events.first(), events.last()) {
        (Some(a), Some(b)) => (b.at - a.at - cost * (events.len() - 1) as f64).max(1e-9),
        _ => 1.0,
    };
    let script = events.first().map(|e| within(e.file, root)).unwrap_or_default();
    let jobs: HashSet<&str> = events.iter().map(|e| e.job).filter(|job| !job.is_empty()).collect();
    let functions_seen: HashSet<&str> = events.iter().flat_map(|e| e.frames.iter().map(|f| f.0)).collect();

    // The commands of the script in order, and those of each background job.
    let mut lanes: BTreeMap<&str, Vec<Step>> = BTreeMap::new();
    let mut seen_pids = HashSet::new();
    // The pid and depth of the last command, if it was the first its process ran.
    let mut fresh: Option<(&str, usize)> = None;
    for event in events {
        let lane = if jobs.contains(event.pid) { event.pid } else { "" };
        let new = seen_pids.insert(event.pid);
        let asked = asked(event.command, &functions_seen, root);
        let steps = lanes.entry(lane).or_default();
        // Processes of one pipeline are all new, on one line and equally deep.
        let joins = lane.is_empty()
            && new
            && fresh.is_some_and(|(pid, depth)| pid != event.pid && depth == event.depth)
            && steps.last().is_some_and(|s| s.event.file == event.file && s.event.frames == event.frames);
        if lane.is_empty() {
            fresh = new.then_some((event.pid, event.depth));
        }
        match steps.last_mut() {
            Some(step) if joins => {
                if weight(asked.as_ref()) > weight(step.asked.as_ref()) {
                    (step.event, step.asked) = (event, asked);
                }
            }
            _ => steps.push(Step { at: event.at, event, asked }),
        }
    }

    let mut functions: BTreeMap<&str, Function> = BTreeMap::new();
    let mut waits: HashMap<(&str, String, &str, u32, Option<String>), Waited> = HashMap::new();
    for (job, steps) in lanes {
        let ends: Vec<f64> = steps.iter().skip(1).map(|s| s.at).collect();
        // The last command has no known end: the mark of the exit gives the one before it its end.
        for (step, end) in steps.into_iter().zip(ends) {
            let Step { at, event, asked } = step;
            let spent = (end - at - cost).max(0.0);
            let (name, line) = event.frames[0];
            let file = if name == TOP { script.clone() } else { within(event.file, root) };
            let mut seen = HashSet::new();
            for (depth, (frame, line)) in event.frames.iter().enumerate() {
                // A job's own commands are no time of the script outside its functions.
                if !seen.insert(*frame) || (!job.is_empty() && *frame == TOP) {
                    continue;
                }
                let row = functions.entry(frame).or_default();
                row.total += spent;
                *row.lines.entry(*line).or_default() += spent;
                if depth == 0 {
                    row.own += spent;
                    row.file.clone_from(&file);
                    if row.line == 0 || *line < row.line {
                        row.line = *line;
                    }
                }
            }
            if let Some(asked) = asked.filter(|_| root.join(&file).is_file()) {
                let waited = waits.entry((asked.kind, file, name, line, asked.what)).or_default();
                waited.spans.push((at, end.max(at)));
                waited.distinct.extend(asked.distinct);
            }
        }
    }

    let rows: Vec<Value> = functions
        .into_iter()
        .filter(|(_, f)| !f.file.is_empty() && f.line > 0)
        .map(|(name, f)| {
            let total = f.total.min(wall);
            json!({"file":f.file,"name":name,"line":f.line,"self":f.own.min(wall),"total":total,
                "share":(f.own / wall).min(1.0),"lines":super::hottest(&f.lines, total, wall)})
        })
        .collect();
    let mut waits: Vec<(f64, Value)> = waits
        .into_iter()
        .map(|((kind, file, name, line, what), waited)| {
            let count = waited.spans.len();
            let seconds = covered(waited.spans).min(wall);
            let mut wait = json!({"kind":kind,"file":file,"name":name,"line":line,"seconds":seconds,
                "count":count,"distinct":waited.distinct.len()});
            if let Some(what) = what {
                wait["what"] = what.into();
            }
            (seconds, wait)
        })
        .collect();
    waits.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.to_string().cmp(&b.1.to_string())));
    let waits: Vec<Value> = waits.into_iter().map(|(_, wait)| wait).collect();
    json!({ "functions": rows, "waits": waits })
}

/// The file Bash named, as a path from `root`. Bash keeps a path as the script wrote it, and Git
/// Bash writes `C:\work` as `/c/work` or `/tmp/work`, so an absolute one is matched from the
/// project's own folder name on.
fn within(file: &str, root: &Path) -> String {
    let file = file.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for part in file.split('/') {
        match part {
            "." => {}
            ".." if parts.last().is_some_and(|p| *p != "..") => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    let plain = parts.join("/");
    if !plain.starts_with('/') && plain.as_bytes().get(1) != Some(&b':') {
        return plain;
    }
    let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    (0..parts.len())
        .rev()
        .filter(|&at| parts[at].eq_ignore_ascii_case(&name))
        .map(|at| parts[at + 1..].join("/"))
        .find(|rest| !rest.is_empty() && root.join(rest).is_file())
        .unwrap_or(plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A trace line: time, process, background job, line, functions, call lines, command.
    fn event(at: f64, pid: u32, job: &str, line: u32, stack: &str, callers: &str, command: &str) -> String {
        format!("+\tfa\t{at}\t{pid}\t{job}\ta.sh\t{line}\t{stack}\t{callers}\t{command}\n")
    }

    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.sh"), "").unwrap();
        std::fs::write(dir.path().join("rates.txt"), "").unwrap();
        dir
    }

    fn wait<'a>(out: &'a Value, kind: &str) -> &'a Value {
        out["waits"].as_array().unwrap().iter().find(|w| w["kind"] == kind).unwrap_or_else(|| panic!("{out}"))
    }

    fn near(value: &Value, want: f64) -> bool {
        (value.as_f64().unwrap() - want).abs() < 1e-6
    }

    #[test]
    fn a_trace_becomes_time_per_function_and_line() {
        let dir = project();
        let trace = [
            event(10.0, 1, "", 9, "", "0", "common 1"),
            event(10.1, 1, "", 3, "common main", "9 0", "sleep 0.8"),
            event(10.9, 1, "", 4, "common main", "9 0", "x=1"),
            event(11.0, 1, "", 10, "", "0", ": fa_end"),
        ]
        .concat();
        let out = rows(&trace, dir.path());
        let rows = out["functions"].as_array().unwrap();
        let row = |name: &str| rows.iter().find(|r| r["name"] == name).unwrap();
        assert_eq!((row("common")["line"].as_u64(), row("<module>")["line"].as_u64()), (Some(3), Some(9)));
        assert!(near(&row("common")["self"], 0.9) && near(&row("<module>")["total"], 1.0), "{out}");
        assert_eq!(row("common")["lines"][0][0], 3);
        // The call stands for what the function did.
        assert_eq!(row("<module>")["lines"][0][0], 9);
        assert!(near(&row("<module>")["lines"][0][1], 1.0), "{out}");
        let sleep = wait(&out, "sleep");
        assert_eq!((&sleep["name"], &sleep["line"], &sleep["count"]), (&json!("common"), &json!(3), &json!(1)));
        assert!(near(&sleep["seconds"], 0.8));
    }

    #[test]
    fn the_cost_of_the_trace_is_not_the_cost_of_a_loop() {
        let dir = project();
        let mut trace = String::new();
        // A thousand turns of two quick steps and a slower one, then a program of a tenth of a second.
        for turn in 0..1000 {
            let at = f64::from(turn) * 0.0005;
            for (after, line, command) in [(0.0, 3, "(( i < n ))"), (0.0001, 3, "(( i++ ))"), (0.0002, 4, "t=1")] {
                trace += &event(at + after, 1, "", line, "slow main", "9 0", command);
            }
        }
        trace += &event(0.5, 1, "", 10, "", "0", "git status");
        trace += &event(0.6, 1, "", 11, "", "0", ": fa_end");
        let out = rows(&trace, dir.path());
        let slow = out["functions"].as_array().unwrap().iter().find(|r| r["name"] == "slow").unwrap();
        assert_eq!(slow["lines"][0][0], 4, "{out}");
        assert!((slow["self"].as_f64().unwrap() - 0.2).abs() < 0.001, "{out}");
        assert!((slow["share"].as_f64().unwrap() - 0.667).abs() < 0.01, "{out}");
    }

    #[test]
    fn a_pipeline_waits_once_for_its_program_and_reads_count_their_files() {
        let dir = project();
        let trace = [
            event(1.0, 1, "", 5, "", "0", "n=1"),
            event(1.1, 2, "", 6, "", "0", "wc -c"),
            event(1.2, 3, "", 6, "", "0", "git --version"),
            event(1.5, 1, "", 7, "", "0", "echo"),
            event(1.6, 4, "", 8, "", "0", "grep -c k1= rates.txt"),
            event(1.7, 5, "", 9, "", "0", "x=2"),
            event(1.8, 6, "", 8, "", "0", "grep -c k2= rates.txt"),
            event(1.9, 1, "", 10, "", "0", ": fa_end"),
        ]
        .concat();
        let out = rows(&trace, dir.path());
        let process = wait(&out, "process");
        assert_eq!((&process["what"], &process["count"]), (&json!("git"), &json!(1)));
        assert!(near(&process["seconds"], 0.4), "{out}");
        let read = wait(&out, "read");
        assert_eq!((&read["count"], &read["distinct"]), (&json!(2), &json!(1)));
        assert!(!out.to_string().contains("rates"), "no file that was read is told: {out}");
        assert_eq!(out["waits"].as_array().unwrap().len(), 2, "{out}");
    }

    #[test]
    fn a_background_job_is_timed_beside_the_script() {
        let dir = project();
        let trace = [
            event(1.0, 2, "", 2, "", "0", "sleep 1"),
            event(1.1, 1, "2", 4, "poll main", "9 0", "sleep 0.5"),
            event(1.6, 1, "2", 4, "poll main", "9 0", "sleep 0.5"),
            event(2.0, 2, "", 2, "", "0", "touch done.flag"),
            event(2.1, 1, "2", 10, "", "0", "wait"),
            event(2.2, 1, "2", 11, "", "0", ": fa_end"),
        ]
        .concat();
        let out = rows(&trace, dir.path());
        let poll = out["waits"].as_array().unwrap().iter().find(|w| w["name"] == "poll").unwrap();
        assert_eq!(poll["count"], 2);
        assert!(near(&poll["seconds"], 1.0), "{out}");
        assert!(near(&wait(&out, "join")["seconds"], 0.1), "{out}");
        let top = out["functions"].as_array().unwrap().iter().find(|r| r["name"] == "<module>").unwrap();
        assert!(near(&top["total"], 1.1) && near(&top["self"], 0.1), "{out}");
        assert!(out["waits"].as_array().unwrap().iter().any(|w| w["line"] == 2 && near(&w["seconds"], 1.0)));
    }

    #[test]
    fn commands_are_told_apart() {
        let dir = project();
        let functions = HashSet::from(["fetch"]);
        let kind = |command: &str| asked(command, &functions, dir.path()).map(|a| a.kind);
        for command in ["x=1", "a+=(2)", "fetch 1", "[ -f x ]", "'[' x ']'", "(( i++ ))", "echo hi", "for i in 1"] {
            assert_eq!(kind(command), None, "{command}");
        }
        assert_eq!(kind("command sleep 1"), Some("sleep"));
        assert_eq!(kind("curl -s http://x"), Some("net"));
        assert_eq!(kind("psql -c 'select 1'"), Some("query"));
        assert_eq!(kind("flock 9"), Some("lock"));
        assert_eq!(kind("cat ./rates.txt"), Some("read"));
        assert_eq!(kind("grep rates.txt"), Some("process"));
        assert_eq!(asked("/usr/bin/git log", &functions, dir.path()).unwrap().what.as_deref(), Some("git"));
        assert_eq!(words("echo 'a b' \"c\" '' d\\ e"), ["echo", "a b", "c", "", "d e"]);
    }

    #[test]
    fn a_file_is_found_however_bash_wrote_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(root.join("lib")).unwrap();
        std::fs::write(root.join("lib/a.sh"), "").unwrap();
        for written in [
            "lib/a.sh",
            "./lib/a.sh",
            "lib/x/../a.sh",
            "/c/Users/me/project/lib/a.sh",
            "/tmp/abc/project/./lib/a.sh",
            "C:\\w\\project\\lib\\a.sh",
        ] {
            assert_eq!(within(written, &root), "lib/a.sh", "{written}");
        }
        assert_eq!(within("/usr/share/a.sh", &root), "/usr/share/a.sh");
    }

    /// A whole run under the bash of this machine.
    #[test]
    fn a_real_script_is_seen_to_wait() {
        let dir = tempfile::tempdir().unwrap();
        // The bash.exe that Windows brings starts a Linux system, or installs one: it is never run.
        let path = std::env::var_os("PATH").unwrap_or_default();
        let first = std::env::split_paths(&path).find(|folder| folder.join("bash.exe").is_file());
        let brought = |folder: &Path| {
            let folder = folder.to_string_lossy().to_ascii_lowercase();
            ["system32", "sysnative", "windowsapps"].iter().any(|part| folder.contains(part))
        };
        if cfg!(windows) && first.is_none_or(|folder| brought(&folder)) {
            eprintln!("no bash of its own on PATH, skipping");
            return;
        }
        let modern = fa_sys::proc::Command::new("bash", dir.path())
            .args(["-c", "[ -n \"$EPOCHREALTIME\" ]"])
            .run()
            .is_ok_and(|run| run.success());
        if !modern {
            eprintln!("no bash 5 on PATH, skipping");
            return;
        }
        let script = "nap() {\n  sleep 0.05\n}\nfor i in 1 2 3; do\n  x=$(nap)\ndone\n";
        std::fs::write(dir.path().join("a.sh"), script).unwrap();
        let argv = ["bash".to_owned(), "a.sh".to_owned()];
        let out = super::super::profile("bash", &argv, dir.path(), Vec::new(), std::time::Duration::from_secs(60));
        let out = out.unwrap();
        let sleep = wait(&out, "sleep");
        assert_eq!((&sleep["file"], &sleep["name"], &sleep["line"]), (&json!("a.sh"), &json!("nap"), &json!(2)));
        assert_eq!((&sleep["count"], &sleep["distinct"]), (&json!(3), &json!(1)));
        assert!(sleep["seconds"].as_f64().unwrap() >= 0.15, "{out}");
        let nap = out["functions"].as_array().unwrap().iter().find(|r| r["name"] == "nap").unwrap();
        assert_eq!(nap["lines"][0][0], 2);
    }
}
