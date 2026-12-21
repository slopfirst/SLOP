# SLOP Plugin

SLOP (Spec, Logic, Observe, Prove) checks Quint safety specs, produces counterexample traces, generates C or Rust firmware logic, replays traces on the host, and guides embedded firmware audits.

## Prerequisites

You must install the `slop` CLI and Quint first. The plugin invokes `slop mcp` on your local `PATH` and does not bundle binaries.

1. Install the `slop` CLI (Rust 1.94+):

   ```sh
   cargo install --git https://github.com/slopfirst/SLOP slop
   ```

2. Install Quint 0.35.0 (Node 24+):

   ```sh
   npm install -g @informalsystems/quint@0.35.0
   ```

## Install

Claude Code (2.1.275 or later):

```
/plugin install slop --marketplace slopfirst/SLOP
```

Or from the CLI:

```sh
claude plugin marketplace add slopfirst/SLOP
claude plugin install slop@slop
```

Antigravity:

```sh
agy plugin install https://github.com/slopfirst/SLOP/tree/main/plugins/slop
```

## What is included

- MCP server (`slop mcp`) exposing `check`, `trace`, `generate`, `generate_check`, `build`, `replay_host`, `report_sign`, `report_verify`, and `ask_user`. `devices` and `larp` are stubs because `slop mcp` opens no serial port.
- Five skills: `slop-pipeline`, `slop-audit`, `quint-spec`, `safety-questions`, and `hardware-intake`.

## Network

`slop mcp` makes no network calls. On its first run, Quint downloads its Rust evaluator to `~/.quint`.

## Honest limits

Evidence, not certification. The check runs against the Quint model, not against the firmware binary. Replay covers only the traces you choose. The C and Rust generators are not verified. `slop mcp` opens no serial port and never flashes a board.
