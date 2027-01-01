# Compare

## Saved runs

```sh
fast compare
```

Compares the last two `find` runs of the same command, function by function, without running anything. It reads only saved samples, so treat it as a hint.

```text
  × Slower: 37.5 ms → 678.5 ms (+1710.8%)

  Function           Before   After      Change
  store.py::unique   –        650.6 ms   +650.6 ms
```

`fast compare BEFORE AFTER` picks runs from `fast history`. `--force` compares runs of different commands.

## Two versions

```sh
fast compare --base main -- python main.py
```

Runs both versions now, in private copies, in turns. It checks that they give the same output. `--head` names the later version (default: your files). The default allowed slowdown is 5% (`--max-slowdown`); use `--goal` and `--max-growth` for memory, CPU or GPU.

```text
  × Worse: Elapsed time +2103.9%.

                 Before    After      Change     Limit
  Elapsed time   32.1 ms   708.3 ms   +2103.9%   +5.0%   over
```

Both versions must ask for the same packages, because only one set is installed.

## Find the commit

```sh
fast compare --find-commit --base v1 -- python main.py
```

`--base` is a version that was still fast. Fast Anything measures versions in between and names the commit that slowed it. It assumes the slowdown happened only once.

```text
  × Commit e78c317980b4 made it worse: slow
```
