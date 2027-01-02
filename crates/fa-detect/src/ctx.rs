//! Small helpers shared by the detectors: number formatting, ids, and the clean-up every finding
//! goes through before it leaves a detector.

use fa_core::finding::{Evidence, Finding, Location, PlayKind};
use fa_core::graph::{CallSite, FileIndex, Symbol};
use fa_core::traits::DetectInput;
use fa_core::units::{ByteSize, Fraction, Seconds};
use fa_core::{Graph, Language, SymbolRef};
use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Fast non-cryptographic hasher for internal integer and string keys.
pub(crate) type FxBuildHasher = BuildHasherDefault<FxHasher>;

#[derive(Default)]
pub(crate) struct FxHasher {
    hash: u64,
}

const FX_K: u64 = 0xf135_7aea_2e97_a850;

impl FxHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(FX_K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            self.add(u64::from_ne_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]));
        }
        bytes = chunks.remainder();
        let mut chunks = bytes.chunks_exact(4);
        for chunk in &mut chunks {
            self.add(u64::from(u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])));
        }
        bytes = chunks.remainder();
        let mut chunks = bytes.chunks_exact(2);
        for chunk in &mut chunks {
            self.add(u64::from(u16::from_ne_bytes([chunk[0], chunk[1]])));
        }
        if let Some(&b) = chunks.remainder().first() {
            self.add(u64::from(b));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }
}

pub(crate) type FxHashMap<K, V> = HashMap<K, V, FxBuildHasher>;
pub(crate) type FxHashSet<K> = std::collections::HashSet<K, FxBuildHasher>;

struct FileSymbols<'g> {
    file: &'g FileIndex,
    by_name: FxHashMap<&'g str, &'g Symbol>,
}

/// First-match lookup and lazy reverse-caller index over [`Graph`], avoiding repeated linear scans.
pub(crate) struct GraphIndex<'g> {
    graph: &'g Graph,
    files: FxHashMap<&'g str, &'g FileIndex>,
    symbols: RefCell<FxHashMap<&'g str, FileSymbols<'g>>>,
    callers: RefCell<Option<FxHashMap<&'g str, Vec<(&'g FileIndex, &'g Symbol, &'g CallSite)>>>>,
}

impl<'g> GraphIndex<'g> {
    pub(crate) fn new(graph: &'g Graph) -> Self {
        let mut files: FxHashMap<&'g str, &'g FileIndex> =
            FxHashMap::with_capacity_and_hasher(graph.files.len(), Default::default());
        for file in &graph.files {
            files.entry(file.path.as_str()).or_insert(file);
        }
        Self { graph, files, symbols: RefCell::new(FxHashMap::default()), callers: RefCell::new(None) }
    }

    pub(crate) fn file(&self, path: &str) -> Option<&'g FileIndex> {
        self.files.get(path).copied()
    }

    pub(crate) fn find_parts(&self, file: &str, name: &str) -> Option<(&'g FileIndex, &'g Symbol)> {
        let mut symbols = self.symbols.borrow_mut();
        let entry = if let Some(entry) = symbols.get(file) {
            entry
        } else {
            let &file_idx = self.files.get(file)?;
            let mut by_name: FxHashMap<&'g str, &'g Symbol> =
                FxHashMap::with_capacity_and_hasher(file_idx.symbols.len(), Default::default());
            for sym in &file_idx.symbols {
                by_name.entry(sym.name.as_str()).or_insert(sym);
            }
            symbols.entry(file_idx.path.as_str()).or_insert(FileSymbols { file: file_idx, by_name })
        };
        let &sym = entry.by_name.get(name)?;
        Some((entry.file, sym))
    }

    pub(crate) fn find_id(&self, id: &str) -> Option<(&'g FileIndex, &'g Symbol)> {
        let (file, name) = id.split_once("::")?;
        self.find_parts(file, name)
    }

    /// Calls `f` with every `(caller_file, caller_symbol, call_site)` that resolves to `id`,
    /// in the exact order of `Graph::callers(id)`, building the reverse index once on first use.
    pub(crate) fn with_callers<R>(
        &self,
        id: &str,
        f: impl FnOnce(&[(&'g FileIndex, &'g Symbol, &'g CallSite)]) -> R,
    ) -> R {
        let mut guard = self.callers.borrow_mut();
        let map = guard.get_or_insert_with(|| {
            let mut rev: FxHashMap<&'g str, Vec<(&'g FileIndex, &'g Symbol, &'g CallSite)>> = FxHashMap::default();
            for (file, sym) in self.graph.symbols() {
                for call in &sym.calls {
                    if let Some(resolved) = call.resolved.as_deref() {
                        rev.entry(resolved).or_default().push((file, sym, call));
                    }
                }
            }
            rev
        });
        match map.get(id) {
            Some(list) => f(list.as_slice()),
            None => f(&[]),
        }
    }

    pub(crate) fn has_callers_parts(&self, file: &str, name: &str) -> bool {
        if self.callers.borrow().is_none() {
            self.with_callers("", |_| ());
        }
        let guard = self.callers.borrow();
        let Some(map) = guard.as_ref() else { return false };
        with_joined_id(file, name, |key| map.contains_key(key))
    }
}

/// Calls `f` with `"{file}::{name}"` formatted on the stack when `<= 128` bytes, avoiding heap allocation.
pub(crate) fn with_joined_id<R>(file: &str, name: &str, f: impl FnOnce(&str) -> R) -> R {
    let total = file.len() + 2 + name.len();
    if total <= 128 {
        let mut buf = [0_u8; 128];
        buf[..file.len()].copy_from_slice(file.as_bytes());
        buf[file.len()] = b':';
        buf[file.len() + 1] = b':';
        buf[file.len() + 2..total].copy_from_slice(name.as_bytes());
        if let Ok(key) = std::str::from_utf8(&buf[..total]) {
            return f(key);
        }
    }
    f(&format!("{file}::{name}"))
}

/// A duration the way people read it (`42.1ms`, `1.25s`).
pub(crate) fn secs(s: f64) -> String {
    Seconds(s.max(0.0)).human()
}

/// A share of the run (`4.2%`, `37%`).
pub(crate) fn pct(f: f64) -> String {
    Fraction(f.max(0.0)).human()
}

/// A size in bytes (`812 B`, `4.2 KB`, `380 MB`).
pub(crate) fn bytes(b: u64) -> String {
    ByteSize(b).human()
}

/// A whole number with thousands separators (`1,204`).
pub(crate) fn num(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// One label and value pair of evidence.
pub(crate) fn ev(label: &str, value: impl Into<String>) -> Evidence {
    Evidence::new(label, value)
}

/// `<detector>:<key>`.
pub(crate) fn make_id(detector: &str, key: &str) -> String {
    format!("{detector}:{key}")
}

/// A place in the source with a note on why it matters.
pub(crate) fn place(file: &str, line: u32, end_line: u32, note: impl Into<String>) -> Location {
    Location { file: file.to_string(), line, end_line: end_line.max(line), note: note.into() }
}

/// The definition line of the symbol `id`, as a location with `note`, when the code map knows it.
pub(crate) fn def_place(graph: &Graph, id: &str, note: impl Into<String>) -> Option<Location> {
    let (file, sym) = graph.find(id)?;
    Some(place(&file.path, sym.line, sym.end_line, note))
}

/// Cuts a raw example down to one readable line.
pub(crate) fn one_line(text: &str, max: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        let cut: String = flat.chars().take(max.saturating_sub(3)).collect();
        format!("{cut}...")
    }
}

/// The symbol `id` with its real definition line from the code map.
pub(crate) fn symbol_ref(graph: &Graph, id: &str) -> Option<SymbolRef> {
    let (file, sym) = graph.find(id)?;
    Some(SymbolRef::new(&file.path, &sym.name, sym.line))
}

/// `symbol` with its definition line taken from the code map (the map reads the source, so it
/// knows the line better than a profile does).
pub(crate) fn with_line(graph: &Graph, symbol: &SymbolRef) -> SymbolRef {
    symbol_ref(graph, &symbol.id()).unwrap_or_else(|| symbol.clone())
}

/// The language a file is written in, falling back to the first language the run saw.
pub(crate) fn language_of(input: &DetectInput<'_>, file: &str) -> Option<Language> {
    Language::from_path(file).or_else(|| input.profile.languages.first().copied())
}

/// Share of the run, between 0 and 1.
pub(crate) fn share(input: &DetectInput<'_>, seconds: f64) -> f64 {
    input.profile.share(seconds)
}

/// The cures of `wanted` that the project's configuration allows, in the order given. Detectors
/// build their estimate and text for the first one that is left.
pub(crate) fn allowed(input: &DetectInput<'_>, wanted: &[PlayKind]) -> Vec<PlayKind> {
    wanted.iter().copied().filter(|p| input.config.play_enabled(*p)).collect()
}

/// Every finding passes through here: numbers are finite, the range is ordered, and no saving is
/// promised beyond the time the finding touches.
pub(crate) fn finish(mut f: Finding) -> Finding {
    let clean = |v: f64| if v.is_finite() { v.max(0.0) } else { 0.0 };
    f.share = clean(f.share).min(1.0);
    f.estimate.high = clean(f.estimate.high).min(f.share);
    f.estimate.low = clean(f.estimate.low).min(f.estimate.high);
    f
}

#[cfg(test)]
mod tests {
    use super::*;
    use fa_core::finding::Estimate;

    #[test]
    fn numbers_get_thousands_separators() {
        assert_eq!(num(0), "0");
        assert_eq!(num(312), "312");
        assert_eq!(num(1204), "1,204");
        assert_eq!(num(12_345_678), "12,345,678");
    }

    #[test]
    fn one_line_flattens_and_cuts() {
        assert_eq!(one_line("select *\n   from  t", 40), "select * from t");
        assert_eq!(one_line("abcdefghij", 6), "abc...");
    }

    #[test]
    fn finish_keeps_the_range_inside_the_share() {
        let f = finish(Finding {
            share: 0.2,
            estimate: Estimate { low: 0.5, high: f64::NAN, ..Estimate::default() },
            ..Finding::default()
        });
        assert_eq!((f.estimate.low, f.estimate.high), (0.0, 0.0));
        let g = finish(Finding {
            share: 0.2,
            estimate: Estimate { low: 0.1, high: 0.9, ..Estimate::default() },
            ..Finding::default()
        });
        assert_eq!((g.estimate.low, g.estimate.high), (0.1, 0.2));
    }

    #[test]
    fn graph_index_matches_graph_callers_order() {
        use fa_core::Language;
        use fa_core::graph::{CallSite, FileIndex, Symbol};

        let c1 = CallSite { callee: "b".into(), line: 4, resolved: Some("a.py::b".into()), ..CallSite::default() };
        let c2 = CallSite { callee: "b".into(), line: 9, resolved: Some("a.py::b".into()), ..CallSite::default() };
        let graph = Graph {
            files: vec![FileIndex {
                path: "a.py".into(),
                language: Language::Python,
                hash: String::new(),
                lines: 20,
                parse_errors: 0,
                imports: vec![],
                symbols: vec![
                    Symbol { name: "a".into(), line: 1, end_line: 5, calls: vec![c1.clone()], ..Symbol::default() },
                    Symbol { name: "b".into(), line: 6, end_line: 8, ..Symbol::default() },
                    Symbol { name: "c".into(), line: 9, end_line: 12, calls: vec![c2.clone()], ..Symbol::default() },
                ],
            }],
        };
        let index = GraphIndex::new(&graph);
        let expected: Vec<(String, u32)> = graph.callers("a.py::b").into_iter().map(|(id, c)| (id, c.line)).collect();
        let got: Vec<(String, u32)> = index.with_callers("a.py::b", |list| {
            list.iter().map(|(f, s, c)| (format!("{}::{}", f.path, s.name), c.line)).collect()
        });
        assert_eq!(got, expected);
        assert!(index.has_callers_parts("a.py", "b"));
        assert!(!index.has_callers_parts("a.py", "missing"));
    }
}
