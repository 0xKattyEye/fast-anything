use super::*;

/// Runs plain git for test setup and checks, with a known identity and no prompts.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "core.quotepath=off"])
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

fn write(dir: &Path, path: &str, text: &str) {
    let file = dir.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

const APP: &str = "def add(a, b):\n    return a + b\n";

/// A repository with one commit, inside a folder whose name has spaces and non-ASCII letters, and
/// a sibling folder for worktrees.
struct Sandbox {
    _dir: tempfile::TempDir,
    root: PathBuf,
    spare: PathBuf,
}

impl Sandbox {
    fn new() -> Sandbox {
        let dir = tempfile::Builder::new().prefix("fa git é 日本 ").tempdir().unwrap();
        let root = dir.path().join("my repo");
        let spare = dir.path().join("work é");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&spare).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        // The machine running the tests may convert line endings on checkout; these tests compare bytes.
        git(&root, &["config", "core.autocrlf", "false"]);
        write(&root, "src/app.py", APP);
        write(&root, "src/naïve é.py", "x = 1\n");
        write(&root, "tests/test_a.py", "def test_a():\n    assert True\n");
        write(&root, "tests/test_b.py", "def test_b():\n    assert True\n");
        write(&root, "fast.toml", "[project]\n");
        write(&root, ".gitignore", "ignored.log\n");
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-q", "-m", "start"]);
        Sandbox { _dir: dir, root, spare }
    }

    /// A worktree on a new branch at HEAD.
    fn worktree(&self, name: &str) -> (Tree, String) {
        let base = git(&self.root, &["rev-parse", "HEAD"]);
        let path = self.spare.join(name);
        git(&self.root, &["worktree", "add", "-q", "--detach", path.to_str().unwrap(), "HEAD"]);
        (Tree::open(&path), base)
    }
}

fn same_folder(a: &Path, b: &Path) -> bool {
    std::fs::canonicalize(a).unwrap() == std::fs::canonicalize(b).unwrap()
}

#[test]
fn the_commit_of_a_checkout_is_told_and_a_repository_without_one_says_so() {
    let sb = Sandbox::new();
    let (tree, base) = sb.worktree("head");
    assert_eq!(tree.head().unwrap(), base);
    let empty = tempfile::tempdir().unwrap();
    git(empty.path(), &["init", "-q", "-b", "main"]);
    let err = Tree::open(empty.path()).head().unwrap_err();
    assert_eq!(Fault::of(&err).unwrap().code, "no-commits");
}

#[test]
fn changed_paths_lists_edits_deletions_and_new_files_but_not_ignored_ones() {
    let sb = Sandbox::new();
    let (tree, base) = sb.worktree("changes");
    let wt = &tree.path;
    assert!(tree.changed_paths(&base).unwrap().is_empty());
    write(wt, "src/app.py", "edited\n");
    std::fs::remove_file(wt.join("tests/test_b.py")).unwrap();
    write(wt, "src/naïve é.py", "x = 2\n");
    write(wt, "new/deeper/file.txt", "new");
    write(wt, "ignored.log", "noise");
    write(wt, "staged.txt", "s");
    git(wt, &["add", "staged.txt"]);
    assert_eq!(
        tree.changed_paths(&base).unwrap(),
        ["new/deeper/file.txt", "src/app.py", "src/naïve é.py", "staged.txt", "tests/test_b.py"]
    );
}

#[test]
fn changed_paths_sees_work_that_was_already_committed() {
    let sb = Sandbox::new();
    let (tree, base) = sb.worktree("committed");
    write(&tree.path, "src/app.py", "edited\n");
    git(&tree.path, &["commit", "-qam", "agent commit"]);
    assert_eq!(tree.changed_paths(&base).unwrap(), ["src/app.py"]);
}

#[test]
fn git_variables_in_our_own_environment_cannot_redirect_us() {
    // A process started from inside a git hook has GIT_DIR set; our commands must ignore it.
    let sb = Sandbox::new();
    let other = tempfile::Builder::new().prefix("fa other é ").tempdir().unwrap();
    git(other.path(), &["init", "-q", "-b", "main"]);
    let run = Runner::new(&sb.root).unwrap();
    let hijacked =
        run.command(&["rev-parse", "--show-toplevel"]).env("GIT_DIR", other.path().join(".git")).run().unwrap();
    assert!(same_folder(Path::new(hijacked.stdout.trim()), &sb.root), "{}", hijacked.stdout);
}
