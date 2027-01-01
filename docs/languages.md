# Languages

What `find` can say depends on the language. `fast languages` shows this on your computer, and whether each program is installed. `fast languages go` shows one.

## Complete: function, line, cause and waits

| Language | Needs | Limits |
|---|---|---|
| Python | the interpreter | |
| JavaScript, TypeScript | Node.js | |
| Go | `go` | |
| Rust | `rustc`, `cargo` | Waits are measured on Windows. On Linux and macOS they are read from the source |
| C# | `dotnet run` with an SDK project | The first run fetches two packages from NuGet |
| PowerShell | `pwsh` or `powershell` | Blocks of `ForEach-Object -Parallel` are timed as a whole |
| Shell | Bash 5 or later | Scripts for zsh and fish are not read |

A language is complete when `find` names the right function, line and cause in programs that compute, pause, wait for a lock, read a file again and start another program.

Python, JavaScript and TypeScript do two things more. `find` counts calls with the same data, and `check` can repeat single function calls on both versions, see [check](check.md#repeated-calls).

In Go, Rust and C# a file that is read in a loop may be told as "I/O inside a loop", without saying that it is the same file each time.

## Functions: the time of each function

| Language | Needs |
|---|---|
| Ruby, PHP | the interpreter |
| Java | a JDK with Flight Recorder (`jfr`) |
| Kotlin | a Gradle application and a JDK with `jfr`. Android is not covered |
| C, C++ | `clang`, `gcc` or `cl`. On Windows with `cl` also the line, the cause and the waits |
| CUDA | `nvcc` and a compatible GPU. Times the host functions only |
| Swift | a SwiftPM program or a supported Xcode scheme |
| R | `Rscript` |
| Lua | a Lua 5.3 or later script run directly |
| Scala | a JDK with `jfr` |
| Dart | a script on the Dart VM whose `main` returns |
| Blood | a Blood package with Clang 16 or later |

## Command: the whole command only

Zig, Luau, Julia, Elixir, Erlang, Haskell, OCaml, Clojure, F#, Visual Basic, Perl, Batch, Fortran, Nim, Groovy, Crystal, Objective-C, D, Odin, Pascal, GDScript, Solidity, SQL, CSS, Vue, Svelte, Assembly, WebAssembly, JVM, COBOL, Racket, Scheme, Lisp, Haxe, V, Tcl, Gleam, Elm, VHDL, Verilog and Mojo.

For Vue and Svelte, the JavaScript generated from the components is timed. Any other program can be measured as a command too.

## Compiled programs

Build before you measure, or let Fast Anything do it. A `cargo run` or `go run` command is understood. For other compilers set `build` under `[checks]` in [fast.toml](configuration.md), so an edit to the sources reaches the program. If a program was already built before it was measured, `check` asks you to set this.
