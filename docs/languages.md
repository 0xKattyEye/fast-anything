# Languages

What `find` can say depends on the language. `fast languages` shows this on your computer, and whether each program is installed. `fast languages go` shows one.

## Complete: function, line, cause and waits

Python, JavaScript and TypeScript (Node.js). `check` can also repeat single function calls on both versions, see [check](check.md#repeated-calls).

## Functions: the time of each function

| Language | Needs |
|---|---|
| Ruby, PHP | the interpreter |
| Java | a JDK with Flight Recorder (`jfr`) |
| Kotlin | a Gradle application and a JDK with `jfr`. Android is not covered |
| Go | `go` |
| Rust | `rustc`, `cargo` |
| C, C++ | `clang`, `gcc` or `cl` |
| CUDA | `nvcc` and a compatible GPU. Times the host functions only |
| Swift | a SwiftPM program or a supported Xcode scheme |
| C# | `dotnet run` with an SDK project. The first run fetches two packages from NuGet |
| R | `Rscript` |
| PowerShell | `pwsh` or `powershell` |
| Lua | a Lua 5.3 or later script run directly |
| Scala | a JDK with `jfr` |
| Dart | a script on the Dart VM whose `main` returns |
| Shell | Bash 5 or later |
| Blood | a Blood package with Clang 16 or later |

## Command: the whole command only

Zig, Luau, Julia, Elixir, Erlang, Haskell, OCaml, Clojure, F#, Visual Basic, Perl, Batch, Fortran, Nim, Groovy, Crystal, Objective-C, D, Odin, Pascal, GDScript, Solidity, SQL, CSS, Vue, Svelte, Assembly, WebAssembly, JVM, COBOL, Racket, Scheme, Lisp, Haxe, V, Tcl, Gleam, Elm, VHDL, Verilog and Mojo.

For Vue and Svelte, the JavaScript generated from the components is timed. Any other program can be measured as a command too.

## Compiled programs

Build before you measure, or let Fast Anything do it. A `cargo run` or `go run` command is understood. For other compilers set `build` under `[checks]` in [fast.toml](configuration.md), so an edit to the sources reaches the program. If a program was already built before it was measured, `check` asks you to set this.
