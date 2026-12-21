# SLOP Plugin

SLOP (Spec, Logic, Observe, Prove) checks Quint safety specs, produces counterexample traces, generates C or Rust firmware logic, replays traces on the host, and guides embedded firmware audits.

## Prerequisites

You must install the `slop` CLI and Quint first. The skills call the `slop` CLI on your local `PATH`. The plugin bundles no binaries and no MCP server.

1. Install the `slop` CLI. Follow the steps in [the install guide](https://github.com/slopfirst/SLOP/blob/main/docs/claude-code-plugin.md#1-install-prerequisites).

2. Install Quint 0.35.0 (Node 24+):

   ```sh
   npm install -g @informalsystems/quint@0.35.0
   ```

## Install

Claude Code (2.1.275 or later):

```
/plugin install slopfirst --marketplace slopfirst/SLOP
```

Or from the CLI:

```sh
claude plugin marketplace add slopfirst/SLOP
claude plugin install slopfirst@slop
```

Antigravity:

```sh
agy plugin install https://github.com/slopfirst/SLOP/tree/main/plugins/slop
```

## What is included

- Five skills: `slop-pipeline`, `slop-audit`, `quint-spec`, `safety-questions`, and `hardware-intake`.

## Network

The skills make no network calls. On its first run, Quint downloads its Rust evaluator to `~/.quint`.

## Honest limits

Evidence, not certification. The check runs against the Quint model, not against the firmware binary. Replay covers only the traces you choose. The C and Rust generators are not verified. The skills never flash a board.
