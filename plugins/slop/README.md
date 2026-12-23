# SLOP Plugin

SLOP (Spec, Logic, Observe, Prove) checks Quint safety specs, produces counterexample traces, generates C or Rust firmware logic, replays traces on the host, and guides embedded firmware audits.

## What is included

Five skills for local firmware safety design and audits:

- `slop-pipeline`: stage order, allowed subcommands, and limits.
- `slop-audit`: triage, model, and check a safety decision in existing firmware.
- `quint-spec`: write Quint node, plant, and system specs.
- `safety-questions`: gather safety requirements and draft invariants.
- `hardware-intake`: record board, sensor, actuator, and enclosure needs.

## Local tools

These skills use the local `slop` command and Quint 0.35.0 that you already have on your machine. They run only the listed `slop` subcommands, only inside your project folder, and only after you agree. The plugin bundles no binaries and installs nothing.

## Network

The plugin and its skills make no network calls. They only use your local `slop` and Quint tools.

## Honest limits

Evidence, not certification. The check runs against the Quint model, not against the firmware binary. Replay covers only the traces you choose. The C and Rust generators are not verified. The skills never flash a board.
