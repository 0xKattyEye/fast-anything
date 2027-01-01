# Check

```sh
fast check
```

`check` compares your files as they are now with the copy that `find` measured. So run `find` first, then edit.

The answer has two parts. **Faster?** yes, not faster, slower or "I cannot tell". **Still right?** same, changed or unknown.

## How an edit is judged

1. **Private copies.** The original and your version are each placed in their own temporary copy. Your files are not touched.
2. **Tests.** A test command, from `fast.toml` or found in the project, has to pass. A build or type check too, when there is one.
3. **Same result.** What the command prints, and the files and state named in `fast.toml`, must be equal.
4. **Timing in turns.** The original, your version and the original again are timed one after another. The second original shows how much the computer itself varies. A gain counts only if it is clearly above that noise and at least 3% (`--gain`).

Times are compared only after both versions gave the same result. It uses 7 rounds by default, fewer when the answer is already clear and more when it is close (`--runs`, `--budget`).

A warning says when you edited the file that decides how much work is measured, such as a benchmark. Less work can look like a faster program.

## Repeated calls

For Python, JavaScript and TypeScript, when your edit changes only functions that `find` saw being called, `check` can also repeat single calls:

- the calls of the original run are recorded and replayed on both versions, forward and backward;
- extra inputs are generated from them;
- return values and changed arguments must match;
- small errors are planted on purpose in your function, and the answer says how many the calls caught. If not all were caught, the calls could miss a small change of the result.

When single calls say too little, the whole command is compared, and the answer says so. A pass shows agreement on what was observed, not on every possible input.

## Limits

```sh
fast check --max-time 2s --max-memory 512MiB -- python main.py
```

With a command and limits, `check` runs it several times. Every run must stay under each limit. A limit that cannot be read is never a pass.

## Check plan

Keep checks in `fast-checks.json` and run `fast check --plan`. Try it first with `--dry-run`, which runs nothing.

```json
{
  "schema": 1,
  "checks": [
    { "id": "limits", "kind": "resources", "argv": ["python", "report.py"], "maxTime": "2s", "maxMemory": "512MiB" },
    { "id": "since-last-commit", "kind": "guard", "argv": ["python", "report.py"], "base": "HEAD~1" }
  ]
}
```

| Kind | What it does | Own fields |
|---|---|---|
| `resources` | Command under limits (at least one) | `maxTime`, `maxMemory`, `maxCpu`, `maxGpu`, `maxVram`, `maxRead`, `maxWrite` |
| `leaks` | Memory must not keep growing | `focus`, `inputs`, `scenario`, `resident`, `timeout` |
| `guard` | Not slower than an earlier version | `test`, `build`, `base` (default `HEAD`), `head`, `goal`, `slowdown`, `growth`, `timeout` |

`resources` and `guard` name one of `argv`, `script`, `workload` or `scenario`. In this file `slowdown` and `growth` are fractions: `0.05` is 5%. A file holds 1 to 64 checks. `--only ID` runs one. `--plan-hash` refuses to run if the file changed since you read it.

## Noise

```sh
fast check --noise -- python report.py
```

This times the unchanged command many times and says the smallest gain that could be proven on this computer. If a check keeps saying "I cannot tell", close other programs, give the command more work or use more `--runs`.
