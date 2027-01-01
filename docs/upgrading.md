# Upgrading from 4.5.0

4.5.1 finds and explains slow code and checks your edit. It no longer edits code itself, ports it to other languages or measures file sizes.

## Before you upgrade

If you used `apply` with 4.5.0 and may want to take that change back, run `fast undo` **with 4.5.0 first**. 4.5.1 has no `undo`. Changes that are applied stay in your files, so your version control keeps working as usual.

Then update with `npm i -g @el4cteo/fast-anything`. Run `fast mcp --config json` again and replace the old settings in your agent.

## Commands

| 4.5.0 | 4.5.1 |
|---|---|
| `scan`, `inspect` | `find` |
| `context`, `status` | `explain` |
| `resources` | `find --resources` |
| `leaks` | `find --leaks` |
| `scale` | `find --sizes` |
| `service` | `find --scenario` |
| `noise` | `check --noise` |
| `verify` | `check` |
| `check` (project plan) | `check --plan` |
| `guard` | `compare --base` |
| `investigate` | `compare --find-commit` |
| `studio` | `report --all` |

Old names print the new one.

## Removed, and what to do instead

| Removed | Instead |
|---|---|
| `optimize`, `go`, `prepare`, `apply`, `diff`, `undo`, `plan` | Edit the code yourself or with your agent, then `check`. Use Git to see and undo changes |
| Ports to other languages | When `find` suggests it may help, decide yourself. Your agent asks you first |
| `size` | Use your build tool's size report |
| `demo` | Try the folders in [examples](../examples) |

## Agents and files

- MCP has four tools: `fast_find`, `fast_explain`, `fast_compare`, `fast_check`. Older tools such as `fast_diagnose`, `fast_optimize` or `fast_apply` are gone.
- The five skills are now one, `fast-anything`.
- In `fast-checks.json`, remove checks of kind `size`.
- `.github/fast-anything.json` stays valid. Its `suggest` list is ignored.
- Run `find` again before `check`. Do not rely on sessions saved by 4.5.0.
