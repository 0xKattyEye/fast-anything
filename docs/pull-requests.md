# Pull requests

`fast pr` measures a pull request by rules that you commit in `.github/fast-anything.json`. Rules and commands are read from the base branch, so a pull request cannot relax its own limits.

```json
{
  "schema": 1,
  "workloads": [
    { "id": "main", "run": ["python", "main.py"], "maxIncreasePercent": { "time": 20, "memory": 15 } }
  ]
}
```

```sh
fast pr --base main --head HEAD --dry-run
fast pr --base main --head HEAD
```

`--dry-run` shows what would run. `--markdown` writes the result as Markdown.

```text
  × This pull request makes the project slower or heavier.

                 Before    After      Change     Limit
  Elapsed time   31.6 ms   683.1 ms   +2060.2%   +20.0%   over
  Peak memory    7.2 MiB   6.7 MiB    -6.7%      +15.0%   within
```

It can also name the function where the time comes from.

## The policy file

| Field | Meaning |
|---|---|
| `schema` | Must be `1` |
| `project` | Folder to measure (default `.`) |
| `runs` | 3 to 21 (default 7) |
| `timeout` | Seconds for one run, 1 to 180 (default 45) |
| `build`, `test` | Commands as lists |
| `protect` | Files or folders that decide what is measured (no wildcards) |
| `workloads` | 1 to 8 entries |

Each workload has an `id` and either `run` (a command) or `workload` (a name in `fast.toml`). `maxIncreasePercent` needs `time` and may have `memory`, `cpu`, `gpu` and `vram`. `whenChanged` limits a workload to changes in the listed paths.

A change to the policy, to `fast.toml`, to the packages, to the tests or to a script that a command names is not judged: a person has to review it. Keep the code you want to speed up out of the script you run. A pass also needs a result that can be seen, and tests that ran if you have them.

## GitHub Actions

`fast pr --github` reads the pull request from the Actions event. It works only for a pull request that the owner of a private repository opened from a branch of that repository. The workflow in [.github/workflows](https://github.com/EL4CTEO/fast-anything/blob/master/.github/workflows/fast-anything-pr.yml) shows one setup. It never comments or edits anything.
