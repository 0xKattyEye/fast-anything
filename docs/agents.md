# AI agents

## MCP

Install with `npm i -g @el4cteo/fast-anything`, then run this in your project folder:

```sh
fast mcp --config json
```

It prints the exact program path and project folder. Paste it into your agent's settings. Use `--config toml` for TOML clients. The shape is:

```json
{
  "mcpServers": {
    "fast-anything": {
      "command": "/path/to/fast",
      "args": ["mcp", "--cwd", "/path/to/project"]
    }
  }
}
```

| Tool | Same as | Runs your code |
|---|---|---|
| `fast_find` | [`fast find`](find.md) | yes |
| `fast_explain` | `fast explain` | no |
| `fast_compare` | [`fast compare`](compare.md) | only with `base` |
| `fast_check` | [`fast check`](check.md) | yes, except with `plan` and `dryRun` |

The arguments are the command-line options in camel case, such as `argv`, `maxMemory`, `findCommit` or `dryRun`. `argv`, `test` and `build` are lists of strings. Percentages are fractions (`0.05` is 5%). `budget` is a number of seconds.

Answers are JSON with an `outcome`, a `summary` and the findings. Long calls send progress messages and can be cancelled.

An agent can run commands through these tools with your permissions. Point it only at projects you trust. See [safety](safety.md).

## Skill and plugins

[skills/fast-anything](../skills/fast-anything/SKILL.md) teaches an agent the loop: find, explain, edit, check. The repository also has plugin files for Claude Code and Codex.

The tools never edit code. When an answer contains `port`, the agent should ask you the question before doing anything about another language.
