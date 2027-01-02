//! A small glob matcher for project paths, so no other crate is needed for it.
//!
//! - `*` matches any run of characters except `/`; `?` matches one such character.
//! - `**` matches any run of characters including `/`. As a whole segment (`a/**/b`) it also
//!   matches no folder at all, so `a/**/b` matches `a/b`.
//! - `[abc]`, `[a-z]` and `[!abc]` match one character except `/`.
//! - `{a,b}` matches either alternative, and may be nested.
//! - A pattern ending in `/` means everything below that folder (`dist/` is `dist/**`).
//! - Matching is on the whole path, case-sensitive, with `/` as the only separator. A pattern
//!   with no `/` in it matches only a path with no `/` in it: write `**/*.lock` for any depth.
//!
//! Paths and patterns may use `\`; both are matched with `/`.

use std::borrow::Cow;

/// Most alternatives one pattern may expand to, so `{a,b}{c,d}...` cannot blow up.
const MAX_EXPANSIONS: usize = 512;

/// Maximum path length handled by the single-word 64-bit bit-parallel matcher (bits `0..=61`).
const BIT64_MAX_LEN: usize = 61;

/// Maximum path length handled by stack-allocated rolling DP arrays (zero heap allocation).
const STACK_DP_LEN: usize = 255;

#[inline]
fn strip_dot_slash(s: &str) -> &str {
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'.' && (bytes[1] == b'/' || bytes[1] == b'\\') { &s[2..] } else { s }
}

#[inline]
fn normalize_bytes(s: &str) -> Cow<'_, [u8]> {
    let stripped = strip_dot_slash(s);
    let bytes = stripped.as_bytes();
    if bytes.contains(&b'\\') {
        let mut out = bytes.to_vec();
        for b in &mut out {
            if *b == b'\\' {
                *b = b'/';
            }
        }
        Cow::Owned(out)
    } else {
        Cow::Borrowed(bytes)
    }
}

#[inline]
fn normalize_str(s: &str) -> Cow<'_, str> {
    let stripped = strip_dot_slash(s);
    if stripped.as_bytes().contains(&b'\\') { Cow::Owned(stripped.replace('\\', "/")) } else { Cow::Borrowed(stripped) }
}

/// Whether `path` (relative, `/` or `\` separated, an optional leading `./`) matches `pattern`.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pat_raw = strip_dot_slash(pattern);
    let pat_bytes = pat_raw.as_bytes();
    let trailing_dir_star = matches!(pat_bytes.last(), Some(b'/' | b'\\'));

    // Fast path for ASCII patterns and paths: avoid UTF-8 decoding and brace stack setup.
    if pat_raw.is_ascii() && path.is_ascii() {
        let path_norm = normalize_bytes(path);
        let path_slice = path_norm.as_ref();
        if !pat_bytes.contains(&b'{') {
            let pat_norm = normalize_bytes(pat_raw);
            return match_ascii(pat_norm.as_ref(), trailing_dir_star, path_slice);
        }
        let pat_norm = normalize_bytes(pat_raw);
        return match_braces_ascii(pat_norm.as_ref(), trailing_dir_star, path_slice);
    }

    let pat_norm = normalize_str(pat_raw);
    let path_norm = normalize_str(path);
    let pat_str = pat_norm.as_ref();
    let path_str = path_norm.as_ref();
    if !pat_str.contains('{') {
        return match_utf8(pat_str, trailing_dir_star, path_str);
    }
    match_braces_utf8(pat_str, trailing_dir_star, path_str)
}

// --------------------------------------------------------------------------- ASCII fast path

/// Finds the matching `}` for the `{` at `open` and collects comma indices at brace depth 1.
#[inline]
fn find_brace_group_ascii(pat: &[u8], open: usize, commas: &mut SliceList<usize>) -> Option<usize> {
    let mut depth = 0usize;
    let mut close = None;
    for (i, &b) in pat.iter().enumerate().skip(open) {
        match b {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(i);
                    break;
                }
            }
            b',' if depth == 1 => commas.push(i),
            _ => {}
        }
    }
    close
}

macro_rules! swap_rows {
    ($prev:expr, $curr:expr) => {{
        let tmp: &mut [bool] = $prev;
        $prev = $curr;
        $curr = tmp;
    }};
}

/// Pure-safe stack-backed slice list (zero heap allocation for <= 16 fragments).
struct SliceList<T> {
    inline: [Option<T>; 16],
    len: usize,
    spill: Vec<T>,
}

impl<T: Copy> SliceList<T> {
    #[inline]
    fn new() -> Self {
        Self { inline: [None; 16], len: 0, spill: Vec::new() }
    }

    #[inline]
    fn push(&mut self, v: T) {
        if self.spill.is_empty() && self.len < self.inline.len() {
            self.inline[self.len] = Some(v);
            self.len += 1;
        } else {
            if self.spill.is_empty() {
                self.spill.reserve(self.len + 1);
                for slot in &mut self.inline[..self.len] {
                    if let Some(item) = slot.take() {
                        self.spill.push(item);
                    }
                }
            }
            self.spill.push(v);
        }
    }

    #[inline]
    fn pop(&mut self) -> Option<T> {
        if !self.spill.is_empty() {
            return self.spill.pop();
        }
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        self.inline[self.len].take()
    }

    #[inline]
    fn for_each(&self, mut f: impl FnMut(T)) {
        if self.spill.is_empty() {
            for slot in &self.inline[..self.len] {
                if let Some(v) = *slot {
                    f(v);
                }
            }
        } else {
            for &v in &self.spill {
                f(v);
            }
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.spill.is_empty() && self.len == 0
    }
}

/// Zero-`String`-allocation DFS brace expansion matching exact recursive expansion order and
/// `MAX_EXPANSIONS` cutoff.
fn match_braces_ascii(pat: &[u8], trailing_dir_star: bool, path: &[u8]) -> bool {
    let mut parts: SliceList<&[u8]> = SliceList::new();
    let mut cont: SliceList<&[u8]> = SliceList::new();
    let mut expansions = 0usize;
    dfs_braces_ascii(pat, trailing_dir_star, path, &mut parts, &mut cont, &mut expansions)
}

fn dfs_braces_ascii<'a>(
    cur: &'a [u8],
    trailing_dir_star: bool,
    path: &[u8],
    parts: &mut SliceList<&'a [u8]>,
    cont: &mut SliceList<&'a [u8]>,
    expansions: &mut usize,
) -> bool {
    let Some(open) = cur.iter().position(|&b| b == b'{') else {
        if let Some(next) = cont.pop() {
            if !cur.is_empty() {
                parts.push(cur);
            }
            let hit = dfs_braces_ascii(next, trailing_dir_star, path, parts, cont, expansions);
            if !cur.is_empty() {
                parts.pop();
            }
            cont.push(next);
            return hit;
        }
        *expansions += 1;
        if !cur.is_empty() {
            parts.push(cur);
        }
        let hit = match_parts_slice_list(parts, trailing_dir_star, path);
        if !cur.is_empty() {
            parts.pop();
        }
        return hit;
    };

    let mut commas: SliceList<usize> = SliceList::new();
    let close = find_brace_group_ascii(cur, open, &mut commas);
    let Some(close) = close.filter(|_| !commas.is_empty()) else {
        // Not a real alternative: keep the brace as text and look at the rest.
        let head_with_brace = &cur[..=open];
        let tail = &cur[open + 1..];
        parts.push(head_with_brace);
        let hit = if tail.is_empty() {
            if let Some(next) = cont.pop() {
                let h = dfs_braces_ascii(next, trailing_dir_star, path, parts, cont, expansions);
                cont.push(next);
                h
            } else {
                *expansions += 1;
                match_parts_slice_list(parts, trailing_dir_star, path)
            }
        } else {
            dfs_braces_ascii(tail, trailing_dir_star, path, parts, cont, expansions)
        };
        parts.pop();
        return hit;
    };

    let head = &cur[..open];
    let tail = &cur[close + 1..];
    if !head.is_empty() {
        parts.push(head);
    }
    let pushed_tail = !tail.is_empty();
    if pushed_tail {
        cont.push(tail);
    }
    let mut start = open + 1;
    let mut hit = false;
    commas.for_each(|end| {
        if hit || *expansions >= MAX_EXPANSIONS {
            return;
        }
        let opt = &cur[start..end];
        if dfs_braces_ascii(opt, trailing_dir_star, path, parts, cont, expansions) {
            hit = true;
        } else {
            start = end + 1;
        }
    });
    if !hit && *expansions < MAX_EXPANSIONS {
        let last_opt = &cur[start..close];
        hit = dfs_braces_ascii(last_opt, trailing_dir_star, path, parts, cont, expansions);
    }
    if pushed_tail {
        cont.pop();
    }
    if !head.is_empty() {
        parts.pop();
    }
    hit
}

/// Bit-parallel `*` transition on `0..=61`: computes `R[i] = a[i] | (u[i - 1] & R[i - 1])`
/// across all 62 bits in O(1), smearing each set bit of `a` across consecutive non-`/`
/// positions (`u`) and stopping right before the next `/`.
///
/// With `x = (u << 1) | a`, `x + a` generates a carry at every bit of `a` and propagates it
/// across every `u[i - 1] = 1`; `C = (x + a) ^ x ^ a` then satisfies `C[i + 1] = R[i]`.
#[inline]
fn smear_star_u64(a: u64, u: u64) -> u64 {
    let x = (u << 1) | a;
    ((x.wrapping_add(a) ^ x ^ a) >> 1) | a
}

/// SWAR equality mask for `bytes.len() <= 61`: bit `k` is 1 iff `bytes[k] == target`.
#[inline]
fn eq_mask_u64(bytes: &[u8], target: u8) -> u64 {
    let len = bytes.len();
    let bcast = u64::from(target) * 0x0101_0101_0101_0101;
    let mut mask = 0u64;
    let mut off = 0usize;
    while off + 8 <= len {
        let w = u64::from_le_bytes([
            bytes[off],
            bytes[off + 1],
            bytes[off + 2],
            bytes[off + 3],
            bytes[off + 4],
            bytes[off + 5],
            bytes[off + 6],
            bytes[off + 7],
        ]);
        let x = w ^ bcast;
        let z = x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080;
        let packed = ((z >> 7).wrapping_mul(0x0102_0408_1020_4080) >> 56) << off;
        mask |= packed;
        off += 8;
    }
    for (k, &b) in bytes[off..].iter().enumerate() {
        if b == target {
            mask |= 1u64 << (off + k);
        }
    }
    mask
}

/// Parses a `[...]` character class in ASCII bytes starting at `start`.
/// Returns `(negated, ranges_slice, next_index)` or `None` if unclosed.
#[inline]
fn parse_class_ascii(pat: &[u8], start: usize) -> Option<(bool, &[u8], usize)> {
    let mut i = start + 1;
    let negated = matches!(pat.get(i), Some(b'!' | b'^'));
    if negated {
        i += 1;
    }
    let content_start = i;
    let mut first = true;
    loop {
        let c = *pat.get(i)?;
        if c == b']' && !first {
            return Some((negated, &pat[content_start..i], i + 1));
        }
        first = false;
        if pat.get(i + 1) == Some(&b'-') && pat.get(i + 2).is_some_and(|&end| end != b']') {
            i += 3;
        } else {
            i += 1;
        }
    }
}

#[inline]
fn class_matches_ascii(class_bytes: &[u8], negated: bool, ch: u8) -> bool {
    let mut i = 0usize;
    let mut hit = false;
    while i < class_bytes.len() {
        let c = class_bytes[i];
        if class_bytes.get(i + 1) == Some(&b'-') && class_bytes.get(i + 2).is_some_and(|&end| end != b']') {
            let end = class_bytes[i + 2];
            let (lo, hi) = if c <= end { (c, end) } else { (end, c) };
            if lo <= ch && ch <= hi {
                hit = true;
                break;
            }
            i += 3;
        } else {
            if c == ch {
                hit = true;
                break;
            }
            i += 1;
        }
    }
    hit != negated
}

/// Fast single-alternative matcher for ASCII patterns against ASCII paths.
fn match_ascii(pat: &[u8], trailing_dir_star: bool, path: &[u8]) -> bool {
    let m = path.len();
    let first_meta = pat.iter().position(|&b| matches!(b, b'*' | b'?' | b'['));

    // Fast path 1: no wildcards at all (pure literal or directory prefix `dist/`).
    let Some(first_meta) = first_meta else {
        if trailing_dir_star {
            return m >= pat.len() && &path[..pat.len()] == pat;
        }
        return m == pat.len() && path == pat;
    };

    // Fast prefix/suffix rejection before touching bitsets or DP buffers.
    if first_meta > m || path[..first_meta] != pat[..first_meta] {
        return false;
    }
    if !trailing_dir_star {
        let mut suf_start = pat.len();
        while suf_start > 0 && !matches!(pat[suf_start - 1], b'*' | b'?' | b'[' | b']') {
            suf_start -= 1;
        }
        // Do not include a `/` that may belong to a preceding `**/` (AnyFolders) wildcard.
        if suf_start > 0 && suf_start < pat.len() && pat[suf_start] == b'/' {
            suf_start += 1;
        }
        let suf_len = pat.len() - suf_start;
        if suf_len > m || path[m - suf_len..] != pat[suf_start..] {
            return false;
        }
        // Ultra-fast path for `**/*<literal_without_slash>` (e.g. `**/*.py`, `**/*.rs`).
        if suf_len > 0
            && first_meta == 0
            && pat.len() >= 4
            && &pat[..4] == b"**/*"
            && !pat[4..].iter().any(|&b| matches!(b, b'*' | b'?' | b'[' | b']' | b'/'))
        {
            return true;
        }
    }

    if m <= BIT64_MAX_LEN {
        return match_ascii_bit64(pat, trailing_dir_star, path);
    }
    if m <= STACK_DP_LEN {
        let mut prev = [false; STACK_DP_LEN + 1];
        let mut curr = [false; STACK_DP_LEN + 1];
        return match_ascii_dp(pat, trailing_dir_star, path, &mut prev[..=m], &mut curr[..=m]);
    }
    let mut prev = vec![false; m + 1];
    let mut curr = vec![false; m + 1];
    match_ascii_dp(pat, trailing_dir_star, path, &mut prev, &mut curr)
}

/// Single-`u64` bit-parallel ASCII glob matcher for `path.len() <= 61`.
fn match_ascii_bit64(pat: &[u8], trailing_dir_star: bool, path: &[u8]) -> bool {
    let m = path.len();
    let valid_mask: u64 = u64::MAX >> (63 - m);

    // Lazily compute slash_mask and non_slash only if needed.
    let mut slash_mask: Option<u64> = None;
    let mut non_slash: Option<u64> = None;
    let mut masks = || -> (u64, u64) {
        if let (Some(sm), Some(ns)) = (slash_mask, non_slash) {
            return (sm, ns);
        }
        let mut sm = 0u64;
        let mut ns = 0u64;
        for (k, &b) in path.iter().enumerate() {
            if b == b'/' {
                sm |= 1u64 << (k + 1);
            } else {
                ns |= 1u64 << k;
            }
        }
        slash_mask = Some(sm);
        non_slash = Some(ns);
        (sm, ns)
    };

    let mut prev: u64 = 1;
    let mut i = 0usize;
    while i < pat.len() {
        if prev == 0 {
            return false;
        }
        match pat[i] {
            b'*' => {
                let mut run = 1usize;
                while pat.get(i + run) == Some(&b'*') {
                    run += 1;
                }
                let at_segment_start = i == 0 || pat[i - 1] == b'/';
                let (sm, ns) = masks();
                if run >= 2 && at_segment_start && pat.get(i + run) == Some(&b'/') {
                    let first = prev.trailing_zeros();
                    prev |= sm & (valid_mask & (u64::MAX << first));
                    i += run + 1;
                } else if run >= 2 {
                    prev = valid_mask & (u64::MAX << prev.trailing_zeros());
                    i += run;
                } else {
                    prev = smear_star_u64(prev, ns);
                    i += 1;
                }
            }
            b'?' => {
                let (_, ns) = masks();
                prev = (prev & ns) << 1;
                i += 1;
            }
            b'[' => {
                if let Some((negated, class_bytes, next)) = parse_class_ascii(pat, i) {
                    let (_, ns) = masks();
                    let mut matched = 0u64;
                    let mut bits = prev & ns;
                    while bits != 0 {
                        let j = bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        if class_matches_ascii(class_bytes, negated, path[j]) {
                            matched |= 1u64 << j;
                        }
                    }
                    prev = matched << 1;
                    i = next;
                } else {
                    let eq = eq_mask_u64(path, b'[');
                    prev = (prev & eq) << 1;
                    i += 1;
                }
            }
            c => {
                if prev.count_ones() <= 2 {
                    let mut next = 0u64;
                    let mut bits = prev;
                    while bits != 0 {
                        let j = bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        if j < m && path[j] == c {
                            next |= 1u64 << (j + 1);
                        }
                    }
                    prev = next;
                } else {
                    let eq = eq_mask_u64(path, c);
                    prev = (prev & eq) << 1;
                }
                i += 1;
            }
        }
    }
    if trailing_dir_star && prev != 0 {
        prev = valid_mask & (u64::MAX << prev.trailing_zeros());
    }
    ((prev >> m) & 1) != 0
}

/// Rolling 1D DP matcher for ASCII patterns against arbitrary-length ASCII paths (`O(m)` space).
fn match_ascii_dp<'a>(
    pat: &[u8],
    trailing_dir_star: bool,
    path: &[u8],
    mut prev: &'a mut [bool],
    mut curr: &'a mut [bool],
) -> bool {
    let m = path.len();
    prev.fill(false);
    prev[0] = true;

    let mut i = 0usize;
    while i < pat.len() {
        match pat[i] {
            b'*' => {
                let mut run = 1usize;
                while pat.get(i + run) == Some(&b'*') {
                    run += 1;
                }
                let at_segment_start = i == 0 || pat[i - 1] == b'/';
                if run >= 2 && at_segment_start && pat.get(i + run) == Some(&b'/') {
                    curr[0] = prev[0];
                    let mut star = prev[0];
                    for j in 1..=m {
                        curr[j] = prev[j] || (star && path[j - 1] == b'/');
                        star |= prev[j];
                    }
                    swap_rows!(prev, curr);
                    i += run + 1;
                } else if run >= 2 {
                    curr[0] = prev[0];
                    for j in 1..=m {
                        curr[j] = prev[j] || curr[j - 1];
                    }
                    swap_rows!(prev, curr);
                    i += run;
                } else {
                    curr[0] = prev[0];
                    for j in 1..=m {
                        curr[j] = prev[j] || (path[j - 1] != b'/' && curr[j - 1]);
                    }
                    swap_rows!(prev, curr);
                    i += 1;
                }
            }
            b'?' => {
                curr[0] = false;
                for j in 1..=m {
                    curr[j] = prev[j - 1] && path[j - 1] != b'/';
                }
                swap_rows!(prev, curr);
                i += 1;
            }
            b'[' => {
                if let Some((negated, class_bytes, next)) = parse_class_ascii(pat, i) {
                    curr[0] = false;
                    for j in 1..=m {
                        curr[j] = prev[j - 1]
                            && path[j - 1] != b'/'
                            && class_matches_ascii(class_bytes, negated, path[j - 1]);
                    }
                    swap_rows!(prev, curr);
                    i = next;
                } else {
                    curr[0] = false;
                    for j in 1..=m {
                        curr[j] = prev[j - 1] && path[j - 1] == b'[';
                    }
                    swap_rows!(prev, curr);
                    i += 1;
                }
            }
            c => {
                curr[0] = false;
                for j in 1..=m {
                    curr[j] = prev[j - 1] && path[j - 1] == c;
                }
                swap_rows!(prev, curr);
                i += 1;
            }
        }
        if !prev.iter().any(|&b| b) {
            return false;
        }
    }
    if trailing_dir_star {
        curr[0] = prev[0];
        for j in 1..=m {
            curr[j] = prev[j] || curr[j - 1];
        }
        return curr[m];
    }
    prev[m]
}

#[inline]
fn match_parts_slice_list(parts: &SliceList<&[u8]>, trailing_dir_star: bool, path: &[u8]) -> bool {
    let mut total = 0usize;
    parts.for_each(|p| total += p.len());
    if total == 0 {
        return match_ascii(b"", trailing_dir_star, path);
    }
    if total <= 256 {
        let mut buf = [0u8; 256];
        let mut off = 0usize;
        parts.for_each(|p| {
            buf[off..off + p.len()].copy_from_slice(p);
            off += p.len();
        });
        return match_ascii(&buf[..off], trailing_dir_star, path);
    }
    let mut flat = Vec::with_capacity(total);
    parts.for_each(|p| flat.extend_from_slice(p));
    match_ascii(&flat, trailing_dir_star, path)
}

// --------------------------------------------------------------------------- UTF-8 general path

fn match_braces_utf8(pat: &str, trailing_dir_star: bool, path: &str) -> bool {
    let mut parts: Vec<&str> = Vec::with_capacity(8);
    let mut cont: Vec<&str> = Vec::with_capacity(8);
    let mut expansions = 0usize;
    dfs_braces_utf8(pat, trailing_dir_star, path, &mut parts, &mut cont, &mut expansions)
}

fn dfs_braces_utf8<'a>(
    cur: &'a str,
    trailing_dir_star: bool,
    path: &str,
    parts: &mut Vec<&'a str>,
    cont: &mut Vec<&'a str>,
    expansions: &mut usize,
) -> bool {
    let Some(open) = cur.find('{') else {
        if let Some(next) = cont.pop() {
            if !cur.is_empty() {
                parts.push(cur);
            }
            let hit = dfs_braces_utf8(next, trailing_dir_star, path, parts, cont, expansions);
            if !cur.is_empty() {
                parts.pop();
            }
            cont.push(next);
            return hit;
        }
        *expansions += 1;
        if !cur.is_empty() {
            parts.push(cur);
        }
        let hit = match_parts_utf8(parts, trailing_dir_star, path);
        if !cur.is_empty() {
            parts.pop();
        }
        return hit;
    };

    let mut depth = 0usize;
    let mut close = None;
    let mut commas: Vec<usize> = Vec::new();
    for (rel, c) in cur[open..].char_indices() {
        let idx = open + rel;
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(idx);
                    break;
                }
            }
            ',' if depth == 1 => commas.push(idx),
            _ => {}
        }
    }
    let Some(close) = close.filter(|_| !commas.is_empty()) else {
        let head_with_brace = &cur[..=open];
        let tail = &cur[open + 1..];
        parts.push(head_with_brace);
        let hit = if tail.is_empty() {
            if let Some(next) = cont.pop() {
                let h = dfs_braces_utf8(next, trailing_dir_star, path, parts, cont, expansions);
                cont.push(next);
                h
            } else {
                *expansions += 1;
                match_parts_utf8(parts, trailing_dir_star, path)
            }
        } else {
            dfs_braces_utf8(tail, trailing_dir_star, path, parts, cont, expansions)
        };
        parts.pop();
        return hit;
    };

    let head = &cur[..open];
    let tail = &cur[close + 1..];
    if !head.is_empty() {
        parts.push(head);
    }
    let pushed_tail = !tail.is_empty();
    if pushed_tail {
        cont.push(tail);
    }
    let mut start = open + 1;
    for &end in &commas {
        let opt = &cur[start..end];
        if dfs_braces_utf8(opt, trailing_dir_star, path, parts, cont, expansions) {
            if pushed_tail {
                cont.pop();
            }
            if !head.is_empty() {
                parts.pop();
            }
            return true;
        }
        if *expansions >= MAX_EXPANSIONS {
            if pushed_tail {
                cont.pop();
            }
            if !head.is_empty() {
                parts.pop();
            }
            return false;
        }
        start = end + 1;
    }
    let last_opt = &cur[start..close];
    let hit = dfs_braces_utf8(last_opt, trailing_dir_star, path, parts, cont, expansions);
    if pushed_tail {
        cont.pop();
    }
    if !head.is_empty() {
        parts.pop();
    }
    hit
}

fn parse_class_utf8(pat: &str, start: usize) -> Option<(bool, &str, usize)> {
    let mut i = start + 1;
    let negated = matches!(pat[i..].chars().next(), Some('!' | '^'));
    if negated {
        i += 1;
    }
    let content_start = i;
    let mut first = true;
    loop {
        let c = pat[i..].chars().next()?;
        if c == ']' && !first {
            return Some((negated, &pat[content_start..i], i + 1));
        }
        first = false;
        let mut look = pat[i..].chars();
        look.next();
        if look.as_str().starts_with('-') {
            let after_dash = &look.as_str()[1..];
            if after_dash.chars().next().is_some_and(|end| end != ']') {
                i = after_dash.chars().next().map_or(pat.len(), |ch| pat.len() - after_dash.len() + ch.len_utf8());
                continue;
            }
        }
        i += c.len_utf8();
    }
}

fn class_matches_utf8(class_str: &str, negated: bool, ch: char) -> bool {
    let mut rem = class_str;
    let mut hit = false;
    while let Some(c) = rem.chars().next() {
        let after_c = &rem[c.len_utf8()..];
        if let Some(after_dash) = after_c.strip_prefix('-')
            && let Some(end) = after_dash.chars().next().filter(|&e| e != ']')
        {
            let (lo, hi) = if c <= end { (c, end) } else { (end, c) };
            if lo <= ch && ch <= hi {
                hit = true;
                break;
            }
            rem = &after_dash[end.len_utf8()..];
            continue;
        }
        if c == ch {
            hit = true;
            break;
        }
        rem = after_c;
    }
    hit != negated
}

fn match_utf8(pat: &str, trailing_dir_star: bool, path: &str) -> bool {
    let char_count = path.chars().count();
    if char_count <= STACK_DP_LEN {
        let mut prev = [false; STACK_DP_LEN + 1];
        let mut curr = [false; STACK_DP_LEN + 1];
        return match_utf8_dp(pat, trailing_dir_star, path, &mut prev[..=char_count], &mut curr[..=char_count]);
    }
    let mut prev = vec![false; char_count + 1];
    let mut curr = vec![false; char_count + 1];
    match_utf8_dp(pat, trailing_dir_star, path, &mut prev, &mut curr)
}

fn match_utf8_dp<'a>(
    pat: &str,
    trailing_dir_star: bool,
    path: &str,
    mut prev: &'a mut [bool],
    mut curr: &'a mut [bool],
) -> bool {
    let m = prev.len() - 1;
    prev.fill(false);
    prev[0] = true;

    let mut i = 0usize;
    while i < pat.len() {
        let ch = pat[i..].chars().next().unwrap_or('\0');
        match ch {
            '*' => {
                let mut run = 1usize;
                while pat[i + run..].starts_with('*') {
                    run += 1;
                }
                let at_segment_start = i == 0 || pat.as_bytes()[i - 1] == b'/';
                if run >= 2 && at_segment_start && pat[i + run..].starts_with('/') {
                    curr[0] = prev[0];
                    let mut star = prev[0];
                    for (j, pc) in path.chars().enumerate() {
                        curr[j + 1] = prev[j + 1] || (star && pc == '/');
                        star |= prev[j + 1];
                    }
                    swap_rows!(prev, curr);
                    i += run + 1;
                } else if run >= 2 {
                    curr[0] = prev[0];
                    for j in 1..=m {
                        curr[j] = prev[j] || curr[j - 1];
                    }
                    swap_rows!(prev, curr);
                    i += run;
                } else {
                    curr[0] = prev[0];
                    for (j, pc) in path.chars().enumerate() {
                        curr[j + 1] = prev[j + 1] || (pc != '/' && curr[j]);
                    }
                    swap_rows!(prev, curr);
                    i += 1;
                }
            }
            '?' => {
                curr[0] = false;
                for (j, pc) in path.chars().enumerate() {
                    curr[j + 1] = prev[j] && pc != '/';
                }
                swap_rows!(prev, curr);
                i += 1;
            }
            '[' => {
                if let Some((negated, class_str, next)) = parse_class_utf8(pat, i) {
                    curr[0] = false;
                    for (j, pc) in path.chars().enumerate() {
                        curr[j + 1] = prev[j] && pc != '/' && class_matches_utf8(class_str, negated, pc);
                    }
                    swap_rows!(prev, curr);
                    i = next;
                } else {
                    curr[0] = false;
                    for (j, pc) in path.chars().enumerate() {
                        curr[j + 1] = prev[j] && pc == '[';
                    }
                    swap_rows!(prev, curr);
                    i += 1;
                }
            }
            c => {
                curr[0] = false;
                for (j, pc) in path.chars().enumerate() {
                    curr[j + 1] = prev[j] && pc == c;
                }
                swap_rows!(prev, curr);
                i += c.len_utf8();
            }
        }
        if !prev.iter().any(|&b| b) {
            return false;
        }
    }
    if trailing_dir_star {
        curr[0] = prev[0];
        for j in 1..=m {
            curr[j] = prev[j] || curr[j - 1];
        }
        return curr[m];
    }
    prev[m]
}

fn match_parts_utf8(parts: &[&str], trailing_dir_star: bool, path: &str) -> bool {
    if parts.len() == 1 {
        return match_utf8(parts[0], trailing_dir_star, path);
    }
    let total: usize = parts.iter().map(|p| p.len()).sum();
    let mut flat = String::with_capacity(total);
    for part in parts {
        flat.push_str(part);
    }
    match_utf8(&flat, trailing_dir_star, path)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::glob_match;

    #[test]
    fn matches_a_table_of_patterns() {
        let yes = [
            ("*.py", "app.py"),
            ("src/*.py", "src/app.py"),
            ("**", "a/b/c.txt"),
            ("**", "c.txt"),
            ("**/*.py", "app.py"),
            ("**/*.py", "a/b/app.py"),
            ("a/**/b", "a/b"),
            ("a/**/b", "a/x/y/b"),
            ("a/**", "a/b"),
            ("a/**", "a/b/c/d"),
            ("tests/**", "tests/unit/test_a.py"),
            ("dist/", "dist/bundle.js"),
            ("dist/", "dist/deep/bundle.js"),
            ("a?c", "abc"),
            ("file[0-9].txt", "file7.txt"),
            ("file[!0-9].txt", "fileX.txt"),
            ("file[^0-9].txt", "fileX.txt"),
            ("**/*.{py,pyi}", "pkg/mod.pyi"),
            ("**/*.{py,pyi}", "mod.py"),
            ("{src,lib}/**/*.rs", "lib/a/b.rs"),
            ("{a,{b,c}}/x", "c/x"),
            ("src/**/test_*.py", "src/a/b/test_x.py"),
            ("shop/orders.py::*", "shop/orders.py::total"),
            ("**::Cart.total", "shop/cart.py::Cart.total"),
            ("*", "README"),
            ("fast.toml", "fast.toml"),
            ("./fast.toml", "fast.toml"),
            ("fast.toml", "./fast.toml"),
            ("src\\*.py", "src/app.py"),
            ("src/*.py", "src\\app.py"),
            ("naïve/*.txt", "naïve/café.txt"),
            ("a?", "aé"),
            ("[]]", "]"),
            ("a[", "a["),
            ("{x}", "{x}"),
            ("**/**/a", "a"),
            ("a/**/**/b", "a/b"),
        ];
        for (pattern, path) in yes {
            assert!(glob_match(pattern, path), "{pattern} should match {path}");
        }
        let no = [
            ("*.py", "src/app.py"),
            ("*.py", "app.pyc"),
            ("src/*.py", "src/a/app.py"),
            ("a/**", "a"),
            ("a/**/b", "a/xb"),
            ("a/**/b", "ab"),
            ("a/**/b", "a/b/c"),
            ("**/*.py", "app.txt"),
            ("dist/", "dist"),
            ("dist/", "distant/a"),
            ("a?c", "a/c"),
            ("a?c", "ac"),
            ("file[0-9].txt", "fileX.txt"),
            ("file[!0-9].txt", "file7.txt"),
            ("**/*.{py,pyi}", "mod.pyc"),
            ("fast.toml", "sub/fast.toml"),
            ("fast.toml", "Fast.toml"),
            ("*", "a/b"),
            ("a*b", "a/b"),
            ("{src,lib}/*.rs", "bin/a.rs"),
            ("", "a"),
        ];
        for (pattern, path) in no {
            assert!(!glob_match(pattern, path), "{pattern} should not match {path}");
        }
    }

    #[test]
    fn a_double_star_inside_a_name_is_a_plain_run_of_any_characters() {
        // `a**b` is not a whole segment, so it is a plain run of any characters.
        assert!(glob_match("a**b", "a/x/b"));
        assert!(glob_match("a**b", "ab"));
    }

    #[test]
    fn many_stars_do_not_blow_up() {
        let pattern = "*a*a*a*a*a*a*a*a*a*a*a*a*b";
        let path = "a".repeat(200);
        assert!(!glob_match(pattern, &path));
    }

    #[test]
    fn brace_expansion_is_capped() {
        let pattern = "{a,b}".repeat(30);
        assert!(!glob_match(&pattern, "zzz"));
    }

    // Reference implementation (upstream semantics) used to differentially test every fast path,
    // boundary length (61/62, 255/256), brace expansion order, class parsing, and Unicode case.
    fn ref_glob_match(pattern: &str, path: &str) -> bool {
        #[derive(Clone)]
        enum Tok {
            Lit(char),
            Any,
            Star,
            DStar,
            Folders,
            Class { neg: bool, ranges: Vec<(char, char)> },
        }
        fn parse_class(chars: &[char], start: usize) -> Option<(Tok, usize)> {
            let mut i = start + 1;
            let neg = matches!(chars.get(i), Some('!' | '^'));
            if neg {
                i += 1;
            }
            let mut ranges = Vec::new();
            let mut first = true;
            loop {
                let c = *chars.get(i)?;
                if c == ']' && !first {
                    return Some((Tok::Class { neg, ranges }, i + 1));
                }
                first = false;
                if chars.get(i + 1) == Some(&'-') && chars.get(i + 2).is_some_and(|e| *e != ']') {
                    let e = chars[i + 2];
                    ranges.push((c.min(e), c.max(e)));
                    i += 3;
                } else {
                    ranges.push((c, c));
                    i += 1;
                }
            }
        }
        fn parse(pat: &str) -> Vec<Tok> {
            let chars: Vec<char> = pat.chars().collect();
            let mut toks = Vec::new();
            let mut i = 0;
            while i < chars.len() {
                match chars[i] {
                    '*' => {
                        let mut run = 1;
                        while chars.get(i + run) == Some(&'*') {
                            run += 1;
                        }
                        let seg = i == 0 || chars[i - 1] == '/';
                        if run >= 2 && seg && chars.get(i + run) == Some(&'/') {
                            toks.push(Tok::Folders);
                            i += run + 1;
                        } else {
                            toks.push(if run >= 2 { Tok::DStar } else { Tok::Star });
                            i += run;
                        }
                    }
                    '?' => {
                        toks.push(Tok::Any);
                        i += 1;
                    }
                    '[' => match parse_class(&chars, i) {
                        Some((t, n)) => {
                            toks.push(t);
                            i = n;
                        }
                        None => {
                            toks.push(Tok::Lit('['));
                            i += 1;
                        }
                    },
                    c => {
                        toks.push(Tok::Lit(c));
                        i += 1;
                    }
                }
            }
            toks
        }
        fn expand(pat: &str) -> Vec<String> {
            let chars: Vec<char> = pat.chars().collect();
            let Some(open) = chars.iter().position(|c| *c == '{') else {
                return vec![pat.to_string()];
            };
            let (mut depth, mut close, mut commas) = (0, None, Vec::new());
            for (i, c) in chars.iter().enumerate().skip(open) {
                match c {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            close = Some(i);
                            break;
                        }
                    }
                    ',' if depth == 1 => commas.push(i),
                    _ => {}
                }
            }
            let Some(close) = close.filter(|_| !commas.is_empty()) else {
                let head: String = chars[..=open].iter().collect();
                let tail: String = chars[open + 1..].iter().collect();
                return expand(&tail).into_iter().take(super::MAX_EXPANSIONS).map(|r| format!("{head}{r}")).collect();
            };
            let head: String = chars[..open].iter().collect();
            let tail: String = chars[close + 1..].iter().collect();
            let mut bounds = vec![open];
            bounds.extend(commas);
            bounds.push(close);
            let mut out = Vec::new();
            for w in bounds.windows(2) {
                let opt: String = chars[w[0] + 1..w[1]].iter().collect();
                for rest in expand(&format!("{opt}{tail}")) {
                    out.push(format!("{head}{rest}"));
                    if out.len() >= super::MAX_EXPANSIONS {
                        return out;
                    }
                }
            }
            out
        }
        fn matches_one(toks: &[Tok], path: &[char]) -> bool {
            let (n, m) = (toks.len(), path.len());
            let mut next_slash = vec![usize::MAX; m + 1];
            for j in (0..m).rev() {
                next_slash[j] = if path[j] == '/' { j } else { next_slash[j + 1] };
            }
            let mut ok = vec![vec![false; m + 1]; n + 1];
            ok[n][m] = true;
            for i in (0..n).rev() {
                for j in (0..=m).rev() {
                    let here = path.get(j).copied();
                    let ns = here.is_some_and(|c| c != '/');
                    ok[i][j] = match &toks[i] {
                        Tok::Lit(c) => here == Some(*c) && ok[i + 1][j + 1],
                        Tok::Any => ns && ok[i + 1][j + 1],
                        Tok::Class { neg, ranges } => {
                            ns && here.is_some_and(|c| ranges.iter().any(|(a, b)| *a <= c && c <= *b) != *neg)
                                && ok[i + 1][j + 1]
                        }
                        Tok::Star => ok[i + 1][j] || (ns && ok[i][j + 1]),
                        Tok::DStar => ok[i + 1][j] || (here.is_some() && ok[i][j + 1]),
                        Tok::Folders => {
                            ok[i + 1][j] || (j < m && next_slash[j] != usize::MAX && ok[i][next_slash[j] + 1])
                        }
                    };
                }
            }
            ok[0][0]
        }
        let path: Vec<char> = fa_core::norm_path(path).chars().collect();
        let mut pat = pattern.replace('\\', "/");
        if let Some(rest) = pat.strip_prefix("./") {
            pat = rest.to_string();
        }
        if pat.ends_with('/') {
            pat.push_str("**");
        }
        expand(&pat).iter().any(|alt| matches_one(&parse(alt), &path))
    }

    #[test]
    fn matches_reference_across_boundaries_and_unicode() {
        let patterns = [
            "",
            "/",
            "./",
            ".\\",
            "a",
            "a/",
            "a\\",
            "./a/b",
            ".\\a\\b",
            "a**b",
            "a**/b",
            "**/a",
            "/**/a",
            "a/**/b",
            "a/**/**/b",
            "**/a/**/b",
            "**/a*b",
            "**/foo*",
            "*a*b*c",
            "a?b?c",
            "a[",
            "a[]",
            "a[!]",
            "[]]",
            "[!]]",
            "[z-a]",
            "[a-z0-9]",
            "file[!0-9].txt",
            "file[^0-9].txt",
            "{a,b}",
            "{a,{b,c}}/x",
            "{{a,b}}",
            "{{a,b}",
            "{a,b{c,d",
            "{a,b}{c,d}/[1-3]",
            "x{a,b}{c,d}/z",
            "a/**/",
            "**/{x,y}/**",
            "naïve/[α-ω]*.txt",
            "naïve/{a,b}{c,d}/x",
            "a/[!é]?",
        ];
        let base_paths = [
            "",
            "/",
            "a",
            "a/",
            "/a",
            "a/b",
            "a//b",
            "a/x/y/b",
            "a/xb",
            "ab",
            "ab/c",
            "axbxc",
            "a/x/a/b",
            "foo/bar/foo",
            "a]b",
            "a!b",
            "a[b",
            "file5.txt",
            "fileX.txt",
            "a/x",
            "c/x",
            "{a}",
            "{a,b}",
            "{a,b{c,d",
            "x{a,b",
            "xac/z",
            "xbd/z",
            "a/c/2",
            "naïve/βeta.txt",
            "naïve/bd/x",
            "a/éx",
            "a/ab",
        ];
        for pat in patterns {
            for path in base_paths {
                assert_eq!(glob_match(pat, path), ref_glob_match(pat, path), "mismatch for ({pat:?}, {path:?})");
            }
        }

        // Exercise lengths around BIT64_MAX_LEN (61) and STACK_DP_LEN (255).
        for pad in [58usize, 59, 60, 61, 62, 63, 64, 120, 253, 254, 255, 256, 260] {
            let dir = "x".repeat(pad);
            let p1 = format!("{dir}/foo/bar.rs");
            let p2 = format!("{dir}/foo/bar.py");
            let p3 = format!("{dir}\\foo\\bar.rs");
            for pat in [
                "**/foo/*.rs",
                "**/foo/*.{rs,py}",
                "**/foo/bar.rs",
                "**/foo/bar/",
                &format!("{}/**/bar.rs", "x".repeat(pad)),
                &format!("{}/*/bar.rs", "x".repeat(pad)),
            ] {
                for path in [&p1, &p2, &p3] {
                    assert_eq!(
                        glob_match(pat, path),
                        ref_glob_match(pat, path),
                        "length mismatch for pad={pad}, pat={pat:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn brace_expansion_cutoff_matches_reference_exactly() {
        // 10 brace pairs -> 1024 combinations, capped at 512:
        // #1..#512 are all 512 strings starting with `a`; #513 starts with `ba`.
        let pat = format!("{{a,b}}{}", "{a,b}".repeat(9));
        let last_allowed = format!("a{}", "b".repeat(9));
        let first_dropped = format!("b{}", "a".repeat(9));
        assert!(glob_match(&pat, &last_allowed));
        assert_eq!(glob_match(&pat, &last_allowed), ref_glob_match(&pat, &last_allowed));
        assert!(!glob_match(&pat, &first_dropped));
        assert_eq!(glob_match(&pat, &first_dropped), ref_glob_match(&pat, &first_dropped));
    }

    #[test]
    fn dense_star_matches_reference_across_slashes() {
        for pat in ["*a*b*c*", "**/*a*b*", "a/**/*b*/*.rs", "*/*/*/*.rs", "a*?b[!x]c"] {
            for path in ["a/b/c", "xaxbxc/x", "a/x/b/c.rs", "a/b/c/d.rs", "ax1byc", "a/xxxbxxxc.rs", "aa/bb/cc/dd.rs"] {
                assert_eq!(glob_match(pat, path), ref_glob_match(pat, path), "dense mismatch ({pat:?}, {path:?})");
            }
        }
        for pat in ["[{]", "[}]", "[{,}]", "{a,{b,c}}", "{a,b,c}{d,e,f}"] {
            for path in ["{", "}", ",", "a", "b", "c", "ad", "cf", "x"] {
                assert_eq!(
                    glob_match(pat, path),
                    ref_glob_match(pat, path),
                    "brace/class mismatch ({pat:?}, {path:?})"
                );
            }
        }
        // Verify `smear_star_u64` at full 61-bit width (including all-1s `u` and `a`) and 62-bit boundary.
        let p61 = "a".repeat(61);
        let s61 = "/".repeat(61);
        let p62 = "a".repeat(62);
        for pat in ["*", "*a*", "**/*a*", "a*a*a*b", "**/"] {
            for path in [p61.as_str(), s61.as_str(), p62.as_str()] {
                assert_eq!(
                    glob_match(pat, path),
                    ref_glob_match(pat, path),
                    "boundary mismatch ({pat:?}, len={})",
                    path.len()
                );
            }
        }
    }
}
