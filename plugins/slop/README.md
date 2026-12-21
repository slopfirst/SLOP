# SLOP Plugin

SLOP (Spec, Logic, Observe, Prove) checks Quint safety specs, produces counterexample traces, generates C or Rust firmware logic, replays traces on the host, and guides embedded firmware audits.

## Prerequisites

Requires the `slop` CLI and Quint 0.35.0 on your PATH. The plugin bundles no binaries and no MCP server.

The `slop` CLI comes from https://github.com/slopfirst/SLOP.
Quint 0.35.0 (Node 24+) comes from https://github.com/informalsystems/quint.
Install both yourself before you use the skills. The skills never install anything.

## Install

Add this plugin from your tool's plugin directory.
The repository https://github.com/slopfirst/SLOP lists the manual steps for each tool.

## What is included

- Five skills: `slop-pipeline`, `slop-audit`, `quint-spec`, `safety-questions`, and `hardware-intake`.

## Network

The skills make no network calls and never post or send anything. On its first run, Quint downloads its Rust evaluator to `~/.quint`.

## Honest limits

Evidence, not certification. The check runs against the Quint model, not against the firmware binary. Replay covers only the traces you choose. The C and Rust generators are not verified. The skills never flash a board.
