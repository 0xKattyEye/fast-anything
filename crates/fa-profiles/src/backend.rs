//! What the language backends share: telling which one a command needs, and the marked blocks
//! appended to source files for one run.

use crate::hotspot::Hotspot;
use crate::measurement::Ctx;
use crate::{cfamily, csharp, golang, java, kotlin, node, php, powershell, python, r, ruby, swift};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    #[default]
    Python,
    Node,
    Ruby,
    Java,
    Go,
    Php,
    C,
    Cpp,
    Cuda,
    Swift,
    #[serde(rename = "csharp")]
    CSharp,
    R,
    Kotlin,
    #[serde(rename = "powershell")]
    PowerShell,
}

/// What a thread of the program did at a line while it did not compute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WaitKind {
    Sleep,
    Lock,
    Read,
    Write,
    Net,
    Query,
    Process,
    /// Another thread or task of the program, whose own work is told where it is done.
    Join,
}

/// Waiting that was measured at a line of the project: the innermost one on the stack.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Wait {
    pub kind: WaitKind,
    pub file: String,
    /// The function, named as its row is.
    pub name: String,
    pub line: u32,
    /// Seconds of the run during which some thread waited here. Threads that wait together count once.
    pub seconds: f64,
    /// How many times, when it was counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
    /// How many different files, addresses, queries or programs were asked for, when that was seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distinct: Option<u64>,
    /// The program that was started, without its arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub what: Option<String>,
}

#[derive(Deserialize)]
pub struct Profile {
    pub wall: f64,
    pub functions: Vec<Hotspot>,
    /// What the scan should tell the user besides the ranking.
    #[serde(default)]
    pub notes: Vec<String>,
    /// Which function called which, where the profiler reads whole stacks.
    #[serde(skip)]
    pub called: Option<crate::called::Called>,
    #[serde(default)]
    pub waits: Vec<Wait>,
}

/// Launchers that can't be unwrapped the way uv run or poetry run are (see python::unwrap_env_runner).
fn wrapper_hint(program: &str) -> Option<&'static str> {
    Some(match crate::util::program_stem(program).as_str() {
        "tsx" | "ts-node" | "npx" => {
            "Node.js 22.6+ runs TypeScript itself, and fast-anything needs node to start the app:\n    fast scan -- node app.ts"
        }
        "bundle" => {
            "bundle exec sets up gems for its own process only. Scan with ruby directly, and if the app needs Bundler, put  require \"bundler/setup\"  at the top of its script:\n    fast scan -- ruby app.rb"
        }
        _ => return None,
    })
}

impl Lang {
    pub fn detect(program: &str) -> Result<Lang> {
        if python::is_python(program) {
            Ok(Lang::Python)
        } else if node::is_node(program) {
            Ok(Lang::Node)
        } else if ruby::is_ruby(program) {
            Ok(Lang::Ruby)
        } else if java::is_java(program) {
            Ok(Lang::Java)
        } else if golang::is_go(program) {
            Ok(Lang::Go)
        } else if php::is_php(program) {
            Ok(Lang::Php)
        } else if csharp::is_csharp(program) {
            Ok(Lang::CSharp)
        } else if r::is_r(program) {
            Ok(Lang::R)
        } else if powershell::is_powershell(program) {
            Ok(Lang::PowerShell)
        } else if swift::is_swift(program) {
            Ok(Lang::Swift)
        } else if let Some(lang) = cfamily::detect(program) {
            Ok(lang)
        } else if let Some(hint) = wrapper_hint(program) {
            bail!("{hint}")
        } else {
            bail!(
                "fast-anything speaks Python, Node.js (JavaScript/TypeScript), Ruby, Java, Go, PHP, C, C++, C#, R, PowerShell, Swift and CUDA host code (see  fast languages). Start the command with one of them:\n    fast scan -- python app.py\n    fast scan -- node app.js  (or bun app.ts, deno run -A app.ts)\n    fast scan -- ruby app.rb\n    fast scan -- java App.java\n    fast scan -- go run .\n    fast scan -- php app.php\n    fast scan -- clang -O2 main.c  (or gcc, g++, clang++, icpx)\n    fast scan -- dotnet run -c Release\n    fast scan -- Rscript app.R\n    fast scan -- pwsh app.ps1\n    fast scan -- swift run -c release PRODUCT\n    fast scan -- nvcc -O2 -std=c++17 app.cu"
            )
        }
    }

    /// Stack samplers leave Hotspot.ncalls at its default, even for a
    /// function observed on the stack. A call counter can measure zero.
    pub fn counts_calls(self) -> bool {
        match self {
            Lang::Node | Lang::Go | Lang::CSharp | Lang::Java | Lang::Kotlin | Lang::R => false,
            Lang::Python
            | Lang::Ruby
            | Lang::Php
            | Lang::C
            | Lang::Cpp
            | Lang::Cuda
            | Lang::Swift
            | Lang::PowerShell => true,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Lang::Python => "Python",
            Lang::Node => "JavaScript",
            Lang::Ruby => "Ruby",
            Lang::Java => "Java",
            Lang::Go => "Go",
            Lang::Php => "PHP",
            Lang::C => "C",
            Lang::Cpp => "C++",
            Lang::Cuda => "CUDA",
            Lang::Swift => "Swift",
            Lang::CSharp => "C#",
            Lang::R => "R",
            Lang::Kotlin => "Kotlin",
            Lang::PowerShell => "PowerShell",
        }
    }

    pub fn resolve(self, program: &str, args: &[String], root: &Path) -> Result<String> {
        match self {
            Lang::Python => python::resolve(program, args, root),
            Lang::Node => node::resolve(program, root),
            Lang::Ruby => ruby::resolve(program, root),
            Lang::Java => java::resolve(program, root),
            Lang::Go => golang::resolve(program, root),
            Lang::Php => php::resolve(program, root),
            Lang::C | Lang::Cpp | Lang::Cuda => cfamily::resolve(program, root),
            Lang::Swift => swift::resolve(program, args, root),
            Lang::CSharp => csharp::resolve(program, root),
            Lang::R => r::resolve(program, root),
            Lang::Kotlin => java::resolve(program, root),
            Lang::PowerShell => powershell::resolve(program, root),
        }
    }

    /// Whether `scan --duration` can stop this language's apps.
    pub fn stops_after_duration(self) -> bool {
        // R: scan interrupts it with SIGINT, which Windows doesn't have
        matches!(
            self,
            Lang::Python
                | Lang::Node
                | Lang::Go
                | Lang::Java
                | Lang::Kotlin
                | Lang::Ruby
                | Lang::Php
                | Lang::C
                | Lang::Cpp
                | Lang::CSharp
                | Lang::PowerShell
                | Lang::Swift
        ) || (self == Lang::R && cfg!(unix))
    }

    /// Whether  scan --keep-failed  can rank a run that exited non-zero.
    pub fn supports_keep_failed(self) -> bool {
        self == Lang::Python
    }

    /// `duration` (see stops_after_duration): stop the app after that many seconds.
    /// `keep_failed` (Python only, see supports_keep_failed): keep the profile of a run that failed.
    pub fn profile(
        self,
        ctx: &Ctx,
        exe: &str,
        args: &[String],
        duration: Option<f64>,
        keep_failed: bool,
    ) -> Result<Profile> {
        match self {
            Lang::Python => python::profile(ctx, exe, args, duration, keep_failed),
            Lang::Node => node::profile(ctx, exe, args, duration),
            Lang::Ruby => ruby::profile(ctx, exe, args, duration),
            Lang::Java => java::profile(ctx, exe, args, duration),
            Lang::Go => golang::profile(ctx, exe, args, duration),
            Lang::Php => php::profile(ctx, exe, args, duration),
            Lang::C | Lang::Cpp | Lang::Cuda => cfamily::profile(ctx, exe, args, self, duration),
            Lang::Swift => swift::profile(ctx, exe, args, duration),
            Lang::CSharp => csharp::profile(ctx, exe, args, duration),
            Lang::R => r::profile(ctx, exe, args, duration),
            Lang::Kotlin => kotlin::profile(ctx, exe, args, duration),
            Lang::PowerShell => powershell::profile(ctx, exe, args, duration),
        }
    }
}

// ------------------------------------------------------------------ held-out calls

// ------------------------------------------------------------------ marked blocks

pub fn markers(comment: &str, id: &str) -> (String, String) {
    (format!("{comment} >>> fast-anything: {id} >>>"), format!("{comment} <<< fast-anything: {id} <<<"))
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn launchers_get_a_hint() {
        assert!(Lang::detect("npx").unwrap_err().to_string().contains("node app.ts"));
        assert!(Lang::detect("tsx").unwrap_err().to_string().contains("node app.ts"));
        assert!(Lang::detect("bundle").unwrap_err().to_string().contains("bundler/setup"));
        assert!(Lang::detect("cobol").unwrap_err().to_string().starts_with("fast-anything speaks"));
    }
}
