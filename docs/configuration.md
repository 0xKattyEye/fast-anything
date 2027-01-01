# Configuration

All files are optional.

## fast.toml

`fast init -- python main.py` writes one in the project folder.

```toml
[[workload]]
name = "report"
run = ["python", "-m", "shop", "report"]

[checks]
build = ["rustc", "-O", "main.rs", "-o", "app"]
test = ["python", "-m", "unittest", "-q"]

[proof]
runs = 7
min_gain = "3%"
```

Run a saved command with `fast find --workload report`.

| Section | Keys |
|---|---|
| `[[workload]]` | `name`, `run`, `cwd`, `env`, `timeout`, `warmup`, `outputs` (files that must be equal), `state` (commands that print the state left behind), `reset` (commands that restore it before each run), `ignore_lines` (patterns of output lines to skip, such as timers), `stdout = "ignore"`, `allow_failure` |
| `[checks]` | `build`, `typecheck`, `lint`, `test` |
| `[proof]` | `runs`, `max_runs`, `min_gain`, `max_memory_growth`, `fuzz`, `planted_bugs` |
| `[project]` | `languages`, `include`, `exclude` |

An unknown key is an error, so a typo cannot hide. Ignore as few lines as possible: everything else must match exactly.

## fast-service.json

A local HTTP service and the requests to send it.

```json
{
  "start": ["node", "server.mjs"],
  "ready": "/health",
  "warmup": 2,
  "iterations": 12,
  "concurrency": 1,
  "requests": [
    { "name": "orders", "path": "/v1/orders", "expect": { "status": 200 } }
  ]
}
```

Requests may set `method`, `headers` and `text` or `json`. `expect` may set `status`, `headers`, `text`, `json` or `sha256`. Optional limits: `readyTimeoutMs`, `requestTimeoutMs`, `timeoutMs`, `maxResponseBytes`. At most 32 requests, and 16 at a time. See [the example](../examples/service/fast-service.json).

## Other files

- [`fast-checks.json`](check.md#check-plan): checks to run with `fast check --plan`.
- [`fast-leaks.json`](find.md#memory-leaks): the function for the leak check.
- [`.github/fast-anything.json`](pull-requests.md): rules for pull requests.
