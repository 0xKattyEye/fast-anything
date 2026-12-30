<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/wordmark-gap-on-light.svg">
    <img src="docs/assets/wordmark-gap.svg" alt="Fast Anything" width="460">
  </picture>
</p>

<p align="center">
  <a href="https://www.npmjs.com/package/@el4cteo/fast-anything"><img src="https://img.shields.io/npm/v/@el4cteo/fast-anything?color=f74c00&label=npm" alt="npm"></a>
  <a href="https://crates.io/crates/fast-anything"><img src="https://img.shields.io/crates/v/fast-anything?color=f74c00" alt="crates.io"></a>
  <a href="https://github.com/EL4CTEO/fast-anything/stargazers"><img src="https://img.shields.io/github/stars/EL4CTEO/fast-anything?color=f74c00" alt="GitHub stars"></a>
  <a href="#license"><img src="https://img.shields.io/badge/license-MIT%20%7C%20Apache--2.0-555" alt="MIT or Apache-2.0"></a>
</p>

<br>

<p align="center">Sponsored by</p>

<p align="center">
  <a href="https://neon.com">
    <picture>
      <source media="(prefers-color-scheme: light)" srcset="docs/assets/neon-light.svg">
      <img src="docs/assets/neon-dark.svg" alt="Neon" width="150">
    </picture>
  </a>
</p>

<p align="center">
  <a href="#get-started">Get started</a> · <a href="docs/cli.md">CLI</a> · <a href="docs/agents.md">MCP &amp; skills</a> · <a href="docs/languages.md">Languages</a>
</p>

# Fast Anything 4.5

**Fast Anything is an open-source profiler and code optimizer for developers and AI coding agents.**

Give it a command you already run. It finds bottlenecks and tests changes in a copy of your project. It can try built-in optimizations or verify a patch you or your agent wrote. You see the diff, how much time and memory each version used, and whether the outputs matched.

Run it in your terminal or connect your coding agent. Fast Anything includes **[15 MCP tools](docs/agents.md#tool-map)** and **[5 skills](docs/agents.md#included-skills)** that guide agents through profiling, optimization and verification. You decide which changes to apply.

<!-- cli45 -->
<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: reduce)" srcset="docs/assets/terminal-v4.5.png">
    <img src="docs/assets/terminal-v4.5.gif" width="960" alt="Fast Anything 4.5 runs Make it faster, compares three changes and asks before applying the winning patch">
  </picture>
</p>

Recorded in the 4.5 terminal menu with waiting time shortened. To try it from a built checkout, run `node dist/cli.js --cwd examples/ts-invoices` and choose **Make it faster**. Results vary by machine.

## Get started

Once 4.5.0 is published, use Node.js 24.14 or newer, npm and Git. The native worker and profiler are distributed separately for each supported platform.

```sh
npm install --global @el4cteo/fast-anything@4.5.0
fast --version
fast inspect --cwd ../my-app
```

To try 4.5.0 before publication, build from source with Rust 1.101+ and a native linker. [Windows setup](docs/windows.md) · [Upgrading from 4.0.1](docs/migrating-from-v4.md)

```sh
npm ci
npm run build
node dist/cli.js --version
```

The version should be `4.5.0`. Run `node dist/cli.js` to open the menu.

> [!IMPORTANT]
> Workloads and checks run with your permissions. Use trusted code and disposable data. A private copy can still reach external services. [Read the safety guide](docs/safety.md).

### Profile a project

Use a project that has an npm script called `bench`. Configure the project's build before scanning if your command runs compiled output.

```sh
fast scan --cwd ../my-app --script bench
fast context --cwd ../my-app
```

Look at the measured process and any gaps in coverage. If a wrapper waits on another executable, investigate that child before editing the wrapper. [Search for a change or verify your own edit](docs/search.md).

### Try a built-in edit from source

```sh
node dist/cli.js optimize --cwd examples/ts-invoices --native --confirm --runs 13 --budget 3m
node dist/cli.js diff --cwd examples/ts-invoices
node dist/cli.js report --cwd examples/ts-invoices
```

A trial can also end with no winner. Confirmation uses new copies and a fresh run order. It may reuse inputs, so test the chosen change on independent cases before shipping.

## What’s new in 4.5

- Ask `fast_diagnose` for the first useful finding, its limitations and a next step. Review estimated verification costs before spending the rest of the session.
- Use [scale](docs/scale.md) to track costs as inputs grow, [compare](docs/compare.md) to review saved scans and [noise](docs/noise.md) to estimate timing variation.
- [Test several files together](docs/search.md#work-on-several-source-files-with-one-command) with `--whole`. [Confirm a selected patch](docs/search.md#confirm-one-patch-after-selection) before applying it.

## Use with a coding agent

```sh
fast mcp --config json --cwd ../my-app
```

Start with `fast_inspect` and `{"compact":true}`. Request full results for raw samples.

[Agent setup](docs/agents.md) · [Start](skills/fast-anything/SKILL.md) · [Profile](skills/fast-profile/SKILL.md) · [Optimize](skills/fast-optimize/SKILL.md) · [Resources](skills/fast-resources/SKILL.md) · [Verify](skills/fast-verify/SKILL.md)

## Documentation

- [Upgrade guide](docs/migrating-from-v4.md) · [CLI reference](docs/cli.md) · [Supported languages](docs/languages.md) · [Call replay](docs/call-replay.md)
- [Memory leaks](docs/leaks-node.md) · [Build size](docs/size.md) · [Resource limits](docs/limits.md) · [Local services](docs/services.md)
- [Project checks](docs/checks.md) · [Pull requests](docs/pull-requests.md) · [Regression testing](docs/regressions.md) · [Testing and packaging](docs/testing.md)
- [Changelog](CHANGELOG.md)

## Community

[Contributors](CONTRIBUTORS.md) · [Report an issue](https://github.com/EL4CTEO/fast-anything/issues)

## Star history

<a href="https://www.star-history.com/#EL4CTEO/fast-anything&amp;Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=EL4CTEO/fast-anything&amp;type=Date&amp;theme=dark">
    <img alt="GitHub star history for Fast Anything" src="https://api.star-history.com/svg?repos=EL4CTEO/fast-anything&amp;type=Date" width="100%">
  </picture>
</a>

## Sponsors

[Neon](https://neon.com) sponsors Fast Anything through its open source program.

Fast Anything is free and open source. If it saves you time, [sponsoring](https://github.com/sponsors/EL4CTEO) keeps it maintained.

## License

Choose either [Apache 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT).
