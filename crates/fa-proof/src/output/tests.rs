use super::*;

fn reference(runs: &[&str]) -> Reference {
    Reference::new(runs, &[]).unwrap()
}

fn globs(patterns: &[&str]) -> Vec<String> {
    patterns.iter().map(|p| (*p).to_string()).collect()
}

// ------------------------------------------------------------------------------------- text

#[test]
fn one_run_means_every_line_must_match_exactly() {
    let r = reference(&["a 1\nb 2\n"]);
    assert!(r.stable());
    assert_eq!(r.loose_lines(), 0);
    assert!(r.compare("a 1\nb 2\n").same);
    let v = r.compare("a 1\nb 3\n");
    assert!(!v.same);
    assert!(v.diff.contains("-b 2") && v.diff.contains("+b 3"), "{}", v.diff);
    assert!(!r.compare("a 1\n").same);
    assert!(!r.compare("a 1\nb 2\nc\n").same);
    assert!(!r.compare("").same);
}

#[test]
fn identical_runs_are_stable_and_nothing_is_loose() {
    let r = reference(&["x\ny\n", "x\ny\n", "x\ny\n"]);
    assert!(r.stable());
    assert_eq!(r.loose_lines(), 0);
    assert!(r.compare("x\ny\n").same);
    assert!(!r.compare("x\nz\n").same);
}

#[test]
fn a_timestamp_is_masked_token_by_token() {
    let r = reference(&["started at 2024-05-01 10:00:01\ndone\n", "started at 2024-05-01 10:00:09\ndone\n"]);
    assert!(!r.stable());
    assert_eq!(r.loose_lines(), 1);
    assert!(r.compare("started at 2024-05-01 10:00:55\ndone\n").same, "a new second is fine");
    assert!(
        r.compare("started at 2024-05-01 10:07:33\ndone\n").same,
        "a time is one token: the minute that happened to be equal in both runs may change too"
    );
    assert!(!r.compare("started 2024-05-01 10:07:33\ndone\n").same, "the words around it are the same in both runs");
    assert!(!r.compare("started at 2024-05-01 10:07:33\nfinished\n").same);
    let v = r.compare("started at 2024-05-01 10:00:33\ndone\n");
    assert_eq!(v.loose_lines, 1);
    assert!(v.diff.is_empty());
}

#[test]
fn a_duration_is_masked_but_the_words_around_it_are_not() {
    let r = reference(&["took 12 ms for 3 items\n", "took 15 ms for 3 items\n"]);
    assert!(r.compare("took 99 ms for 3 items\n").same);
    assert!(!r.compare("took 99 ms for 4 items\n").same, "the item count is the same in both runs: it must match");
    assert!(!r.compare("took 99 s for 3 items\n").same, "the unit is the same in both runs: it must match");
    assert!(!r.compare("took 99 ms\n").same, "a different number of tokens is not the same line");
}

#[test]
fn a_changed_word_on_a_masked_line_is_still_caught() {
    let r = reference(&["worker 1 finished in 10 ms\n", "worker 1 finished in 12 ms\n"]);
    assert!(r.compare("worker 1 finished in 77 ms\n").same);
    let v = r.compare("worker 1 failed in 77 ms\n");
    assert!(!v.same);
    assert!(v.diff.contains("+worker 1 failed in 77 ms"), "{}", v.diff);
    assert!(v.diff.contains("-worker 1 finished in 10 ms"), "{}", v.diff);
}

#[test]
fn runs_that_disagree_on_how_many_tokens_a_line_has_let_any_line_through() {
    let r = reference(&["id: abc\nend\n", "id: a-b-c\nend\n"]);
    assert_eq!(r.loose_lines(), 1);
    assert!(r.compare("id: anything at all\nend\n").same);
    assert!(!r.compare("id: x\nstop\n").same, "the lines around it still count");
    assert!(!r.compare("end\n").same, "it is not optional");
}

#[test]
fn a_block_of_lines_only_some_runs_print_is_optional() {
    let r = reference(&["start\nwarning: slow disk\nwarning: retrying\nend\n", "start\nend\n"]);
    assert_eq!(r.loose_lines(), 2);
    assert!(r.compare("start\nend\n").same);
    assert!(r.compare("start\nwarning: slow disk\nwarning: retrying\nend\n").same);
    assert!(r.compare("start\nwarning: slow disk\nend\n").same, "a part of the block is fine too");
    assert!(!r.compare("start\nwarning: other\nend\n").same, "an optional line still has to be one of those");
    assert!(!r.compare("start\nwarning: retrying\nwarning: slow disk\nend\n").same, "in order");
    assert!(!r.compare("start\n").same, "required lines stay required");
}

#[test]
fn optional_lines_work_at_the_start_and_at_the_end() {
    let r = reference(&["banner\nbody\n", "body\nfooter\n"]);
    assert!(r.compare("banner\nbody\nfooter\n").same);
    assert!(r.compare("body\n").same);
    assert!(r.compare("banner\nbody\n").same);
    assert!(!r.compare("banner\nfooter\n").same);
    assert!(!r.compare("").same);
}

#[test]
fn lines_matching_an_ignore_pattern_are_dropped_from_the_runs_and_the_candidate() {
    let ignore = globs(&["^\\[debug\\]", "^pid "]);
    let r = Reference::new(&["pid 10\nresult 1\n[debug] x\n", "pid 11\nresult 1\n"], &ignore).unwrap();
    assert!(r.stable(), "after ignoring, the runs are the same");
    assert!(r.compare("[debug] anything\nresult 1\npid 99\n").same);
    assert!(!r.compare("result 2\n").same);
    assert!(!r.compare("result 1\n[debug-ish] kept\n").same, "only lines that match are dropped");
}

#[test]
fn a_bad_ignore_pattern_is_a_bad_config_fault_that_names_it() {
    let err = Reference::new(&["a\n"], &globs(&["fine", "(unclosed"])).unwrap_err();
    let fault = fa_core::Fault::of(&err).expect("a fault, not a plain error");
    assert_eq!(fault.code, "bad-config");
    assert!(fault.message.contains("(unclosed"), "{}", fault.message);
    assert!(fault.hint.is_some());
}

#[test]
fn a_missing_final_newline_is_a_difference_unless_the_original_varies() {
    let r = reference(&["a\nb\n"]);
    assert!(r.compare("a\nb\n").same);
    let v = r.compare("a\nb");
    assert!(!v.same);
    assert!(v.diff.contains("line break at the end"), "{}", v.diff);
    let loose = reference(&["a\nb\n", "a\nb"]);
    assert!(!loose.stable());
    assert!(loose.compare("a\nb").same && loose.compare("a\nb\n").same);
    let none = reference(&["a\nb"]);
    assert!(none.compare("a\nb").same);
    assert!(!none.compare("a\nb\n").same);
    // empty output stays empty
    assert!(reference(&[""]).compare("").same);
    assert!(!reference(&[""]).compare("\n").same);
}

#[test]
fn crlf_counts_as_lf_in_the_runs_and_in_the_candidate() {
    let r = reference(&["a\r\nb\r\n"]);
    assert!(r.compare("a\nb\n").same);
    assert!(r.compare("a\r\nb\r\n").same);
    let r = reference(&["a\nb\n"]);
    assert!(r.compare("a\r\nb\r\n").same);
    assert!(!r.compare("a\r\nc\r\n").same);
}

#[test]
fn the_diff_is_a_short_unified_diff_against_the_first_run() {
    let original: String = (1..=200).map(|i| format!("line {i}\n")).collect();
    let r = reference(&[&original]);
    assert_eq!(r.compare(&original).diff, "");
    let changed: String = (1..=200).map(|i| format!("other {i}\n")).collect();
    let v = r.compare(&changed);
    assert!(!v.same);
    let lines: Vec<&str> = v.diff.lines().collect();
    assert!(lines.len() <= 40, "{} lines", lines.len());
    assert_eq!(lines[0], "--- original");
    assert_eq!(lines[1], "+++ candidate");
    assert!(lines[2].starts_with("@@"), "{}", lines[2]);
    assert!(lines.last().unwrap().contains("more lines"), "{}", lines.last().unwrap());
    let small = reference(&["a\nb\nc\nd\ne\nf\ng\nh\n"]).compare("a\nb\nc\nd\nX\nf\ng\nh\n");
    assert!(small.diff.contains("-e\n+X"), "{}", small.diff);
    assert!(small.diff.contains(" d\n"), "context: {}", small.diff);
}

#[test]
fn the_diff_does_not_show_what_the_original_lets_vary() {
    let r = reference(&["t=1 ok\nname a\nend\n", "t=2 ok\nname a\nend\n"]);
    let v = r.compare("t=9 ok\nname b\nend\n");
    assert!(!v.same);
    assert!(v.diff.contains("-name a") && v.diff.contains("+name b"), "{}", v.diff);
    assert!(!v.diff.contains("t=9"), "{}", v.diff);
}

#[test]
fn many_lines_and_many_runs_are_handled() {
    let make = |i: usize| -> String { (0..2000).map(|n| format!("row {n} took {} ms\n", n * 3 + i)).collect() };
    let runs: Vec<String> = (0..4).map(make).collect();
    let refs: Vec<&str> = runs.iter().map(String::as_str).collect();
    let r = reference(&refs);
    assert_eq!(r.loose_lines(), 2000);
    assert!(r.compare(&make(77)).same);
    assert!(!r.compare(&make(77).replace("row 1999", "col 1999")).same);
}

// ----------------------------------------------------------------- numbers, durations, scale

#[test]
fn a_faster_run_prints_a_duration_the_original_never_printed() {
    let r = reference(&["took 0.52s for 12 items\n", "took 0.53s for 12 items\n"]);
    for faster in
        ["took 0.60s for 12 items", "took 1.02s for 12 items", "took 10.52s for 12 items", "took 0.0031s for 12 items"]
    {
        assert!(r.compare(&format!("{faster}\n")).same, "{faster}");
    }
    assert!(!r.compare("took 0.5s for 13 items\n").same, "the item count did not vary");
    let r = reference(&["took 5.21s\n", "took 5.34s\n"]);
    assert!(r.compare("took 2.10s\n").same, "twice as fast");
    assert!(r.compare("took 112ms\n").same, "the unit is part of the number's token");
}

#[test]
fn a_decimal_number_a_time_and_a_date_are_one_token_each() {
    assert_eq!(
        tokens("took 0.52s at 10:00:01 on 2024-05-01."),
        ["took", " ", "0.52s", " ", "at", " ", "10:00:01", " ", "on", " ", "2024-05-01", "."]
    );
    assert_eq!(tokens("v1.2.3"), ["v1", ".", "2.3"]);
    assert_eq!(tokens("a-b 5-"), ["a", "-", "b", " ", "5", "-"]);
    assert_eq!(tokens("日本語 é1.5"), ["日本語", " ", "é1", ".", "5"]);
    assert_eq!(tokens(""), Vec::<&str>::new());
}

#[test]
fn a_whole_number_that_was_the_same_in_every_run_still_has_to_match() {
    let r = reference(&["12 items in 0.5s\n", "12 items in 0.7s\n"]);
    assert!(r.compare("12 items in 0.1s\n").same);
    assert!(!r.compare("13 items in 0.1s\n").same);
}

fn many_lines(n: usize, tag: &str) -> String {
    (0..n).map(|i| format!("{tag} {i}\n")).collect()
}

#[test]
fn a_long_optional_block_is_matched_in_linear_time() {
    // the runs differ in length by 60,000 lines, so 60,000 slots are optional
    let long = many_lines(60_000, "row");
    let r = reference(&[&long, "row 0\n"]);
    let start = std::time::Instant::now();
    assert!(r.compare(&long).same);
    assert!(r.compare("row 0\n").same);
    assert!(r.compare(&many_lines(60_000, "row").replace("row 59999\n", "")).same);
    assert!(!r.compare(&long.replace("row 30000\n", "row 30000x\n")).same);
    assert!(start.elapsed() < Duration::from_secs(20), "took {:?}", start.elapsed());
}

#[test]
fn optional_slots_in_the_middle_are_still_matched_exactly() {
    // required lines must stay in order around optional ones that repeat the same text
    let r = reference(&["a\nx\nx\nb\nx\nc\n", "a\nb\nc\n"]);
    assert!(r.compare("a\nb\nc\n").same);
    assert!(r.compare("a\nx\nb\nx\nc\n").same);
    assert!(r.compare("a\nx\nx\nb\nc\n").same);
    assert!(!r.compare("a\nx\nx\nx\nb\nc\n").same, "more x than the original ever printed");
    assert!(!r.compare("a\nx\nc\n").same, "b is required");
}

#[test]
fn a_huge_output_that_differs_everywhere_gets_a_first_difference_and_does_not_overflow() {
    let original = many_lines(100_000, "line");
    let r = reference(&[&original]);
    let candidate = (0..100_000).map(|i| format!("lane {i}\n")).collect::<String>();
    // run in a thread with the default test stack: the diff must not recurse deeply
    let v = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(move || r.compare(&candidate))
        .unwrap()
        .join()
        .unwrap();
    assert!(!v.same);
    assert!(v.diff.contains("-line 0") && v.diff.contains("+lane 0"), "{}", v.diff);
    assert!(v.diff.contains("too long"), "{}", v.diff);
    assert!(v.diff.lines().count() <= 40);
}

// ----------------------------------------------------------------- big files with a control

#[test]
fn an_output_too_uneven_to_decide_in_the_budget_is_not_called_the_same() {
    // every line is a pattern, so every candidate line has to be tried against every slot it may fill
    let runs: Vec<String> =
        (0..2).map(|k| (0..50).map(|i| format!("id {i}{}\n", "a".repeat(k + 1))).collect()).collect();
    let r = reference(&[&runs[0], &runs[1], "id 0a\n"]);
    let lines: Vec<String> = (0..50).map(|i| format!("id {i}a")).collect();
    assert_eq!(r.accepts_within(&lines, 0), None, "no work allowed: it says it cannot tell");
    assert_ne!(r.accepts_within(&lines, MATCH_BUDGET), Some(false));
}
