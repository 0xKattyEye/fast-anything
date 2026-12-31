//! Numbers and lists as people read them.

/// `37%`
pub fn percent(share: f64) -> String {
    format!("{}%", (share * 100.0).round())
}

/// `37.4%`
pub fn percent_1(share: f64) -> String {
    format!("{:.1}%", share * 100.0)
}

/// `1,234,567`
pub fn count(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (at, digit) in digits.char_indices() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// `a`, `a and b`, `a, b and c`
pub fn list<S: AsRef<str>>(names: &[S]) -> String {
    match names {
        [] => String::new(),
        [one] => one.as_ref().to_string(),
        [rest @ .., last] => {
            let rest: Vec<&str> = rest.iter().map(AsRef::as_ref).collect();
            format!("{} and {}", rest.join(", "), last.as_ref())
        }
    }
}

/// `nested-loop` as `nested loop`
pub fn plain(kind: &str) -> String {
    kind.replace('-', " ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn numbers_and_lists() {
        assert_eq!(super::count(1_234_567), "1,234,567");
        assert_eq!(super::count(999), "999");
        assert_eq!(super::list(&["a", "b", "c"]), "a, b and c");
        assert_eq!(super::percent(0.946), "95%");
    }
}
