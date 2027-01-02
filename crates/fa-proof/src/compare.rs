//! Are two answers the same?
//!
//! The referee asks the original and the candidate the same question and reads the two answers
//! with the `[compare]` rules of the project. The same code reads the original against itself (the
//! control, see [`stable`]), so a function that answers two ways by itself is never held against a
//! candidate.
//!
//! Values are wire values (see [`fa_core::wire`]) and are read by what they mean, not by how they
//! are written: `1` and `1.0` are different numbers, a list is not a tuple, a plain JSON object is a
//! dict whose keys are in sorted order, and a value that is shared on one side and copied on the
//! other is a difference.

use crate::b64;
use fa_core::capture::Raised;
use fa_core::config::CompareConfig;
use fa_core::proof::FailureKind;
use fa_core::protocol::HarnessReply;
use fa_core::wire::{self, preview};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;

/// Longest text a difference carries for one side.
const SHOW: usize = 240;
/// Most items matched against each other when an order does not matter and a tolerance is set.
const MATCH_LIMIT: usize = 2000;
/// Deepest nesting that is followed. Wire values come from JSON, which stops far earlier.
const MAX_DEPTH: usize = 400;

static NULL: Value = Value::Null;

// ------------------------------------------------------------------------------------ answers

/// Why a call has no answer to compare.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CallFailure {
    /// No reply came in time; the process was stopped.
    Timeout,
    /// The harness process died or spoke nonsense. The text is the end of what it wrote to stderr.
    Crash(String),
    /// The harness answered `ok: false`: it could not serve the call. The text is its reason.
    Error(String),
}

impl CallFailure {
    fn describe(&self) -> String {
        match self {
            CallFailure::Timeout => "it did not answer in time".into(),
            CallFailure::Crash(text) if text.trim().is_empty() => "the process died".into(),
            CallFailure::Crash(text) => format!("the process died: {}", text.trim()),
            CallFailure::Error(text) => format!("the harness refused the call: {}", text.trim()),
        }
    }

    /// The kind of failure the referee reports it as.
    fn kind(&self) -> FailureKind {
        match self {
            CallFailure::Timeout => FailureKind::Timeout,
            CallFailure::Crash(_) | CallFailure::Error(_) => FailureKind::Crash,
        }
    }

    fn same_way(&self, other: &CallFailure) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }
}

/// What one side said about one call: the value or the exception, what the call did to its
/// arguments, and whether it stayed inside the recorded outside world. Stored with the evidence of a
/// task, so it is serializable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Answer {
    /// The returned value. Absent when the call raised. A returned `null` and an absent result are
    /// the same thing (a harness writing `"result": null` reads back as absent).
    pub result: Option<Value>,
    /// The exception the call ended with.
    pub raised: Option<Raised>,
    /// The arguments after the call, only when the call changed one in place.
    pub args_after: Option<Vec<Value>>,
    /// The encoded keyword arguments after a mutation.
    pub kwargs_after: Option<Value>,
    /// The receiver after the call, only when the call changed it.
    pub this_after: Option<Value>,
    /// What the answer shows its caller beyond its data (see `HarnessReply::traits`).
    pub traits: Vec<String>,
    /// Places in the result that hold a container an earlier call already returned. It depends on
    /// the calls made before, so [`compare`] leaves it to a referee that made the same ones.
    pub reused: Vec<String>,
    /// False when the call reached outside for something it had no recorded answer for.
    pub effects_ok: bool,
    /// What was refused, one line each.
    pub refused: Vec<String>,
    /// Positions of recorded outside answers nobody asked for.
    pub effects_unused: Vec<u32>,
    /// Set when there is no answer at all.
    pub failure: Option<CallFailure>,
    /// How long the call took, in seconds.
    pub dur_s: Option<f64>,
}

impl Default for Answer {
    fn default() -> Self {
        Answer {
            result: None,
            raised: None,
            args_after: None,
            kwargs_after: None,
            this_after: None,
            traits: Vec::new(),
            reused: Vec::new(),
            effects_ok: true,
            refused: Vec::new(),
            effects_unused: Vec::new(),
            failure: None,
            dur_s: None,
        }
    }
}

impl Answer {
    /// The answer a harness reply stands for. A reply with `ok: false` is a [`CallFailure::Error`].
    pub fn from_reply(reply: &HarnessReply) -> Answer {
        if !reply.ok {
            let why = reply.error.clone().unwrap_or_else(|| "the harness could not serve the call".into());
            return Answer { failure: Some(CallFailure::Error(why)), ..Answer::default() };
        }
        Answer {
            result: reply.result.clone(),
            raised: reply.raised.clone(),
            args_after: reply.args_after.clone(),
            kwargs_after: reply.kwargs_after.clone(),
            this_after: reply.this_after.clone(),
            traits: reply.traits.clone(),
            reused: reply.reused.clone(),
            effects_ok: reply.effects_ok.unwrap_or(true),
            refused: reply.refused.clone(),
            effects_unused: reply.effects_unused.clone(),
            failure: None,
            dur_s: reply.dur_s,
        }
    }

    /// The answer of a call that did not finish in time.
    pub fn timeout() -> Answer {
        Answer { failure: Some(CallFailure::Timeout), ..Answer::default() }
    }

    /// The answer of a call whose process died. `text` is what the process last wrote to stderr.
    pub fn crash(text: impl Into<String>) -> Answer {
        Answer { failure: Some(CallFailure::Crash(text.into())), ..Answer::default() }
    }

    fn summary(&self) -> String {
        if let Some(failure) = &self.failure {
            return failure.describe();
        }
        if let Some(raised) = &self.raised {
            return describe_raised(raised);
        }
        format!("returned {}", show(self.result.as_ref().unwrap_or(&NULL)))
    }
}

fn describe_raised(raised: &Raised) -> String {
    if raised.message.is_empty() {
        format!("raised {}", raised.type_name)
    } else {
        cut(&format!("raised {}: {}", raised.type_name, raised.message))
    }
}

// -------------------------------------------------------------------------------------- rules

/// What "the same" means for one target function.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Rules {
    /// Relative tolerance for floats; 0 means exact.
    pub float_tolerance: f64,
    /// Lists compare as bags, and the key order of dicts stops mattering.
    pub unordered: bool,
    /// Paths into the value that are left out (`$.created_at`, `$[*].id`).
    pub ignore: Vec<String>,
    /// Exceptions must carry the same message and fields, not just the same type.
    pub exception_message: bool,
    /// A set keeps the order its items were added in, and iterating shows it (JavaScript).
    pub ordered_sets: bool,
    /// Node uses tagged integers for BigInt, a distinct type even for small values.
    pub distinct_bigint: bool,
}

impl Rules {
    /// The rules for the function `target_id` (`shop/orders.py::Cart.total`). Every rule of the
    /// project whose glob matches the whole id applies, in order: `unordered` and
    /// `exception_message` are OR-ed, `ignore` lists are joined, and the last `float_tolerance`
    /// given wins. `compare.float_tolerance` is where it starts.
    pub fn for_target(config: &CompareConfig, target_id: &str) -> Rules {
        let mut rules = Rules { float_tolerance: sane_tolerance(config.float_tolerance), ..Rules::default() };
        for rule in &config.rules {
            if !fa_sys::fs::glob_match(&rule.target, target_id) {
                continue;
            }
            rules.unordered |= rule.unordered;
            rules.exception_message |= rule.exception_message;
            rules.ignore.extend(rule.ignore.iter().cloned());
            if let Some(tolerance) = rule.float_tolerance {
                rules.float_tolerance = sane_tolerance(tolerance);
            }
        }
        rules
    }

    /// Whether every ignore pattern is a path this module can read (`$.a.b`, `$[*].id`, `.a`,
    /// `[0]`, ...). A pattern it cannot read would be dropped and the comparison would stay strict
    /// without a word, so call this when the rules are built and show the fault to the person who
    /// wrote `fast.toml`: a `bad-config` fault that names the pattern.
    pub fn check_ignore(&self) -> Result<(), fa_core::Fault> {
        match self.ignore.iter().find(|p| parse_pattern(p).is_none()) {
            None => Ok(()),
            Some(bad) => Err(fa_core::Fault::usage(
                "bad-config",
                format!("the ignore path `{bad}` in the compare rules is not a path I can read"),
            )
            .hint("write it like $.created_at, $.items[*].id or $[0].meta.* in the [compare] rules of fast.toml")),
        }
    }

    #[cfg(test)]
    /// One plain line for the proof: `exactly`, or for example
    /// `floats within 1e-9, lists in any order, ignoring $.created_at`.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if self.float_tolerance > 0.0 {
            let t = self.float_tolerance;
            parts.push(if t >= 1e-3 { format!("floats within {t}") } else { format!("floats within {t:e}") });
        }
        if self.unordered {
            parts.push("lists in any order".to_string());
        }
        if self.exception_message {
            parts.push("exception messages must match".to_string());
        }
        if !self.ignore.is_empty() {
            parts.push(format!("ignoring {}", self.ignore.join(", ")));
        }
        if parts.is_empty() { "exactly".to_string() } else { parts.join(", ") }
    }
}

/// A tolerance that can be used: finite and not negative, else exact.
fn sane_tolerance(t: f64) -> f64 {
    if t.is_finite() && t > 0.0 { t } else { 0.0 }
}

// ------------------------------------------------------------------------------------- paths

/// One step into a value, borrowed from the input values so building a path allocates nothing.
#[derive(Debug, Clone, Copy)]
enum PathSeg<'a> {
    Key(&'a str),
    Index(usize),
    /// A key that is not a string (a tuple, a number), written as it prints on diff.
    Raw(&'a Value),
}

type Path<'a> = Vec<PathSeg<'a>>;

/// One step of an ignore pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pat {
    Key(String),
    AnyKey,
    Index(usize),
    AnyIndex,
}

/// Reads `$.a.b[2][*].*` and friends. `None` when it is not a path.
fn parse_pattern(text: &str) -> Option<Vec<Pat>> {
    let text = text.trim();
    let owned;
    let text = if text.starts_with('$') {
        text
    } else if text.starts_with(['[', '.']) {
        owned = format!("${text}");
        &owned
    } else {
        owned = format!("$.{text}");
        &owned
    };
    let chars: Vec<char> = text.chars().skip(1).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '.' => {
                let start = i + 1;
                let mut end = start;
                while end < chars.len() && chars[end] != '.' && chars[end] != '[' {
                    end += 1;
                }
                let name: String = chars[start..end].iter().collect();
                if name.is_empty() {
                    return None;
                }
                out.push(if name == "*" { Pat::AnyKey } else { Pat::Key(name) });
                i = end;
            }
            '[' => {
                let close = chars[i..].iter().position(|c| *c == ']')? + i;
                let inner: String = chars[i + 1..close].iter().collect();
                let inner = inner.trim();
                if inner == "*" {
                    out.push(Pat::AnyIndex);
                } else if let Ok(n) = inner.parse::<usize>() {
                    out.push(Pat::Index(n));
                } else if inner.len() >= 2
                    && (inner.starts_with('"') && inner.ends_with('"')
                        || inner.starts_with('\'') && inner.ends_with('\''))
                {
                    out.push(Pat::Key(inner[1..inner.len() - 1].to_string()));
                } else {
                    return None;
                }
                i = close + 1;
            }
            _ => return None,
        }
    }
    Some(out)
}

fn parse_patterns(texts: &[String]) -> Vec<Vec<Pat>> {
    texts.iter().filter_map(|t| parse_pattern(t)).collect()
}

fn pat_matches_seg(pat: &Pat, seg: &PathSeg<'_>) -> bool {
    match (pat, seg) {
        (Pat::Key(k), PathSeg::Key(s)) => k == s,
        (Pat::AnyKey, PathSeg::Key(_) | PathSeg::Raw(_)) => true,
        (Pat::Index(n), PathSeg::Index(i)) => *n == *i,
        (Pat::AnyIndex, PathSeg::Index(_)) => true,
        _ => false,
    }
}

fn pattern_matches(pattern: &[Pat], path: &[PathSeg<'_>]) -> bool {
    pattern.len() == path.len() && pattern.iter().zip(path).all(|(p, s)| pat_matches_seg(p, s))
}

fn is_ignored(ignore: &[Vec<Pat>], path: &[PathSeg<'_>]) -> bool {
    ignore.iter().any(|p| pattern_matches(p, path))
}

fn child_ignored<'a>(ignore: &[Vec<Pat>], path: &mut Path<'a>, seg: PathSeg<'a>) -> bool {
    if ignore.is_empty() {
        return false;
    }
    path.push(seg);
    let hit = is_ignored(ignore, path);
    path.pop();
    hit
}

fn child_ignored_index(ignore: &[Vec<Pat>], path: &[PathSeg<'_>], index: usize) -> bool {
    if ignore.is_empty() {
        return false;
    }
    ignore.iter().any(|p| {
        p.len() == path.len() + 1
            && match p.last() {
                Some(Pat::AnyIndex) => true,
                Some(Pat::Index(n)) => *n == index,
                _ => false,
            }
            && p[..path.len()].iter().zip(path).all(|(pat, seg)| pat_matches_seg(pat, seg))
    })
}

fn child_ignored_key(ignore: &[Vec<Pat>], path: &[PathSeg<'_>], key: &str) -> bool {
    if ignore.is_empty() {
        return false;
    }
    ignore.iter().any(|p| {
        p.len() == path.len() + 1
            && match p.last() {
                Some(Pat::AnyKey) => true,
                Some(Pat::Key(k)) => k == key,
                _ => false,
            }
            && p[..path.len()].iter().zip(path).all(|(pat, seg)| pat_matches_seg(pat, seg))
    })
}

fn render_path(path: &[PathSeg<'_>]) -> String {
    let mut out = String::from("$");
    for seg in path {
        match seg {
            PathSeg::Key(k) if !k.is_empty() && k.chars().all(|c| c.is_alphanumeric() || c == '_') => {
                out.push('.');
                out.push_str(k);
            }
            PathSeg::Key(k) => {
                out.push('[');
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(']');
            }
            PathSeg::Index(i) => out.push_str(&format!("[{i}]")),
            PathSeg::Raw(v) => out.push_str(&format!("[{}]", preview(v, 40))),
        }
    }
    out
}

// ------------------------------------------------------------------------------------- texts

fn show(v: &Value) -> String {
    preview(v, SHOW)
}

fn cut(text: &str) -> String {
    if text.chars().count() <= SHOW {
        text.to_string()
    } else {
        let head: String = text.chars().take(SHOW - 1).collect();
        format!("{head}…")
    }
}

/// `show(v)` followed by a note, still at most [`SHOW`] characters.
fn noted(v: &Value, note: &str) -> String {
    let room = SHOW.saturating_sub(note.chars().count() + 1).max(20);
    cut(&format!("{} {}", preview(v, room), note))
}

// --------------------------------------------------------------------------------- differences

/// The first place where two values differ.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValueDiff {
    /// Where, like `$.items[3].price`.
    pub path: String,
    /// What the original has there (at most 240 characters).
    pub expected: String,
    /// What the candidate has there (at most 240 characters).
    pub got: String,
}

#[cfg(test)]
/// The first difference between `expected` and `got` under `rules`, or `None` when they are the
/// same. The rules of the module doc apply: numbers by kind, order and key order, sets as bags,
/// sharing, and the `ignore` paths on both sides.
pub fn first_difference(expected: &Value, got: &Value, rules: &Rules) -> Option<ValueDiff> {
    let ignore = parse_patterns(&rules.ignore);
    Walker::new(rules, &ignore).root(expected, got)
}

#[cfg(test)]
/// Whether `a` and `b` are the same under `rules`.
pub fn same(a: &Value, b: &Value, rules: &Rules) -> bool {
    first_difference(a, b, rules).is_none()
}

// ------------------------------------------------------------------------------------- kinds

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Null,
    Bool,
    Num,
    Str,
    List,
    Tuple,
    Set,
    Dict,
    Map,
    Object,
    Ndarray,
    Bytes,
    Text,
    Undefined,
    Opaque,
    Other,
}

fn kind(v: &Value) -> Kind {
    match v {
        Value::Null => Kind::Null,
        Value::Bool(_) => Kind::Bool,
        Value::Number(_) => Kind::Num,
        Value::String(_) => Kind::Str,
        Value::Array(_) => Kind::List,
        Value::Object(_) => match wire::tag(v) {
            None => Kind::Dict,
            Some("int" | "float") => {
                if num_of(v).is_some() {
                    Kind::Num
                } else {
                    Kind::Other
                }
            }
            Some("bytes") => Kind::Bytes,
            Some("tuple") => Kind::Tuple,
            Some("set") => Kind::Set,
            Some("map") => Kind::Map,
            Some("dict") => Kind::Dict,
            Some("object") => Kind::Object,
            Some("ndarray") => Kind::Ndarray,
            Some("undefined") => Kind::Undefined,
            Some("opaque") => Kind::Opaque,
            Some("date" | "datetime" | "time" | "timedelta" | "decimal") => Kind::Text,
            Some(_) => Kind::Other,
        },
    }
}

/// A number as the wire writes it.
#[derive(Debug, Clone, PartialEq)]
enum Num {
    /// A signed 64-bit integer from JSON (no allocation).
    Int(i64),
    /// An unsigned 64-bit integer from JSON (no allocation).
    UInt(u64),
    /// A normalised decimal BigInt from the wire (`{"$t": "int", "v": "..."}`).
    BigInt(String),
    Float(f64),
}

fn num_of(v: &Value) -> Option<Num> {
    match v {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(Num::Int(i))
            } else if let Some(u) = n.as_u64() {
                Some(Num::UInt(u))
            } else {
                n.as_f64().map(Num::Float)
            }
        }
        Value::Object(map) => match wire::tag(v) {
            Some("int") => map.get("v")?.as_str().map(|s| Num::BigInt(normalise_int(s))),
            Some("float") => match map.get("v")?.as_str()? {
                "NaN" => Some(Num::Float(f64::NAN)),
                "Infinity" => Some(Num::Float(f64::INFINITY)),
                "-Infinity" => Some(Num::Float(f64::NEG_INFINITY)),
                "-0.0" => Some(Num::Float(-0.0)),
                other => other.trim().parse::<f64>().ok().map(Num::Float),
            },
            _ => None,
        },
        _ => None,
    }
}

/// Extracts a plain finite `f64` value (JSON float or non-shared wire float) when it cannot carry
/// graph sharing or BigInt distinctions.
fn as_plain_finite_float(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) if n.is_f64() => n.as_f64().filter(|f| f.is_finite()),
        Value::Object(map) if wire::tag(v) == Some("float") => {
            let f = match map.get("v")?.as_str()? {
                "-0.0" => -0.0,
                other => other.trim().parse::<f64>().ok()?,
            };
            f.is_finite().then_some(f)
        }
        _ => None,
    }
}

/// Writes `s` as a JSON string literal into `out`, matching `serde_json::to_string(s)`.
fn write_json_string(s: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push('"');
    let mut start = 0;
    for (i, b) in s.bytes().enumerate() {
        let esc: Option<&[u8]> = match b {
            b'"' => Some(b"\\\""),
            b'\\' => Some(b"\\\\"),
            0x08 => Some(b"\\b"),
            0x0c => Some(b"\\f"),
            b'\n' => Some(b"\\n"),
            b'\r' => Some(b"\\r"),
            b'\t' => Some(b"\\t"),
            0x00..=0x1f => None,
            _ => continue,
        };
        if s.is_char_boundary(i) {
            out.push_str(&s[start..i]);
            if let Some(seq) = esc {
                // Safety/purity: ASCII escape sequences are valid UTF-8.
                out.push_str(std::str::from_utf8(seq).unwrap_or_default());
            } else {
                let hi = HEX[usize::from(b >> 4)];
                let lo = HEX[usize::from(b & 0x0f)];
                out.push_str("\\u00");
                out.push(char::from(hi));
                out.push(char::from(lo));
            }
            start = i + 1;
        }
    }
    out.push_str(&s[start..]);
    out.push('"');
}

/// Writes `v` as 16 lowercase hexadecimal digits into `out`.
fn write_hex_u64(v: u64, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut buf = [0u8; 16];
    let mut x = v;
    for slot in buf.iter_mut().rev() {
        *slot = HEX[(x & 0x0f) as usize];
        x >>= 4;
    }
    out.push_str(std::str::from_utf8(&buf).unwrap_or_default());
}

/// Decimal integer text without a plus sign or leading zeros; `-0` is `0`.
fn normalise_int(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    write_normalised_int(text, &mut out);
    out
}

/// Writes decimal integer text without a plus sign or leading zeros; `-0` is `0`.
fn write_normalised_int(text: &str, out: &mut String) {
    let t = text.trim();
    let (negative, digits) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        out.push_str(t);
        return;
    }
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        out.push('0');
    } else {
        if negative {
            out.push('-');
        }
        out.push_str(trimmed);
    }
}

/// Whether two floats are the same: exactly (NaN equals NaN, 0.0 and -0.0 differ), or, with a
/// tolerance, within `tolerance` of the larger one.
fn float_same(a: f64, b: f64, tolerance: f64) -> bool {
    if a.is_nan() || b.is_nan() {
        return a.is_nan() && b.is_nan();
    }
    if tolerance > 0.0 {
        a == b || (a.is_finite() && b.is_finite() && (a - b).abs() <= tolerance * a.abs().max(b.abs()))
    } else {
        a.to_bits() == b.to_bits()
    }
}

fn int_as_float(text: &str) -> Option<f64> {
    // Rust can parse a perfectly finite (very large) integer as infinity.
    text.parse::<f64>().ok().filter(|n| n.is_finite())
}

fn text_of<'v>(v: &'v Value, key: &str) -> &'v str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn items_of(v: &Value) -> Option<&[Value]> {
    match v {
        Value::Array(items) => Some(items.as_slice()),
        _ => v.get("v")?.as_array().map(Vec::as_slice),
    }
}

/// The element type of an array's `dtype` when it is one this module can read: a letter (`f` float,
/// `i` signed, `u` unsigned) and the size in bytes. Little-endian only.
fn parse_dtype(dtype: &str) -> Option<(char, usize)> {
    let name = dtype.strip_prefix(['<', '=', '|']).unwrap_or(dtype);
    Some(match name {
        "float32" | "f4" => ('f', 4),
        "float64" | "f8" | "double" => ('f', 8),
        "int8" | "i1" => ('i', 1),
        "int16" | "i2" => ('i', 2),
        "int32" | "i4" => ('i', 4),
        "int64" | "i8" => ('i', 8),
        "uint8" | "u1" | "bool" | "b1" | "?" => ('u', 1),
        "uint16" | "u2" => ('u', 2),
        "uint32" | "u4" => ('u', 4),
        "uint64" | "u8" => ('u', 8),
        _ => return None,
    })
}

fn element_bytes(bytes: &[u8], index: usize, size: usize) -> Option<&[u8]> {
    bytes.get(index * size..(index + 1) * size)
}

fn read_float(bytes: &[u8], index: usize, size: usize) -> Option<f64> {
    let b = element_bytes(bytes, index, size)?;
    match size {
        4 => Some(f64::from(f32::from_le_bytes(b.try_into().ok()?))),
        8 => Some(f64::from_le_bytes(b.try_into().ok()?)),
        _ => None,
    }
}

/// One element of an array as text, for a message.
fn element_text(bytes: &[u8], index: usize, class: char, size: usize) -> String {
    let Some(b) = element_bytes(bytes, index, size) else {
        return "(nothing)".to_string();
    };
    match class {
        'f' => read_float(bytes, index, size).map_or_else(|| "?".to_string(), |f| f.to_string()),
        'i' => {
            let mut buf = [if b[size - 1] & 0x80 != 0 { 0xff } else { 0 }; 8];
            buf[..size].copy_from_slice(b);
            i64::from_le_bytes(buf).to_string()
        }
        _ => {
            let mut buf = [0u8; 8];
            buf[..size].copy_from_slice(b);
            u64::from_le_bytes(buf).to_string()
        }
    }
}

fn unravel(shape: &Value, mut flat: usize) -> Vec<usize> {
    let dims: Vec<usize> = shape
        .as_array()
        .map(|a| a.iter().filter_map(|d| d.as_u64().and_then(|d| usize::try_from(d).ok())).collect())
        .unwrap_or_default();
    if dims.is_empty() || dims.contains(&0) {
        return vec![flat];
    }
    let mut out = vec![0; dims.len()];
    for (slot, dim) in out.iter_mut().zip(&dims).rev() {
        *slot = flat % dim;
        flat /= dim;
    }
    out
}

// -------------------------------------------------------------------------------- sharing

enum Sharing<'a> {
    Plain,
    Shared(u64, &'a Value),
    Ref(u64),
}

fn sharing(v: &Value) -> Sharing<'_> {
    match wire::tag(v) {
        Some("shared") => match v.get("id").and_then(Value::as_u64) {
            Some(id) => Sharing::Shared(id, v.get("v").unwrap_or(&NULL)),
            None => Sharing::Plain,
        },
        Some("ref") => match v.get("id").and_then(Value::as_u64) {
            Some(id) => Sharing::Ref(id),
            None => Sharing::Plain,
        },
        _ => Sharing::Plain,
    }
}

// ----------------------------------------------------------------------------- dict entries

/// The key of a dict entry: a string, or (for a map) any other value.
#[derive(Debug, Clone, Copy)]
enum KeyRef<'a> {
    Str(&'a str),
    Val(&'a Value),
}

impl<'a> KeyRef<'a> {
    fn seg(self) -> PathSeg<'a> {
        match self {
            KeyRef::Str(s) => PathSeg::Key(s),
            KeyRef::Val(v) => PathSeg::Raw(v),
        }
    }

    fn text(self) -> String {
        match self {
            KeyRef::Str(s) => serde_json::to_string(s).unwrap_or_default(),
            KeyRef::Val(v) => show(v),
        }
    }
}

/// The entries of a dict (plain or tagged) or a map, in the order the value has them (a plain
/// object: sorted by key), without the entries an ignore path matches. `None` when the value is
/// not written the way the wire table says.
fn entries<'v>(v: &'v Value, ignore: &[Vec<Pat>], path: &mut Path<'v>) -> Option<Vec<(KeyRef<'v>, &'v Value)>> {
    let mut out = Vec::new();
    let map = v.as_object()?;
    if wire::tag(v).is_none() {
        out.reserve(map.len());
        for (key, value) in map {
            if !child_ignored_key(ignore, path, key) {
                out.push((KeyRef::Str(key), value));
            }
        }
    } else {
        let pairs = map.get("v")?.as_array()?;
        out.reserve(pairs.len());
        for pair in pairs {
            let [key, value] = pair.as_array()?.as_slice() else { return None };
            let key = match key {
                Value::String(s) => KeyRef::Str(s),
                other => KeyRef::Val(other),
            };
            if !child_ignored(ignore, path, key.seg()) {
                out.push((key, value));
            }
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------------- canonical

/// Sort keys and matching hints for order-free comparisons. They omit sharing and
/// cannot prove equality on their own.
struct Canon<'a> {
    unordered: bool,
    ignore: &'a [Vec<Pat>],
    /// Write every number (and the bytes of an array) as a placeholder: two values that could be
    /// the same under a float tolerance have the same text.
    skeleton: bool,
    ordered_sets: bool,
    distinct_bigint: bool,
}

impl Canon<'_> {
    /// Appends the canonical text of one item of a bag (its key if any, and its value) to `out`.
    fn item_into<'a>(&self, item: &Item<'a>, path: &mut Path<'a>, out: &mut String) {
        if let Some(k) = item.key {
            self.write_key(k, out);
        }
        out.push('=');
        if self.ignore.is_empty() {
            self.write(item.val, path, out, 0);
        } else {
            path.push(item.key.map_or(PathSeg::Index(item.idx), KeyRef::seg));
            self.write(item.val, path, out, 0);
            path.pop();
        }
    }

    fn write_key(&self, key: KeyRef<'_>, out: &mut String) {
        match key {
            KeyRef::Str(s) => write_json_string(s, out),
            KeyRef::Val(v) => {
                Canon { unordered: false, ignore: &[], skeleton: false, ..*self }.write(v, &mut Vec::new(), out, 0)
            }
        }
    }

    fn write<'a>(&self, v: &'a Value, path: &mut Path<'a>, out: &mut String, depth: usize) {
        if depth > MAX_DEPTH {
            out.push('~');
            return;
        }
        match v {
            Value::Null => {
                out.push('n');
                return;
            }
            Value::Bool(b) => {
                out.push(if *b { 't' } else { 'f' });
                return;
            }
            Value::String(s) => {
                out.push('s');
                write_json_string(s, out);
                return;
            }
            Value::Number(n) => {
                if self.skeleton {
                    out.push('N');
                } else if let Some(i) = n.as_i64() {
                    out.push('i');
                    let _ = std::fmt::Write::write_fmt(out, format_args!("{i}"));
                } else if let Some(u) = n.as_u64() {
                    out.push('i');
                    let _ = std::fmt::Write::write_fmt(out, format_args!("{u}"));
                } else if let Some(f) = n.as_f64() {
                    if f.is_nan() {
                        out.push_str("fNaN");
                    } else {
                        out.push('f');
                        write_hex_u64(f.to_bits(), out);
                    }
                } else {
                    out.push('?');
                }
                return;
            }
            Value::Array(items) => {
                self.write_sequence('L', items, path, out, depth, self.unordered);
                return;
            }
            Value::Object(_) => {}
        }
        match sharing(v) {
            Sharing::Shared(_, inner) => return self.write(inner, path, out, depth + 1),
            Sharing::Ref(_) => {
                out.push('R');
                return;
            }
            Sharing::Plain => {}
        }
        match kind(v) {
            Kind::Null => out.push('n'),
            Kind::Bool => out.push(if v.as_bool() == Some(true) { 't' } else { 'f' }),
            Kind::Str => {
                out.push('s');
                if let Some(s) = v.as_str() {
                    write_json_string(s, out);
                } else {
                    out.push_str(&serde_json::to_string(v).unwrap_or_default());
                }
            }
            Kind::Num if self.distinct_bigint && wire::tag(v) == Some("int") => {
                out.push('b');
                write_normalised_int(text_of(v, "v"), out);
            }
            Kind::Num if self.skeleton => out.push('N'),
            Kind::Num => match num_of(v) {
                Some(Num::Int(i)) => {
                    out.push('i');
                    let _ = std::fmt::Write::write_fmt(out, format_args!("{i}"));
                }
                Some(Num::UInt(u)) => {
                    out.push('i');
                    let _ = std::fmt::Write::write_fmt(out, format_args!("{u}"));
                }
                Some(Num::BigInt(text)) => {
                    out.push('i');
                    out.push_str(&text);
                }
                Some(Num::Float(f)) if f.is_nan() => out.push_str("fNaN"),
                Some(Num::Float(f)) => {
                    out.push('f');
                    write_hex_u64(f.to_bits(), out);
                }
                None => out.push('?'),
            },
            Kind::List | Kind::Tuple | Kind::Set => {
                let k = kind(v);
                let tag = match k {
                    Kind::List => 'L',
                    Kind::Tuple => 'T',
                    _ => 'S',
                };
                out.push(tag);
                if k == Kind::Set && v.get("frozen").and_then(Value::as_bool) == Some(true) {
                    out.push('!');
                }
                let unordered = self.unordered || (k == Kind::Set && !self.ordered_sets);
                if let Some(items) = items_of(v) {
                    self.write_sequence_items(items, path, out, depth, unordered);
                } else {
                    out.push_str("[]");
                }
            }
            Kind::Dict | Kind::Map => {
                out.push(if kind(v) == Kind::Dict { 'D' } else { 'M' });
                let no_ignore = self.ignore.is_empty();
                if no_ignore
                    && let Some(map) = v.as_object()
                    && wire::tag(v).is_none()
                {
                    // Plain JSON objects (`serde_json::Map` = `BTreeMap`) are already sorted by key,
                    // so their canonical order is identical whether `self.unordered` is set or not.
                    out.push('{');
                    for (key, value) in map {
                        write_json_string(key, out);
                        out.push(':');
                        self.write(value, path, out, depth + 1);
                        out.push(',');
                    }
                    out.push('}');
                    return;
                }
                if !self.unordered {
                    out.push('{');
                    if no_ignore
                        && wire::tag(v) == Some("dict")
                        && let Some(pairs) = items_of(v)
                    {
                        for pair in pairs {
                            if let [key, value] = pair.as_array().map(Vec::as_slice).unwrap_or(&[]) {
                                match key {
                                    Value::String(s) => write_json_string(s, out),
                                    other => {
                                        Canon { unordered: false, ignore: &[], skeleton: false, ..*self }
                                            .write(other, path, out, 0);
                                    }
                                }
                                out.push(':');
                                self.write(value, path, out, depth + 1);
                                out.push(',');
                            }
                        }
                    } else if let Some(found) = entries(v, self.ignore, path) {
                        for (key, value) in found {
                            self.write_key(key, out);
                            out.push(':');
                            if no_ignore {
                                self.write(value, path, out, depth + 1);
                            } else {
                                path.push(key.seg());
                                self.write(value, path, out, depth + 1);
                                path.pop();
                            }
                            out.push(',');
                        }
                    } else {
                        out.push_str(&v.to_string());
                    }
                    out.push('}');
                    return;
                }
                // Unordered dict/map: read pairs directly without allocating `entries()` when no
                // ignore rules apply, detect already-sorted keys in O(k) to skip sorting, and use
                // a single flat String arena instead of per-entry heap Strings when sorting is needed.
                if no_ignore
                    && wire::tag(v) == Some("dict")
                    && let Some(pairs) = items_of(v)
                {
                    let mut all_str_pairs = true;
                    let mut sorted = true;
                    let mut prev_str: Option<&str> = None;
                    for pair in pairs {
                        let Some([key, _]) = pair.as_array().map(Vec::as_slice) else {
                            all_str_pairs = false;
                            break;
                        };
                        let Value::String(s) = key else {
                            all_str_pairs = false;
                            break;
                        };
                        if let Some(p) = prev_str
                            && p > s.as_str()
                        {
                            sorted = false;
                        }
                        prev_str = Some(s.as_str());
                    }
                    if all_str_pairs {
                        if sorted {
                            out.push('{');
                            for pair in pairs {
                                let Some([key, value]) = pair.as_array().map(Vec::as_slice) else {
                                    continue;
                                };
                                if let Value::String(s) = key {
                                    write_json_string(s, out);
                                    out.push(':');
                                    self.write(value, path, out, depth + 1);
                                    out.push(',');
                                }
                            }
                            out.push('}');
                            return;
                        }
                        let mut arena = String::new();
                        let mut spans: Vec<std::ops::Range<usize>> = Vec::with_capacity(pairs.len());
                        for pair in pairs {
                            let Some([key, value]) = pair.as_array().map(Vec::as_slice) else {
                                continue;
                            };
                            let start = arena.len();
                            if let Value::String(s) = key {
                                write_json_string(s, &mut arena);
                            }
                            arena.push(':');
                            self.write(value, path, &mut arena, depth + 1);
                            spans.push(start..arena.len());
                        }
                        spans.sort_by(|a, b| arena[a.clone()].cmp(&arena[b.clone()]));
                        out.push('{');
                        for span in spans {
                            out.push_str(&arena[span]);
                            out.push(',');
                        }
                        out.push('}');
                        return;
                    }
                }
                let mut parts = Vec::new();
                if let Some(found) = entries(v, self.ignore, path) {
                    for (key, value) in found {
                        let mut s = String::new();
                        self.write_key(key, &mut s);
                        s.push(':');
                        path.push(key.seg());
                        self.write(value, path, &mut s, depth + 1);
                        path.pop();
                        parts.push(s);
                    }
                } else {
                    out.push_str(&v.to_string());
                }
                parts.sort();
                out.push('{');
                for (i, part) in parts.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(part);
                }
                out.push('}');
            }
            Kind::Object | Kind::Other => {
                out.push('O');
                write_json_string(text_of(v, "class"), out);
                out.push_str(wire::tag(v).unwrap_or(""));
                out.push('(');
                let fields =
                    if kind(v) == Kind::Object { v.get("fields").and_then(Value::as_object) } else { v.as_object() };
                if let Some(fields) = fields {
                    let no_ignore = self.ignore.is_empty();
                    for (name, value) in fields {
                        if name == wire::TAG {
                            continue;
                        }
                        if !no_ignore {
                            if child_ignored_key(self.ignore, path, name) {
                                continue;
                            }
                            write_json_string(name, out);
                            out.push(':');
                            path.push(PathSeg::Key(name));
                            self.write(value, path, out, depth + 1);
                            path.pop();
                        } else {
                            write_json_string(name, out);
                            out.push(':');
                            self.write(value, path, out, depth + 1);
                        }
                        out.push(',');
                    }
                }
                out.push(')');
            }
            Kind::Ndarray => {
                out.push('A');
                out.push_str(text_of(v, "dtype"));
                out.push_str(&v.get("shape").map(Value::to_string).unwrap_or_default());
                out.push_str(if v.get("scalar").and_then(Value::as_bool) == Some(true) { "s" } else { "a" });
                if !self.skeleton {
                    write_digest_of(text_of(v, "b64"), out);
                }
            }
            Kind::Bytes => {
                out.push('B');
                out.push_str(text_of(v, "class"));
                out.push(':');
                write_digest_of(text_of(v, "b64"), out);
            }
            Kind::Text => {
                out.push('X');
                out.push_str(wire::tag(v).unwrap_or(""));
                out.push(':');
                out.push_str(text_of(v, "v"));
            }
            Kind::Undefined => out.push('u'),
            Kind::Opaque => {
                out.push('?');
                out.push_str(text_of(v, "class"));
            }
        }
    }

    fn write_sequence<'a>(
        &self,
        tag: char,
        items: &'a [Value],
        path: &mut Path<'a>,
        out: &mut String,
        depth: usize,
        unordered: bool,
    ) {
        out.push(tag);
        self.write_sequence_items(items, path, out, depth, unordered);
    }

    fn write_sequence_items<'a>(
        &self,
        items: &'a [Value],
        path: &mut Path<'a>,
        out: &mut String,
        depth: usize,
        unordered: bool,
    ) {
        let no_ignore = self.ignore.is_empty();
        if !unordered {
            out.push('[');
            let mut first = true;
            for (i, item) in items.iter().enumerate() {
                if !no_ignore && child_ignored_index(self.ignore, path, i) {
                    continue;
                }
                if !first {
                    out.push(',');
                }
                first = false;
                if no_ignore {
                    self.write(item, path, out, depth + 1);
                } else {
                    path.push(PathSeg::Index(i));
                    self.write(item, path, out, depth + 1);
                    path.pop();
                }
            }
            out.push(']');
            return;
        }
        let mut arena = String::new();
        let mut spans: Vec<(std::ops::Range<usize>, usize)> = Vec::with_capacity(items.len());
        for (i, item) in items.iter().enumerate() {
            if !no_ignore && child_ignored_index(self.ignore, path, i) {
                continue;
            }
            let start = arena.len();
            if no_ignore {
                self.write(item, path, &mut arena, depth + 1);
            } else {
                path.push(PathSeg::Index(i));
                self.write(item, path, &mut arena, depth + 1);
                path.pop();
            }
            spans.push((start..arena.len(), i));
        }
        spans.sort_by(|a, b| arena[a.0.clone()].cmp(&arena[b.0.clone()]));
        out.push('[');
        for (i, (span, _)) in spans.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&arena[span.clone()]);
        }
        out.push(']');
    }
}

/// Sixteen hex characters standing for the bytes a base64 text holds.
fn write_digest_of(b64_text: &str, out: &mut String) {
    match b64::decode(b64_text) {
        Some(bytes) => {
            let hash = blake3::hash(&bytes);
            let bytes = hash.as_bytes();
            write_hex_u64(u64::from_be_bytes(bytes[..8].try_into().unwrap_or([0; 8])), out);
        }
        None => {
            out.push_str("raw:");
            out.push_str(b64_text);
        }
    }
}

/// True when `v` is a plain scalar JSON value that cannot hold wire references or sub-containers.
fn is_plain_scalar(v: &Value) -> bool {
    matches!(v, Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_))
}

// ----------------------------------------------------------------------------------- walker

/// One element of an order-free comparison: a list item, or an entry of a dict or map.
#[derive(Debug, Clone, Copy)]
struct Item<'a> {
    idx: usize,
    key: Option<KeyRef<'a>>,
    val: &'a Value,
}

#[derive(Default)]
struct Links {
    ab: HashMap<u64, u64>,
    ba: HashMap<u64, u64>,
    at_a: HashMap<u64, String>,
    at_b: HashMap<u64, String>,
}

struct Walker<'r> {
    rules: &'r Rules,
    ignore: &'r [Vec<Pat>],
    tol: f64,
    links: Links,
    /// Only whether values differ matters, not how: no text is made for a difference.
    quiet: bool,
}

impl<'r> Walker<'r> {
    fn new(rules: &'r Rules, ignore: &'r [Vec<Pat>]) -> Self {
        Walker { rules, ignore, tol: sane_tolerance(rules.float_tolerance), links: Links::default(), quiet: false }
    }

    fn canon(&self) -> Canon<'r> {
        Canon {
            unordered: self.rules.unordered,
            ignore: self.ignore,
            skeleton: false,
            ordered_sets: self.rules.ordered_sets,
            distinct_bigint: self.rules.distinct_bigint,
        }
    }

    fn diff(&self, path: &[PathSeg<'_>], expected: String, got: String) -> ValueDiff {
        if self.quiet {
            return ValueDiff { path: String::new(), expected: String::new(), got: String::new() };
        }
        ValueDiff { path: render_path(path), expected: cut(&expected), got: cut(&got) }
    }

    fn diff_at<'a>(&self, path: &mut Path<'a>, seg: PathSeg<'a>, expected: String, got: String) -> ValueDiff {
        path.push(seg);
        let d = self.diff(path, expected, got);
        path.pop();
        d
    }

    fn different(&self, path: &[PathSeg<'_>], a: &Value, b: &Value) -> ValueDiff {
        if self.quiet {
            return self.diff(path, String::new(), String::new());
        }
        self.diff(path, show(a), show(b))
    }

    /// Compares two whole values (the path `$`), unless the rules ignore the whole value.
    fn root<'a>(&mut self, a: &'a Value, b: &'a Value) -> Option<ValueDiff> {
        if is_ignored(self.ignore, &[]) {
            return None;
        }
        let mut path = Vec::with_capacity(16);
        self.cmp(a, b, &mut path, 0)
    }

    fn cmp<'a>(&mut self, a: &'a Value, b: &'a Value, path: &mut Path<'a>, depth: usize) -> Option<ValueDiff> {
        if depth > MAX_DEPTH {
            return Some(self.diff(path, "a value nested too deeply to compare".into(), show(b)));
        }
        match (a, b) {
            (Value::Null, Value::Null) => return None,
            (Value::Bool(x), Value::Bool(y)) => return (x != y).then(|| self.different(path, a, b)),
            (Value::String(x), Value::String(y)) => return (x != y).then(|| self.different(path, a, b)),
            (Value::Number(_), Value::Number(_)) if a == b => return None,
            (Value::Number(_), Value::Number(_)) if self.tol == 0.0 && !self.rules.distinct_bigint => {
                return Some(self.different(path, a, b));
            }
            (Value::Array(_), Value::Array(_)) => {
                return self.sequence(a, b, self.rules.unordered, path, depth);
            }
            (Value::Object(ma), Value::Object(mb)) => {
                let (ta, tb) = (wire::tag(a), wire::tag(b));
                let plain_obj = |t: Option<&str>| matches!(t, None | Some("dict" | "map" | "object" | "int" | "float"));
                if plain_obj(ta) && plain_obj(tb) {
                    return match (ta, tb) {
                        (None, None) => self.plain_dicts(ma, mb, path, depth),
                        (Some("dict"), Some("dict")) => self.dict_tagged(a, b, path, depth),
                        (Some("object"), Some("object")) => self.object(a, b, path, depth),
                        _ => {
                            let (ka, kb) = (kind(a), kind(b));
                            if ka != kb {
                                return Some(self.different(path, a, b));
                            }
                            match ka {
                                Kind::Num => self.numbers(a, b, path),
                                Kind::Dict | Kind::Map => self.dict_tagged(a, b, path, depth),
                                Kind::Other => {
                                    if ta != tb {
                                        return Some(self.different(path, a, b));
                                    }
                                    self.fields(ma, mb, path, depth)
                                }
                                _ => Some(self.different(path, a, b)),
                            }
                        }
                    };
                }
            }
            _ => {}
        }
        match (sharing(a), sharing(b)) {
            (Sharing::Plain, Sharing::Plain) => {}
            (Sharing::Shared(i, inner_a), Sharing::Shared(j, inner_b)) => {
                self.links.at_a.insert(i, render_path(path));
                self.links.at_b.insert(j, render_path(path));
                if let Some(d) = self.link(i, j, path) {
                    return Some(d);
                }
                return self.cmp(inner_a, inner_b, path, depth + 1);
            }
            (Sharing::Ref(i), Sharing::Ref(j)) => return self.refs(i, j, path),
            (sa, sb) => {
                let side = |s: &Sharing<'_>, v: &Value| match s {
                    Sharing::Plain => noted(v, "(a separate copy)"),
                    Sharing::Shared(_, inner) => noted(inner, "(the same object is used in more than one place)"),
                    Sharing::Ref(_) => "the same object as another place in the value".to_string(),
                };
                return Some(self.diff(path, side(&sa, a), side(&sb, b)));
            }
        }
        let (ka, kb) = (kind(a), kind(b));
        if ka == Kind::Opaque || kb == Kind::Opaque {
            let side = |k: Kind, v: &Value| {
                if k == Kind::Opaque { noted(v, "(not data: cannot be compared)") } else { show(v) }
            };
            return Some(self.diff(path, side(ka, a), side(kb, b)));
        }
        if ka != kb {
            return Some(self.different(path, a, b));
        }
        match ka {
            Kind::Null | Kind::Undefined | Kind::Opaque => None,
            Kind::Bool => (a != b).then(|| self.different(path, a, b)),
            Kind::Str => (a != b).then(|| self.different(path, a, b)),
            Kind::Num => self.numbers(a, b, path),
            Kind::List => self.sequence(a, b, self.rules.unordered, path, depth),
            Kind::Tuple => self.sequence(a, b, self.rules.unordered, path, depth),
            Kind::Set => {
                let frozen = |v: &Value| v.get("frozen").and_then(Value::as_bool) == Some(true);
                if frozen(a) != frozen(b) {
                    return Some(self.different(path, a, b));
                }
                self.sequence(a, b, self.rules.unordered || !self.rules.ordered_sets, path, depth)
            }
            Kind::Dict | Kind::Map => self.dict(a, b, path, depth),
            Kind::Object => self.object(a, b, path, depth),
            Kind::Ndarray => self.ndarray(a, b, path),
            Kind::Bytes => self.bytes(a, b, path),
            Kind::Text => {
                (wire::tag(a) != wire::tag(b) || text_of(a, "v") != text_of(b, "v")).then(|| self.different(path, a, b))
            }
            Kind::Other => {
                if wire::tag(a) != wire::tag(b) {
                    return Some(self.different(path, a, b));
                }
                let (Some(ma), Some(mb)) = (a.as_object(), b.as_object()) else {
                    return Some(self.different(path, a, b));
                };
                self.fields(ma, mb, path, depth)
            }
        }
    }

    /// Two references: they must point at corresponding shared values. A reference to a value that
    /// was never written out (it lies in an ignored part, or the data is damaged) can only be the
    /// same as a reference to the same id. Kept out of `cmp` so that deep values cost less stack.
    #[inline(never)]
    fn refs(&mut self, i: u64, j: u64, path: &[PathSeg<'_>]) -> Option<ValueDiff> {
        if (!self.links.at_a.contains_key(&i) || !self.links.at_b.contains_key(&j)) && i != j {
            return Some(self.diff(
                path,
                "a reference to a value that is not in the data".to_string(),
                "a reference to another value that is not in the data".to_string(),
            ));
        }
        self.link(i, j, path)
    }

    /// Records that the shared value `i` of the original is the shared value `j` of the candidate,
    /// or says they cannot be, because one of them is already paired with another.
    fn link(&mut self, i: u64, j: u64, path: &[PathSeg<'_>]) -> Option<ValueDiff> {
        let links = &mut self.links;
        let clash = links.ab.get(&i).is_some_and(|x| *x != j) || links.ba.get(&j).is_some_and(|y| *y != i);
        if clash {
            let place = |map: &HashMap<u64, String>, id: u64| {
                map.get(&id).map_or_else(|| "another place".to_string(), |p| format!("the value at {p}"))
            };
            return Some(self.diff(
                path,
                format!("the same object as {}", place(&self.links.at_a, i)),
                format!("the same object as {}, which is a different one", place(&self.links.at_b, j)),
            ));
        }
        links.ab.insert(i, j);
        links.ba.insert(j, i);
        None
    }

    fn numbers(&self, a: &Value, b: &Value, path: &[PathSeg<'_>]) -> Option<ValueDiff> {
        if self.rules.distinct_bigint {
            let bigint = |v| wire::tag(v) == Some("int");
            if bigint(a) != bigint(b) {
                let display = |v| if bigint(v) { noted(v, "(BigInt)") } else { noted(v, "(Number)") };
                return Some(self.diff(path, display(a), display(b)));
            }
        }
        let (Some(x), Some(y)) = (num_of(a), num_of(b)) else { return (a != b).then(|| self.different(path, a, b)) };
        let int_as_f64 = |n: Num| match n {
            Num::Int(i) => Some(i as f64),
            Num::UInt(u) => Some(u as f64),
            Num::BigInt(s) => int_as_float(&s),
            Num::Float(_) => None,
        };
        let equal = match (&x, &y) {
            (Num::Int(p), Num::Int(q)) => p == q,
            (Num::UInt(p), Num::UInt(q)) => p == q,
            (Num::Int(p), Num::UInt(q)) => *p >= 0 && (*p as u64) == *q,
            (Num::UInt(p), Num::Int(q)) => *q >= 0 && *p == (*q as u64),
            (Num::BigInt(p), Num::BigInt(q)) => p == q,
            (Num::BigInt(s), Num::Int(i)) | (Num::Int(i), Num::BigInt(s)) => s.parse::<i64>().ok() == Some(*i),
            (Num::BigInt(s), Num::UInt(u)) | (Num::UInt(u), Num::BigInt(s)) => s.parse::<u64>().ok() == Some(*u),
            (Num::Float(p), Num::Float(q)) => float_same(*p, *q, self.tol),
            (n, Num::Float(f)) | (Num::Float(f), n) => {
                self.tol > 0.0 && int_as_f64(n.clone()).is_some_and(|i| float_same(i, *f, self.tol))
            }
        };
        (!equal).then(|| self.different(path, a, b))
    }

    fn sequence<'a>(
        &mut self,
        a: &'a Value,
        b: &'a Value,
        unordered: bool,
        path: &mut Path<'a>,
        depth: usize,
    ) -> Option<ValueDiff> {
        let (Some(la), Some(lb)) = (items_of(a), items_of(b)) else {
            return (a != b).then(|| self.different(path, a, b));
        };
        if !unordered {
            let no_ignore = self.ignore.is_empty();
            let mut ia = 0usize;
            let mut ib = 0usize;
            let mut seen_a = 0usize;
            let mut seen_b = 0usize;
            while ia < la.len() && ib < lb.len() {
                if !no_ignore && child_ignored_index(self.ignore, path, ia) {
                    ia += 1;
                    continue;
                }
                if !no_ignore && child_ignored_index(self.ignore, path, ib) {
                    ib += 1;
                    continue;
                }
                let (va, vb) = (&la[ia], &lb[ib]);
                if no_ignore
                    && va == vb
                    && (is_plain_scalar(va) && (self.tol == 0.0 || !matches!(va, Value::Number(_)))
                        || plain_json_eq(va, vb, 64))
                {
                    ia += 1;
                    ib += 1;
                    seen_a += 1;
                    seen_b += 1;
                    continue;
                }
                path.push(PathSeg::Index(ia));
                let found = self.cmp(va, vb, path, depth + 1);
                path.pop();
                if found.is_some() {
                    return found;
                }
                ia += 1;
                ib += 1;
                seen_a += 1;
                seen_b += 1;
            }
            while ia < la.len() && !no_ignore && child_ignored_index(self.ignore, path, ia) {
                ia += 1;
            }
            while ib < lb.len() && !no_ignore && child_ignored_index(self.ignore, path, ib) {
                ib += 1;
            }
            if ia < la.len() {
                seen_a += 1;
            } else if ib < lb.len() {
                seen_b += 1;
            }
            let la_rem = la.len() - ia;
            let lb_rem = lb.len() - ib;
            if la_rem > 0 || lb_rem > 0 {
                seen_a += la_rem.saturating_sub(1);
                seen_b += lb_rem.saturating_sub(1);
            }
            if la_rem != lb_rem {
                let side = |n: usize, v: &Value| {
                    let word = if n == 1 { "item" } else { "items" };
                    let head = format!("{n} {word}: ");
                    cut(&format!("{head}{}", preview(v, SHOW.saturating_sub(head.chars().count()).max(20))))
                };
                return Some(self.diff(path, side(seen_a, a), side(seen_b, b)));
            }
            return None;
        }
        let (xs, ys) = (pick_items(la, self.ignore, path), pick_items(lb, self.ignore, path));
        self.unordered(&xs, &ys, path, depth)
    }

    fn cmp_items<'a>(&mut self, x: Item<'a>, y: Item<'a>, path: &mut Path<'a>, depth: usize) -> Option<ValueDiff> {
        match (x.key, y.key) {
            (Some(kx), Some(ky)) => {
                if !self.keys_equal(kx, ky, path, depth) {
                    return Some(self.diff(path, format!("the key {}", kx.text()), format!("the key {}", ky.text())));
                }
                path.push(kx.seg());
            }
            _ => path.push(PathSeg::Index(x.idx)),
        }
        let found = self.cmp(x.val, y.val, path, depth + 1);
        path.pop();
        found
    }

    fn keys_equal<'a>(&mut self, a: KeyRef<'a>, b: KeyRef<'a>, path: &mut Path<'a>, depth: usize) -> bool {
        match (a, b) {
            (KeyRef::Str(p), KeyRef::Str(q)) => p == q,
            (KeyRef::Val(p), KeyRef::Val(q)) => {
                // Keys compare exactly, even under value tolerances. An object used as
                // a key can also occur in another key, a value or a different argument.
                let strict = Rules {
                    ordered_sets: self.rules.ordered_sets,
                    distinct_bigint: self.rules.distinct_bigint,
                    ..Rules::default()
                };
                let mut key = Walker::new(&strict, &[]);
                key.links = std::mem::take(&mut self.links);
                path.push(a.seg());
                let same = key.cmp(p, q, path, depth + 1).is_none();
                path.pop();
                self.links = key.links;
                same
            }
            _ => false,
        }
    }

    /// Items compared one by one, in the order they come.
    fn in_order<'a>(
        &mut self,
        xs: &[Item<'a>],
        ys: &[Item<'a>],
        a: &Value,
        b: &Value,
        path: &mut Path<'a>,
        depth: usize,
    ) -> Option<ValueDiff> {
        for (x, y) in xs.iter().zip(ys) {
            if let Some(d) = self.cmp_items(*x, *y, path, depth) {
                return Some(d);
            }
        }
        if xs.len() != ys.len() {
            let side = |n: usize, v: &Value| {
                let word = if n == 1 { "item" } else { "items" };
                let head = format!("{n} {word}: ");
                cut(&format!("{head}{}", preview(v, SHOW.saturating_sub(head.chars().count()).max(20))))
            };
            return Some(self.diff(path, side(xs.len(), a), side(ys.len(), b)));
        }
        None
    }

    /// Items compared as bags.
    fn unordered<'a>(
        &mut self,
        xs: &[Item<'a>],
        ys: &[Item<'a>],
        path: &mut Path<'a>,
        depth: usize,
    ) -> Option<ValueDiff> {
        if self.tol > 0.0 {
            if xs.len().max(ys.len()) > MATCH_LIMIT {
                let note = "(more than 2,000 items: compared in order, not in any order)";
                let found = self.in_order_items(xs, ys, path, depth);
                return found.map(|mut d| {
                    d.got = cut_with_note(&d.got, note);
                    d
                });
            }
            if let Some(done) = self.try_match_plain_floats(xs, ys) {
                return done;
            }
            return self.matching(xs, ys, path, depth);
        }
        let (arena_x, cx) = self.sorted_by_canon(xs, path);
        let (arena_y, cy) = self.sorted_by_canon(ys, path);
        // walk both sorted lists: what is left over on either side has no partner
        let (mut only_x, mut only_y) = (Vec::new(), Vec::new());
        let (mut i, mut j) = (0, 0);
        while i < cx.len() && j < cy.len() {
            match arena_x[cx[i].0.clone()].cmp(&arena_y[cy[j].0.clone()]) {
                std::cmp::Ordering::Equal => {
                    if let Some(d) = self.cmp_items(cx[i].1, cy[j].1, path, depth) {
                        return Some(d);
                    }
                    i += 1;
                    j += 1;
                }
                std::cmp::Ordering::Less => {
                    only_x.push(cx[i].1);
                    i += 1;
                }
                std::cmp::Ordering::Greater => {
                    only_y.push(cy[j].1);
                    j += 1;
                }
            }
        }
        only_x.extend(cx[i..].iter().map(|c| c.1));
        only_y.extend(cy[j..].iter().map(|c| c.1));
        self.report_unmatched(&only_x, &only_y, path)
    }

    /// Exact maximum-cardinality matching for bags of equal-length plain finite `f64` items when
    /// `0 < tol < 1`. Under `tol < 1`, values of opposite signs never compare equal (zeros match
    /// only zeros), and within each sign the compatibility relation is a unit-interval graph in
    /// log-magnitude space, so an O(n) two-pointer scan on sorted values is exact.
    fn try_match_plain_floats(&self, xs: &[Item<'_>], ys: &[Item<'_>]) -> Option<Option<ValueDiff>> {
        if self.tol <= 0.0 || self.tol >= 1.0 || xs.len() != ys.len() || self.rules.distinct_bigint {
            return None;
        }
        let mut ax: Vec<(f64, usize)> = Vec::with_capacity(xs.len());
        for x in xs {
            if x.key.is_some() {
                return None;
            }
            ax.push((as_plain_finite_float(x.val)?, x.idx));
        }
        let mut ay: Vec<(f64, usize)> = Vec::with_capacity(ys.len());
        for y in ys {
            if y.key.is_some() {
                return None;
            }
            ay.push((as_plain_finite_float(y.val)?, y.idx));
        }
        ax.sort_unstable_by(|p, q| p.0.total_cmp(&q.0));
        ay.sort_unstable_by(|p, q| p.0.total_cmp(&q.0));
        let tol = self.tol;
        let (mut i, mut j, mut matched) = (0usize, 0usize, 0usize);
        let n = ax.len();
        while i < n && j < n {
            let (a, b) = (ax[i].0, ay[j].0);
            if a < 0.0 && b < 0.0 {
                if float_same(a, b, tol) {
                    matched += 1;
                    i += 1;
                    j += 1;
                } else if b < a {
                    j += 1;
                } else {
                    i += 1;
                }
            } else if a == 0.0 && b == 0.0 {
                matched += 1;
                i += 1;
                j += 1;
            } else if a > 0.0 && b > 0.0 {
                if float_same(a, b, tol) {
                    matched += 1;
                    i += 1;
                    j += 1;
                } else if b < a {
                    j += 1;
                } else {
                    i += 1;
                }
            } else if b > 0.0 {
                i += 1;
            } else {
                j += 1;
            }
        }
        if matched == n {
            return Some(None);
        }
        Some(Some(self.diff(&[], format!("{n} items"), format!("{matched} items matched"))))
    }

    fn sorted_by_canon<'v>(
        &self,
        items: &[Item<'v>],
        path: &mut Path<'v>,
    ) -> (String, Vec<(std::ops::Range<usize>, Item<'v>)>) {
        let canon = self.canon();
        let mut arena = String::new();
        let mut out: Vec<(std::ops::Range<usize>, Item<'v>)> = Vec::with_capacity(items.len());
        for item in items {
            let start = arena.len();
            canon.item_into(item, path, &mut arena);
            out.push((start..arena.len(), *item));
        }
        out.sort_by(|p, q| arena[p.0.clone()].cmp(&arena[q.0.clone()]));
        (arena, out)
    }

    fn in_order_items<'a>(
        &mut self,
        xs: &[Item<'a>],
        ys: &[Item<'a>],
        path: &mut Path<'a>,
        depth: usize,
    ) -> Option<ValueDiff> {
        for (x, y) in xs.iter().zip(ys) {
            if let Some(d) = self.cmp_items(*x, *y, path, depth) {
                return Some(d);
            }
        }
        if xs.len() != ys.len() {
            let (n, m) = (xs.len(), ys.len());
            return Some(self.diff(path, format!("{n} items"), format!("{m} items")));
        }
        None
    }

    /// The difference to report when some items have no partner on the other side: the first one
    /// of each side, in the order the lists were written.
    fn report_unmatched<'a>(&self, only_x: &[Item<'a>], only_y: &[Item<'a>], path: &mut Path<'a>) -> Option<ValueDiff> {
        let text = |item: Item<'_>| match item.key {
            Some(k) => cut(&format!("{}: {}", k.text(), preview(item.val, SHOW - 40))),
            None => show(item.val),
        };
        let seg = |item: Item<'a>| item.key.map_or(PathSeg::Index(item.idx), KeyRef::seg);
        match (first_of(only_x), first_of(only_y)) {
            (Some(x), Some(y)) => Some(self.diff_at(path, seg(x), text(x), text(y))),
            (Some(x), None) => Some(self.diff_at(path, seg(x), text(x), "(no equal item on this side)".into())),
            (None, Some(y)) => Some(self.diff_at(path, seg(y), "(no equal item on this side)".into(), text(y))),
            (None, None) => None,
        }
    }

    /// Bags compared with a tolerance: an item matches any item it is the same as, and every item
    /// needs its own partner (a matching, so a chain of near values cannot trick it).
    fn matching<'a>(
        &mut self,
        xs: &[Item<'a>],
        ys: &[Item<'a>],
        path: &mut Path<'a>,
        depth: usize,
    ) -> Option<ValueDiff> {
        let canon = self.canon();
        // Build one flat string arena of canonical keys for `ys`, sorted by key, so equal items
        // pair without allocating a HashMap + per-item Vecs.
        let mut arena_y = String::new();
        let mut sorted_y: Vec<(std::ops::Range<usize>, usize)> = Vec::with_capacity(ys.len());
        for (j, y) in ys.iter().enumerate() {
            let start = arena_y.len();
            canon.item_into(y, path, &mut arena_y);
            sorted_y.push((start..arena_y.len(), j));
        }
        sorted_y.sort_by(|p, q| arena_y[p.0.clone()].cmp(&arena_y[q.0.clone()]).then_with(|| p.1.cmp(&q.1)));
        // Group runs of equal keys as index ranges into `sorted_y` so each pop returns the exact
        // original `ys` index even when equal items are interleaved with other keys.
        let mut runs_y: Vec<(std::ops::Range<usize>, usize, usize)> = Vec::new();
        for (pos, (span, _)) in sorted_y.iter().enumerate() {
            if let Some((prev_span, _, end)) = runs_y.last_mut()
                && arena_y[prev_span.clone()] == arena_y[span.clone()]
            {
                *end = pos;
            } else {
                runs_y.push((span.clone(), pos, pos));
            }
        }
        let mut scratch = String::new();
        let mut partner_of_x: Vec<Option<usize>> = vec![None; xs.len()];
        let mut taken_y = vec![false; ys.len()];
        for (i, x) in xs.iter().enumerate() {
            scratch.clear();
            canon.item_into(x, path, &mut scratch);
            if let Ok(pos) = runs_y.binary_search_by(|(span, _, _)| arena_y[span.clone()].cmp(scratch.as_str())) {
                let (_, next, end) = &mut runs_y[pos];
                if *next <= *end {
                    let j = sorted_y[*next].1;
                    if *next == *end {
                        *next = usize::MAX;
                    } else {
                        *next += 1;
                    }
                    partner_of_x[i] = Some(j);
                    taken_y[j] = true;
                }
            }
        }
        let left_x: Vec<usize> = (0..xs.len()).filter(|i| partner_of_x[*i].is_none()).collect();
        let left_y: Vec<usize> = (0..ys.len()).filter(|j| !taken_y[*j]).collect();
        if left_x.is_empty() && left_y.is_empty() {
            if !self.quiet {
                for (x, partner) in xs.iter().zip(partner_of_x) {
                    if let Some(j) = partner
                        && let Some(diff) = self.cmp_items(*x, ys[j], path, depth)
                    {
                        return Some(diff);
                    }
                }
            }
            return None;
        }
        // who may pair with whom: only items of the same shape (the same text once every number is
        // blanked out), and of those only the ones whose first number is close enough
        let skeleton = Canon { skeleton: true, ..self.canon() };
        let mut groups: HashMap<String, Group> = HashMap::new();
        for (slot, &j) in left_y.iter().enumerate() {
            scratch.clear();
            skeleton.item_into(&ys[j], path, &mut scratch);
            let lead = self.lead_of_item(&ys[j], path);
            if let Some(group) = groups.get_mut(scratch.as_str()) {
                group.add(slot, lead);
            } else {
                let mut group = Group::default();
                group.add(slot, lead);
                groups.insert(scratch.clone(), group);
            }
        }
        for group in groups.values_mut() {
            group.sorted.sort_by(|p, q| p.0.total_cmp(&q.0));
        }
        let mut adjacent: Vec<Vec<usize>> = Vec::with_capacity(left_x.len());
        let mut candidates = Vec::new();
        for &i in &left_x {
            scratch.clear();
            skeleton.item_into(&xs[i], path, &mut scratch);
            let lead = self.lead_of_item(&xs[i], path);
            let mut row = Vec::new();
            if let Some(group) = groups.get(scratch.as_str()) {
                candidates.clear();
                group.collect_candidates(lead, self.tol, &mut candidates);
                for &slot in &candidates {
                    if self.items_same(xs[i], ys[left_y[slot]], path) {
                        row.push(slot);
                    }
                }
            }
            row.sort_unstable();
            adjacent.push(row);
        }
        let mut owner: Vec<Option<usize>> = vec![None; left_y.len()];
        let mut seen = vec![0u32; left_y.len()];
        let mut mark = 0u32;
        for (u, adj) in adjacent.iter().enumerate() {
            if adj.is_empty() {
                continue;
            }
            mark = mark.wrapping_add(1);
            if mark == 0 {
                seen.fill(0);
                mark = 1;
            }
            augment(u, &adjacent, &mut seen, mark, &mut owner);
        }
        for (slot, who) in owner.iter().enumerate() {
            if let Some(u) = who {
                partner_of_x[left_x[*u]] = Some(left_y[slot]);
                taken_y[left_y[slot]] = true;
            }
        }
        let only_x: Vec<Item<'_>> = left_x.iter().filter(|&&i| partner_of_x[i].is_none()).map(|&i| xs[i]).collect();
        let only_y: Vec<Item<'_>> = left_y.iter().filter(|&&j| !taken_y[j]).map(|&j| ys[j]).collect();
        if !only_x.is_empty() || !only_y.is_empty() {
            return self.report_unmatched(&only_x, &only_y, path);
        }
        // A sort key cannot establish object identity or make an opaque item comparable.
        // Check the chosen pairing in one walk, with the links from the enclosing value.
        // Quiet walks only select possible partners and need no second pass of their own.
        if !self.quiet {
            for (x, partner) in xs.iter().zip(partner_of_x) {
                if let Some(j) = partner
                    && let Some(diff) = self.cmp_items(*x, ys[j], path, depth)
                {
                    return Some(diff);
                }
            }
        }
        None
    }

    fn lead_of_item<'a>(&self, item: &Item<'a>, path: &mut Path<'a>) -> Option<f64> {
        if self.ignore.is_empty() {
            return self.lead_number(item.val, path, 0);
        }
        path.push(item.key.map_or(PathSeg::Index(item.idx), KeyRef::seg));
        let lead = self.lead_number(item.val, path, 0);
        path.pop();
        lead
    }

    /// The first number of a value, found the same way in two values that are the same, whatever
    /// order their parts were written in: entries by key, fields by name, lists in order (or not at
    /// all when lists compare in any order). `None` when there is no such number.
    fn lead_number<'a>(&self, v: &'a Value, path: &mut Path<'a>, depth: usize) -> Option<f64> {
        if depth > 64 {
            return None;
        }
        if let Value::Number(n) = v {
            return n.as_f64();
        }
        if let Sharing::Shared(_, inner) = sharing(v) {
            return self.lead_number(inner, path, depth + 1);
        }
        match kind(v) {
            Kind::Num => match num_of(v)? {
                Num::Float(f) => Some(f),
                Num::Int(i) => Some(i as f64),
                Num::UInt(u) => Some(u as f64),
                Num::BigInt(text) => int_as_float(&text),
            },
            Kind::List | Kind::Tuple if !self.rules.unordered => {
                let no_ignore = self.ignore.is_empty();
                for (i, item) in items_of(v)?.iter().enumerate() {
                    if !no_ignore && child_ignored_index(self.ignore, path, i) {
                        continue;
                    }
                    if no_ignore {
                        let found = self.lead_number(item, path, depth + 1);
                        if found.is_some() {
                            return found;
                        }
                    } else {
                        path.push(PathSeg::Index(i));
                        let found = self.lead_number(item, path, depth + 1);
                        path.pop();
                        if found.is_some() {
                            return found;
                        }
                    }
                }
                None
            }
            Kind::Dict | Kind::Map => {
                let no_ignore = self.ignore.is_empty();
                if wire::tag(v).is_none() {
                    let map = v.as_object()?;
                    for (key, value) in map {
                        if !no_ignore {
                            if child_ignored_key(self.ignore, path, key) {
                                continue;
                            }
                            path.push(PathSeg::Key(key));
                            let lead = self.lead_number(value, path, depth + 1);
                            path.pop();
                            if lead.is_some() {
                                return lead;
                            }
                        } else {
                            let lead = self.lead_number(value, path, depth + 1);
                            if lead.is_some() {
                                return lead;
                            }
                        }
                    }
                    return None;
                }
                let mut found = entries(v, self.ignore, path)?;
                found.sort_by(|(a, _), (b, _)| match (a, b) {
                    (KeyRef::Str(x), KeyRef::Str(y)) => x.cmp(y),
                    _ => a.text().cmp(&b.text()),
                });
                for (key, value) in found {
                    if no_ignore {
                        let lead = self.lead_number(value, path, depth + 1);
                        if lead.is_some() {
                            return lead;
                        }
                    } else {
                        path.push(key.seg());
                        let lead = self.lead_number(value, path, depth + 1);
                        path.pop();
                        if lead.is_some() {
                            return lead;
                        }
                    }
                }
                None
            }
            Kind::Object => {
                let fields = v.get("fields")?.as_object()?;
                let no_ignore = self.ignore.is_empty();
                for (name, value) in fields {
                    if !no_ignore {
                        if child_ignored_key(self.ignore, path, name) {
                            continue;
                        }
                        path.push(PathSeg::Key(name));
                        let lead = self.lead_number(value, path, depth + 1);
                        path.pop();
                        if lead.is_some() {
                            return lead;
                        }
                    } else {
                        let lead = self.lead_number(value, path, depth + 1);
                        if lead.is_some() {
                            return lead;
                        }
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn items_same<'a>(&self, x: Item<'a>, y: Item<'a>, path: &mut Path<'a>) -> bool {
        let mut fresh = Walker::new(self.rules, self.ignore);
        fresh.quiet = true;
        fresh.cmp_items(x, y, path, 1).is_none()
    }

    fn plain_dicts<'a>(
        &mut self,
        ma: &'a Map<String, Value>,
        mb: &'a Map<String, Value>,
        path: &mut Path<'a>,
        depth: usize,
    ) -> Option<ValueDiff> {
        let no_ignore = self.ignore.is_empty();
        let unordered = self.rules.unordered;
        if ma.len() == mb.len() && ma.keys().eq(mb.keys()) {
            let skip_scalar = !unordered && self.tol == 0.0;
            for ((ka, va), (_, vb)) in ma.iter().zip(mb.iter()) {
                if !no_ignore && child_ignored_key(self.ignore, path, ka) {
                    continue;
                }
                if skip_scalar && is_plain_scalar(va) && va == vb {
                    continue;
                }
                path.push(PathSeg::Key(ka));
                let found = self.cmp(va, vb, path, depth + 1);
                path.pop();
                if found.is_some() {
                    return found;
                }
            }
            return None;
        }
        // One sorted merge finds the earliest non-ignored key of `ma` missing from `mb`
        // (reported first), else the earliest non-ignored key of `mb` missing from `ma`.
        let mut ia = ma.iter();
        let mut ib = mb.iter();
        let (mut cur_a, mut cur_b) = (ia.next(), ib.next());
        let mut missing_in_b: Option<(&'a String, &'a Value)> = None;
        let mut missing_in_a: Option<(&'a String, &'a Value)> = None;
        loop {
            if let Some((ka, _)) = cur_a
                && !no_ignore
                && child_ignored_key(self.ignore, path, ka)
            {
                cur_a = ia.next();
                continue;
            }
            if let Some((kb, _)) = cur_b
                && !no_ignore
                && child_ignored_key(self.ignore, path, kb)
            {
                cur_b = ib.next();
                continue;
            }
            match (cur_a, cur_b) {
                (Some((ka, va)), Some((kb, vb))) => match ka.cmp(kb) {
                    std::cmp::Ordering::Equal => {
                        cur_a = ia.next();
                        cur_b = ib.next();
                    }
                    std::cmp::Ordering::Less => {
                        missing_in_b = Some((ka, va));
                        if missing_in_a.is_some() {
                            break;
                        }
                        cur_a = ia.next();
                    }
                    std::cmp::Ordering::Greater => {
                        missing_in_a = Some((kb, vb));
                        if missing_in_b.is_some() {
                            break;
                        }
                        cur_b = ib.next();
                    }
                },
                (None, Some((kb, vb))) => {
                    if missing_in_a.is_none() {
                        missing_in_a = Some((kb, vb));
                    }
                    break;
                }
                (Some((ka, va)), None) => {
                    if missing_in_b.is_none() {
                        missing_in_b = Some((ka, va));
                    }
                    break;
                }
                (None, None) => break,
            }
        }
        if let Some((ka, va)) = missing_in_b {
            return Some(self.diff_at(path, PathSeg::Key(ka), show(va), "(missing)".into()));
        }
        if let Some((kb, vb)) = missing_in_a {
            return Some(self.diff_at(path, PathSeg::Key(kb), "(missing)".into(), show(vb)));
        }
        None
    }

    fn dict<'a>(&mut self, a: &'a Value, b: &'a Value, path: &mut Path<'a>, depth: usize) -> Option<ValueDiff> {
        if wire::tag(a).is_none() && wire::tag(b).is_none() {
            let (Some(ma), Some(mb)) = (a.as_object(), b.as_object()) else {
                return (a != b).then(|| self.different(path, a, b));
            };
            return self.plain_dicts(ma, mb, path, depth);
        }
        self.dict_tagged(a, b, path, depth)
    }

    fn dict_tagged<'a>(&mut self, a: &'a Value, b: &'a Value, path: &mut Path<'a>, depth: usize) -> Option<ValueDiff> {
        let no_ignore = self.ignore.is_empty();
        let unordered = self.rules.unordered;
        // String-keyed wire dicts (the standard Python/JS dict wire format) usually match
        // key-for-key in order even when `unordered` is set. Walk their slices directly without
        // allocating entry Vecs or HashMaps.
        if wire::tag(a) == Some("dict")
            && wire::tag(b) == Some("dict")
            && let (Some(la), Some(lb)) = (items_of(a), items_of(b))
            && la.len() == lb.len()
        {
            let mut lockstep = true;
            let skip_scalar = no_ignore && self.tol == 0.0;
            for (pa, pb) in la.iter().zip(lb.iter()) {
                let (Some([ka, va]), Some([kb, vb])) =
                    (pa.as_array().map(Vec::as_slice), pb.as_array().map(Vec::as_slice))
                else {
                    lockstep = false;
                    break;
                };
                let (Value::String(sa), Value::String(sb)) = (ka, kb) else {
                    lockstep = false;
                    break;
                };
                if sa != sb {
                    lockstep = false;
                    break;
                }
                if !no_ignore && child_ignored_key(self.ignore, path, sa) {
                    continue;
                }
                if skip_scalar && is_plain_scalar(va) && va == vb {
                    continue;
                }
                path.push(PathSeg::Key(sa));
                let found = self.cmp(va, vb, path, depth + 1);
                path.pop();
                if found.is_some() {
                    return found;
                }
            }
            if lockstep {
                return None;
            }
        }
        // Unordered string-keyed wire dicts with different key orders: for small dicts (<= 16 keys)
        // a single-pass bitmask scan beats allocating entry Vecs + two SipHash HashMaps.
        if unordered
            && no_ignore
            && wire::tag(a) == Some("dict")
            && wire::tag(b) == Some("dict")
            && let (Some(la), Some(lb)) = (items_of(a), items_of(b))
            && la.len() == lb.len()
            && la.len() <= 16
        {
            let mut used: u16 = 0;
            let mut all_matched = true;
            for pa in la {
                let Some([ka, va]) = pa.as_array().map(Vec::as_slice) else {
                    all_matched = false;
                    break;
                };
                let Value::String(sa) = ka else {
                    all_matched = false;
                    break;
                };
                let mut found = None;
                for (idx, pb) in lb.iter().enumerate() {
                    if (used & (1u16 << idx)) != 0 {
                        continue;
                    }
                    if let Some([Value::String(sb), vb]) = pb.as_array().map(Vec::as_slice)
                        && sb == sa
                    {
                        found = Some((idx, vb));
                        break;
                    }
                }
                let Some((idx, vb)) = found else {
                    all_matched = false;
                    break;
                };
                used |= 1u16 << idx;
                path.push(PathSeg::Key(sa));
                let found = self.cmp(va, vb, path, depth + 1);
                path.pop();
                if found.is_some() {
                    return found;
                }
            }
            if all_matched {
                return None;
            }
        }
        let (Some(ea), Some(eb)) = (entries(a, self.ignore, path), entries(b, self.ignore, path)) else {
            return (a != b).then(|| self.different(path, a, b));
        };
        let all_strings = ea.iter().chain(eb.iter()).all(|(k, _)| matches!(k, KeyRef::Str(_)));
        if all_strings {
            fn lookup<'v>(list: &[(KeyRef<'v>, &Value)]) -> HashMap<&'v str, usize> {
                list.iter()
                    .enumerate()
                    .filter_map(|(n, (k, _))| if let KeyRef::Str(s) = k { Some((*s, n)) } else { None })
                    .collect()
            }
            let (index_a, index_b) = (lookup(&ea), lookup(&eb));
            for (key, value) in &ea {
                if let KeyRef::Str(s) = key
                    && !index_b.contains_key(*s)
                {
                    return Some(self.diff_at(path, key.seg(), show(value), "(missing)".into()));
                }
            }
            for (key, value) in &eb {
                if let KeyRef::Str(s) = key
                    && !index_a.contains_key(*s)
                {
                    return Some(self.diff_at(path, key.seg(), "(missing)".into(), show(value)));
                }
            }
            for (key, va) in &ea {
                let KeyRef::Str(s) = key else { continue };
                let vb = eb[index_b[*s]].1;
                path.push(key.seg());
                let found = self.cmp(va, vb, path, depth + 1);
                path.pop();
                if found.is_some() {
                    return found;
                }
            }
            if !unordered {
                let same_order = ea.len() == eb.len()
                    && ea.iter().zip(&eb).all(|((ka, _), (kb, _))| match (ka, kb) {
                        (KeyRef::Str(x), KeyRef::Str(y)) => x == y,
                        _ => ka.text() == kb.text(),
                    });
                if !same_order {
                    let names = |list: &[(KeyRef<'_>, &Value)]| {
                        list.iter().map(|(k, _)| k.text()).collect::<Vec<_>>().join(", ")
                    };
                    return Some(self.diff(
                        path,
                        format!("keys in this order: {}", names(&ea)),
                        format!("keys in this order: {}", names(&eb)),
                    ));
                }
            }
            return None;
        }
        let (xs, ys) = (items_of_entries(&ea), items_of_entries(&eb));
        if unordered { self.unordered(&xs, &ys, path, depth) } else { self.in_order(&xs, &ys, a, b, path, depth) }
    }

    fn object<'a>(&mut self, a: &'a Value, b: &'a Value, path: &mut Path<'a>, depth: usize) -> Option<ValueDiff> {
        let (ca, cb) = (text_of(a, "class"), text_of(b, "class"));
        if ca != cb {
            return Some(self.diff(path, noted(a, &format!("[class {ca}]")), noted(b, &format!("[class {cb}]"))));
        }
        match (a.get("fields").and_then(Value::as_object), b.get("fields").and_then(Value::as_object)) {
            (Some(fa), Some(fb)) => self.fields(fa, fb, path, depth),
            (None, None) => None,
            _ => {
                let empty = Map::new();
                let fa = a.get("fields").and_then(Value::as_object).unwrap_or(&empty);
                let fb = b.get("fields").and_then(Value::as_object).unwrap_or(&empty);
                let mut empty_path = Vec::new();
                self.fields(fa, fb, &mut empty_path, depth).map(|mut d| {
                    if d.path == "$" {
                        d.path = render_path(path);
                    } else if let Some(rest) = d.path.strip_prefix('$') {
                        d.path = format!("{}{rest}", render_path(path));
                    }
                    d
                })
            }
        }
    }

    /// Named fields, in no particular order, present on both sides or on neither.
    fn fields<'a>(
        &mut self,
        ma: &'a Map<String, Value>,
        mb: &'a Map<String, Value>,
        path: &mut Path<'a>,
        depth: usize,
    ) -> Option<ValueDiff> {
        let no_ignore = self.ignore.is_empty();
        if no_ignore && ma.len() == mb.len() && ma == mb && plain_json_eq_map(ma, mb, 64) {
            return None;
        }
        let skip_scalar = no_ignore && self.tol == 0.0 && !self.rules.unordered;
        let mut ia = ma.iter().filter(|(k, _)| k.as_str() != wire::TAG);
        let mut ib = mb.iter().filter(|(k, _)| k.as_str() != wire::TAG);
        let mut cur_a = ia.next();
        let mut cur_b = ib.next();
        loop {
            match (cur_a, cur_b) {
                (Some((na, x)), Some((nb, y))) => {
                    if !no_ignore {
                        if child_ignored_key(self.ignore, path, na) {
                            cur_a = ia.next();
                            continue;
                        }
                        if child_ignored_key(self.ignore, path, nb) {
                            cur_b = ib.next();
                            continue;
                        }
                    }
                    match na.cmp(nb) {
                        std::cmp::Ordering::Equal => {
                            if !(skip_scalar && is_plain_scalar(x) && x == y) {
                                path.push(PathSeg::Key(na));
                                let found = self.cmp(x, y, path, depth + 1);
                                path.pop();
                                if found.is_some() {
                                    return found;
                                }
                            }
                            cur_a = ia.next();
                            cur_b = ib.next();
                        }
                        std::cmp::Ordering::Less => {
                            return Some(self.diff_at(path, PathSeg::Key(na), show(x), "(missing)".into()));
                        }
                        std::cmp::Ordering::Greater => {
                            return Some(self.diff_at(path, PathSeg::Key(nb), "(missing)".into(), show(y)));
                        }
                    }
                }
                (Some((na, x)), None) => {
                    if no_ignore || !child_ignored_key(self.ignore, path, na) {
                        return Some(self.diff_at(path, PathSeg::Key(na), show(x), "(missing)".into()));
                    }
                    cur_a = ia.next();
                }
                (None, Some((nb, y))) => {
                    if no_ignore || !child_ignored_key(self.ignore, path, nb) {
                        return Some(self.diff_at(path, PathSeg::Key(nb), "(missing)".into(), show(y)));
                    }
                    cur_b = ib.next();
                }
                (None, None) => return None,
            }
        }
    }

    fn bytes(&self, a: &Value, b: &Value, path: &[PathSeg<'_>]) -> Option<ValueDiff> {
        let (class_a, class_b) = (a.get("class").and_then(Value::as_str), b.get("class").and_then(Value::as_str));
        if class_a != class_b {
            let name = |c: Option<&str>| c.unwrap_or("bytes").to_string();
            return Some(self.diff(
                path,
                format!("{} of {}", name(class_a), show(a)),
                format!("{} of {}", name(class_b), show(b)),
            ));
        }
        match (b64::decode(text_of(a, "b64")), b64::decode(text_of(b, "b64"))) {
            (Some(x), Some(y)) if x == y => None,
            (Some(x), Some(y)) => {
                let at = x.iter().zip(&y).position(|(p, q)| p != q);
                let side = |bytes: &[u8]| match at {
                    Some(k) => format!("{} bytes, byte {k} is 0x{:02x}", bytes.len(), bytes[k]),
                    None => format!("{} bytes", bytes.len()),
                };
                Some(self.diff(path, side(&x), side(&y)))
            }
            _ => (text_of(a, "b64") != text_of(b, "b64")).then(|| self.different(path, a, b)),
        }
    }

    fn ndarray(&self, a: &Value, b: &Value, path: &mut Path<'_>) -> Option<ValueDiff> {
        let scalar = |v: &Value| v.get("scalar").and_then(Value::as_bool) == Some(true);
        if text_of(a, "dtype") != text_of(b, "dtype") || a.get("shape") != b.get("shape") || scalar(a) != scalar(b) {
            return Some(self.different(path, a, b));
        }
        let (Some(x), Some(y)) = (b64::decode(text_of(a, "b64")), b64::decode(text_of(b, "b64"))) else {
            return (text_of(a, "b64") != text_of(b, "b64")).then(|| self.different(path, a, b));
        };
        let element = parse_dtype(text_of(a, "dtype"));
        let shape = a.get("shape").unwrap_or(&NULL);
        let describe = |bytes: &[u8], index: usize| match element {
            Some((class, size)) => element_text(bytes, index, class, size),
            None => bytes.get(index).map_or_else(|| "(nothing)".to_string(), |b| format!("byte 0x{b:02x}")),
        };
        let place = |path: &mut Path<'_>, index: usize| {
            for step in unravel(shape, index) {
                path.push(PathSeg::Index(step));
            }
        };
        if self.tol > 0.0
            && let Some(('f', size)) = element
            && x.len() == y.len()
            && x.len() % size == 0
        {
            for index in 0..x.len() / size {
                let (p, q) = (read_float(&x, index, size)?, read_float(&y, index, size)?);
                if !float_same(p, q, self.tol) {
                    let base = path.len();
                    place(path, index);
                    let d = self.diff(path, p.to_string(), q.to_string());
                    path.truncate(base);
                    return Some(d);
                }
            }
            return None;
        }
        if x == y {
            return None;
        }
        let size = element.map_or(1, |(_, s)| s);
        let at = x.iter().zip(&y).position(|(p, q)| p != q).unwrap_or_else(|| x.len().min(y.len()));
        let index = at / size;
        let base = path.len();
        place(path, index);
        let d = self.diff(path, describe(&x, index), describe(&y, index));
        path.truncate(base);
        Some(d)
    }
}

/// The items of a list an ignore path does not skip.
fn pick_items<'v>(list: &'v [Value], ignore: &[Vec<Pat>], path: &mut Path<'_>) -> Vec<Item<'v>> {
    if ignore.is_empty() {
        return list.iter().enumerate().map(|(i, val)| Item { idx: i, key: None, val }).collect();
    }
    (0..list.len())
        .filter(|i| !child_ignored_index(ignore, path, *i))
        .map(|i| Item { idx: i, key: None, val: &list[i] })
        .collect()
}

/// Structural equality for pure JSON subtrees that contain no wire-tagged (`"$t"`) objects
/// anywhere inside. Any wire tag (such as `shared`, `ref`, `opaque`, or `dict`) returns `false`
/// so normal comparison handles graph links and wire semantics.
fn plain_json_eq(a: &Value, b: &Value, limit: usize) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => x == y,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Array(xa), Value::Array(xb)) => {
            limit > 1 && xa.len() == xb.len() && xa.iter().zip(xb).all(|(x, y)| plain_json_eq(x, y, limit - 1))
        }
        (Value::Object(ma), Value::Object(mb)) => {
            limit > 1 && !ma.contains_key(wire::TAG) && !mb.contains_key(wire::TAG) && plain_json_eq_map(ma, mb, limit)
        }
        _ => false,
    }
}

fn plain_json_eq_map(ma: &Map<String, Value>, mb: &Map<String, Value>, limit: usize) -> bool {
    limit > 1
        && !ma.contains_key(wire::TAG)
        && !mb.contains_key(wire::TAG)
        && ma.len() == mb.len()
        && ma.iter().zip(mb).all(|((ka, va), (kb, vb))| ka == kb && plain_json_eq(va, vb, limit - 1))
}

/// The item that comes first in the order the lists were written.
fn first_of<'v>(items: &[Item<'v>]) -> Option<Item<'v>> {
    items.iter().min_by_key(|i| i.idx).copied()
}

fn items_of_entries<'v>(list: &[(KeyRef<'v>, &'v Value)]) -> Vec<Item<'v>> {
    list.iter().enumerate().map(|(idx, (key, val))| Item { idx, key: Some(*key), val }).collect()
}

fn cut_with_note(text: &str, note: &str) -> String {
    let room = SHOW.saturating_sub(note.chars().count() + 1);
    let head: String = text.chars().take(room).collect();
    format!("{head} {note}")
}

/// The items of one shape in a bag compared with a tolerance, found by their first number.
#[derive(Default)]
struct Group {
    /// `(first number, slot)` of the items that have a usable first number, sorted by it.
    sorted: Vec<(f64, usize)>,
    /// The slots of the items that have none (or a NaN), which may pair with anything of the shape.
    anywhere: Vec<usize>,
}

impl Group {
    fn add(&mut self, slot: usize, lead: Option<f64>) {
        match lead {
            Some(f) if !f.is_nan() => self.sorted.push((f, slot)),
            _ => self.anywhere.push(slot),
        }
    }

    /// Appends the slots an item with first number `lead` could be the same as into `out`.
    /// Every pair that is the same is among them: two numbers within a relative tolerance `t` of
    /// each other lie within `[v * (1 - t), v / (1 - t)]` of `v` (a window made a little wider to be safe).
    fn collect_candidates(&self, lead: Option<f64>, tolerance: f64, out: &mut Vec<usize>) {
        let Some(v) = lead.filter(|v| v.is_finite() && tolerance < 0.5) else {
            out.extend(self.sorted.iter().map(|p| p.1).chain(self.anywhere.iter().copied()));
            return;
        };
        let (a, b) = (v * (1.0 - tolerance), v / (1.0 - tolerance));
        let slack = 1e-9 * v.abs() + f64::MIN_POSITIVE;
        let (lo, hi) = (a.min(b) - slack, a.max(b) + slack);
        let start = self.sorted.partition_point(|p| p.0 < lo);
        out.extend(self.sorted[start..].iter().take_while(|p| p.0 <= hi).map(|p| p.1));
        out.extend(self.anywhere.iter().copied());
    }
}

/// One step of the search for a perfect pairing (Kuhn's algorithm): tries to give `u` a partner,
/// moving others to a different one when needed.
fn augment(u: usize, adjacent: &[Vec<usize>], seen: &mut [u32], mark: u32, owner: &mut [Option<usize>]) -> bool {
    for &slot in &adjacent[u] {
        if seen[slot] == mark {
            continue;
        }
        seen[slot] = mark;
        let free = match owner[slot] {
            None => true,
            Some(other) => augment(other, adjacent, seen, mark, owner),
        };
        if free {
            owner[slot] = Some(u);
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------------- answers

/// One place where the candidate's answer is not the original's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mismatch {
    /// What kind of difference it is.
    pub kind: FailureKind,
    /// Where in the answer, like `$.items[3].price` (`args[1]...` for a changed argument).
    pub path: String,
    /// What the original did.
    pub expected: String,
    /// What the candidate did.
    pub got: String,
}

fn mismatch(kind: FailureKind, path: &str, expected: String, got: String) -> Mismatch {
    Mismatch { kind, path: path.to_string(), expected: cut(&expected), got: cut(&got) }
}

/// Whether the candidate's answer `got` differs from the original's `expected`, and where. In
/// this order: a candidate that failed where the original did not (a timeout, a dead process); a
/// value where an exception was expected or the other way round, then the exception's type (and
/// message when the rules ask for it); the returned value; what the call did to its arguments and
/// receiver (absent means unchanged); a candidate that reached outside for an answer the original
/// did not need. How the answer came (as a promise, as a value that cannot be changed) counts like
/// the value itself.
pub fn compare(expected: &Answer, got: &Answer, rules: &Rules) -> Option<Mismatch> {
    match (&expected.failure, &got.failure) {
        (Some(e), Some(g)) if e.same_way(g) => return None,
        (_, Some(g)) => {
            return Some(mismatch(g.kind(), "$", expected.summary(), g.describe()));
        }
        (Some(e), None) => {
            // the original could not answer and the candidate did: it is the candidate's answer
            // that has nothing to be compared with, not a failure of the candidate
            return Some(mismatch(FailureKind::Result, "$", e.describe(), got.summary()));
        }
        (None, None) => {}
    }
    match (&expected.raised, &got.raised) {
        (None, None) => {}
        (Some(e), Some(g)) => {
            if e.type_name != g.type_name || (rules.exception_message && e.message != g.message) {
                return Some(mismatch(FailureKind::Exception, "$", expected.summary(), got.summary()));
            }
            if rules.exception_message && e.detail != g.detail {
                let fields = |r: &Raised| r.detail.as_ref().map_or_else(|| "no other fields".to_string(), show);
                return Some(mismatch(FailureKind::Exception, "$ fields", fields(e), fields(g)));
            }
        }
        _ => return Some(mismatch(FailureKind::Exception, "$", expected.summary(), got.summary())),
    }
    let ignore = parse_patterns(&rules.ignore);
    if expected.raised.is_none() {
        let ea = expected.result.as_ref().unwrap_or(&NULL);
        let ga = got.result.as_ref().unwrap_or(&NULL);
        let diff = Walker::new(rules, &ignore).root(ea, ga);
        if let Some(d) = diff {
            return Some(mismatch(FailureKind::Result, &d.path, d.expected, d.got));
        }
    }
    if expected.traits != got.traits {
        let list = |traits: &[String]| if traits.is_empty() { "a plain value".into() } else { traits.join(", ") };
        return Some(mismatch(FailureKind::Result, "$ form", list(&expected.traits), list(&got.traits)));
    }
    if let Some(found) = compare_mutation(expected, got, rules, &ignore) {
        return Some(found);
    }
    if !got.effects_ok && expected.effects_ok {
        let refused = if got.refused.is_empty() {
            "it reached outside the recorded answers".to_string()
        } else {
            got.refused.join("; ")
        };
        return Some(mismatch(FailureKind::Effects, "$", "no calls to the outside world".into(), refused));
    }
    None
}

fn compare_mutation(expected: &Answer, got: &Answer, rules: &Rules, ignore: &[Vec<Pat>]) -> Option<Mismatch> {
    let mut walker = Walker::new(rules, ignore);
    let moved = |d: ValueDiff, name: String| {
        let rest = d.path.strip_prefix('$').unwrap_or(&d.path);
        mismatch(FailureKind::Mutation, &format!("{name}{rest}"), d.expected, d.got)
    };
    match (&expected.args_after, &got.args_after) {
        (None, None) => {}
        (Some(e), Some(g)) => {
            for (i, (x, y)) in e.iter().zip(g).enumerate() {
                if let Some(d) = walker.root(x, y) {
                    return Some(moved(d, format!("args[{i}]")));
                }
            }
            if e.len() != g.len() {
                return Some(mismatch(
                    FailureKind::Mutation,
                    "args",
                    format!("{} arguments after the call", e.len()),
                    format!("{} arguments after the call", g.len()),
                ));
            }
        }
        (Some(e), None) => {
            return Some(mismatch(
                FailureKind::Mutation,
                "args",
                cut(&format!("changed in place: {}", show(&Value::Array(e.clone())))),
                "left as they were".into(),
            ));
        }
        (None, Some(g)) => {
            return Some(mismatch(
                FailureKind::Mutation,
                "args",
                "left as they were".into(),
                cut(&format!("changed in place: {}", show(&Value::Array(g.clone())))),
            ));
        }
    }
    match (&expected.kwargs_after, &got.kwargs_after) {
        (None, None) => {}
        (Some(e), Some(g)) => {
            if let Some(d) = walker.root(e, g) {
                return Some(moved(d, "kwargs".into()));
            }
        }
        (e, g) => {
            let state = |v: &Option<Value>| match v {
                Some(value) => cut(&format!("changed in place: {}", show(value))),
                None => "left as they were".into(),
            };
            return Some(mismatch(FailureKind::Mutation, "kwargs", state(e), state(g)));
        }
    }
    match (&expected.this_after, &got.this_after) {
        (None, None) => None,
        (Some(e), Some(g)) => walker.root(e, g).map(|d| moved(d, "this".to_string())),
        (Some(e), None) => Some(mismatch(
            FailureKind::Mutation,
            "this",
            cut(&format!("changed in place: {}", show(e))),
            "left as it was".into(),
        )),
        (None, Some(g)) => Some(mismatch(
            FailureKind::Mutation,
            "this",
            "left as it was".into(),
            cut(&format!("changed in place: {}", show(g))),
        )),
    }
}

/// The positions of recorded outside answers that the original asked for and the candidate did
/// not (`effects_unused` of the candidate, without those the original did not use either). Whether
/// that matters depends on what they are: an unused read is a shorter way, an unused write is a
/// write the candidate no longer makes. Only the referee knows which is which (it has the case's
/// `effects`), so [`compare`] leaves them alone and [`compare_dropped_writes`] judges them.
pub fn dropped_effects(expected: &Answer, got: &Answer) -> Vec<u32> {
    got.effects_unused.iter().copied().filter(|n| !expected.effects_unused.contains(n)).collect()
}

/// A mismatch of kind `Effects` when the candidate no longer makes a recorded write the original
/// made. `is_write(n)` says whether the recorded answer at position `n` of the case's `effects` is
/// a write (SQL that is not a read, a request that is not a GET, a mail, a subprocess).
pub fn compare_dropped_writes(expected: &Answer, got: &Answer, is_write: impl Fn(u32) -> bool) -> Option<Mismatch> {
    if expected.failure.is_some() || got.failure.is_some() {
        return None;
    }
    let dropped: Vec<u32> = dropped_effects(expected, got).into_iter().filter(|n| is_write(*n)).collect();
    let first = dropped.first()?;
    let more = if dropped.len() > 1 { format!(" (and {} more)", dropped.len() - 1) } else { String::new() };
    Some(mismatch(
        FailureKind::Effects,
        "$",
        format!("the original made the recorded write number {first}{more}"),
        "the candidate no longer makes it".to_string(),
    ))
}

/// The control: whether the original, asked twice the same question in the same world, gave the
/// same answer. A function that does not is unstable, and what it answers proves nothing about a
/// candidate.
pub fn stable(first: &Answer, second: &Answer, rules: &Rules) -> bool {
    first.effects_ok == second.effects_ok && compare(first, second, rules).is_none()
}

#[cfg(test)]
mod tests;
