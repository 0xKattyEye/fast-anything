//! Enforce the replay boundary and exclude edits with no identified executable change.
use super::*;
use std::collections::BTreeSet;

pub(super) const NO_CHANGE: &str =
    "No executable change identified in the selected source. There is no speed improvement to prove.";

pub(super) fn check(
    r: &Request,
    whole: bool,
    scope: &[(&SymbolRef, &SymbolRef)],
    sources: &BTreeSet<String>,
) -> Result<bool> {
    // Syntax comparison may decline a speed claim. It cannot certify equivalence.
    // Extra files, ports, resource comparisons and regression guards need their normal trials.
    let single_source = r.op == "verify"
        && !r.goal.resource()
        && r.build.is_empty()
        && scope.len() == 1
        && r.diff.lines().filter(|l| l.starts_with("diff --git ")).count() == 1;
    // The coordinator names every file of an edit to the whole command, so all of them can be read.
    let listed = whole && r.op == "verify" && !r.goal.resource() && r.build.is_empty() && !r.paths.is_empty();
    if whole && !single_source && !listed {
        return Ok(false);
    }
    let mut paths = scope.iter().map(|(source, _)| source.file.clone()).collect::<Vec<_>>();
    if whole && paths.is_empty() {
        paths.clone_from(&r.paths);
    }
    let changes = fa_graph::diff_trees(&r.base, &r.candidate, &paths);
    if whole {
        // Whole-workload verification also handles sources outside the parser's coverage.
        return Ok(changes.is_ok_and(|d| d == fa_graph::TreeDiff::default()));
    }
    let changes = changes?;
    for f in &changes.functions {
        ensure!(
            sources.contains(&f.id) || f.kind == fa_graph::ChangeKind::Added,
            "the edit also changes {}, which is not one of the functions whose calls are repeated",
            f.id
        );
    }
    if !r.additional.is_empty() {
        for name in sources {
            ensure!(
                changes.functions.iter().any(|f| &f.id == name && f.kind == fa_graph::ChangeKind::Changed),
                "no code change for {name}. Select only the functions changed in this trial"
            );
        }
    }
    Ok(single_source && changes == fa_graph::TreeDiff::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edit_outside_the_selected_function_is_refused_with_the_way_to_test_it() {
        let dir = tempfile::tempdir().unwrap();
        let (base, candidate) = (dir.path().join("base"), dir.path().join("candidate"));
        let source = |find: &str, register: &str| {
            format!("def find(x):\n    return {find}\n\n\ndef register(x):\n    return {register}\n")
        };
        for (tree, text) in [(&base, source("x + 1", "x + 2")), (&candidate, source("x + 3", "x + 4"))] {
            std::fs::create_dir(tree).unwrap();
            std::fs::write(tree.join("visitor.py"), text).unwrap();
        }
        let target = SymbolRef { file: "visitor.py".into(), name: "find".into(), line: 1 };
        let r = Request { op: "verify".into(), base, candidate, ..Default::default() };
        let sources = BTreeSet::from(["visitor.py::find".to_owned()]);
        let refused = check(&r, false, &[(&target, &target)], &sources).unwrap_err().to_string();
        assert!(refused.contains("visitor.py::register"), "{refused}");
        assert!(refused.ends_with("which is not one of the functions whose calls are repeated"), "{refused}");
        // The same edit is inside the scope of a whole-command trial.
        assert!(!check(&r, true, &[(&target, &target)], &sources).unwrap());
    }
}
