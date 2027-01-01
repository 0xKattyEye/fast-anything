//! What the threads of a JVM did, out of its flight recording: computing, or waiting and for what.

use crate::backend::WaitKind;
use crate::ticks::Tick;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};

/// What Recording.java writes.
#[derive(Deserialize)]
pub(super) struct Recorded {
    pub runs: Vec<Run>,
    /// `package.Class.method:line`
    pub frames: Vec<String>,
    /// The innermost frame first.
    pub stacks: Vec<Vec<usize>>,
    pub paths: Vec<String>,
    pub unreadable: Vec<String>,
}

/// One JVM: a build starts more than one.
#[derive(Deserialize)]
pub(super) struct Run {
    pub seconds: f64,
    /// Seconds the collector stopped the program.
    pub collecting: f64,
    pub spans: Vec<Span>,
}

/// What a thread was seen doing: what, thread, start and length in nanoseconds, stack, path or -1, and 1 when a
/// read came to the end of the file.
#[derive(Deserialize, Clone, Copy)]
pub(super) struct Span(pub u8, pub i64, pub i64, pub i64, pub usize, pub i64, pub u8);

pub(super) const SAMPLE: u8 = 0;
pub(super) const NATIVE: u8 = 1;
pub(super) const READ: u8 = 5;
pub(super) const START: u8 = 8;

/// A frame as its class, method and line.
pub(super) fn parts(frame: &str) -> (&str, &str, u32) {
    let (name, line) = frame.rsplit_once(':').unwrap_or((frame, "0"));
    let (class, method) = name.rsplit_once('.').unwrap_or(("", name));
    (class, method, line.parse().unwrap_or(0))
}

/// What a span is a wait for, by the calls below the method of the app, the innermost first. None when they
/// compute.
pub(super) fn classify(what: u8, calls: &[&str], named: bool) -> Option<WaitKind> {
    let has = |names: &[&str]| calls.iter().any(|c| names.iter().any(|n| c.starts_with(n)));
    // Code that is loaded is no file of the program.
    if what == SAMPLE || has(&["jdk.internal.loader.", "java.lang.ClassLoader.", "java.util.jar.", "java.util.zip."]) {
        return None;
    }
    const QUERIES: &[&str] =
        &["java.sql.", "com.mysql.", "org.postgresql.", "org.h2.", "org.sqlite.", "org.mariadb.", "oracle.jdbc."];
    const NET: &[&str] =
        &["java.net.", "sun.nio.ch.NioSocketImpl.", "sun.nio.ch.SocketChannelImpl.", "jdk.internal.net.http."];
    if has(&["java.lang.Process"]) {
        return Some(WaitKind::Process);
    }
    if has(QUERIES) {
        return Some(WaitKind::Query);
    }
    if has(NET) {
        return Some(WaitKind::Net);
    }
    Some(match what {
        2 => WaitKind::Sleep,
        3 => WaitKind::Lock,
        // A file without a name is a pipe: what another program says.
        READ if !named => WaitKind::Process,
        READ => WaitKind::Read,
        6 => WaitKind::Write,
        7 => WaitKind::Net,
        4 if has(&[
            "java.util.concurrent.locks.ReentrantLock",
            "java.util.concurrent.locks.ReentrantReadWriteLock",
            "java.util.concurrent.locks.StampedLock.",
            "java.util.concurrent.Semaphore.",
            "kotlinx.coroutines.sync.",
        ]) =>
        {
            WaitKind::Lock
        }
        4 if calls.iter().all(|c| {
            c.starts_with("jdk.internal.misc.Unsafe.") || c.starts_with("java.util.concurrent.locks.LockSupport.")
        }) =>
        {
            WaitKind::Sleep
        }
        4 => WaitKind::Join,
        // In the system: what opens and closes files is not recorded as reading them.
        NATIVE => {
            let files =
                ["java.io.File", "java.io.RandomAccessFile.", "java.nio.file.", "sun.nio.fs.", "sun.nio.ch.File"];
            if !has(&files) {
                return None;
            }
            let writes = calls.iter().any(|c| parts(c).1.to_ascii_lowercase().contains("write"));
            if writes { WaitKind::Write } else { WaitKind::Read }
        }
        _ => return None,
    })
}

/// A sample stands for the time until the next one, and for no more than this: a thread that does nothing is not
/// sampled.
const HOLD: i64 = 50_000_000;
/// After a wait this long, what the thread computed before it is over.
const PAUSE: i64 = 5_000_000;

/// The spans of one thread without overlaps: waits as they are, and what was sampled between them.
fn laid_out(spans: &[Span]) -> Vec<(i64, i64, usize)> {
    let mut out: Vec<(i64, i64, usize)> = Vec::new();
    // what the thread was last seen computing, and until when that counts
    let mut held: Option<(usize, i64)> = None;
    let mut at = i64::MIN;
    for (i, s) in spans.iter().enumerate() {
        if s.0 == START {
            continue;
        }
        let begin = s.2.max(at);
        if let Some((known, until)) = held
            && at < begin.min(until)
        {
            out.push((at, begin.min(until), known));
        }
        if s.0 <= NATIVE {
            held = Some((i, begin + HOLD));
            at = begin;
        } else {
            let end = (s.2 + s.3).max(begin);
            if end > begin {
                out.push((begin, end, i));
            }
            at = end;
            if s.3 >= PAUSE {
                held = None;
            }
        }
    }
    if let Some((known, until)) = held {
        out.push((at, until, known));
    }
    out
}

/// The run cut wherever a thread begins something else. A sample of a tick is a thread and the number of a span.
pub(super) fn ticks(run: &Run) -> Vec<Tick> {
    let mut threads: BTreeMap<i64, Vec<(usize, Span)>> = BTreeMap::new();
    for (i, span) in run.spans.iter().enumerate() {
        threads.entry(span.1).or_default().push((i, *span));
    }
    let end = (run.seconds * 1e9) as i64;
    let mut edges: Vec<(i64, bool, i64, usize)> = Vec::new();
    for (thread, spans) in &threads {
        let own: Vec<Span> = spans.iter().map(|s| s.1).collect();
        for (from, to, i) in laid_out(&own) {
            let to = to.min(end);
            if to > from {
                edges.push((from, true, *thread, spans[i].0));
                edges.push((to, false, *thread, spans[i].0));
            }
        }
    }
    // what ends at a moment ends before the next begins
    edges.sort_unstable();
    let mut doing: BTreeMap<i64, usize> = BTreeMap::new();
    let (mut out, mut at) = (Vec::new(), 0);
    for (moment, begins, thread, span) in edges {
        if moment > at {
            out.push(Tick {
                weight: (moment - at) as f64 * 1e-9,
                samples: doing.iter().map(|(thread, span)| (*thread, *span)).collect(),
            });
            at = moment;
        }
        if begins {
            doing.insert(thread, span);
        } else {
            doing.remove(&thread);
        }
    }
    out
}

/// What was asked for at a line: how often, how many different things, and the program.
#[derive(Default)]
pub(super) struct Asked {
    pub count: u64,
    pub things: HashMap<i64, u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stack_says_what_it_waits_for() {
        assert_eq!(classify(2, &["java.lang.Thread.sleep:1"], false), Some(WaitKind::Sleep));
        assert_eq!(classify(3, &[], false), Some(WaitKind::Lock));
        let park = "jdk.internal.misc.Unsafe.park:0";
        assert_eq!(
            classify(4, &[park, "java.util.concurrent.locks.ReentrantLock.lock:322"], false),
            Some(WaitKind::Lock)
        );
        assert_eq!(classify(4, &[park, "java.util.concurrent.FutureTask.get:190"], false), Some(WaitKind::Join));
        assert_eq!(
            classify(4, &[park, "java.util.concurrent.locks.LockSupport.parkNanos:5"], false),
            Some(WaitKind::Sleep)
        );
        assert_eq!(classify(4, &[park, "java.lang.ProcessImpl.waitFor:5"], false), Some(WaitKind::Process));
        assert_eq!(classify(READ, &["java.io.FileInputStream.read:5"], false), Some(WaitKind::Process));
        assert_eq!(classify(READ, &["sun.nio.ch.FileChannelImpl.read:5"], true), Some(WaitKind::Read));
        assert_eq!(
            classify(READ, &["java.io.FileInputStream.read:5", "org.postgresql.x.Y.z:1"], true),
            Some(WaitKind::Query)
        );
        assert_eq!(
            classify(READ, &["sun.nio.ch.FileChannelImpl.read:5", "java.lang.ClassLoader.loadClass:1"], true),
            None
        );
        assert_eq!(classify(NATIVE, &["sun.nio.fs.UnixNativeDispatcher.open0:0"], false), Some(WaitKind::Read));
        assert_eq!(classify(NATIVE, &["java.lang.Object.hashCode:0"], false), None);
        assert_eq!(classify(SAMPLE, &["java.nio.file.Files.readString:1"], false), None);
    }

    #[test]
    fn waits_cut_what_a_thread_was_seen_computing() {
        let ms = 1_000_000;
        let span = |what, thread, from: i64, length: i64| Span(what, thread, from * ms, length * ms, 0, -1, 0);
        let run = Run {
            seconds: 0.3,
            collecting: 0.0,
            spans: vec![
                span(SAMPLE, 1, 10, 0),
                span(READ, 1, 12, 1),
                span(SAMPLE, 1, 20, 0),
                span(2, 1, 30, 100),
                span(SAMPLE, 2, 40, 0),
                span(SAMPLE, 1, 280, 0),
            ],
        };
        let mut spent = BTreeMap::<usize, f64>::new();
        for tick in ticks(&run) {
            for (_, span) in tick.samples {
                *spent.entry(span).or_default() += (tick.weight * 1e3).round();
            }
        }
        // the short read interrupts the first sample, the sleep ends the second, and the end of the run the last
        assert_eq!(spent, BTreeMap::from([(0, 9.0), (1, 1.0), (2, 10.0), (3, 100.0), (4, 50.0), (5, 20.0)]));
    }

    #[test]
    fn a_frame_has_a_class_a_method_and_a_line() {
        assert_eq!(parts("demo.App$Inner.work:12"), ("demo.App$Inner", "work", 12));
        assert_eq!(parts("App.<init>:3"), ("App", "<init>", 3));
    }
}
