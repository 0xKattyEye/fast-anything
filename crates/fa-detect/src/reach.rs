//! Who can reach whom in the code map, computed once, and the rule for when two findings explain
//! the same measured time. Shared by de-duplication, the plan and the hot-compute detector.

use crate::ctx::{FxHashMap, GraphIndex, with_joined_id};
use fa_core::Graph;
use fa_core::finding::Finding;
use fa_core::graph::{Effects, Symbol};
use std::cell::RefCell;

/// Compact growable bitset over dense node indices.
#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct BitSet {
    words: Vec<u64>,
}

impl Clone for BitSet {
    #[inline]
    fn clone(&self) -> Self {
        Self { words: self.words.clone() }
    }

    #[inline]
    fn clone_from(&mut self, source: &Self) {
        self.words.clear();
        self.words.extend_from_slice(&source.words);
    }
}

impl BitSet {
    pub(crate) fn with_capacity_bits(bits: usize) -> Self {
        Self { words: Vec::with_capacity(bits.div_ceil(64)) }
    }

    pub(crate) fn with_bit(bit: usize, total_bits: usize) -> Self {
        let mut out = Self { words: vec![0; total_bits.div_ceil(64).max((bit / 64) + 1)] };
        out.words[bit / 64] = 1_u64 << (bit & 63);
        out
    }

    #[inline]
    pub(crate) fn insert(&mut self, bit: usize) -> bool {
        let word = bit / 64;
        if word >= self.words.len() {
            self.words.resize(word + 1, 0);
        }
        let mask = 1_u64 << (bit & 63);
        let prev = self.words[word];
        self.words[word] = prev | mask;
        (prev & mask) == 0
    }

    #[inline]
    pub(crate) fn contains(&self, bit: usize) -> bool {
        self.words.get(bit / 64).is_some_and(|w| ((w >> (bit & 63)) & 1) != 0)
    }

    pub(crate) fn or_with(&mut self, other: &BitSet) {
        if other.words.len() > self.words.len() {
            self.words.resize(other.words.len(), 0);
        }
        for (dst, &src) in self.words.iter_mut().zip(&other.words) {
            *dst |= src;
        }
    }

    #[inline]
    pub(crate) fn words(&self) -> &[u64] {
        &self.words
    }

    #[inline]
    pub(crate) fn words_mut(&mut self) -> &mut Vec<u64> {
        &mut self.words
    }

    pub(crate) fn for_each_bit(&self, mut f: impl FnMut(usize)) {
        for (wi, &word) in self.words.iter().enumerate() {
            let mut w = word;
            let base = wi * 64;
            while w != 0 {
                let tz = w.trailing_zeros() as usize;
                f(base + tz);
                w &= w - 1;
            }
        }
    }
}

struct GraphNodes<'g> {
    symbols: Vec<Option<&'g Symbol>>,
    callees: Vec<Vec<u32>>,
}

/// The call graph as an interned dense index with lazy bitset reachability.
///
/// `Graph::reachable` rescans the whole map on every step, which is far too slow when it is asked
/// for every finding. This index reads the map once, interns symbol ids to dense `u32` slots,
/// caches reachable sets lazily as compact [`BitSet`]s, and answers deep-purity queries via a
/// single lazy reverse breadth-first walk.
pub(crate) struct Reach<'g> {
    graph: GraphIndex<'g>,
    nodes: RefCell<GraphNodes<'g>>,
    by_id: RefCell<FxHashMap<String, u32>>,
    by_parts: RefCell<FxHashMap<(&'g str, &'g str), u32>>,
    cache: RefCell<Vec<Option<BitSet>>>,
    impure_desc: RefCell<Option<Vec<bool>>>,
}

impl<'g> Reach<'g> {
    /// Reads every symbol's resolved calls. When two symbols share an id the first one wins, like
    /// `Graph::find`.
    pub fn new(graph: &'g Graph) -> Reach<'g> {
        let graph_index = GraphIndex::new(graph);
        let est_syms: usize = graph.files.iter().map(|f| f.symbols.len()).sum();
        let mut symbols: Vec<Option<&'g Symbol>> = Vec::with_capacity(est_syms);
        let mut by_id: FxHashMap<String, u32> = FxHashMap::default();
        let mut by_parts: FxHashMap<(&'g str, &'g str), u32> =
            FxHashMap::with_capacity_and_hasher(est_syms, Default::default());
        let mut callees: Vec<Vec<u32>> = Vec::with_capacity(est_syms);
        let mut seen_callees = BitSet::with_capacity_bits(est_syms);

        for (file, sym) in graph.symbols() {
            let (idx, newly_inserted) = if let Some(&existing) = by_parts.get(&(file.path.as_str(), sym.name.as_str()))
            {
                (existing as usize, false)
            } else {
                let existing = with_joined_id(file.path.as_str(), sym.name.as_str(), |id| by_id.get(id).copied());
                if let Some(existing) = existing {
                    let idx = existing as usize;
                    by_parts.insert((file.path.as_str(), sym.name.as_str()), existing);
                    if symbols[idx].is_none() {
                        symbols[idx] = Some(sym);
                    }
                    (idx, true)
                } else {
                    let idx = symbols.len();
                    by_parts.insert((file.path.as_str(), sym.name.as_str()), idx as u32);
                    symbols.push(Some(sym));
                    callees.push(Vec::new());
                    (idx, true)
                }
            };

            if !newly_inserted || sym.calls.is_empty() {
                continue;
            }
            if sym.calls.len() <= 8 {
                let mut out: [Option<&str>; 8] = [None; 8];
                let mut out_len = 0usize;
                for c in sym.calls.iter().filter_map(|c| c.resolved.as_deref()) {
                    if !out[..out_len].iter().any(|seen| *seen == Some(c)) {
                        out[out_len] = Some(c);
                        out_len += 1;
                    }
                }
                if out_len == 0 {
                    continue;
                }
                let mut targets = Vec::with_capacity(out_len);
                for &target in &out[..out_len] {
                    let target = target.unwrap();
                    let target_idx = intern_target(target, &mut symbols, &mut by_id, &by_parts, &mut callees);
                    targets.push(target_idx);
                }
                callees[idx] = targets;
            } else {
                let mut targets = Vec::new();
                let mut touched = Vec::new();
                for c in sym.calls.iter().filter_map(|c| c.resolved.as_deref()) {
                    let target_idx = intern_target(c, &mut symbols, &mut by_id, &by_parts, &mut callees);
                    if seen_callees.insert(target_idx as usize) {
                        touched.push(target_idx as usize);
                        targets.push(target_idx);
                    }
                }
                for bit in touched {
                    clear_bit(&mut seen_callees, bit);
                }
                callees[idx] = targets;
            }
        }

        let n = symbols.len();
        Reach {
            graph: graph_index,
            nodes: RefCell::new(GraphNodes { symbols, callees }),
            by_id: RefCell::new(by_id),
            by_parts: RefCell::new(by_parts),
            cache: RefCell::new(vec![None; n]),
            impure_desc: RefCell::new(None),
        }
    }

    #[inline]
    pub(crate) fn graph(&self) -> &GraphIndex<'g> {
        &self.graph
    }

    #[inline]
    pub(crate) fn symbol(&self, id: u32) -> Option<&'g Symbol> {
        self.nodes.borrow().symbols.get(id as usize).copied().flatten()
    }

    /// Interns `(file, name)` without allocating on hits for known graph symbols.
    pub(crate) fn intern_parts(&self, file: &str, name: &str) -> u32 {
        if let Some(&existing) = self.by_parts.borrow().get(&(file, name)) {
            return existing;
        }
        if let Some((file_idx, sym)) = self.graph.find_parts(file, name)
            && let Some(&existing) = self.by_parts.borrow().get(&(file_idx.path.as_str(), sym.name.as_str()))
        {
            return existing;
        }
        self.intern(&format!("{file}::{name}"))
    }

    /// Interns an arbitrary symbol id string.
    pub(crate) fn intern(&self, id: &str) -> u32 {
        if let Some((file, name)) = id.split_once("::")
            && let Some(&existing) = self.by_parts.borrow().get(&(file, name))
        {
            return existing;
        }
        if let Some(&existing) = self.by_id.borrow().get(id) {
            return existing;
        }
        let mut nodes = self.nodes.borrow_mut();
        let mut by_id = self.by_id.borrow_mut();
        if let Some(&existing) = by_id.get(id) {
            return existing;
        }
        let idx = nodes.symbols.len() as u32;
        by_id.insert(id.to_string(), idx);
        nodes.symbols.push(None);
        nodes.callees.push(Vec::new());
        drop(by_id);
        drop(nodes);
        self.cache.borrow_mut().push(None);
        idx
    }

    fn compute_reach_bits(&self, start: u32) -> BitSet {
        let mut cache = self.cache.borrow_mut();
        if let Some(hit) = cache.get(start as usize).and_then(Option::as_ref) {
            return hit.clone();
        }
        let nodes = self.nodes.borrow();
        let n = nodes.symbols.len();
        let mut bits = BitSet::with_bit(start as usize, n);
        let mut queue: Vec<u32> = Vec::with_capacity(32);
        queue.push(start);
        let mut head = 0;
        while head < queue.len() {
            let cur = queue[head];
            head += 1;
            if cur != start
                && let Some(Some(sub)) = cache.get(cur as usize)
            {
                bits.or_with(sub);
                continue;
            }
            for &next in &nodes.callees[cur as usize] {
                if bits.insert(next as usize) {
                    queue.push(next);
                }
            }
        }
        if let Some(slot) = cache.get_mut(start as usize) {
            *slot = Some(bits.clone());
        }
        bits
    }

    /// Runs `f` on the cached reachable bitset of `id` without cloning it.
    pub(crate) fn with_reach_bits<R>(&self, id: u32, f: impl FnOnce(&BitSet) -> R) -> R {
        {
            let cache = self.cache.borrow();
            if let Some(Some(bits)) = cache.get(id as usize) {
                return f(bits);
            }
        }
        let computed = self.compute_reach_bits(id);
        f(&computed)
    }

    /// Returns whether `id` and everything it reaches have no purity-breaking effects.
    /// Equivalent to `self.deep_effects(id).is_pure()` without cloning or allocating.
    pub(crate) fn is_deep_pure(&self, id: u32) -> bool {
        if self.symbol(id).is_some_and(|s| !s.effects.is_pure()) {
            return false;
        }
        let mut impure_guard = self.impure_desc.borrow_mut();
        let impure = impure_guard.get_or_insert_with(|| {
            let nodes = self.nodes.borrow();
            let n = nodes.symbols.len();
            let mut rev: Vec<Vec<u32>> = vec![Vec::new(); n];
            for (u, targets) in nodes.callees.iter().enumerate() {
                for &v in targets {
                    rev[v as usize].push(u as u32);
                }
            }
            let mut has_impure = vec![false; n];
            let mut queue: Vec<u32> = Vec::new();
            for (u, sym) in nodes.symbols.iter().enumerate() {
                if let Some(sym) = sym
                    && (!sym.effects.io.is_empty()
                        || !sym.effects.nondeterministic.is_empty()
                        || !sym.effects.writes_global.is_empty())
                {
                    has_impure[u] = true;
                    queue.push(u as u32);
                }
            }
            let mut head = 0;
            while head < queue.len() {
                let cur = queue[head];
                head += 1;
                for &caller in &rev[cur as usize] {
                    if !has_impure[caller as usize] {
                        has_impure[caller as usize] = true;
                        queue.push(caller);
                    }
                }
            }
            has_impure
        });
        !impure.get(id as usize).copied().unwrap_or(false)
    }

    /// Populates `out` with the sorted, deduplicated `reads_global` effects across `id` and
    /// everything it reaches. Returns `false` immediately without traversing if `id` is not
    /// deep-pure or no reachable symbol reads global state.
    pub(crate) fn deep_reads_global_if_pure(&self, id: u32, out: &mut Vec<String>) -> bool {
        if !self.is_deep_pure(id) {
            return false;
        }
        // Fast check: if no symbol in the graph has `reads_global`, nothing reachable can either.
        let nodes = self.nodes.borrow();
        if !nodes.symbols.iter().flatten().any(|s| !s.effects.reads_global.is_empty()) {
            return true;
        }
        out.clear();
        self.with_reach_bits(id, |bits| {
            bits.for_each_bit(|b| {
                if let Some(sym) = nodes.symbols[b] {
                    out.extend(sym.effects.reads_global.iter().cloned());
                }
            });
        });
        out.sort();
        out.dedup();
        true
    }
}

#[inline]
fn clear_bit(bits: &mut BitSet, bit: usize) {
    let word = bit / 64;
    if let Some(slot) = bits.words.get_mut(word) {
        *slot &= !(1_u64 << (bit & 63));
    }
}

fn intern_target<'g>(
    target: &str,
    symbols: &mut Vec<Option<&'g Symbol>>,
    by_id: &mut FxHashMap<String, u32>,
    by_parts: &FxHashMap<(&'g str, &'g str), u32>,
    callees: &mut Vec<Vec<u32>>,
) -> u32 {
    if let Some((file, name)) = target.split_once("::")
        && let Some(&idx) = by_parts.get(&(file, name))
    {
        return idx;
    }
    if let Some(&idx) = by_id.get(target) {
        return idx;
    }
    let idx = symbols.len() as u32;
    by_id.insert(target.to_string(), idx);
    symbols.push(None);
    callees.push(Vec::new());
    idx
}

impl Reach<'_> {
    /// The effects of `id` together with those of everything it reaches: the same answer as
    /// `Graph::deep_effects`, without its rescans. Only `id` itself contributes the effects on its
    /// own arguments and `self`, because those do not travel up the call chain.
    pub fn deep_effects(&self, id: &str) -> Effects {
        let root = self.intern(id);
        let mut all = Effects::default();
        let nodes = self.nodes.borrow();
        self.with_reach_bits(root, |bits| {
            bits.for_each_bit(|b| {
                let Some(s) = nodes.symbols[b] else { return };
                let e = &s.effects;
                all.io.extend(e.io.iter().cloned());
                all.nondeterministic.extend(e.nondeterministic.iter().cloned());
                all.writes_global.extend(e.writes_global.iter().cloned());
                all.reads_global.extend(e.reads_global.iter().cloned());
                if b == root as usize {
                    all.mutates_params.extend(e.mutates_params.iter().cloned());
                    all.reads_self.extend(e.reads_self.iter().cloned());
                    all.writes_self.extend(e.writes_self.iter().cloned());
                }
            });
        });
        for list in [&mut all.io, &mut all.nondeterministic, &mut all.writes_global, &mut all.reads_global] {
            list.sort();
            list.dedup();
        }
        all
    }
}

/// What kind of time a finding explains. Findings of different classes never explain the same
/// time, so they may share targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    /// Waiting on the outside world. The time belongs to outside-call groups, and each group has
    /// exactly one site, so two waiting findings share time only when they share the target.
    Waiting,
    /// Computing, converting, copying: the time of a function includes everything it calls, so a
    /// finding about a caller covers the time of a finding about its callee.
    Computing,
    /// Start-up, tests and memory: they have no call tree to overlap in.
    Other,
}

/// The class of the findings one detector makes. An unknown detector counts as computing, the
/// widest reading.
pub(crate) fn class_of(detector: &str) -> Class {
    match detector {
        "n-plus-one" | "repeated-io" | "sequential-waits" => Class::Waiting,
        "slow-startup" | "slow-tests" | "memory-churn" => Class::Other,
        _ => Class::Computing,
    }
}

/// A finding reduced to what decides whether it overlaps another: its class, its targets and the
/// symbols those targets reach.
pub(crate) struct Claim {
    class: Class,
    id: String,
    targets: Vec<u32>,
    reach: BitSet,
}

impl Claim {
    /// The claim of `f`. Only computing findings need the reach set, so it is built only for them.
    pub fn new(f: &Finding, reach: &Reach<'_>) -> Claim {
        let class = class_of(&f.detector);
        let targets: Vec<u32> = f.targets.iter().map(|t| reach.intern_parts(&t.file, &t.name)).collect();
        let mut reach_set = BitSet::default();
        if class == Class::Computing {
            for &t in &targets {
                reach.with_reach_bits(t, |bits| reach_set.or_with(bits));
            }
        }
        Claim { class, id: f.id.clone(), targets, reach: reach_set }
    }

    /// Whether the two findings explain the same measured time.
    ///
    /// Waiting findings do when they have a target in common (the same loop and the same calls);
    /// two waits at different sites are different time even on one call chain. Computing findings
    /// do when one's target is reachable from the other's, because a function's total time
    /// contains its callees' time. The rest only when they are the same finding.
    pub fn same_time(&self, other: &Claim) -> bool {
        if self.id == other.id {
            return true;
        }
        if self.class != other.class || self.targets.is_empty() || other.targets.is_empty() {
            return false;
        }
        match self.class {
            Class::Waiting => self.targets.iter().any(|t| other.targets.contains(t)),
            Class::Computing => {
                self.targets.iter().any(|&t| other.reach.contains(t as usize))
                    || other.targets.iter().any(|&t| self.reach.contains(t as usize))
            }
            Class::Other => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fa_core::Language;
    use fa_core::graph::{CallSite, FileIndex};

    fn call(target: &str) -> CallSite {
        CallSite { callee: target.into(), line: 1, resolved: Some(target.into()), ..CallSite::default() }
    }

    #[test]
    fn reach_handles_cycles_forward_refs_and_deep_purity() {
        // a -> b -> c -> b (cycle), c also calls d (forward ref, reads_global only), e calls f (io)
        let graph = Graph {
            files: vec![FileIndex {
                path: "m.py".into(),
                language: Language::Python,
                hash: String::new(),
                lines: 50,
                parse_errors: 0,
                imports: vec![],
                symbols: vec![
                    Symbol {
                        name: "a".into(),
                        line: 1,
                        end_line: 5,
                        calls: vec![call("m.py::b")],
                        ..Symbol::default()
                    },
                    Symbol {
                        name: "b".into(),
                        line: 6,
                        end_line: 10,
                        calls: vec![call("m.py::c")],
                        ..Symbol::default()
                    },
                    Symbol {
                        name: "c".into(),
                        line: 11,
                        end_line: 15,
                        calls: vec![call("m.py::b"), call("m.py::d")],
                        ..Symbol::default()
                    },
                    Symbol {
                        name: "e".into(),
                        line: 21,
                        end_line: 25,
                        calls: vec![call("m.py::f")],
                        ..Symbol::default()
                    },
                    Symbol { name: "d".into(), line: 16, end_line: 20, ..Symbol::default() },
                    Symbol {
                        name: "f".into(),
                        line: 26,
                        end_line: 30,
                        effects: Effects { io: vec!["open".into()], ..Effects::default() },
                        ..Symbol::default()
                    },
                ],
            }],
        };
        let reach = Reach::new(&graph);
        let a = reach.intern_parts("m.py", "a");
        let d = reach.intern_parts("m.py", "d");
        let e = reach.intern_parts("m.py", "e");
        let missing = reach.intern("m.py::unknown");

        let mut bits_a = BitSet::default();
        reach.with_reach_bits(a, |b| bits_a.clone_from(b));
        assert!(bits_a.contains(a as usize));
        assert!(bits_a.contains(reach.intern_parts("m.py", "b") as usize));
        assert!(bits_a.contains(reach.intern_parts("m.py", "c") as usize));
        assert!(bits_a.contains(d as usize));
        assert!(!bits_a.contains(e as usize));
        assert!(reach.with_reach_bits(missing, |b| {
            b.contains(missing as usize) && b.words().iter().map(|w| w.count_ones()).sum::<u32>() == 1
        }));

        assert!(reach.is_deep_pure(a));
        assert!(reach.is_deep_pure(d));
        assert!(!reach.is_deep_pure(e));
        let mut reads = Vec::new();
        assert!(reach.deep_reads_global_if_pure(a, &mut reads));
        assert!(reads.is_empty());
        assert!(!reach.deep_reads_global_if_pure(e, &mut reads));
    }
}
