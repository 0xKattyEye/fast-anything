//! Where the time of a sampled run went, by what every thread did meanwhile: computing, or waiting and for what.
//! C# and the JVM are read this way.

use crate::backend::WaitKind;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// Threads and the stack each was at, and the seconds this stands for.
#[derive(Deserialize)]
pub(crate) struct Tick {
    pub weight: f64,
    pub samples: Vec<(i64, usize)>,
}

/// A stack as the counting needs it.
#[derive(Default)]
pub(crate) struct Seen {
    /// The app's methods on it, the innermost first, each once, with the line it is at (0 when unknown).
    pub app: Vec<(usize, u32)>,
    /// The innermost method with a line, which a wait is told at.
    pub at: Option<(usize, u32)>,
    pub wait: Option<WaitKind>,
    /// A thread with nothing to do.
    pub idle: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Tally {
    /// Seconds by method: in it or in the libraries it calls, and that with its callees.
    pub own: BTreeMap<usize, f64>,
    pub total: BTreeMap<usize, f64>,
    /// Seconds by method and line, callees included.
    pub lines: BTreeMap<(usize, u32), f64>,
    pub waits: BTreeMap<(WaitKind, usize, u32), f64>,
    /// Seconds by stack on the processor: computing, and reading or writing files, which the system does
    /// for the thread that asks.
    pub ran: BTreeMap<usize, f64>,
}

/// The time of the run without what the system held it up for before any code of the app ran: a program that
/// was just built is scanned at its first start, which can take seconds and is not of the program.
pub(crate) fn without_stalls(ticks: &mut [Tick], seen: &[Seen], wall: f64) -> f64 {
    // the sampler looks every few ms, from the start of the runtime to its end
    const LOOK: f64 = 0.05;
    const START: f64 = 0.3;
    let own = |t: &Tick| t.samples.iter().any(|(_, s)| !seen[*s].app.is_empty());
    let Some(began) = ticks.iter().position(own) else { return wall };
    let sampled: f64 = ticks.iter().map(|t| t.weight).sum();
    let mut stalled = (wall - sampled - START).max(0.0);
    for tick in &mut ticks[..began] {
        let over = (tick.weight - LOOK).max(0.0);
        tick.weight -= over;
        stalled += over;
    }
    wall - stalled
}

/// Computing adds up over the threads, and is cut down to `wall` when they had more of it than that.
/// Waiting counts once however many threads wait, and not where another thread computed.
pub(crate) fn tally(ticks: &[Tick], seen: &[Seen], wall: f64) -> Tally {
    // threads that ran the app's own code: the runtime's own threads don't count
    let app: HashSet<i64> =
        ticks.iter().flat_map(|t| &t.samples).filter(|(_, s)| !seen[*s].app.is_empty()).map(|(t, _)| *t).collect();
    let computes = |(thread, s): &&(i64, usize)| app.contains(thread) && seen[*s].wait.is_none() && !seen[*s].idle;
    let busy: f64 = ticks.iter().map(|t| t.weight * t.samples.iter().filter(computes).count() as f64).sum();
    let scale = if busy > wall { wall / busy } else { 1.0 };
    let mut out = Tally::default();
    for tick in ticks {
        let (mut own, mut total, mut lines) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
        let (mut waiting_own, mut waiting, mut waiting_lines) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
        let mut waits = BTreeSet::new();
        for sample in &tick.samples {
            let stack = &seen[sample.1];
            let seconds = tick.weight * scale;
            if app.contains(&sample.0)
                && !stack.idle
                && matches!(stack.wait, None | Some(WaitKind::Read | WaitKind::Write))
            {
                *out.ran.entry(sample.1).or_default() += seconds;
            }
            if computes(&sample) {
                if let Some((method, _)) = stack.app.first() {
                    *out.own.entry(*method).or_default() += seconds;
                    own.insert(*method);
                }
                for &(method, line) in &stack.app {
                    *out.total.entry(method).or_default() += seconds;
                    *out.lines.entry((method, line)).or_default() += seconds;
                    total.insert(method);
                    lines.insert((method, line));
                }
            } else if let (Some(kind), Some((method, line))) = (stack.wait, stack.at) {
                waits.insert((kind, method, line));
                // what another thread does meanwhile is that one's own work, not this method's
                if kind != WaitKind::Join {
                    waiting_own.insert(method);
                }
                waiting.extend(stack.app.iter().map(|f| f.0));
                waiting_lines.extend(stack.app.iter().copied());
            }
        }
        for key in waits {
            *out.waits.entry(key).or_default() += tick.weight;
        }
        for method in waiting_own.difference(&own) {
            *out.own.entry(*method).or_default() += tick.weight;
        }
        for method in waiting.difference(&total) {
            *out.total.entry(*method).or_default() += tick.weight;
        }
        for key in waiting_lines.difference(&lines) {
            *out.lines.entry(*key).or_default() += tick.weight;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stall_before_the_app_runs_is_not_of_the_run() {
        let seen = [Seen::default(), Seen { app: vec![(0, 5)], ..Seen::default() }];
        let tick = |weight, stack| Tick { weight, samples: vec![(1, stack)] };
        let mut ticks = [tick(0.01, 0), tick(3.05, 0), tick(1.2, 1), tick(0.5, 0)];
        let wall = without_stalls(&mut ticks, &seen, 4.96);
        assert!((wall - 1.96).abs() < 1e-9, "{wall}");
        assert_eq!(ticks.map(|t| (t.weight * 100.0).round()), [1.0, 5.0, 120.0, 50.0]);
        // two seconds before the runtime looked at anything
        assert!((without_stalls(&mut [tick(1.0, 1)], &seen, 3.3) - 1.3).abs() < 1e-9);
        // no code of the app: nothing to compare with
        assert_eq!(without_stalls(&mut [tick(3.0, 0)], &seen, 3.0), 3.0);
    }

    #[test]
    fn threads_that_wait_together_count_once_and_computing_adds_up() {
        let seen = [
            Seen { app: vec![(0, 5)], at: Some((0, 5)), wait: Some(WaitKind::Lock), idle: true },
            Seen { app: vec![(0, 6), (1, 9)], at: Some((0, 6)), wait: None, idle: false },
            Seen { idle: true, ..Seen::default() },
        ];
        let ticks = [
            Tick { weight: 1.0, samples: vec![(1, 0), (2, 0), (3, 2)] },
            Tick { weight: 1.0, samples: vec![(1, 0), (2, 1)] },
        ];
        let got = tally(&ticks, &seen, 10.0);
        assert_eq!(got.waits[&(WaitKind::Lock, 0, 5)], 2.0);
        // the second tick computed in method 0, so its wait adds nothing to the method
        assert_eq!((got.total[&0], got.total[&1], got.own[&0]), (2.0, 1.0, 2.0));
        assert_eq!((got.lines[&(0, 5)], got.lines[&(0, 6)], got.lines[&(1, 9)]), (2.0, 1.0, 1.0));
        // two threads that compute for a run of one second share it
        let parallel = [Tick { weight: 1.0, samples: vec![(1, 1), (2, 1)] }];
        assert_eq!(tally(&parallel, &seen, 1.0).total[&1], 1.0);
    }
}
