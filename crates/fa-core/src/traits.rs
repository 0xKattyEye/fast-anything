//! The seams of the system. Each trait is implemented in exactly one layer and used by the layers
//! above it, so a new language or detector is added without touching anything else.

use crate::config::{Cmd, Config, Workload};
use crate::finding::{Finding, PlayKind};
use crate::graph::Graph;
use crate::lang::Language;
use crate::profile::Profile;
use std::path::{Path, PathBuf};

// ------------------------------------------------------------------ languages

/// A process to start.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Launch {
    pub program: String,
    pub args: Vec<String>,
    /// Added to (and overriding) the inherited environment.
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
}

/// What an adapter found out about a project without running it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Detection {
    pub languages: Vec<Language>,
    /// The runtime that would run the project (absolute path) and its version.
    pub runtime: String,
    pub runtime_version: String,
    /// `uv`, `poetry`, `pip`, `npm`, `pnpm`, `yarn`, `bun`.
    pub package_manager: Option<String>,
    /// `django`, `fastapi`, `flask`, `express`, `next`, `nestjs`, ...
    pub frameworks: Vec<String>,
    /// Folders that hold the project's importable code, relative to the root (`src`, `.`).
    pub source_roots: Vec<String>,
    /// Suggestions for `fast.toml`, each only when the adapter is confident.
    pub workloads: Vec<Workload>,
    pub test: Option<Cmd>,
    pub lint: Option<Cmd>,
    pub typecheck: Option<Cmd>,
    pub build: Option<Cmd>,
    /// Untracked folders an isolated copy needs linked in (`.venv`, `node_modules`).
    pub links: Vec<String>,
    /// Globs that are never project code (`**/migrations/**`, `dist/**`).
    pub exclude: Vec<String>,
    /// Plain-language remarks for `init` and `doctor`.
    pub notes: Vec<String>,
}

/// How a Rust port is added to a project of this language, the ordinary way: a normal crate in the
/// repository, built by the project's own tooling, loaded with a fallback to the original.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NativeRecipe {
    /// Where the one native crate of the project lives, relative to the root (`native`).
    pub crate_dir: String,
    /// The binding technology in a few words: "PyO3 (abi3) extension module".
    pub binding: String,
    /// Commands that build it in a tree and put the artifact where the loader looks.
    pub build: Vec<Cmd>,
    /// Starter files for a project that has no native crate yet, as `(path, content)`.
    pub scaffold: Vec<(String, String)>,
    /// The rules an agent must follow: how the function keeps its name and signature, how the
    /// loader falls back, how `FAST_ANYTHING_DISABLE` is honoured, how to pass big data cheaply.
    pub rules: Vec<String>,
}

/// One language runtime. Adapters know how to get code of theirs watched and called; they hold no
/// state and never decide what is slow.
pub trait LanguageAdapter: Send + Sync {
    /// `python`, `node`: also the folder name under `.fast/rt/`.
    fn name(&self) -> &'static str;

    fn languages(&self) -> &'static [Language];

    /// Look at the files under `root`. `None` when the project has no code of this language.
    fn detect(&self, root: &Path) -> anyhow::Result<Option<Detection>>;

    /// Write the probe and the harness into `rt_dir`. Cheap when they are already current.
    fn install_runtime(&self, rt_dir: &Path) -> anyhow::Result<()>;

    /// The environment that makes every process of this language started with it load the probe
    /// and read `spec_file` (a [`crate::protocol::ProbeSpec`]). It must combine with what the
    /// user's environment already sets (`PYTHONPATH`, `NODE_OPTIONS`), not replace it.
    fn probe_env(&self, rt_dir: &Path, spec_file: &Path) -> anyhow::Result<Vec<(String, String)>>;

    /// The environment that makes code in `tree` win over an installed copy of the same project
    /// (an editable install pointing at the main checkout, a workspace link).
    fn tree_env(&self, tree: &Path, detection: &Detection) -> Vec<(String, String)>;

    /// How to start the harness for the code in `tree`.
    fn harness(&self, rt_dir: &Path, tree: &Path, detection: &Detection) -> anyhow::Result<Launch>;

    /// What an agent must know about this language's semantics when applying `play`: the pitfalls
    /// that make a "same" rewrite differ (integer width, string units, dict ordering, ...).
    fn brief_notes(&self, play: PlayKind) -> Vec<String>;

    /// How Rust is added to a project of this language, if the adapter supports it.
    fn native_recipe(&self, root: &Path, detection: &Detection) -> Option<NativeRecipe>;
}

// ------------------------------------------------------------------ detectors

/// Everything a detector may look at.
#[derive(Debug, Clone, Copy)]
pub struct DetectInput<'a> {
    pub profile: &'a Profile,
    pub graph: &'a Graph,
    pub config: &'a Config,
}

/// One kind of slowness. A detector reports a finding only when the measurement shows the place
/// costs real time; the source alone is never enough.
pub trait Detector: Send + Sync {
    /// Kebab-case, stable: the first half of every finding id it produces.
    fn id(&self) -> &'static str;

    fn detect(&self, input: &DetectInput<'_>) -> Vec<Finding>;
}

// ------------------------------------------------------------------ source

/// A piece of the project's source, quoted as evidence.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Excerpt {
    pub file: String,
    pub line: u32,
    pub end_line: u32,
    pub language: Option<Language>,
    pub text: String,
}
