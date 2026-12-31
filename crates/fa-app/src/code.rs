//! The text of the lines the time goes to, read from the measured copy when an answer is given and never
//! saved.

use std::collections::HashMap;
use std::path::Path;

use crate::findings::Findings;
use crate::paths;

const LONGEST: usize = 160;

/// Adds the text of the hot lines. A file that cannot be read leaves the numbers.
pub fn quote(found: &mut Findings, base: &Path) {
    let mut files: HashMap<String, Vec<String>> = HashMap::new();
    for finding in &mut found.findings {
        let Some(place) = &finding.place else { continue };
        let text = files.entry(place.file.clone()).or_insert_with(|| read(base, &place.file).unwrap_or_default());
        for line in &mut finding.lines {
            let code = text.get((line.line as usize).wrapping_sub(1)).map(|code| without_texts(code.trim()));
            line.code = code.filter(|code| !code.is_empty()).map(|code| match code.char_indices().nth(LONGEST) {
                Some((end, _)) => format!("{}…", &code[..end]),
                None => code,
            });
        }
    }
}

fn read(base: &Path, file: &str) -> Option<Vec<String>> {
    let path = paths::safe(base, file).ok()?;
    let small = std::fs::metadata(&path).ok()?.len() <= 4_000_000;
    let text = small.then(|| std::fs::read(&path)).and_then(Result::ok)?;
    Some(String::from_utf8_lossy(&text).lines().map(String::from).collect())
}

/// A line of code without what its texts say: a query, an address or a key belongs to the reader and is not
/// needed to see what the line does. A text that goes on in the next line is left out up to the end.
pub fn without_texts(code: &str) -> String {
    let mut out = String::new();
    let mut rest = code;
    while let Some(first) = rest.chars().next() {
        let mark = [r#"""""#, "'''", "\"", "'", "`"].into_iter().find(|mark| rest.starts_with(mark));
        // An apostrophe inside a word is no text: don't, Rust's lifetimes and digits as in 1'000.
        let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let before = out.chars().next_back();
        let inside = before.is_some_and(|c| c.is_ascii_digit() || c == '<' || c == '&')
            || (out.chars().rev().take(3).count() == 3 && out.chars().rev().take(3).all(word));
        let Some(mark) = mark.filter(|mark| *mark != "'" || !inside) else {
            out.push(first);
            rest = &rest[first.len_utf8()..];
            continue;
        };
        let text = &rest[mark.len()..];
        let mut end = None;
        let mut letters = text.char_indices();
        while let Some((at, c)) = letters.next() {
            if text[at..].starts_with(mark) {
                end = Some(at);
                break;
            }
            if c == '\\' {
                letters.next();
            }
        }
        let said = &text[..end.unwrap_or(text.len())];
        out.push_str(mark);
        out.push_str(if said.chars().count() > 4 { "…" } else { said });
        match end {
            Some(end) => {
                out.push_str(mark);
                rest = &text[end + mark.len()..];
            }
            None => break,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::without_texts;

    #[test]
    fn texts_are_left_out_and_code_stays() {
        for (code, shown) in [
            (r#"db.query("select secret from t", id)"#, r#"db.query("…", id)"#),
            (r#"x = 'ab' + "a\"bcdef" "#, r#"x = 'ab' + "…" "#),
            ("fn a<'a>(x: &'a str) {", "fn a<'a>(x: &'a str) {"),
            ("n = 1'000'000;", "n = 1'000'000;"),
            (r#"sql = """select a"#, r#"sql = """…"#),
            ("s = `https://x.y/${key}` + é", "s = `…` + é"),
        ] {
            assert_eq!(without_texts(code), shown);
        }
    }
}
