//! `hot-compute`: project code that burns CPU. One finding per region of the call tree where the
//! time is computing, not waiting.
//!
//! The region is the outermost project function that holds the time, after skipping wrappers that
//! only call everything else: the entry point and any function near 100% of the run are walked
//! through, dominant child first, until a function that holds the time itself is found. Once a
//! function qualifies the walk stops there: the target is that function, not the leaf that does
//! the work, because the function that contains the loop is what a fix has to preserve. A function
//! that only runs its steps one after the other, each outside a loop, gives way to the steps.
//!
//! Regions can share a callee (two callers of one helper). The profile attributes the helper's
//! time per caller, so each caller's region keeps its own share and their shares add up; nothing
//! is double counted. A function that sits inside another region is never a region of its own.
//!
//! The source classifies the region (a smell, a pure function, neither) and picks the cure; it
//! never creates a region by itself, and a smell only counts when it sits in a function that has
//! real time of its own.

use crate::attrib::{BucketKey, StackNeeds, StackSummary};
use crate::ctx::{FxHashMap, allowed, ev, finish, language_of, make_id, num, pct, place, secs, share};
use crate::reach::{BitSet, Reach};
use fa_core::finding::{Estimate, Finding, FindingStatus, Level, Location, PlayKind};
use fa_core::graph::{CallSite, Effects, SmellKind, Symbol};
use fa_core::profile::{FunctionStat, Origin, Profile};
use fa_core::traits::{DetectInput, Detector};
use fa_core::{Language, SymbolRef};

/// A region must hold at least this share of the run.
pub const MIN_REGION_SHARE: f64 = 0.05;
/// At least this part of the region's time must be computing: the rest may be waiting.
pub const MIN_CPU_PART: f64 = 0.7;
/// A function this close to the whole run is a wrapper that only calls everything else.
pub const WRAPPER_SHARE: f64 = 0.95;
/// A child holding this part of its parent's time is where the time really is: look inside it.
pub const DOMINANT_CHILD: f64 = 0.8;
/// Libraries (and serializers) holding this part of a region, all together, mean the time is in
/// them, which is the `library-hotspot` story, not a computing one. A port to Rust could not
/// speed that time up.
pub const LIBRARY_PART: f64 = 0.3;
/// Even a smaller library share is named as a reason against a port once it reaches this part:
/// the port would have to call back into the library.
pub const LIBRARY_BLOCKER_PART: f64 = 0.1;
/// A function inside a region is "hot" only when its own lines hold this part of the region's
/// time. Time in its callees does not count: a smell in a function that only calls the hot one
/// explains nothing.
pub const HOT_SELF: f64 = 0.1;
/// With a known slow pattern in the hot code, the saving is between these parts of the region.
pub const SMELL_LOW: f64 = 0.3;
/// See [`SMELL_LOW`].
pub const SMELL_HIGH: f64 = 0.9;
/// With no pattern and no port, the most a better algorithm is promised to save, as a part of the region.
pub const GUESS_HIGH: f64 = 0.5;
/// Local speed-up of a port to Rust, as (lower, upper): Python is slow enough to gain a lot.
pub const PYTHON_SPEEDUP: (f64, f64) = (5.0, 40.0);
/// Local speed-up of a port for JavaScript and TypeScript: V8 already compiles them, so the gain is small.
pub const JS_SPEEDUP: (f64, f64) = (1.5, 4.0);
/// A port goes first for JavaScript and TypeScript only when the region holds this share of the run.
pub const JS_PORT_FIRST_SHARE: f64 = 0.3;

/// Smells that make code slow by their shape, whatever it computes.
const ALGORITHMIC: [SmellKind; 10] = [
    SmellKind::ArrayAppendInLoop,
    SmellKind::NestedLoop,
    SmellKind::LinearSearchInLoop,
    SmellKind::SortInLoop,
    SmellKind::QueueOnArrayInLoop,
    SmellKind::StringConcatInLoop,
    SmellKind::RegexCompileInLoop,
    SmellKind::DeepCopyInLoop,
    SmellKind::SerializeInLoop,
    SmellKind::RecursionWithoutMemo,
];

/// Finds regions of project code that burn CPU.
#[derive(Debug, Clone, Copy, Default)]
pub struct HotCompute;

fn smell_words(kind: SmellKind) -> &'static str {
    match kind {
        SmellKind::NestedLoop => "a loop inside a loop",
        SmellKind::LinearSearchInLoop => "searching a list inside a loop",
        SmellKind::SortInLoop => "sorting inside a loop",
        SmellKind::QueueOnArrayInLoop => "using a list as a queue inside a loop",
        SmellKind::StringConcatInLoop => "building text piece by piece in a loop",
        SmellKind::RegexCompileInLoop => "compiling a pattern inside a loop",
        SmellKind::DeepCopyInLoop => "copying whole objects inside a loop",
        SmellKind::SerializeInLoop => "converting data again and again in a loop",
        SmellKind::RecursionWithoutMemo => "a recursive function that repeats the same work",
        SmellKind::ArrayAppendInLoop => "growing an array with += inside a loop",
        _ => "a slow pattern",
    }
}

/// The seconds at the line of a pattern that is paid for on that very line. None where the profile does not
/// place most of the function's time, and for a pattern that is spread over a loop or a whole function.
/// Python only takes a sample between two instructions, so the time of a search or a copy made in C
/// shows on a later line: there the whole loop around the pattern stands for its line.
fn at_line(f: &FunctionStat, symbol: &Symbol, kind: SmellKind, line: u32) -> Option<f64> {
    let spread = matches!(kind, SmellKind::NestedLoop | SmellKind::RecursionWithoutMemo);
    let placed = f.lines.values().sum::<f64>();
    let around = f
        .symbol
        .file
        .ends_with(".py")
        .then(|| {
            symbol.loops.iter().filter(|l| l.line <= line && line <= l.end_line).min_by_key(|l| l.end_line - l.line)
        })
        .flatten();
    let (from, to) = around.map_or((line, line), |l| (line, l.end_line));
    (!spread && placed > 0.0 && placed >= 0.5 * f.self_s).then(|| f.lines.range(from..=to).map(|(_, s)| s).sum())
}

/// The project call tree as the profile saw it.
struct Tree {
    fn_sym_id: Vec<u32>,
    /// Children of each project function, as (index, seconds on behalf of the parent).
    children: Vec<Vec<(u32, f64)>>,
    has_parent: Vec<bool>,
}

impl Tree {
    fn build(p: &Profile, reach: &Reach<'_>) -> Tree {
        let n = p.functions.len();
        let project = |i: u32| p.functions.get(i as usize).is_some_and(|f| f.origin == Origin::Project);
        let mut children: Vec<Vec<(u32, f64)>> = vec![Vec::new(); n];
        let mut has_parent = vec![false; n];
        let mut has_edges = false;
        for e in &p.edges {
            if project(e.caller) && project(e.callee) && e.caller != e.callee {
                has_edges = true;
                children[e.caller as usize].push((e.callee, e.total_s));
            }
        }
        if !has_edges {
            // No project-to-project edges: read the call tree off the stacks instead. Each stack
            // counts once for every project function that directly follows another on it.
            for stack in &p.stacks {
                let mut prev: Option<u32> = None;
                for &idx in &stack.frames {
                    if project(idx) {
                        if let Some(a) = prev
                            && a != idx
                        {
                            children[a as usize].push((idx, stack.self_s));
                        }
                        prev = Some(idx);
                    }
                }
            }
        }
        for (caller, list) in children.iter_mut().enumerate() {
            if list.len() <= 1 {
                if let Some(&(b, _)) = list.first() {
                    has_parent[b as usize] = true;
                }
                continue;
            }
            list.sort_by_key(|x| x.0);
            let mut write = 0;
            for read in 1..list.len() {
                if list[read].0 == list[write].0 {
                    list[write].1 += list[read].1;
                } else {
                    has_parent[list[write].0 as usize] = true;
                    write += 1;
                    list[write] = list[read];
                }
            }
            has_parent[list[write].0 as usize] = true;
            list.truncate(write + 1);
            if list.len() > 1 {
                list.sort_by(|x, y| y.1.total_cmp(&x.1).then_with(|| x.0.cmp(&y.0)));
            }
            let _ = caller;
        }
        let fn_sym_id = p.functions.iter().map(|f| reach.intern_parts(&f.symbol.file, &f.symbol.name)).collect();
        Tree { fn_sym_id, children, has_parent }
    }
}

struct Region {
    root: u32,
    /// Interned Reach id of `root` (its graph-reachable set is lazily read from `Reach`).
    root_sym: u32,
    /// Interned Reach ids of functions observed in the profile call tree below `root`.
    extra_members: BitSet,
    /// The project functions the profile saw below the root, the root first.
    below: Vec<u32>,
    /// Seconds in the region spent waiting on outside calls made by its functions.
    waiting_s: f64,
    /// Seconds below its functions inside libraries and serializers: no port speeds these up.
    foreign_s: f64,
    /// The library holding most of that time.
    top_foreign: Option<(String, f64)>,
    /// The region is the program's entry point, which a port can never replace.
    entry: bool,
}

impl Region {
    fn contains(&self, reach: &Reach<'_>, sid: usize) -> bool {
        self.extra_members.contains(sid) || reach.with_reach_bits(self.root_sym, |rbits| rbits.contains(sid))
    }
}

struct WaitingIndex {
    /// Bitset over Reach ids that have non-zero waiting time.
    sym_bits: BitSet,
    /// Waiting seconds indexed by Reach id.
    by_sym: Vec<f64>,
}

impl WaitingIndex {
    fn build(p: &Profile, reach: &Reach<'_>, locked: &[(String, f64)]) -> Self {
        let mut map: FxHashMap<u32, f64> = FxHashMap::default();
        for g in &p.io {
            if g.key != crate::waiting::TIMER
                && let Some(site) = &g.site
            {
                let sid = reach.intern_parts(&site.file, &site.name);
                *map.entry(sid).or_default() += g.total_s;
            }
        }
        for (id, s) in locked {
            let sid = reach.intern(id);
            *map.entry(sid).or_default() += *s;
        }
        if map.is_empty() {
            return Self { sym_bits: BitSet::default(), by_sym: Vec::new() };
        }
        let max_id = map.keys().copied().max().unwrap_or(0) as usize;
        let mut sym_bits = BitSet::with_capacity_bits(max_id + 1);
        let mut by_sym = vec![0.0_f64; max_id + 1];
        for (sid, s) in map {
            sym_bits.insert(sid as usize);
            by_sym[sid as usize] = s;
        }
        Self { sym_bits, by_sym }
    }

    fn waiting_in_union(&self, a: &BitSet, b: &BitSet) -> f64 {
        if self.sym_bits.words().is_empty() {
            return 0.0;
        }
        let aw = a.words();
        let bw = b.words();
        let mut sum = 0.0_f64;
        for (wi, &w) in self.sym_bits.words().iter().enumerate() {
            let mut hit = w & (aw.get(wi).copied().unwrap_or(0) | bw.get(wi).copied().unwrap_or(0));
            let base = wi * 64;
            while hit != 0 {
                let tz = hit.trailing_zeros() as usize;
                sum += self.by_sym[base + tz];
                hit &= hit - 1;
            }
        }
        sum
    }
}

struct Walk<'a, 'b> {
    input: &'a DetectInput<'b>,
    reach: &'a Reach<'b>,
    tree: Tree,
    waiting: WaitingIndex,
    summary: &'a StackSummary<'b>,
    seen: Vec<bool>,
    below_stamp: Vec<u32>,
    below_gen: u32,
    below_queue: Vec<u32>,
    below_sym_bits: BitSet,
    per_bucket: Vec<(BucketKey<'b>, f64)>,
    regions: Vec<Region>,
}

impl Walk<'_, '_> {
    fn collect_below(&mut self, f: u32) {
        self.below_queue.clear();
        self.below_gen = self.below_gen.wrapping_add(1);
        if self.below_gen == 0 {
            self.below_stamp.fill(0);
            self.below_gen = 1;
        }
        let stamp = self.below_gen;
        self.below_stamp[f as usize] = stamp;
        self.below_queue.push(f);
        let mut head = 0;
        while head < self.below_queue.len() {
            let cur = self.below_queue[head] as usize;
            head += 1;
            for &(c, _) in &self.tree.children[cur] {
                if self.below_stamp[c as usize] != stamp {
                    self.below_stamp[c as usize] = stamp;
                    self.below_queue.push(c);
                }
            }
        }
    }

    /// Whether the time under `f` is computing in project code (not waiting, not inside a library).
    fn holds(&mut self, f: u32) -> Option<Region> {
        let p = self.input.profile;
        let fs = &p.functions[f as usize];
        if fs.total_s <= 0.0 {
            return None;
        }
        let loading = self.summary.loading.get(f as usize).copied().unwrap_or(0.0);
        if 1.0 - loading < MIN_CPU_PART {
            return None;
        }
        self.collect_below(f);
        let root_sym = self.tree.fn_sym_id[f as usize];

        let waiting = if self.waiting.sym_bits.words().is_empty() {
            0.0
        } else {
            self.below_sym_bits.words_mut().clear();
            for &b in &self.below_queue {
                self.below_sym_bits.insert(self.tree.fn_sym_id[b as usize] as usize);
            }
            self.reach.with_reach_bits(root_sym, |rbits| self.waiting.waiting_in_union(rbits, &self.below_sym_bits))
        };
        if (fs.total_s - waiting.min(fs.total_s)) / fs.total_s - loading < MIN_CPU_PART {
            return None;
        }

        let mut foreign_s = 0.0_f64;
        for &o in &self.below_queue {
            if let Some(&s) = self.summary.foreign_any.get(o as usize) {
                foreign_s += s;
            }
        }
        let foreign_s = foreign_s.min(fs.total_s);
        if foreign_s >= LIBRARY_PART * fs.total_s {
            return None;
        }
        self.per_bucket.clear();
        for &o in &self.below_queue {
            if let Some(list) = self.summary.foreign.get(o as usize) {
                for &(key, s) in list {
                    if let Some(slot) = self.per_bucket.iter_mut().find(|(k, _)| *k == key) {
                        slot.1 += s;
                    } else {
                        self.per_bucket.push((key, s));
                    }
                }
            }
        }
        let top_foreign = self
            .per_bucket
            .iter()
            .copied()
            .max_by(|a, b| a.1.total_cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
            .map(|(name, s)| (name.label(), s));
        if self.waiting.sym_bits.words().is_empty() {
            self.below_sym_bits.words_mut().clear();
        }
        for &b in &self.below_queue {
            self.below_sym_bits.insert(self.tree.fn_sym_id[b as usize] as usize);
        }
        Some(Region {
            root: f,
            root_sym,
            extra_members: self.below_sym_bits.clone(),
            below: self.below_queue.clone(),
            waiting_s: waiting,
            foreign_s,
            top_foreign,
            entry: false,
        })
    }

    fn explore(&mut self, f: u32) {
        if self.seen[f as usize] {
            return;
        }
        self.seen[f as usize] = true;
        let p = self.input.profile;
        let fs = &p.functions[f as usize];
        let sh = p.share(fs.total_s);
        if sh < MIN_REGION_SHARE {
            return;
        }
        let has_dominant_child =
            self.tree.children[f as usize].first().is_some_and(|(_, t)| *t >= DOMINANT_CHILD * fs.total_s);
        let entry = !self.tree.has_parent[f as usize]
            && !self.reach.graph().has_callers_parts(&fs.symbol.file, &fs.symbol.name)
            && sh >= 0.5;
        if entry || sh >= WRAPPER_SHARE {
            // A wrapper is never the region just for calling everything: look inside, dominant child
            // first. Only a wrapper that does real work of its own, with no child holding the time,
            // is a region itself.
            if !has_dominant_child
                && fs.self_s >= 0.5 * fs.total_s
                && let Some(mut r) = self.holds(f)
            {
                r.entry = entry;
                self.regions.push(r);
                return;
            }
        } else if let Some(r) = self.holds(f) {
            // A function that only runs its steps one after the other holds no loop a fix has to
            // preserve: the steps are the regions, unless none of them holds enough by itself.
            let before = self.regions.len();
            let n_kids = self.tree.children[f as usize].len();
            if self.only_sequences(f) {
                for idx in 0..n_kids {
                    let c = self.tree.children[f as usize][idx].0;
                    self.explore(c);
                }
            }
            if self.regions.len() == before {
                self.regions.push(r);
            }
            return;
        }
        let n_kids = self.tree.children[f as usize].len();
        for idx in 0..n_kids {
            let c = self.tree.children[f as usize][idx].0;
            self.explore(c);
        }
    }

    /// Whether `f` does next to nothing itself and calls each step that takes time outside any loop.
    fn only_sequences(&self, f: u32) -> bool {
        let p = self.input.profile;
        let kids = &self.tree.children[f as usize];
        let fs = &p.functions[f as usize];
        let Some((_, symbol)) = self.reach.graph().find_parts(&fs.symbol.file, &fs.symbol.name) else {
            return false;
        };
        fn last(name: &str) -> &str {
            name.rsplit(['.', ':']).next().unwrap_or(name)
        }
        let calls = |child: &SymbolRef, s: &CallSite| match s.resolved.as_deref() {
            Some(id) => id.split_once("::").is_some_and(|(file, name)| file == child.file && name == child.name),
            None => last(&s.callee) == last(&child.name),
        };
        // A decorator or a dispatcher calls whatever it was given, under a name of its own. With no call
        // in a loop it only passes the time on, to however many functions there are.
        let passes_on = symbol.calls.iter().all(|s| s.loop_depth == 0);
        let named = |c: u32| symbol.calls.iter().any(|s| calls(&p.functions[c as usize].symbol, s));
        let dispatches = passes_on && kids.iter().any(|(c, _)| !named(*c));
        let mut steps: Vec<(u32, f64)> = Vec::new();
        let mut covered = 0.0_f64;
        for &(c, t) in kids {
            if dispatches || p.share(t) >= MIN_REGION_SHARE {
                steps.push((c, t));
                covered += t;
            }
        }
        if covered < DOMINANT_CHILD * fs.total_s {
            return false;
        }
        steps.into_iter().all(|(c, seconds)| {
            // A helper that others call too stays part of each caller's region.
            let step = &p.functions[c as usize];
            if step.total_s > 1.05 * seconds {
                return false;
            }
            let child = &step.symbol;
            let mut sites = symbol.calls.iter().filter(|s| calls(child, s)).peekable();
            (dispatches || sites.peek().is_some()) && sites.all(|s| s.loop_depth == 0)
        })
    }
}

impl HotCompute {
    pub(crate) fn detect_with<'a>(
        &self,
        input: &'a DetectInput<'a>,
        reach: &Reach<'a>,
        summary: &'a StackSummary<'a>,
        locked: &[(String, f64)],
    ) -> Vec<Finding> {
        let p = input.profile;
        let tree = Tree::build(p, reach);
        let waiting = WaitingIndex::build(p, reach, locked);
        let mut walk = Walk {
            input,
            reach,
            tree,
            waiting,
            summary,
            seen: vec![false; p.functions.len()],
            below_stamp: vec![0; p.functions.len()],
            below_gen: 0,
            below_queue: Vec::with_capacity(32),
            below_sym_bits: BitSet::default(),
            per_bucket: Vec::with_capacity(8),
            regions: Vec::new(),
        };
        let by_total = |a: &u32, b: &u32| p.functions[*b as usize].total_s.total_cmp(&p.functions[*a as usize].total_s);
        let mut roots: Vec<u32> = (0..p.functions.len())
            .filter_map(|i| u32::try_from(i).ok())
            .filter(|i| p.functions[*i as usize].origin == Origin::Project && !walk.tree.has_parent[*i as usize])
            .collect();
        roots.sort_by(by_total);
        for r in roots {
            walk.explore(r);
        }
        // Functions only reachable through a cycle (mutual recursion) have no root above them.
        // Anything inside a region already found stays inside it: the walk stopped there on purpose.
        let mut rest: Vec<u32> = (0..p.functions.len())
            .filter_map(|i| u32::try_from(i).ok())
            .filter(|i| {
                let f = &p.functions[*i as usize];
                f.origin == Origin::Project && !walk.seen[*i as usize] && p.share(f.total_s) >= MIN_REGION_SHARE
            })
            .filter(|i| {
                let sid = walk.tree.fn_sym_id[*i as usize] as usize;
                !walk.regions.iter().any(|r| r.contains(walk.reach, sid))
            })
            .collect();
        rest.sort_by(by_total);
        for r in rest {
            walk.explore(r);
        }
        let regions = std::mem::take(&mut walk.regions);
        let total = |r: &Region| p.functions[r.root as usize].total_s;
        // A region whose root sits inside another region is part of that one. Two regions that
        // contain each other (mutual recursion) are one: the bigger stays.
        let kept: Vec<&Region> = regions
            .iter()
            .enumerate()
            .filter(|(at, r)| {
                let sid = walk.tree.fn_sym_id[r.root as usize] as usize;
                !regions.iter().enumerate().any(|(other_at, k)| {
                    k.root != r.root
                        && k.contains(reach, sid)
                        && (!r.contains(reach, walk.tree.fn_sym_id[k.root as usize] as usize)
                            || total(k) > total(r)
                            || (total(k) == total(r) && other_at < *at))
                })
            })
            .map(|(_, r)| r)
            .collect();
        let mut out: Vec<Finding> = kept.into_iter().filter_map(|r| build(input, reach, r)).collect();
        out.sort_by(|a, b| b.share.total_cmp(&a.share).then_with(|| a.id.cmp(&b.id)));
        out
    }
}

/// What stands in the way of moving a function to Rust, as plain sentences.
fn port_blockers(sym: &Symbol, deep: &fa_core::graph::Effects) -> Vec<String> {
    let mut out = Vec::new();
    if !deep.io.is_empty() {
        out.push(format!("does I/O: {}", deep.io.join(", ")));
    }
    if !deep.nondeterministic.is_empty() {
        out.push(format!("depends on the clock, randomness or the environment: {}", deep.nondeterministic.join(", ")));
    }
    if !deep.writes_global.is_empty() {
        out.push(format!("changes shared state: {}", deep.writes_global.join(", ")));
    }
    if !deep.reads_global.is_empty() {
        out.push(format!("reads shared state: {}", deep.reads_global.join(", ")));
    }
    if !deep.mutates_params.is_empty() {
        out.push(format!("changes its arguments: {}", deep.mutates_params.join(", ")));
    }
    if !deep.writes_self.is_empty() || !deep.reads_self.is_empty() {
        let mut state = deep.reads_self.clone();
        state.extend(deep.writes_self.iter().cloned());
        state.sort();
        state.dedup();
        out.push(format!("uses self state: {}", state.join(", ")));
    }
    if sym.is_async {
        out.push("is async".to_string());
    }
    if sym.is_generator {
        out.push("is a generator".to_string());
    }
    for p in &sym.params {
        if p.variadic || p.keyword_variadic {
            out.push(format!("takes a variable number of arguments (`{}`)", p.name));
        } else if let Some(hint) = p.type_hint.as_deref().filter(|h| !is_data_type(h)) {
            out.push(format!("`{}` is annotated `{hint}`, which is not plain data", p.name));
        }
    }
    out
}

/// Type names that are plain data: they can be handed to native code and back cheaply.
const DATA_TYPES: [&str; 44] = [
    "int",
    "float",
    "str",
    "bytes",
    "bool",
    "list",
    "dict",
    "tuple",
    "set",
    "frozenset",
    "None",
    "Optional",
    "Union",
    "List",
    "Dict",
    "Tuple",
    "Set",
    "FrozenSet",
    "Sequence",
    "Mapping",
    "Iterable",
    "number",
    "string",
    "boolean",
    "bigint",
    "null",
    "undefined",
    "Array",
    "ReadonlyArray",
    "Record",
    "Map",
    "readonly",
    "Uint8Array",
    "Float64Array",
    "Int32Array",
    "Uint32Array",
    "Float32Array",
    "Int8Array",
    "Uint16Array",
    "Int16Array",
    "bytearray",
    "complex",
    "Literal",
    "Any",
];

/// Whether every name in a type annotation is a plain data type.
fn is_data_type(hint: &str) -> bool {
    hint.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.')).filter(|w| !w.is_empty()).all(|w| {
        DATA_TYPES.contains(&w) || w.chars().all(|c| c.is_ascii_digit()) || w.starts_with('\'') || w.starts_with('"')
    })
}

fn speedup(language: Option<Language>) -> (f64, f64) {
    match language {
        Some(Language::JavaScript | Language::TypeScript) => JS_SPEEDUP,
        _ => PYTHON_SPEEDUP,
    }
}

impl Detector for HotCompute {
    fn id(&self) -> &'static str {
        "hot-compute"
    }

    fn detect(&self, input: &DetectInput<'_>) -> Vec<Finding> {
        if input.profile.functions.is_empty() {
            return Vec::new();
        }
        let reach = Reach::new(input.graph);
        let summary = StackSummary::build(input.profile, StackNeeds::HOT_COMPUTE);
        let locked: Vec<(String, f64)> =
            crate::waiting::lock_seconds_with(input, reach.graph()).into_iter().map(|(id, (s, _))| (id, s)).collect();
        self.detect_with(input, &reach, &summary, &locked)
    }
}

/// Everything that depends on which cure comes first.
struct Outcome {
    title: String,
    summary: String,
    plays: Vec<PlayKind>,
    estimate: Estimate,
    blockers: Vec<String>,
    effort: Level,
    risk: Level,
}

/// The estimate for a port: the local speed-up applies to the part of the region a port replaces,
/// which is the region's own computing. Time inside libraries is left as it is.
fn port_estimate(
    language: Option<Language>,
    name: &str,
    cpu_s: f64,
    portable_s: f64,
    input: &DetectInput<'_>,
) -> Estimate {
    let (s_low, s_high) = speedup(language);
    let (sh, portable_sh) = (share(input, cpu_s), share(input, portable_s));
    let library_note = if portable_s + 1e-9 < cpu_s {
        format!(" {} of it is inside libraries, which a port does not speed up.", pct(share(input, cpu_s - portable_s)))
    } else {
        String::new()
    };
    Estimate {
        low: portable_sh * (1.0 - 1.0 / s_low),
        high: portable_sh * (1.0 - 1.0 / s_high),
        confidence: Level::Medium,
        basis: format!(
            "{} of the run ({}) is computing in `{name}`.{library_note} A port makes this kind of computing {s_low}x to {s_high}x faster, so it saves that part minus what is left after the speed-up.",
            pct(sh),
            secs(cpu_s)
        ),
    }
}

fn build(input: &DetectInput<'_>, reach: &Reach<'_>, region: &Region) -> Option<Finding> {
    let p = input.profile;
    let root = &p.functions[region.root as usize];
    let (root_file, root_sym) = reach.graph().find_parts(&root.symbol.file, &root.symbol.name).unzip();
    let target = match (root_file, root_sym) {
        (Some(file), Some(sym)) => SymbolRef::new(&file.path, &sym.name, sym.line),
        _ => root.symbol.clone(),
    };
    let id = format!("{}::{}", root.symbol.file, root.symbol.name);
    let cpu_s = (root.total_s - region.waiting_s).max(0.0);
    let sh = share(input, cpu_s);
    let total_sh = share(input, root.total_s);
    let name = &root.symbol.name;
    let language = language_of(input, &root.symbol.file);

    // The hot functions of the region: those whose own lines hold real time. The one with the
    // most own time first.
    let mut hot: Vec<(u32, f64)> = region
        .below
        .iter()
        .map(|i| (*i, p.functions[*i as usize].self_s))
        .filter(|(i, self_s)| p.functions[*i as usize].origin == Origin::Project && *self_s >= HOT_SELF * root.total_s)
        .collect();
    hot.sort_by(|a, b| b.1.total_cmp(&a.1));

    // Slow patterns in the hot functions, with the own time of the function that holds each.
    let mut smells: Vec<(SmellKind, f64, Location)> = Vec::new();
    // The function that holds each pattern, in step with `smells`. The region is named after its
    // outermost function, and the pattern is often one call below it.
    let mut holders: Vec<&str> = Vec::new();
    for (i, self_s) in &hot {
        let f = &p.functions[*i as usize];
        if let Some((file, sym)) = reach.graph().find_parts(&f.symbol.file, &f.symbol.name) {
            for s in sym.smells.iter().filter(|s| ALGORITHMIC.contains(&s.kind)) {
                let spent = at_line(f, sym, s.kind, s.line);
                if spent.is_some_and(|spent| spent < HOT_SELF * root.total_s) {
                    continue;
                }
                let note = format!("{}: {}", smell_words(s.kind), s.detail);
                smells.push((s.kind, spent.unwrap_or(*self_s), place(&file.path, s.line, s.line, note)));
                holders.push(&f.symbol.name);
            }
        }
    }
    let own_s: f64 = region.below.iter().map(|i| p.functions[*i as usize].self_s).sum::<f64>().min(root.total_s);
    let portable_s = (cpu_s - region.foreign_s).max(0.0);

    let mut evidence = vec![
        ev("time in this code", secs(root.total_s)),
        ev("share of the run", pct(total_sh)),
        ev("of it computing", pct(sh)),
        ev("time in its own lines", secs(own_s)),
    ];
    if region.foreign_s > 0.0 {
        let named = region.top_foreign.as_ref().map_or(String::new(), |(lib, _)| format!(", mostly {lib}"));
        evidence.push(ev("time inside libraries it calls", format!("{}{named}", secs(region.foreign_s))));
    }
    if region.waiting_s > 0.0 {
        evidence.push(ev("of it waiting on outside calls", secs(region.waiting_s)));
    }
    if let Some((i, self_s)) = hot.first() {
        evidence.push(ev(
            "hottest function",
            format!("{} ({} of its own)", p.functions[*i as usize].symbol.name, secs(*self_s)),
        ));
    }
    if let Some(calls) = root.calls {
        evidence.push(ev("calls", num(calls)));
    }

    // What stands in the way of a port.
    let sym = input.graph.find(&id).map(|(_, s)| s);
    let deep: Effects = reach.deep_effects(&id);
    let mut reasons = sym.map_or_else(|| vec!["is not in the code map".to_string()], |s| port_blockers(s, &deep));
    if region.entry {
        reasons.push("is the program's entry point, so a port would have to take over the whole run".to_string());
    }
    if region.foreign_s >= LIBRARY_BLOCKER_PART * root.total_s
        && let Some((lib, _)) = &region.top_foreign
    {
        reasons.push(format!(
            "calls into {lib}, {} of its time, which a port cannot speed up",
            pct(region.foreign_s / root.total_s)
        ));
    }
    let port_ok = reasons.is_empty() && input.config.play_enabled(PlayKind::NativePort);
    let js = matches!(language, Some(Language::JavaScript | Language::TypeScript));

    let locations;
    let outcome = if let Some((at, (kind, _, _))) = smells.iter().enumerate().max_by(|a, b| a.1.1.total_cmp(&b.1.1)) {
        locations = smells.iter().map(|s| s.2.clone()).collect::<Vec<_>>();
        smell_outcome(input, *kind, (name, holders[at]), (cpu_s, portable_s), port_ok, language)?
    } else {
        locations = vec![place(&root.symbol.file, target.line, target.line, "the region that burns the CPU")];
        plain_outcome(input, name, (cpu_s, portable_s), port_ok, js, language, reasons)?
    };
    Some(finish(Finding {
        id: make_id("hot-compute", &id),
        detector: "hot-compute".into(),
        title: outcome.title,
        summary: outcome.summary,
        workload: p.workload.clone(),
        targets: vec![target],
        locations,
        evidence,
        share: sh,
        estimate: outcome.estimate,
        effort: outcome.effort,
        risk: outcome.risk,
        plays: outcome.plays,
        blockers: outcome.blockers,
        status: FindingStatus::Open,
    }))
}

/// A region whose hot code shows a slow pattern. `None` when no cure the project allows fits.
fn smell_outcome(
    input: &DetectInput<'_>,
    kind: SmellKind,
    (name, holder): (&str, &str),
    (cpu_s, portable_s): (f64, f64),
    port_ok: bool,
    language: Option<Language>,
) -> Option<Outcome> {
    let sh = share(input, cpu_s);
    let words = smell_words(kind);
    // The share is the region's. When the pattern sits in a function the region calls, the title says
    // so: naming the outer function alone sends the reader to code that has no such loop.
    let title = if holder == name {
        format!("{} of the run goes to {words} in `{name}`", pct(sh))
    } else {
        format!("{} of the run goes through `{name}`: {words} in `{holder}`", pct(sh))
    };
    let shows = if holder == name {
        format!("the code shows {words}")
    } else {
        format!("the code of `{holder}` shows {words}")
    };
    let wanted: &[PlayKind] = if kind == SmellKind::RecursionWithoutMemo {
        &[PlayKind::Algorithm, PlayKind::Cache]
    } else if port_ok {
        &[PlayKind::Algorithm, PlayKind::NativePort]
    } else {
        &[PlayKind::Algorithm]
    };
    let plays = allowed(input, wanted);
    let first = *plays.first()?;
    if first == PlayKind::NativePort {
        // The better algorithm is turned off: only the port is left, so it is estimated as a port.
        return Some(Outcome {
            title: title.clone(),
            summary: format!(
                "`{name}` and what it calls spend {} ({} of the run) computing, and {shows}. \
                 It takes data in and gives data back, so it can move to Rust behind the same function. \
                 The result stays the same and the computing runs several times faster.",
                secs(cpu_s),
                pct(sh)
            ),
            plays,
            estimate: port_estimate(language, name, cpu_s, portable_s, input),
            blockers: Vec::new(),
            effort: Level::Medium,
            risk: Level::Medium,
        });
    }
    let cure = if first == PlayKind::Cache {
        "Remembering the answers it has already worked out keeps the result and does less work."
    } else {
        "A better algorithm or data structure keeps the result and does less work."
    };
    Some(Outcome {
        title,
        summary: format!(
            "`{name}` and what it calls spend {} ({} of the run) computing, and {shows}. \
             That shape does more work than the problem needs, so the time grows quickly with the size of the data. \
             {cure}",
            secs(cpu_s),
            pct(sh)
        ),
        plays,
        estimate: Estimate {
            low: SMELL_LOW * sh,
            high: SMELL_HIGH * sh,
            confidence: Level::Medium,
            basis: format!(
                "{} of the run ({}) is computing in `{name}`, and the code shows {words}. {} saves between {} and {} of that time.",
                pct(sh),
                secs(cpu_s),
                if first == PlayKind::Cache { "Remembering results" } else { "A better algorithm" },
                pct(SMELL_LOW),
                pct(SMELL_HIGH)
            ),
        },
        blockers: Vec::new(),
        effort: Level::Medium,
        risk: Level::Low,
    })
}

/// A region with no known slow pattern: a port when the code allows one, a better algorithm
/// otherwise. `None` when no cure the project allows fits.
fn plain_outcome(
    input: &DetectInput<'_>,
    name: &str,
    (cpu_s, portable_s): (f64, f64),
    port_ok: bool,
    js: bool,
    language: Option<Language>,
    reasons: Vec<String>,
) -> Option<Outcome> {
    let sh = share(input, cpu_s);
    if !port_ok {
        let plays = allowed(input, &[PlayKind::Algorithm]);
        if plays.is_empty() {
            return None;
        }
        return Some(Outcome {
            title: format!("{} of the run is computing in `{name}`", pct(sh)),
            summary: format!(
                "`{name}` and what it calls spend {} ({} of the run) computing. No known slow pattern shows in the code, \
                 so the first thing to try is a better algorithm or data structure for the hottest part.",
                secs(cpu_s),
                pct(sh)
            ),
            plays,
            estimate: Estimate {
                low: 0.0,
                high: GUESS_HIGH * sh,
                confidence: Level::Low,
                basis: format!(
                    "{} of the run ({}) is computing in `{name}`, but nothing shows what would make it faster, so no saving is promised; at most about half is a safe ceiling.",
                    pct(sh),
                    secs(cpu_s)
                ),
            },
            blockers: reasons,
            effort: Level::Medium,
            risk: Level::Medium,
        });
    }
    // A port is possible. For JavaScript and TypeScript it goes first only when the region is big:
    // V8 already compiles the code, so a small region gains little.
    let port_first = !js || sh >= JS_PORT_FIRST_SHARE;
    let wanted: &[PlayKind] = if port_first {
        &[PlayKind::NativePort, PlayKind::Algorithm]
    } else {
        &[PlayKind::Algorithm, PlayKind::NativePort]
    };
    let plays = allowed(input, wanted);
    if plays.is_empty() {
        return None;
    }
    let mut estimate = port_estimate(language, name, cpu_s, portable_s, input);
    if plays.first() == Some(&PlayKind::NativePort) && !port_first {
        // Only a port is left for a small JavaScript region: say so and trust the range less.
        estimate.confidence = Level::Low;
    }
    let story = if plays.first() == Some(&PlayKind::Algorithm) {
        "It takes data in and gives data back, so a port to Rust is possible, but the code already runs compiled, \
         so a port gains little here. A better algorithm is the first thing to try."
    } else {
        "It takes data in and gives data back, so it can move to Rust behind the same function. \
         The result stays the same and the computing runs several times faster."
    };
    Some(Outcome {
        title: format!("{} of the run is plain computing in `{name}`", pct(sh)),
        summary: format!(
            "`{name}` and what it calls spend {} ({} of the run) computing, with no I/O and no shared state. {story}",
            secs(cpu_s),
            pct(sh)
        ),
        plays,
        estimate,
        blockers: Vec::new(),
        effort: Level::Medium,
        risk: Level::Medium,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{SymExt, World, assert_readable, close, sym, target_ids};
    use fa_core::config::NativeMode;
    use fa_core::graph::{Param, Symbol};
    use fa_core::profile::IoKind;

    const FILE: &str = "app/calc.py";

    fn run(w: &World) -> Vec<Finding> {
        HotCompute.detect(&w.input())
    }

    /// main -> run -> hot -> leaf, in `file`. `hot` and `leaf` hold nearly all of a 10 s run.
    fn chain(file: &str) -> World {
        let mut w = World::new(10.0);
        let main = w.project(file, "main", 0.1, 10.0);
        let run = w.project(file, "run", 0.1, 9.9);
        let hot = w.project(file, "hot", 0.5, 9.0);
        let leaf = w.project(file, "leaf", 8.5, 8.5);
        w.edge(main, run, 9.9);
        w.edge(run, hot, 9.0);
        w.edge(hot, leaf, 8.5);
        let q = |n: &str| format!("{file}::{n}");
        w.code(
            file,
            vec![
                sym("main", 1, 9).calls("run", 3, 0, Some(&q("run"))),
                sym("run", 11, 19).calls("hot", 13, 0, Some(&q("hot"))),
                sym("hot", 21, 39).calls("leaf", 25, 1, Some(&q("leaf"))),
                sym("leaf", 41, 60),
            ],
        );
        w
    }

    fn with_symbol(w: &mut World, name: &str, f: impl FnOnce(Symbol) -> Symbol) {
        let at = w.graph.files[0].symbols.iter().position(|s| s.name == name).unwrap();
        let s = w.graph.files[0].symbols[at].clone();
        w.graph.files[0].symbols[at] = f(s);
    }

    #[test]
    fn the_region_is_the_outermost_function_that_holds_the_time() {
        let w = chain(FILE);
        let found = run(&w);
        assert_eq!(found.len(), 1, "one region, not one per level");
        // Not main or run (wrappers around everything), and not leaf (inside the region).
        assert_eq!(target_ids(&found[0]), ["app/calc.py::hot"]);
        assert_eq!(found[0].id, "hot-compute:app/calc.py::hot");
        assert_readable(&found);
    }

    #[test]
    fn a_function_that_only_runs_its_steps_gives_way_to_them() {
        // The start of the program is not a wrapper by its share: loading modules took a third of the run.
        let build = |depth: u8| {
            let mut w = World::new(10.0);
            let start = w.project(FILE, "<module>", 0.1, 9.9);
            let report = w.project(FILE, "report", 0.1, 6.5);
            let load = w.project(FILE, "Reader.load", 2.0, 2.0);
            let crunch = w.project(FILE, "crunch", 4.0, 4.0);
            w.edge(start, report, 6.5);
            w.edge(report, load, 2.0);
            w.edge(report, crunch, 4.0);
            let site = format!("{FILE}::crunch");
            w.code(
                FILE,
                vec![
                    sym("report", 1, 9).calls("reader.load", 3, 0, None).calls("crunch", 4, depth, Some(&site)),
                    sym("Reader.load", 11, 19),
                    sym("crunch", 21, 39),
                ],
            );
            run(&w).iter().flat_map(target_ids).collect::<Vec<_>>()
        };
        assert_eq!(build(0), ["app/calc.py::crunch", "app/calc.py::Reader.load"]);
        // With a loop around a step the function itself is what a fix has to look at.
        assert_eq!(build(1), ["app/calc.py::report"]);
    }

    #[test]
    fn a_dispatcher_gives_way_to_what_it_was_given() {
        let build = |depth: u8| {
            let mut w = World::new(10.0);
            let start = w.project(FILE, "<module>", 0.1, 9.0);
            let call = w.project("app/dispatch.py", "Dispatch.__call__", 0.2, 8.0);
            let paths = w.project(FILE, "paths", 4.0, 4.0);
            let groups = w.project(FILE, "groups", 3.4, 3.4);
            let tiny = w.project(FILE, "tiny", 0.4, 0.4);
            w.edge(start, call, 8.0);
            w.edge(call, paths, 4.0);
            w.edge(call, groups, 3.4);
            w.edge(call, tiny, 0.4);
            w.code("app/dispatch.py", vec![sym("Dispatch.__call__", 1, 9).calls("self.func", 3, depth, None)]);
            w.code(FILE, vec![sym("paths", 1, 9), sym("groups", 11, 19), sym("tiny", 21, 22)]);
            run(&w).iter().flat_map(target_ids).collect::<Vec<_>>()
        };
        assert_eq!(build(0), ["app/calc.py::paths", "app/calc.py::groups"]);
        assert_eq!(build(1), ["app/dispatch.py::Dispatch.__call__"]);
    }

    #[test]
    fn loading_modules_is_not_computing() {
        let mut w = World::new(10.0);
        let start = w.project(FILE, "<module>", 0.0, 10.0);
        let get = w.project("app/lazy.py", "__getattr__", 0.1, 5.0);
        let load = w.func("<frozen importlib._bootstrap>", "_find_and_load", Origin::Runtime, 1.0, 4.9);
        let module = w.project("app/big.py", "<module>", 3.9, 3.9);
        let hot = w.project(FILE, "hot", 4.0, 4.0);
        w.edge(start, get, 5.0);
        w.edge(start, hot, 4.0);
        w.edge(get, module, 3.9);
        w.stack(&[start, get, load], 1.0);
        w.stack(&[start, get, load, module], 3.9);
        w.stack(&[start, get], 0.1);
        w.stack(&[start, hot], 4.0);
        w.code(FILE, vec![sym("hot", 1, 9)]);
        // What the loaded module works out itself is computing, wherever it was asked for.
        assert_eq!(
            run(&w).iter().flat_map(target_ids).collect::<Vec<_>>(),
            ["app/calc.py::hot", "app/big.py::<module>"]
        );
    }

    #[test]
    fn the_call_tree_can_be_read_off_the_stacks_when_there_are_no_edges() {
        let mut w = chain(FILE);
        w.profile.edges.clear();
        w.stack(&[0, 1, 2, 3], 8.5);
        w.stack(&[0, 1, 2], 0.5);
        w.stack(&[0, 1], 0.1);
        w.stack(&[0], 0.1);
        let found = run(&w);
        assert_eq!(found.len(), 1);
        assert_eq!(target_ids(&found[0]), ["app/calc.py::hot"]);
    }

    #[test]
    fn a_pure_python_region_is_a_port_with_a_range_from_the_speedups() {
        let found = run(&chain(FILE));
        let f = &found[0];
        close(f.share, 0.9);
        assert_eq!(f.plays, [PlayKind::NativePort, PlayKind::Algorithm]);
        close(f.estimate.low, 0.9 * (1.0 - 1.0 / 5.0));
        close(f.estimate.high, 0.9 * (1.0 - 1.0 / 40.0));
        assert_eq!(f.estimate.confidence, Level::Medium);
        assert!(f.blockers.is_empty());
        assert_eq!(f.title, "90% of the run is plain computing in `hot`");
        assert!(f.evidence.iter().any(|e| e.label == "hottest function" && e.value.starts_with("leaf")));
    }

    #[test]
    fn a_wrapper_that_is_not_quite_everything_still_walks_down_to_the_hot_function() {
        let mut w = chain(FILE);
        // The deepest function that still holds 80% of its parent's time: hot holds 96% of run.
        w.profile.functions[2].total_s = 9.5;
        w.profile.edges[1].total_s = 9.5;
        w.profile.functions[3].total_s = 9.0;
        w.profile.functions[3].self_s = 9.0;
        w.profile.edges[2].total_s = 9.0;
        let found = run(&w);
        assert_eq!(found.len(), 1);
        // hot is 95% of the run: a wrapper too, and leaf holds 94% of it.
        assert_eq!(target_ids(&found[0]), ["app/calc.py::leaf"]);
    }

    #[test]
    fn a_known_slow_pattern_names_the_smell_and_points_at_its_line() {
        let mut w = chain(FILE);
        with_symbol(&mut w, "leaf", |s| s.smell(SmellKind::NestedLoop, 47));
        let found = run(&w);
        let f = &found[0];
        // The region is `hot`, and the loop is in `leaf`, one call below it: both are named.
        assert_eq!(f.title, "90% of the run goes through `hot`: a loop inside a loop in `leaf`");
        assert!(f.summary.contains("the code of `leaf` shows a loop inside a loop"), "{}", f.summary);
        assert_eq!(f.plays, [PlayKind::Algorithm, PlayKind::NativePort]);
        close(f.estimate.low, 0.9 * 0.3);
        close(f.estimate.high, 0.9 * 0.9);
        assert_eq!(f.estimate.confidence, Level::Medium);
        assert_eq!(f.locations.len(), 1);
        assert_eq!((f.locations[0].file.as_str(), f.locations[0].line), (FILE, 47));
        assert_eq!(target_ids(f), ["app/calc.py::hot"]);
        assert_readable(&found);
    }

    #[test]
    fn a_pattern_on_a_line_that_takes_no_time_is_not_what_is_slow() {
        let mut w = chain(FILE);
        with_symbol(&mut w, "leaf", |s| s.smell(SmellKind::LinearSearchInLoop, 47));
        let leaf = w.profile.functions.iter().position(|f| f.symbol.name == "leaf").unwrap();
        let slow = |w: &World| run(w)[0].title.contains("searching a list inside a loop");
        // Nothing is known about the lines.
        assert!(slow(&w));
        let own = w.profile.functions[leaf].self_s;
        w.profile.functions[leaf].lines = [(45, own * 0.98), (47, own * 0.02)].into();
        assert!(!slow(&w));
        w.profile.functions[leaf].lines = [(45, own * 0.4), (47, own * 0.6)].into();
        assert!(slow(&w));
        // Too little is placed to rule a line out.
        w.profile.functions[leaf].lines = [(45, own * 0.1)].into();
        assert!(slow(&w));
    }

    #[test]
    fn recursion_without_a_memo_is_cured_by_remembering() {
        let mut w = chain(FILE);
        // `hot` has real time of its own here, so its smell counts.
        w.profile.functions[2].self_s = 3.0;
        w.profile.functions[3].self_s = 6.0;
        with_symbol(&mut w, "hot", |s| s.smell(SmellKind::RecursionWithoutMemo, 22));
        let f = &run(&w)[0];
        assert_eq!(f.plays, [PlayKind::Algorithm, PlayKind::Cache]);
        assert!(f.title.contains("a recursive function that repeats the same work"));
    }

    #[test]
    fn a_smell_in_a_function_that_is_not_hot_is_ignored() {
        let mut w = chain(FILE);
        with_symbol(&mut w, "main", |s| s.smell(SmellKind::NestedLoop, 5));
        let f = &run(&w)[0];
        assert_eq!(f.plays, [PlayKind::NativePort, PlayKind::Algorithm]);
        assert!(f.locations.iter().all(|l| l.line != 5));
    }

    #[test]
    fn io_in_the_region_takes_the_port_off_the_table() {
        let mut w = chain(FILE);
        with_symbol(&mut w, "leaf", |s| s.io_effect("open"));
        let f = &run(&w)[0];
        assert_eq!(f.plays, [PlayKind::Algorithm]);
        assert!(f.blockers.iter().any(|b| b == "does I/O: open"), "{:?}", f.blockers);
        close(f.estimate.low, 0.0);
        close(f.estimate.high, 0.45);
        assert_eq!(f.estimate.confidence, Level::Low);
    }

    #[test]
    fn changed_arguments_and_self_state_are_blockers() {
        let mut w = chain(FILE);
        with_symbol(&mut w, "hot", |mut s| {
            s.effects.mutates_params = vec!["rows".into()];
            s.effects.reads_self = vec!["self.cfg".into()];
            s
        });
        let f = &run(&w)[0];
        assert_eq!(f.plays, [PlayKind::Algorithm]);
        assert!(f.blockers.iter().any(|b| b.starts_with("changes its arguments")));
        assert!(f.blockers.iter().any(|b| b.starts_with("uses self state")));
    }

    #[test]
    fn async_generators_variadics_and_non_data_types_are_blockers() {
        let mut w = chain(FILE);
        with_symbol(&mut w, "hot", |mut s| {
            s.is_async = true;
            s.is_generator = true;
            s.params = vec![
                Param { name: "conn".into(), type_hint: Some("Connection".into()), ..Param::default() },
                Param { name: "rows".into(), type_hint: Some("list[dict[str, int]]".into()), ..Param::default() },
                Param { name: "args".into(), variadic: true, ..Param::default() },
            ];
            s
        });
        let f = &run(&w)[0];
        assert_eq!(f.plays, [PlayKind::Algorithm]);
        assert_eq!(f.blockers.len(), 4, "{:?}", f.blockers);
        assert!(f.blockers.iter().any(|b| b == "is async"));
        assert!(f.blockers.iter().any(|b| b.contains("`conn` is annotated `Connection`")));
        assert!(!f.blockers.iter().any(|b| b.contains("`rows`")));
    }

    #[test]
    fn javascript_regions_use_the_smaller_speedups_when_the_region_is_big() {
        let mut w = chain("src/calc.ts");
        w.profile.languages = vec![Language::TypeScript];
        let f = &run(&w)[0];
        assert_eq!(f.plays, [PlayKind::NativePort, PlayKind::Algorithm]);
        close(f.estimate.low, 0.9 * (1.0 - 1.0 / 1.5));
        close(f.estimate.high, 0.9 * (1.0 - 1.0 / 4.0));
    }

    /// main is mostly waiting; `hot` holds `hot_s` of a 10 s run; `fetch` waits on the network.
    fn small_region(file: &str, hot_s: f64) -> World {
        let mut w = World::new(10.0);
        let main = w.project(file, "main", 0.5, 10.0);
        let hot = w.project(file, "hot", hot_s, hot_s);
        let fetch = w.project(file, "fetch", 0.5, 9.0 - hot_s);
        w.edge(main, hot, hot_s);
        w.edge(main, fetch, 9.0 - hot_s);
        let q = |n: &str| format!("{file}::{n}");
        w.code(
            file,
            vec![
                sym("main", 1, 9).calls("hot", 3, 0, Some(&q("hot"))).calls("fetch", 4, 0, Some(&q("fetch"))),
                sym("hot", 21, 39),
                sym("fetch", 41, 60).calls("requests.get", 45, 0, None),
            ],
        );
        w.io(IoKind::Http, 3, 8.5 - hot_s, (file, "fetch", 45), None);
        w
    }

    #[test]
    fn javascript_does_not_start_with_a_port_for_a_small_region() {
        let mut w = small_region("src/calc.ts", 2.5);
        w.profile.languages = vec![Language::TypeScript];
        let found = run(&w);
        assert_eq!(found.len(), 1, "the waiting function is not computing");
        let f = &found[0];
        close(f.share, 0.25);
        assert_eq!(f.plays, [PlayKind::Algorithm, PlayKind::NativePort]);
        // The spec's range for a port (1.5x to 4x), whatever the order of the cures.
        close(f.estimate.low, 0.25 * (1.0 - 1.0 / 1.5));
        close(f.estimate.high, 0.25 * (1.0 - 1.0 / 4.0));
        assert_eq!(f.estimate.confidence, Level::Medium);
        assert!(f.summary.contains("gains little"), "{}", f.summary);
    }

    #[test]
    fn the_javascript_estimate_does_not_jump_at_the_port_first_line() {
        let at = |hot_s: f64| {
            let mut w = small_region("src/calc.ts", hot_s);
            w.profile.languages = vec![Language::TypeScript];
            run(&w).remove(0)
        };
        let (small, big) = (at(2.9), at(3.1));
        assert_eq!(small.plays[0], PlayKind::Algorithm);
        assert_eq!(big.plays[0], PlayKind::NativePort);
        assert_eq!(small.estimate.confidence, big.estimate.confidence);
        // The same formula on both sides: the range per share is the same.
        close(small.estimate.low / small.share, big.estimate.low / big.share);
        close(small.estimate.high / small.share, big.estimate.high / big.share);
    }

    #[test]
    fn a_region_just_under_five_percent_is_not_reported() {
        assert!(run(&small_region(FILE, 0.49)).is_empty());
        assert_eq!(run(&small_region(FILE, 0.5)).len(), 1);
    }

    #[test]
    fn a_smell_in_code_that_is_not_hot_creates_no_finding() {
        let mut w = small_region(FILE, 0.4);
        with_symbol(&mut w, "hot", |s| s.smell(SmellKind::NestedLoop, 30).smell(SmellKind::SortInLoop, 31));
        assert!(run(&w).is_empty());
        assert!(crate::detect(&w.input()).is_empty());
    }

    #[test]
    fn time_spent_waiting_is_not_computing() {
        // `fetch` is 90% of the run but all of it is waiting.
        let w = small_region(FILE, 1.0);
        let found = run(&w);
        assert_eq!(found.len(), 1);
        assert_eq!(target_ids(&found[0]), ["app/calc.py::hot"]);
    }

    #[test]
    fn two_separate_regions_are_two_findings() {
        let mut w = World::new(10.0);
        let main = w.project(FILE, "main", 0.5, 10.0);
        let a = w.project(FILE, "parse", 5.0, 5.0);
        let b = w.project(FILE, "render", 4.5, 4.5);
        w.edge(main, a, 5.0);
        w.edge(main, b, 4.5);
        w.code(
            FILE,
            vec![
                sym("main", 1, 9).calls("parse", 3, 0, Some("app/calc.py::parse")).calls(
                    "render",
                    4,
                    0,
                    Some("app/calc.py::render"),
                ),
                sym("parse", 21, 39),
                sym("render", 41, 60),
            ],
        );
        let found = run(&w);
        let mut ids: Vec<String> = found.iter().map(|f| f.id.clone()).collect();
        ids.sort();
        assert_eq!(ids, ["hot-compute:app/calc.py::parse", "hot-compute:app/calc.py::render"]);
    }

    #[test]
    fn time_inside_a_library_is_left_to_the_library_detector() {
        let mut w = World::new(10.0);
        let main = w.project(FILE, "main", 0.5, 10.0);
        let hot = w.project(FILE, "hot", 0.3, 3.0);
        let lib = w.library("numpy", "dot", 2.7, 2.7);
        w.edge(main, hot, 3.0);
        w.edge(hot, lib, 2.7);
        w.code(FILE, vec![sym("main", 1, 9).calls("hot", 3, 0, Some("app/calc.py::hot")), sym("hot", 21, 39)]);
        assert!(run(&w).is_empty());
    }

    #[test]
    fn turning_native_ports_off_leaves_the_algorithm_play_and_a_modest_estimate() {
        let mut w = chain(FILE);
        w.config.plays.native = NativeMode::Never;
        let f = &run(&w)[0];
        assert_eq!(f.plays, [PlayKind::Algorithm]);
        close(f.estimate.high, 0.45);
        let all = crate::detect(&w.input());
        assert_eq!(all[0].plays, [PlayKind::Algorithm]);
    }

    #[test]
    fn data_types_are_recognised_in_python_and_typescript_annotations() {
        for ok in [
            "int",
            "list[int]",
            "dict[str, list[float]]",
            "Optional[str]",
            "number[]",
            "Record<string, number>",
            "Uint8Array",
        ] {
            assert!(is_data_type(ok), "{ok}");
        }
        for bad in ["Connection", "requests.Session", "Callable[[int], int]", "list[Row]"] {
            assert!(!is_data_type(bad), "{bad}");
        }
    }

    /// `rank` (own `own_s` of a 10 s run) calls `numpy.dot`, which takes `lib_s`.
    fn with_library(lib_s: f64) -> World {
        let mut w = World::new(10.0);
        let main = w.project(FILE, "main", 0.5, 10.0);
        let hot = w.project(FILE, "hot", 9.0 - lib_s, 9.0);
        let lib = w.library("numpy", "dot", lib_s, lib_s);
        w.edge(main, hot, 9.0);
        w.edge(hot, lib, lib_s);
        w.code(FILE, vec![sym("main", 1, 9).calls("hot", 3, 0, Some("app/calc.py::hot")), sym("hot", 21, 39)]);
        w
    }

    #[test]
    fn a_smell_in_a_root_that_barely_runs_does_not_explain_the_time_of_its_child() {
        // main -> run -> hot (self 0.01, a nested loop on line 14) -> leaf (self 8.99, no smell).
        let mut w = chain(FILE);
        w.profile.functions[2].self_s = 0.01;
        w.profile.functions[3].self_s = 8.99;
        with_symbol(&mut w, "hot", |s| s.smell(SmellKind::NestedLoop, 14));
        let f = &run(&w)[0];
        assert_eq!(target_ids(f), ["app/calc.py::hot"]);
        assert_eq!(f.title, "90% of the run is plain computing in `hot`");
        assert_eq!(f.plays, [PlayKind::NativePort, PlayKind::Algorithm]);
        assert!(f.locations.iter().all(|l| l.line != 14), "{:?}", f.locations);
        close(f.estimate.low, 0.9 * (1.0 - 1.0 / 5.0));
    }

    #[test]
    fn a_smell_in_the_function_that_burns_the_time_is_taken_even_when_it_is_the_root() {
        let mut w = chain(FILE);
        w.profile.functions[2].self_s = 8.0;
        w.profile.functions[3].self_s = 1.0;
        with_symbol(&mut w, "hot", |s| s.smell(SmellKind::SortInLoop, 30));
        let f = &run(&w)[0];
        assert_eq!(f.title, "90% of the run goes to sorting inside a loop in `hot`");
        assert_eq!(f.locations.len(), 1);
        assert_eq!(f.locations[0].line, 30);
    }

    #[test]
    fn a_region_mostly_inside_libraries_is_not_computing() {
        // rank: 3 s of its own, 3 s in pandas, 3 s in numpy, of a 10 s run.
        let mut w = World::new(10.0);
        let main = w.project(FILE, "main", 1.0, 10.0);
        let rank = w.project(FILE, "rank", 3.0, 9.0);
        let pandas = w.library("pandas", "merge", 3.0, 3.0);
        let numpy = w.library("numpy", "dot", 3.0, 3.0);
        w.edge(main, rank, 9.0);
        w.edge(rank, pandas, 3.0);
        w.edge(rank, numpy, 3.0);
        w.code(FILE, vec![sym("main", 1, 9).calls("rank", 3, 0, Some("app/calc.py::rank")), sym("rank", 21, 39)]);
        assert!(run(&w).is_empty());
    }

    #[test]
    fn a_stack_that_passes_two_libraries_counts_once() {
        // One stack through pandas and numpy: 2 s, which is 22% of `hot`, not 44%.
        let mut w = World::new(10.0);
        let main = w.project(FILE, "main", 1.0, 10.0);
        let hot = w.project(FILE, "hot", 7.0, 9.0);
        let pandas = w.library("pandas", "merge", 0.0, 2.0);
        let numpy = w.library("numpy", "dot", 2.0, 2.0);
        w.edge(main, hot, 9.0);
        w.stack(&[main, hot], 7.0);
        w.stack(&[main, hot, pandas, numpy], 2.0);
        w.stack(&[main], 1.0);
        w.code(FILE, vec![sym("main", 1, 9).calls("hot", 3, 0, Some("app/calc.py::hot")), sym("hot", 21, 39)]);
        let f = &run(&w)[0];
        assert_eq!(target_ids(f), ["app/calc.py::hot"]);
        assert!(f.blockers.iter().any(|b| b.starts_with("calls into")), "{:?}", f.blockers);
    }

    #[test]
    fn library_time_is_not_sped_up_by_a_port() {
        // 5% of the run is in numpy: under the blocker line, so a port is offered, but only the rest speeds up.
        let f = &run(&with_library(0.45))[0];
        assert_eq!(f.plays, [PlayKind::NativePort, PlayKind::Algorithm]);
        assert!(f.blockers.is_empty());
        close(f.share, 0.9);
        close(f.estimate.low, 0.855 * (1.0 - 1.0 / 5.0));
        close(f.estimate.high, 0.855 * (1.0 - 1.0 / 40.0));
        assert!(f.estimate.high < 0.9 * (1.0 - 1.0 / 40.0));
        assert!(f.evidence.iter().any(|e| e.label == "time inside libraries it calls" && e.value.contains("numpy")));
        assert!(f.estimate.basis.contains("inside libraries"), "{}", f.estimate.basis);
        assert_readable(std::slice::from_ref(f));
    }

    #[test]
    fn a_library_part_that_matters_is_a_blocker_for_the_port() {
        // 2.6 of 9 s (29%) is in numpy: still the project's computing, but a port cannot take it.
        let f = &run(&with_library(2.6))[0];
        assert_eq!(f.plays, [PlayKind::Algorithm]);
        assert!(f.blockers.iter().any(|b| b.starts_with("calls into numpy")), "{:?}", f.blockers);
        assert_eq!(f.estimate.confidence, Level::Low);
        // 2.8 of 9 s is over the line: the library detector's business.
        assert!(run(&with_library(2.8)).is_empty());
    }

    /// main calls `f1` and `f2` (4 s each), and both call `shared`, which holds nearly all of it.
    fn diamond() -> World {
        let mut w = World::new(10.0);
        let main = w.project(FILE, "main", 2.0, 10.0);
        let f1 = w.project(FILE, "f1", 0.1, 4.0);
        let f2 = w.project(FILE, "f2", 0.1, 4.0);
        let shared = w.project(FILE, "shared", 7.8, 7.8);
        w.edge(main, f1, 4.0);
        w.edge(main, f2, 4.0);
        w.edge(f1, shared, 3.9);
        w.edge(f2, shared, 3.9);
        let q = |n: &str| format!("{FILE}::{n}");
        w.code(
            FILE,
            vec![
                sym("main", 1, 9).calls("f1", 3, 0, Some(&q("f1"))).calls("f2", 4, 0, Some(&q("f2"))),
                sym("f1", 11, 19).calls("shared", 13, 0, Some(&q("shared"))),
                sym("f2", 21, 29).calls("shared", 23, 0, Some(&q("shared"))),
                sym("shared", 31, 49),
            ],
        );
        w
    }

    #[test]
    fn two_callers_of_one_helper_are_two_regions_and_the_helper_is_not_a_third() {
        let w = diamond();
        let found = run(&w);
        let mut ids: Vec<&str> = found.iter().map(|f| f.id.as_str()).collect();
        ids.sort_unstable();
        // The outermost function that holds each caller's time. The helper's own total (7.8 s) adds
        // the two callers' time, so it is not a region: it sits inside both.
        assert_eq!(ids, ["hot-compute:app/calc.py::f1", "hot-compute:app/calc.py::f2"]);
        close(found.iter().map(|f| f.share).sum::<f64>(), 0.8);
        // The full pipeline keeps both: waiting is not involved and neither reaches the other.
        assert_eq!(crate::detect(&w.input()).len(), 2);
    }

    #[test]
    fn a_chain_stops_at_the_outermost_function_that_holds_the_time_not_at_the_leaf() {
        // The same rule on a plain chain: `leaf` holds 94% of `hot`, and the target is still `hot`.
        let found = run(&chain(FILE));
        assert_eq!(target_ids(&found[0]), ["app/calc.py::hot"]);
    }

    #[test]
    fn a_program_that_is_only_main_is_never_offered_a_port() {
        let mut w = World::new(10.0);
        w.project(FILE, "main", 9.5, 9.5);
        w.code(FILE, vec![sym("main", 1, 30)]);
        let found = run(&w);
        assert_eq!(found.len(), 1);
        let f = &found[0];
        assert_eq!(f.plays, [PlayKind::Algorithm]);
        assert!(f.blockers.iter().any(|b| b.contains("entry point")), "{:?}", f.blockers);
        assert_eq!(f.estimate.confidence, Level::Low);
        // Also with a smell in it: the port stays off the list.
        with_symbol(&mut w, "main", |s| s.smell(SmellKind::NestedLoop, 5));
        assert_eq!(run(&w)[0].plays, [PlayKind::Algorithm]);
    }

    #[test]
    fn with_the_better_algorithm_turned_off_a_smell_region_is_estimated_as_a_port() {
        let mut w = chain(FILE);
        with_symbol(&mut w, "leaf", |s| s.smell(SmellKind::NestedLoop, 47));
        w.config.plays.disabled = vec![PlayKind::Algorithm];
        let f = &run(&w)[0];
        assert_eq!(f.plays, [PlayKind::NativePort]);
        close(f.estimate.low, 0.9 * (1.0 - 1.0 / 5.0));
        close(f.estimate.high, 0.9 * (1.0 - 1.0 / 40.0));
        assert!(f.summary.contains("Rust"), "{}", f.summary);
        // With neither cure left, there is nothing to recommend.
        w.config.plays.native = NativeMode::Never;
        assert!(run(&w).is_empty());
    }

    #[test]
    fn recursion_with_the_better_algorithm_turned_off_is_cured_by_a_cache_in_the_text_too() {
        let mut w = chain(FILE);
        w.profile.functions[2].self_s = 3.0;
        w.profile.functions[3].self_s = 6.0;
        with_symbol(&mut w, "hot", |s| s.smell(SmellKind::RecursionWithoutMemo, 22));
        w.config.plays.disabled = vec![PlayKind::Algorithm];
        let f = &run(&w)[0];
        assert_eq!(f.plays, [PlayKind::Cache]);
        assert!(f.summary.contains("Remembering") && !f.summary.contains("better algorithm"), "{}", f.summary);
        assert!(f.estimate.basis.contains("Remembering"), "{}", f.estimate.basis);
    }

    #[test]
    fn a_small_javascript_region_with_only_the_port_left_is_low_confidence() {
        let mut w = small_region("src/calc.ts", 2.5);
        w.profile.languages = vec![Language::TypeScript];
        w.config.plays.disabled = vec![PlayKind::Algorithm];
        let f = &run(&w)[0];
        assert_eq!(f.plays, [PlayKind::NativePort]);
        assert_eq!(f.estimate.confidence, Level::Low);
    }
}
