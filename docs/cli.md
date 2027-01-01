# Command line

`fast` alone opens a menu: find what is slow, explain a problem, check my edit, see what got slower, and more.

Write the command you want to measure after `--`. In PowerShell write `"--"` with quotes. No shell is used, so pipes and `&&` do not work there. `fast COMMAND --help` lists the options.

```sh
fast find -- python main.py
fast explain 1
fast check
```

## Commands

| Command | What it does |
|---|---|
| `fast find -- COMMAND` | Run a command in a private copy and list what makes it slow |
| `fast explain [NUMBER or PATH::FUNCTION]` | Explain one problem. Runs nothing |
| `fast compare` | See what got slower between runs or versions, and find the commit |
| `fast check` | After your edit: is it faster, and is the result still right? |
| `fast report` | Write a page to read offline or share (HTML and Markdown) |
| `fast history` | List the saved runs of this project |
| `fast init -- COMMAND` | Save the command in `fast.toml` |
| `fast languages [NAME]` | Show what `find` can say for each language |
| `fast doctor` | Check which programs are installed |
| `fast mcp --config json` | Print the settings for an AI agent. `fast mcp` alone runs the server |
| `fast pr --base REV --head REV` | Measure a pull request |

Every command accepts `--cwd PATH` (the project folder), `--details` (show everything measured) and `--json`.

## Choosing what to run

`find`, `compare`, `check` and `init` accept a command after `--`, or:

| Option | Meaning |
|---|---|
| `--script NAME` | Run a script of `package.json` |
| `--workspace PATH` | The package or folder that holds the script |
| `--workload NAME` | Run a command saved in `fast.toml` |
| `--no-infer` | Do not look for a build, type check or test |

`fast find` with no command uses `fast.toml`, or lists what the project can run.

## find

| Option | Meaning |
|---|---|
| `--test JSON`, `--build JSON` | Test and build commands, such as `'["npm","test"]'` |
| `--scenario FILE` | Measure a local HTTP service |
| `--resources` | Also measure memory, CPU, disk and GPU over several runs |
| `--runs N` | Runs to time, 3 to 100 |
| `--memory` | Also find the functions that allocate the most memory |
| `--quick` | Skip counting calls (Python, JavaScript, TypeScript) |
| `--whole` | Time the whole command only |
| `--sizes N,N,N` | 3 to 8 input sizes. Write `{n}` in the command |
| `--leaks` | Check whether memory keeps growing |
| `--focus PATH::NAME` | A function. With leaks: the function to repeat |
| `--inputs FILE` | With leaks: JSON list of argument lists |
| `--resident` | With leaks and a scenario: memory of the server process |
| `--timeout SECONDS` | Most time for one run |
| `--profile-command JSON` | Use your own profiler |

## explain

`--focus PATH::NAME` (or a problem number) and `--session ID` (default: the latest run).

## compare

| Option | Meaning |
|---|---|
| `BEFORE AFTER` | Two saved runs. Without them: the last two of the same command |
| `--force` | Compare runs of different commands anyway |
| `--base REVISION`, `--head REVISION` | Run two versions now. Head defaults to your files |
| `--find-commit` | Search for the commit that slowed it (needs `--base`) |
| `--steps N` | Most versions to measure in the search |
| `--goal WHAT` | `speed` (default), `memory`, `cpu`, `gpu`, `vram` |
| `--max-slowdown PERCENT`, `--max-growth PERCENT` | How much is allowed |

Also `--test`, `--build`, `--scenario`, `--runs` and `--timeout`.

## check

| Option | Meaning |
|---|---|
| `--session ID` | The saved run to compare with (default: the latest) |
| `--goal WHAT` | What has to improve |
| `--gain PERCENT` | Smallest gain that counts |
| `--max-slowdown PERCENT` | Allowed slowdown |
| `--runs N`, `--budget TIME` | Runs to time, and when to stop (`90s`, `10m`) |
| `--max-time`, `--max-memory`, `--max-cpu`, `--max-gpu`, `--max-vram`, `--max-read`, `--max-write` | Limits for every run (`500ms`, `2s`, `512MiB`, `1GB`) |
| `--plan [FILE]`, `--only ID`, `--dry-run`, `--plan-hash SHA256` | Run the checks in `fast-checks.json` |
| `--noise`, `--rounds N` | How small a change can be seen on this computer (8 to 40 rounds) |

## Others

- `fast report [--session ID]`, `fast report --all` (every saved run on one page), `--profile folded` or `--profile speedscope` (export the stacks).
- `fast pr --base REV --head REV [--dry-run] [--markdown]`, or `fast pr --github` inside GitHub Actions.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Done, and nothing failed |
| 1 | Wrong input or it could not run |
| 3 | A check or comparison did not pass, or could not tell |
| 130 | Stopped by you |

Saved runs live in `.fast-anything` in your home folder. Set `FAST_ANYTHING_HOME` to move them, outside the project. `NO_COLOR` turns colors off.
