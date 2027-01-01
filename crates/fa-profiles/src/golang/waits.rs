//! What the hooks saw the goroutines wait for, and what was asked for at the calls they count.

use crate::backend::WaitKind;
use std::collections::{BTreeMap, HashMap};

/// A goroutine state and the call a function of the project waits in.
#[derive(Debug, PartialEq)]
pub(super) struct Waited {
    pub kind: WaitKind,
    pub function: String,
    pub file: String,
    pub line: u32,
    pub seconds: f64,
}

/// What was asked for at a call: how often, and how many different things.
#[derive(Debug, PartialEq)]
pub(super) struct Site {
    pub file: String,
    pub line: u32,
    pub kind: WaitKind,
    pub count: u64,
    pub distinct: u64,
    /// The program started, without its arguments.
    pub what: Option<String>,
}

#[derive(Debug, Default)]
pub(super) struct Seen {
    pub waits: Vec<Waited>,
    /// Seconds each function, and each of its lines, was on the stack of a waiting goroutine.
    pub total: HashMap<String, f64>,
    pub lines: HashMap<String, BTreeMap<u32, f64>>,
    pub sites: Vec<Site>,
}

/// What a goroutine in this state waits for, by the call made from the project. None when that says nothing.
pub(super) fn classify(state: &str, call: &str) -> Option<WaitKind> {
    let starts = |names: &[&str]| names.iter().any(|n| call.starts_with(n));
    let file = starts(&["os.", "io.", "io/", "bufio.", "fmt.", "log.", "syscall."]);
    let writes = ["Write", "Flush", "Print", "Create", "Sync", "log."].iter().any(|w| call.contains(w));
    Some(if starts(&["os/exec."]) {
        WaitKind::Process
    } else if starts(&["database/sql."]) {
        WaitKind::Query
    } else if starts(&["net.", "net/"]) || state == "IO wait" {
        WaitKind::Net
    } else if state == "sleep" || call == "time.Sleep" {
        WaitKind::Sleep
    } else if state.starts_with("sync.Mutex") || state.starts_with("sync.RWMutex") {
        WaitKind::Lock
    } else if state == "syscall" && file {
        if writes { WaitKind::Write } else { WaitKind::Read }
    } else if ["chan ", "select", "semacquire", "sync.WaitGroup", "sync.Cond"].iter().any(|s| state.starts_with(s)) {
        WaitKind::Join
    } else {
        return None;
    })
}

/// The file the hooks wrote: one record a line, its fields separated by tabs.
pub(super) fn parse(text: &str, declared: impl Fn(&str) -> String) -> Seen {
    let mut seen = Seen::default();
    let seconds = |ns: &str| ns.parse::<f64>().unwrap_or(0.0) * 1e-9;
    let number = |text: &str| text.parse::<u32>().unwrap_or(0);
    for record in text.lines() {
        match record.split('\t').collect::<Vec<_>>()[..] {
            ["W", ns, state, function, file, line, call] => {
                if let Some(kind) = classify(state, call) {
                    seen.waits.push(Waited {
                        kind,
                        function: declared(function),
                        file: file.to_owned(),
                        line: number(line),
                        seconds: seconds(ns),
                    });
                }
            }
            // A closure counts as its function, which is on the stack with it: the larger time stands.
            ["F", ns, function] => {
                let total = seen.total.entry(declared(function)).or_default();
                *total = total.max(seconds(ns));
            }
            ["L", ns, function, line] => {
                *seen.lines.entry(declared(function)).or_default().entry(number(line)).or_default() += seconds(ns);
            }
            ["S", file, line, kind, count, distinct, what] => {
                let kind = match kind {
                    "read" => WaitKind::Read,
                    "net" => WaitKind::Net,
                    _ => WaitKind::Process,
                };
                seen.sites.push(Site {
                    file: file.to_owned(),
                    line: number(line),
                    kind,
                    count: count.parse().unwrap_or(0),
                    distinct: distinct.parse().unwrap_or(0),
                    what: (!what.is_empty()).then(|| what.to_owned()),
                });
            }
            _ => {}
        }
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_and_a_call_say_what_is_waited_for() {
        let kind = classify;
        assert_eq!(kind("sleep", "time.Sleep"), Some(WaitKind::Sleep));
        assert_eq!(kind("sync.Mutex.Lock", "sync.(*Mutex).Lock"), Some(WaitKind::Lock));
        assert_eq!(kind("sync.RWMutex.RLock", "sync.(*RWMutex).RLock"), Some(WaitKind::Lock));
        assert_eq!(kind("syscall", "os.ReadFile"), Some(WaitKind::Read));
        assert_eq!(kind("syscall", "fmt.Println"), Some(WaitKind::Write));
        assert_eq!(kind("syscall", "os/exec.(*Cmd).Output"), Some(WaitKind::Process));
        assert_eq!(kind("select", "net/http.Get"), Some(WaitKind::Net));
        assert_eq!(kind("IO wait", "io.ReadAll"), Some(WaitKind::Net));
        assert_eq!(kind("chan receive", "database/sql.(*DB).Query"), Some(WaitKind::Query));
        assert_eq!(kind("sync.WaitGroup.Wait", "sync.(*WaitGroup).Wait"), Some(WaitKind::Join));
        assert_eq!(kind("chan receive", ""), Some(WaitKind::Join));
        assert_eq!(kind("syscall", "golang.org/x/sys/windows.Foo"), None);
        assert_eq!(kind("GC assist wait", ""), None);
    }

    #[test]
    fn the_records_of_the_hooks_are_read() {
        let text = "W\t20000000\tsleep\tmain.main.func1\tC:/a/main.go\t7\ttime.Sleep\nF\t20000000\tmain.main\n\
                    F\t30000000\tmain.main.func1\nL\t20000000\tmain.main.func1\t7\n\
                    S\tC:/a/main.go\t9\tprocess\t15\t1\tgit\nnoise\n";
        let seen = parse(text, |name| name.trim_end_matches(".func1").to_owned());
        assert_eq!((seen.waits.len(), seen.waits[0].function.as_str(), seen.waits[0].line), (1, "main.main", 7));
        assert!((seen.total["main.main"] - 0.03).abs() < 1e-9 && (seen.lines["main.main"][&7] - 0.02).abs() < 1e-9);
        assert_eq!((seen.sites[0].count, seen.sites[0].distinct, seen.sites[0].what.as_deref()), (15, 1, Some("git")));
    }
}
