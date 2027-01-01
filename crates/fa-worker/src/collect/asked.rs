//! What a compiled program asked the system for, told by the functions between the project's own line and
//! the system call.

use fa_profiles::{Wait, WaitKind};
use std::collections::BTreeMap;

use super::Seen;

/// Parts of function names that settle what a stack is for, the surest first: a program that is started
/// is also read from, and a thread that is joined is waited for.
const SAYS: &[(WaitKind, &[&str])] = &[
    (
        WaitKind::Process,
        &[
            "std::process::",
            "CreateProcess",
            "std::sys::process",
            "_popen",
            "_pclose",
            "_wspawn",
            "common_spawnv",
            "ShellExecute",
        ],
    ),
    (WaitKind::Query, &["sqlite3_step", "sqlite3_exec", "PQexec", "mysql_real_query", "mysql_query", "SQLExec"]),
    (WaitKind::Net, &["std::net::", "WSA", "WinHttp", "HttpSendRequest", "getaddrinfo", "GetAddrInfo", "curl_easy"]),
    (WaitKind::Sleep, &["thread::sleep", "sleep_for", "sleep_until", "SleepEx", "DelayExecution", "_sleep"]),
    // Below these Windows tells the wrong names, such as `RtlSleepConditionVariableCS`.
    (WaitKind::Lock, &["RtlEnterCriticalSection", "RtlAcquireSRWLock", "_Mtx_lock"]),
    (
        WaitKind::Join,
        &["thread::join", "JoinHandle", "JoinInner", "mpsc", "mpmc", "Condvar", "_Cnd_", "SleepCondition"],
    ),
    (
        WaitKind::Lock,
        &["Mutex", "RwLock", "lock_contended", "AcquireSRWLock", "EnterCriticalSection", "_Mtx_lock", "WaitOnCritical"],
    ),
    (WaitKind::Write, &["NtWriteFile", "ZwWriteFile", "FlushBuffersFile"]),
    (
        WaitKind::Read,
        &["ReadFile", "CreateFile", "OpenFile", "InformationFile", "QueryDirectoryFile", "AttributesFile"],
    ),
];

/// Printing is a write as well, and no file.
const SCREEN: [&str; 4] = ["stdio::", "Console", "_write_nolock", "printf"];

fn kind(below: &[&str]) -> Option<WaitKind> {
    let has = |names: &[&str]| below.iter().any(|frame| names.iter().any(|name| frame.contains(name)));
    let Some((kind, _)) = SAYS.iter().find(|(_, names)| has(names)) else {
        // The program itself waits for a thread, a process or an event.
        let asks = ["WaitForSingleObject", "WaitForMultipleObjects", "_Thrd_join"];
        return below.first().filter(|call| asks.iter().any(|ask| call.starts_with(ask))).map(|_| WaitKind::Join);
    };
    (!matches!(kind, WaitKind::Write | WaitKind::Read) || !has(&SCREEN)).then_some(*kind)
}

/// `own` finds the function of the project a frame stands for: its file, its name and its line.
pub(super) fn waits(seen: &Seen, seconds: f64, own: impl Fn(&str) -> Option<(String, String, u32)>) -> Vec<Wait> {
    let mut found: BTreeMap<(WaitKind, String, String, u32), u64> = BTreeMap::new();
    for (stack, count) in &seen.asked {
        let Some((at, (file, name, first), line)) = stack
            .iter()
            .enumerate()
            .rev()
            .find_map(|(at, (frame, place))| Some((at, own(frame)?, place.as_ref().map_or(0, |place| place.1))))
        else {
            continue;
        };
        let below: Vec<&str> = stack[at + 1..].iter().map(|(frame, _)| frame.as_str()).collect();
        if let Some(kind) = kind(&below) {
            *found.entry((kind, file, name, if line == 0 { first } else { line })).or_default() += count;
        }
    }
    let each = seconds / seen.total() as f64;
    found
        .into_iter()
        .map(|((kind, file, name, line), count)| Wait {
            kind,
            file,
            name,
            line,
            seconds: (count as f64 * each).min(seconds),
            count: None,
            distinct: None,
            what: None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_calls_between_say_what_for() {
        for (below, want) in [
            (&["std::thread::sleep", "WaitForSingleObject", "NtWaitForSingleObject"][..], Some(WaitKind::Sleep)),
            (
                &["std::sys::sync::mutex::futex::Mutex::lock_contended", "NtWaitForAlertByThreadId"],
                Some(WaitKind::Lock),
            ),
            (&["std::process::Command::output", "ReadFile", "NtReadFile"], Some(WaitKind::Process)),
            (&["std::fs::read_to_string::inner", "CreateFileW", "NtCreateFile"], Some(WaitKind::Read)),
            (&["std::io::stdio::_print", "NtWriteFile"], None),
            (&["std::thread::JoinInner::join", "NtWaitForSingleObject"], Some(WaitKind::Join)),
            (
                &["RtlEnterCriticalSection", "RtlSleepConditionVariableCS", "NtWaitForAlertByThreadId"],
                Some(WaitKind::Lock),
            ),
            (&["SleepConditionVariableSRW", "RtlSleepConditionVariableSRW"], Some(WaitKind::Join)),
            (&["WaitForMultipleObjects", "ZwWaitForMultipleObjects"], Some(WaitKind::Join)),
            (&["system", "common_spawnv<char>", "WaitForSingleObjectEx"], Some(WaitKind::Process)),
            (&["NtAllocateVirtualMemory"], None),
            (&[], None),
        ] {
            assert_eq!(kind(below), want, "{below:?}");
        }
    }

    #[test]
    fn time_goes_to_the_innermost_line_of_the_project() {
        let frame = |name: &str, line: u32| (name.to_owned(), (line > 0).then(|| ("a.rs".to_owned(), line)));
        let asked = BTreeMap::from([
            (vec![frame("main", 9), frame("rate", 4), frame("CreateFileW", 0), frame("NtCreateFile", 0)], 300),
            (vec![frame("main", 9), frame("rate", 4), frame("ReadFile", 0), frame("NtReadFile", 0)], 200),
        ]);
        let seen = Seen { stacks: BTreeMap::from([(vec!["main".to_owned()], 1000)]), asked, ..Seen::default() };
        let own = |name: &str| (name == "main" || name == "rate").then(|| ("a.rs".to_owned(), name.to_owned(), 1));
        let got = waits(&seen, 2.0, own);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!((got[0].kind, got[0].name.as_str(), got[0].line, got[0].seconds), (WaitKind::Read, "rate", 4, 1.0));
    }
}
