//! Who pays for time spent below project code: which project function was the innermost one on the
//! stack when a library or runtime function was running.

use crate::ctx::FxHashMap;
use crate::serialization::family;
#[cfg(test)]
use fa_core::profile::FunctionStat;
use fa_core::profile::{Origin, Profile};
#[cfg(test)]
use std::collections::BTreeMap;

/// Non-project attribution bucket: either a library package name or a serialization family.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub(crate) enum BucketKey<'p> {
    Library(&'p str),
    Family(&'static str),
}

impl BucketKey<'_> {
    pub(crate) fn label(self) -> String {
        match self {
            BucketKey::Library(name) => name.to_string(),
            BucketKey::Family(name) => name.to_string(),
        }
    }
}

/// Precomputed classification of one function in `Profile::functions`.
#[derive(Clone, Copy)]
pub(crate) struct FnMeta<'p> {
    pub(crate) is_project: bool,
    pub(crate) bucket: Option<BucketKey<'p>>,
    pub(crate) serial_family: Option<&'static str>,
    pub(crate) library: Option<&'p str>,
    pub(crate) named_library: Option<&'p str>,
    pub(crate) is_importer: bool,
    pub(crate) is_idle: bool,
}

/// Which attributions a [`StackSummary`] pass should compute.
#[derive(Clone, Copy, Default)]
pub(crate) struct StackNeeds {
    pub(crate) idle: bool,
    pub(crate) loading: bool,
    pub(crate) foreign: bool,
    pub(crate) serial: bool,
    pub(crate) serial_first: bool,
    pub(crate) library: bool,
}

impl StackNeeds {
    pub(crate) const HOT_COMPUTE: Self =
        Self { idle: false, loading: true, foreign: true, serial: false, serial_first: false, library: false };
    pub(crate) const SERIALIZATION: Self =
        Self { idle: false, loading: false, foreign: false, serial: true, serial_first: false, library: false };
    pub(crate) const LIBRARY: Self =
        Self { idle: false, loading: false, foreign: false, serial: false, serial_first: false, library: true };
    pub(crate) const REREAD: Self =
        Self { idle: false, loading: false, foreign: false, serial: false, serial_first: true, library: false };
}

/// Single-pass attribution summary over `Profile::stacks` (or `Profile::edges` when there are no
/// stacks), shared across all detectors in one `fa_detect::detect` call.
pub(crate) struct StackSummary<'p> {
    pub(crate) idle_s: f64,
    /// Share of each project function's stacks where a module is being loaded below it.
    pub(crate) loading: Vec<f64>,
    /// Seconds below each project function in ANY library or serializer bucket (counted once per stack).
    pub(crate) foreign_any: Vec<f64>,
    /// Seconds below each project function broken down by library / serializer bucket.
    pub(crate) foreign: Vec<Vec<(BucketKey<'p>, f64)>>,
    /// Seconds below each project function in ANY serialization family (counted once per stack).
    pub(crate) serial_any: Vec<f64>,
    /// Seconds below each project function in the FIRST serialization family seen below it.
    pub(crate) serial_first: Vec<f64>,
    /// Seconds below each project function broken down by serialization family.
    pub(crate) serial_by_family: Vec<Vec<(&'static str, f64)>>,
    /// Seconds below each project function in the FIRST library package seen below it.
    pub(crate) library_by_owner: Vec<Vec<(&'p str, f64)>>,
    /// Named library leaf functions charged to `(innermost_project_owner, package)`.
    pub(crate) library_leaves: FxHashMap<(u32, &'p str), Vec<(&'p str, f64)>>,
}

fn coalesce_sorted<K: Ord + Copy>(rows: &mut Vec<(K, f64)>) {
    if rows.len() <= 1 {
        return;
    }
    // Stable sort preserves key order while keeping exact float accumulation order per key.
    rows.sort_by_key(|(k, _)| *k);
    let mut write = 0;
    for read in 1..rows.len() {
        if rows[read].0 == rows[write].0 {
            rows[write].1 += rows[read].1;
        } else {
            write += 1;
            rows[write] = rows[read];
        }
    }
    rows.truncate(write + 1);
}

impl<'p> StackSummary<'p> {
    pub(crate) fn build(profile: &'p Profile, needs: StackNeeds) -> Self {
        let n = profile.functions.len();
        let mut has_importer = false;
        let mut has_idle = false;
        let meta: Vec<FnMeta<'p>> = profile
            .functions
            .iter()
            .map(|f| {
                let is_project = f.origin == Origin::Project;
                let serial_family = if needs.foreign || needs.serial || needs.serial_first { family(f) } else { None };
                let library = match &f.origin {
                    Origin::Library(name) => Some(name.as_str()),
                    _ => None,
                };
                let bucket = if needs.foreign {
                    match &f.origin {
                        Origin::Library(name) => Some(BucketKey::Library(name.as_str())),
                        Origin::Runtime => serial_family.map(BucketKey::Family),
                        Origin::Project => None,
                    }
                } else {
                    None
                };
                let named_library = if needs.library {
                    library.filter(|_| !f.symbol.name.is_empty() && !f.symbol.name.starts_with(['(', '<']))
                } else {
                    None
                };
                let is_importer = needs.loading && f.symbol.file.starts_with("<frozen importlib._bootstrap");
                let is_idle = needs.idle && f.symbol.name == "(idle)";
                has_importer |= is_importer;
                has_idle |= is_idle;
                FnMeta { is_project, bucket, serial_family, library, named_library, is_importer, is_idle }
            })
            .collect();

        let mut idle_s = 0.0_f64;
        let mut load_all = if needs.loading && has_importer { vec![0.0_f64; n] } else { Vec::new() };
        let mut load_below = if needs.loading && has_importer { vec![0.0_f64; n] } else { Vec::new() };
        let mut foreign_any = if needs.foreign { vec![0.0_f64; n] } else { Vec::new() };
        let mut foreign: Vec<Vec<(BucketKey<'p>, f64)>> = if needs.foreign { vec![Vec::new(); n] } else { Vec::new() };
        let mut serial_any = if needs.serial { vec![0.0_f64; n] } else { Vec::new() };
        let mut serial_first = if needs.serial_first { vec![0.0_f64; n] } else { Vec::new() };
        let mut serial_by_family: Vec<Vec<(&'static str, f64)>> =
            if needs.serial { vec![Vec::new(); n] } else { Vec::new() };
        let mut library_by_owner: Vec<Vec<(&'p str, f64)>> =
            if needs.library { vec![Vec::new(); n] } else { Vec::new() };
        let mut library_leaves: FxHashMap<(u32, &'p str), Vec<(&'p str, f64)>> = FxHashMap::default();

        if profile.stacks.is_empty() {
            if needs.foreign || needs.serial || needs.serial_first || needs.library {
                for e in &profile.edges {
                    let Some(caller) = meta.get(e.caller as usize) else { continue };
                    let Some(callee) = meta.get(e.callee as usize) else { continue };
                    if !caller.is_project || callee.is_project {
                        continue;
                    }
                    if needs.foreign
                        && let Some(b) = callee.bucket
                    {
                        foreign_any[e.caller as usize] += e.total_s;
                        foreign[e.caller as usize].push((b, e.total_s));
                    }
                    if (needs.serial || needs.serial_first)
                        && let Some(fam) = callee.serial_family
                    {
                        if needs.serial {
                            serial_any[e.caller as usize] += e.total_s;
                            serial_by_family[e.caller as usize].push((fam, e.total_s));
                        }
                        if needs.serial_first {
                            serial_first[e.caller as usize] += e.total_s;
                        }
                    }
                    if needs.library
                        && let Some(pkg) = callee.library
                    {
                        library_by_owner[e.caller as usize].push((pkg, e.total_s));
                    }
                }
            }
        } else {
            let mut load_seen: Vec<u32> = if needs.loading && has_importer { vec![0; n] } else { Vec::new() };
            let mut load_gen: u32 = 0;
            let mut seen_buckets: Vec<BucketKey<'p>> = Vec::with_capacity(8);
            let mut seen_families: Vec<&'static str> = Vec::with_capacity(6);

            for stack in &profile.stacks {
                let s = stack.self_s;
                if needs.idle
                    && has_idle
                    && let Some(&last_idx) = stack.frames.last()
                    && meta.get(last_idx as usize).is_some_and(|m| m.is_idle)
                {
                    idle_s += s;
                }

                let mut owner: Option<usize> = None;
                // Scanning leaf -> root means the LAST matching non-project frame seen before
                // hitting `owner` is the FIRST one in root -> leaf order below `owner`.
                let mut first_bucket: Option<BucketKey<'p>> = None;
                let mut first_family: Option<&'static str> = None;
                let mut first_library: Option<&'p str> = None;
                seen_buckets.clear();
                seen_families.clear();

                for &idx in stack.frames.iter().rev() {
                    let Some(m) = meta.get(idx as usize) else { continue };
                    if m.is_project {
                        owner = Some(idx as usize);
                        break;
                    }
                    if needs.foreign
                        && let Some(b) = m.bucket
                    {
                        first_bucket = Some(b);
                        if !seen_buckets.contains(&b) {
                            seen_buckets.push(b);
                        }
                    }
                    if (needs.serial || needs.serial_first)
                        && let Some(fam) = m.serial_family
                    {
                        first_family = Some(fam);
                        if needs.serial && !seen_families.contains(&fam) {
                            seen_families.push(fam);
                        }
                    }
                    if needs.library
                        && let Some(pkg) = m.library
                    {
                        first_library = Some(pkg);
                    }
                }

                if let Some(o) = owner {
                    if needs.foreign {
                        if first_bucket.is_some() {
                            foreign_any[o] += s;
                        }
                        if !seen_buckets.is_empty() {
                            for &b in &seen_buckets {
                                foreign[o].push((b, s));
                            }
                        }
                    }
                    if needs.serial {
                        if !seen_families.is_empty() {
                            serial_any[o] += s;
                            for &fam in &seen_families {
                                serial_by_family[o].push((fam, s));
                            }
                        }
                    }
                    if needs.serial_first && first_family.is_some() {
                        serial_first[o] += s;
                    }
                    if needs.library {
                        if let Some(pkg) = first_library {
                            library_by_owner[o].push((pkg, s));
                        }
                        if let Some(&leaf_idx) = stack.frames.last()
                            && let Some(leaf) = meta.get(leaf_idx as usize)
                            && let Some(pkg) = leaf.named_library
                        {
                            library_leaves
                                .entry((o as u32, pkg))
                                .or_default()
                                .push((profile.functions[leaf_idx as usize].symbol.name.as_str(), s));
                        }
                    }
                }

                if needs.loading && has_importer {
                    // Loading can happen above a project frame (e.g. a lazy `__getattr__` loading
                    // a submodule), so scan the full stack for the deepest importer frame.
                    let last_importer =
                        stack.frames.iter().rposition(|&idx| meta.get(idx as usize).is_some_and(|m| m.is_importer));
                    if let Some(last_imp) = last_importer {
                        load_gen = load_gen.wrapping_add(1);
                        if load_gen == 0 {
                            load_seen.fill(0);
                            load_gen = 1;
                        }
                        for (at, &idx) in stack.frames.iter().enumerate() {
                            let f = idx as usize;
                            if meta.get(f).is_some_and(|m| m.is_project) && load_seen[f] != load_gen {
                                load_seen[f] = load_gen;
                                load_all[f] += s;
                                if at < last_imp {
                                    load_below[f] += s;
                                }
                            }
                        }
                    } else {
                        // Still need `load_all` for project frames on stacks without an importer
                        // so the ratio `load_below[f] / load_all[f]` matches the original exactly.
                        load_gen = load_gen.wrapping_add(1);
                        if load_gen == 0 {
                            load_seen.fill(0);
                            load_gen = 1;
                        }
                        for &idx in &stack.frames {
                            let f = idx as usize;
                            if meta.get(f).is_some_and(|m| m.is_project) && load_seen[f] != load_gen {
                                load_seen[f] = load_gen;
                                load_all[f] += s;
                            }
                        }
                    }
                }
            }
        }

        let loading = if needs.loading && has_importer {
            load_all.into_iter().zip(load_below).map(|(all, below)| if all > 0.0 { below / all } else { 0.0 }).collect()
        } else if needs.loading {
            vec![0.0; n]
        } else {
            Vec::new()
        };

        if needs.foreign {
            for list in &mut foreign {
                coalesce_sorted(list);
            }
        }
        if needs.serial {
            for list in &mut serial_by_family {
                coalesce_sorted(list);
            }
        }
        if needs.library {
            for list in &mut library_by_owner {
                coalesce_sorted(list);
            }
            for list in library_leaves.values_mut() {
                coalesce_sorted(list);
            }
        }

        StackSummary {
            idle_s,
            loading,
            foreign_any,
            foreign,
            serial_any,
            serial_first,
            serial_by_family,
            library_by_owner,
            library_leaves,
        }
    }
}

/// Seconds spent in non-project code, grouped by the innermost project function above it (an index
/// into `profile.functions`) and by `key` of the non-project function.
///
/// With stacks, a stack counts once for each distinct key among the frames below its innermost
/// project frame (or only for the first frame that has a key, when `first_only` is set). Without
/// stacks the edges from project callers to non-project callees are used instead.
#[cfg(test)]
pub(crate) fn below_project<K: Ord + Clone>(
    profile: &Profile,
    key: impl Fn(&FunctionStat) -> Option<K>,
    first_only: bool,
) -> BTreeMap<(u32, K), f64> {
    let mut out: BTreeMap<(u32, K), f64> = BTreeMap::new();
    let is_project = |i: u32| profile.functions.get(i as usize).is_some_and(|f| f.origin == Origin::Project);
    if profile.stacks.is_empty() {
        for e in &profile.edges {
            if !is_project(e.caller) || is_project(e.callee) {
                continue;
            }
            if let Some(k) = profile.functions.get(e.callee as usize).and_then(&key) {
                *out.entry((e.caller, k)).or_default() += e.total_s;
            }
        }
        return out;
    }
    let mut seen_keys: Vec<K> = Vec::with_capacity(8);
    for stack in &profile.stacks {
        let Some(at) = stack.frames.iter().rposition(|&i| is_project(i)) else { continue };
        seen_keys.clear();
        for &i in &stack.frames[at + 1..] {
            let Some(k) = profile.functions.get(i as usize).and_then(&key) else { continue };
            if first_only {
                seen_keys.push(k);
                break;
            }
            if !seen_keys.contains(&k) {
                seen_keys.push(k);
            }
        }
        let owner = stack.frames[at];
        for k in &seen_keys {
            *out.entry((owner, k.clone())).or_default() += stack.self_s;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use fa_core::SymbolRef;
    use fa_core::profile::{Edge, Stack};

    fn f(name: &str, origin: Origin) -> FunctionStat {
        FunctionStat { symbol: SymbolRef::new("a.py", name, 1), origin, ..FunctionStat::default() }
    }

    fn profile() -> Profile {
        Profile {
            functions: vec![
                f("outer", Origin::Project),
                f("inner", Origin::Project),
                f("entry", Origin::Library("pandas".into())),
                f("deep", Origin::Library("numpy".into())),
            ],
            ..Profile::default()
        }
    }

    fn pkg(fs: &FunctionStat) -> Option<String> {
        match &fs.origin {
            Origin::Library(n) => Some(n.clone()),
            _ => None,
        }
    }

    #[test]
    fn a_stack_is_charged_to_its_innermost_project_frame() {
        let mut p = profile();
        p.stacks = vec![Stack { frames: vec![0, 1, 2, 3], self_s: 0.5 }, Stack { frames: vec![0, 2], self_s: 0.25 }];
        let first = below_project(&p, pkg, true);
        assert_eq!(first.get(&(1, "pandas".to_string())), Some(&0.5));
        assert_eq!(first.get(&(0, "pandas".to_string())), Some(&0.25));
        assert!(!first.contains_key(&(1, "numpy".to_string())));
        let all = below_project(&p, pkg, false);
        assert_eq!(all.get(&(1, "numpy".to_string())), Some(&0.5));
    }

    #[test]
    fn edges_stand_in_when_there_are_no_stacks() {
        let mut p = profile();
        p.edges = vec![
            Edge { caller: 1, callee: 2, total_s: 0.7, calls: None },
            Edge { caller: 0, callee: 1, total_s: 0.9, calls: None },
        ];
        let got = below_project(&p, pkg, true);
        assert_eq!(got.len(), 1);
        assert_eq!(got.get(&(1, "pandas".to_string())), Some(&0.7));
    }

    #[test]
    fn frames_out_of_range_are_ignored() {
        let mut p = profile();
        p.stacks = vec![Stack { frames: vec![0, 99, 2], self_s: 1.0 }];
        assert_eq!(below_project(&p, pkg, true).get(&(0, "pandas".to_string())), Some(&1.0));
    }

    #[test]
    fn stack_summary_handles_recursive_loading_and_first_library_vs_bucket() {
        let mut p = Profile {
            functions: vec![
                f("outer", Origin::Project),
                f("inner", Origin::Project),
                FunctionStat {
                    symbol: SymbolRef::new("<frozen importlib._bootstrap>", "_find_and_load", 1),
                    origin: Origin::Runtime,
                    ..FunctionStat::default()
                },
                f("encode", Origin::Runtime),
                f("apply", Origin::Library("pandas".into())),
            ],
            ..Profile::default()
        };
        p.functions[3].symbol = SymbolRef::new("json/encoder.py", "encode", 1);
        p.functions[4].symbol.name = "DataFrame.apply".into();
        // outer calls inner -> json -> pandas; AND outer -> importer -> inner -> outer
        p.stacks =
            vec![Stack { frames: vec![0, 1, 3, 4], self_s: 0.6 }, Stack { frames: vec![0, 2, 1, 0], self_s: 0.4 }];
        let summary = StackSummary::build(
            &p,
            StackNeeds { idle: true, loading: true, foreign: true, serial: true, serial_first: true, library: true },
        );
        // On stack 0, inner is innermost project; first bucket is json, first library is pandas.
        assert!((summary.foreign_any[1] - 0.6).abs() < 1e-12);
        assert!((summary.serial_any[1] - 0.6).abs() < 1e-12);
        assert!((summary.serial_first[1] - 0.6).abs() < 1e-12);
        assert_eq!(summary.library_by_owner[1], vec![("pandas", 0.6)]);
        assert_eq!(summary.library_leaves.get(&(1, "pandas")), Some(&vec![("DataFrame.apply", 0.6)]));
        // On stack 1, outer is before importer (at=0 < last=1), inner is after importer (at=2 > last=1).
        // outer has 0.4s below importer out of 1.0s total (0.6s on stack 0 + 0.4s on stack 1) -> ratio 0.4.
        assert!((summary.loading[0] - 0.4).abs() < 1e-12, "outer loading: {}", summary.loading[0]);
        assert!((summary.loading[1] - 0.0).abs() < 1e-12, "inner loading: {}", summary.loading[1]);
    }
}
