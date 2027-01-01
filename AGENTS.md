# AGENTS.md

SLOP turns a safety spec into firmware logic and tests it on real boards.
SLOP means Spec, Logic, Observe, Prove.
SLOP is a generic pipeline.
The tank and pump system in `quint/tank_pump/` is only the demo.
Any system works: one Quint module per node, a system spec and a `slop.toml`.
See [Add a new system](#add-a-new-system).
Read [README.md](README.md) first for the pipeline, the bench and where SLOP is going.
This file tells coding agents how to work in this repo.
It works for any agent. Do not rely on features of one vendor.

## Goal

This is the end goal. Most of it is planned, not built. Never describe a planned stage as working.
SLOP aims to be a full engineering pipeline, from idea to a tested board.
It has two paths.

**Design path** (a new board or system):

1. The chat agent turns the idea into requirements, a block diagram and draft invariants in plain words.
2. The agent designs the board in KiCad, from off-the-shelf parts that SLOP supports. SLOP tooling keeps this cheap and checked: reference blocks, `slop hw check`, and later a KiCad plugin that connects to SLOP.
3. The agent finds where the board can fail and suggests test points, each with a clear reason. A person decides.
4. The agent writes the Quint spec. Quint checks the firmware logic of the system, for example a sensor mesh, before manufacturing.
5. `slop gen` writes the logic. `slop emu` boots the firmware.
6. SLOP prepares the files for a manufacturer. Files only, no quote or order.
7. SLOP tests the made board: trace replay and fault injection through its test points.

**Audit path** (an existing project). This is a product on its own and the strongest part today. Keep it first-class: a design-path change must not weaken it.

1. Read the code, then model the safety decision in Quint first.
2. Build evidence on the real source: a host harness, `esp-emu`, and the real board when one is at hand.
3. Inject faults on the real board. This is a main selling point. For now the Waveshare bench relays cut power and make glitches.

Two labels, never mixed:

- **Maturity** of a design: Concept, Prototype (dev board), Product (made board).
- **Test level** of a result: model, emulator, dev board, made board. A result never claims a higher level than it reached.

Scope:

- Design path: only ESP32 projects, because `esp-emu` can boot their firmware. Other boards are out of scope for now. We can reconsider.
- Audit path: C, C++ and Rust firmware for any chip. The host harness needs no board. Only ESP32 firmware also boots in `esp-emu`.
- The 4-board tank and pump rig is the demo bench, not the target. It is not connected to a development machine all the time. A person sets it up for a demo or a board run.

## Status

See [How to work](#how-to-work) for the issue and pull request flow.
The commands below show the full interface. These run today: `slop check`, `slop trace`, `slop hw check`, `slop gen`, `slop build`, `slop emu`, `slop devices`, `slop replay`, `slop larp`, `slop ota`, `slop report`, `slop usage`, `slop mcp` and `slop prove` (beta).
The website is live at <https://slopfirst.com>. Its source lives in its own repository.
`slop trace` writes the ITF trace and its LARP script.
`slop larp` replays the script on the boards.
If a command is missing, add it with the name shown here, in the same pull request.
Do not invent a second name for it.
A missing command or stub exits non-zero with `not implemented yet`.

## Agent files

- `AGENTS.md` is the only instruction file. Edit this file.
- Never add a `CLAUDE.md` or a `CLAUDE.local.md`. Claude Code 2.1.277 or later reads `AGENTS.md` by itself, and stops reading it when one of those exists.
- Skills for agents that work on this repo live in `.agents/skills/<name>/SKILL.md`.
- `.claude/skills` is a symlink to `../.agents/skills`. For another tool that needs its own path, add a symlink the same way.
- On Windows, clone inside WSL. Or turn on Developer Mode and run `git config --global core.symlinks true` before you clone. Without it, git writes each link as a text file and no agent finds the skills.
- Never copy a skill into a tool folder. Always link.
- `plugins/slop/skills/` is a different thing. It holds skills and data for the SLOP plugin and the agents that the SLOP app runs. Do not mix the two folders.
- A skill is a folder with a `SKILL.md`. The file starts with `name` and `description` front matter.

## Hard rules

1. Never hand-edit a generated file. This includes every logic file, the plant model, the pin maps, the KiCad files, the diagrams and the LARP scripts. Change the spec, the board script or the generator, then regenerate.
2. Safety logic comes only from the spec. Agents write the spec text and the glue code. Agents never write a logic file.
3. Glue makes no safety decision. It reads inputs, calls the generated step function and applies the outputs.
4. Faults live only in `firmware/bench`. Never put a fault, a test hook or a debug switch in a logic file or in node code.
5. Never enable Secure Boot or flash encryption. Never burn a real eFuse. Use `espefuse` virtual mode for experiments.
6. Keep OTA and reflash working on every board. After a firmware change, flash the board again and run one OTA update. When the rig is not connected, build the image, boot it with `slop emu`, and open an issue for the flash and OTA run.
7. Keep diffs small. One issue per pull request.
8. Never commit a secret. This includes the signing key and Wi-Fi credentials.
9. Do not install tools system-wide without the maintainer's approval. Prefer project dependencies.
10. Pipeline code calls the `slop` CLI or the MCP tools. It never calls one agent vendor's SDK directly.
11. Every audit result on another repo, refuted and model-only ones included, gets one SLOP stamp v1 in the format of [slopfirst/SLOP#98](https://github.com/slopfirst/SLOP/issues/98). Post it there as one comment per target before anything goes upstream, and edit that comment to update it. Only a `CONFIRMED` stamp, or a `LATENT` one worded as a defensive fix, goes upstream, after an independent refuter in a clean context and a person's OK. The upstream post credits SLOP with a link to this repo, includes the stamp and does not lead with the Quint model.

## Repo layout

```
slop.toml              Manifest: system spec, invariant, nodes and their language.
Cargo.toml             Rust workspace with cli/ only. Firmware crates stay outside it.
package.json           pnpm workspace root (with pnpm-workspace.yaml): Quint and app.
.agents/skills/        Skills for agents that work on this repo. Source of truth.
.claude/skills         Symlink to .agents/skills.
.github/workflows/     GitHub Actions CI workflow (`ci.yml`).
.githooks/             Fast local pre-commit and pre-push checks.
app/                   Web app (chat, diagrams, code view, live log, devices) and its backend.
quint/                 Quint specs, one folder per system, and trace fixtures.
plugins/slop/          Claude Code and Antigravity plugin, holding the pipeline skills and data (`plugins/slop/skills/`).
cli/                   Rust crate `slop`: CLI, MCP server, generators, replay, LARP runner, signing.
firmware/common/       Shared C components: slop_msg.h and ESP-NOW setup.
firmware/controller/   7 inch 800x480 touch controller (Waveshare ESP32-S3-Touch-LCD-7, LVGL).
firmware/tank/         Tank sensor node (ESP32-C3).
firmware/cistern/      Cistern sensor node (ESP32-C3).
firmware/bench/        Bench board: ESP-NOW hub, plant model, faults, relays.
hardware/<node>/       KiCad project of a custom board and the scripts that generate it. None yet.
mechanical/<node>/     Case of a custom board. Planned.
```

- Specs live in `quint/<system>/`. For the demo: `quint/tank_pump/`.
- `firmware/controller/`, `firmware/tank/` and `firmware/cistern/` belong to the demo. Another system adds one folder per node.
- `slop trace` writes traces to `quint/traces/<system folder>/`. Commit fixtures only.
- The committed v1 fixtures keep the older flat path `quint/traces/v1.itf.json` and `quint/traces/v1.larp.json`.
- `slop gen` writes diagrams to `out/gen/`. Diagram fixtures for tests live in `cli/tests/fixtures/`.
- `cli/tests/fixtures/thermostat/` is a small second system with one node. The CLI tests run on it.
- The fixed ESP-IDF project of a node never changes between builds. Only its logic file changes.

## Nodes and languages

A node is one board that runs generated logic.
`slop.toml` lists every node:

```toml
spec = "quint/tank_pump/system_v2.qnt"
invariant = "safe"
# out_dir = "audit"       # optional: folder for every output of `slop gen` and `slop trace`

[[node]]
name = "controller"          # also the name of its Quint module
id = 3                       # src value in slop_msg_t
target = "esp32s3"
lang = "c"
project = "firmware/controller"

[[node]]
name = "tank"
id = 1
target = "esp32c3"
lang = "c"                   # "rust" also works on the ESP32-C3
project = "firmware/tank"
# hardware = "hardware/tank" # optional: KiCad project of a custom board

[[node]]
name = "cistern"
id = 2
target = "esp32c3"
lang = "c"
project = "firmware/cistern"

[bench]
id = 4
module = "plant"
target = "esp32s3"
project = "firmware/bench"

[quint]                      # optional
max_samples = 10000          # quint run --max-samples, default 10000
max_steps = 100              # quint run --max-steps, default 100
# seed = 7                   # quint run --seed. Default: random for `slop check`, 1 for `slop trace`

[prove]                      # optional: defaults for `slop prove` (Lean/Veil, beta)
spec = "quint/tank_pump/controller_proof_v2.qnt"
invariant = "pump_fresh"
proofs = "quint/tank_pump/controller_proof_v2.lean"  # optional: Lean file for --proofs
```

- Paths in `slop.toml` are relative to its folder.
- `target` is the chip of the board, `esp32s3` or `esp32c3`. It is optional for a node and for the bench. Leave it out for a board that `slop` does not build or flash, for example when you audit firmware for another chip. `slop build`, `slop emu` and `slop ota` need it.
- `out_dir` is optional. When set, `slop gen` writes the logic files and the diagrams, and `slop trace` writes the ITF trace and the LARP script, under that folder with the same relative layout, for example `audit/quint/traces/<system folder>/`. It must be a relative path without `..`. `slop build`, `slop emu` and `slop report` do not read it yet, so build from the default layout.
- `slop` rejects a `slop.toml` with any of these:
  - a duplicate node name, or a node id that another node or the bench uses
  - a node named `bench`
  - a `lang` other than `c` and `rust`, or `rust` on `esp32s3`
  - a spec file that does not exist
- Each node has one Quint module with the node's name. The module holds the node's safety logic.
- The system spec imports the node modules. It adds the plant, the network, time and faults. The invariants live in the system spec.
- `slop gen` writes the logic of every node in its `lang`, and the bench plant model in C.
- C is the default on every node. Rust works on the ESP32-C3 nodes.
- Rust on the ESP32-S3 is out of scope for now. It needs the Xtensa `esp` toolchain from `espup`, and the Rust LVGL bindings are weak.
- Nodes talk only through `slop_msg_t`. C nodes and Rust nodes share one network.

Spec files for the demo:

```
quint/tank_pump/system_common.qnt  shared system model imported by system_v1 and system_v2
quint/tank_pump/system_v1.qnt      thin wrapper importing controller_v1.qnt
quint/tank_pump/system_v2.qnt      thin wrapper importing controller_v2.qnt
quint/tank_pump/network.qnt        ESP-NOW network and bench faults
quint/tank_pump/controller_v1.qnt       module controller, stale-reading bug
quint/tank_pump/controller_v2.qnt       module controller, 3 s freshness rule
quint/tank_pump/controller_proof_v1.qnt Veil proof wrapper for controller_v1 (must fail)
quint/tank_pump/controller_proof_v2.qnt Veil proof wrapper for controller_v2
quint/tank_pump/controller_proof_v2.lean Lean 4 proof checked with --proofs
quint/tank_pump/tank.qnt           module tank
quint/tank_pump/cistern.qnt        module cistern
quint/tank_pump/plant.qnt          module plant
```

Generated files:

| Source | File |
| --- | --- |
| C node | `<project>/components/logic/logic.c` and `logic.h` |
| Rust node | `<project>/src/logic.rs` |
| Plant module | `firmware/bench/components/plant/plant.c` and `plant.h` |
| KiCad netlist of a custom board | `<project>/components/pins/pins.h` |
| Diagrams | `out/gen/<node>.dot` and `out/gen/system.dot` |
| LARP script | `quint/traces/<system folder>/<name>.larp.json` |

The first line of each generated file names the spec file, the module, the spec SHA-256 and the generator version.

- The spec SHA-256 covers the system spec and every file it imports. It is the output of `sha256sum <files> | sha256sum`, with the files sorted by path relative to the repo root.
- The generator version is `slop <crate version>+<hash>`. The hash covers the generator source, so a generator change makes every generated file stale. It is not the git SHA: a file generated before a commit would be stale after it.

### Spec rules for node modules

The generator supports a small subset of Quint.
It rejects everything else with a clear error.

- A node module defines `type State`, `type Input`, `type Output`, `pure val init: State` and `pure def step(s: State, i: Input): { state: State, out: Output }`.
- `State` has a field `mode` of a sum type. The diagram draws one box per `mode` value. `state_id` returns the index of `mode`.
- Types: `bool`, `int`, sum types without payload, and records of these. `int` becomes a 32-bit signed integer. A type alias such as `type Level = int` also works.
- Declare every sum type by name, with `type Mode = Off | On`. An inline sum type and `str` are outside the subset.
- A record field must not use a name that C reserves: a C keyword, `asm`, `typeof`, `bool`, `true`, `false`, `NULL` or an `INT*_MAX` style macro.
- A `match` must cover every variant of its sum type, with one arm each or with a final `_` arm.
- Expressions: `+`, `-`, `*`, unary `-`, comparison, `and`, `or`, `not`, `if`, `match`, record literals, record access and record update (`r.with("f", v)` and `{ ...r, f: v }`).
- `==` and `!=` work on `bool`, `int` and sum types, not on records.
- `/`, `%` and `^` are outside the subset. Division by zero and some overflows are undefined behavior in C, and the generated code has no way to report an error.
- Integer literals must fit in 32 bits. Generated C computes `+`, `-` and `*` in 64 bits and converts the result back to 32 bits, so an overflow wraps instead of being undefined behavior. The spec must still keep values in range.
- `pure val` and `pure def` helpers at module level are fine, if every parameter has a type annotation. So are `val` bindings inside a definition, at the top of a branch or a body.
- A node module has no sets, maps, lists, `nondet`, actions or temporal operators. These belong in the system spec.
- The system spec imports each node module under a name, for example `import controller as C from "./controller_v2"`. Every node module defines `State`, `Input`, `Output`, `init` and `step`. So `import controller.*` fails with a name conflict.
- Time is an input. `Input` has `now_ms: int`. Logic never reads a clock.
- The system spec passes the time after the step: the `now_ms` field of a `step` call is the value the action sets for `now_ms'`, as in `val t = now_ms + TICK_MS` with `now_ms: t` and `now_ms' = t`. `slop replay host` reads the input `now_ms` from the trace state after the step, so a call that passes `now_ms` before the step makes the logic differ from its own trace.
- The plant module follows the same rules, except that it needs no `mode` and no `now_ms`.
- The system spec names every action. `quint run --mbt` stores the action name in `mbt::actionTaken`. An anonymous `any` branch gives an empty name and breaks replay.

The generated files are not the whole component. Each logic and plant component has a `CMakeLists.txt` written by hand. It builds the component with `-Wall -Wextra -Werror`.

### Quint modelling idioms for firmware audits

Common traps when transcribing real C/C++ firmware into the Quint subset:

- **Unsigned 32-bit wraparound.** The subset has signed 32-bit `int` only, with no `uint32_t`. Encode an unsigned elapsed check `(uint32_t)(now - last) > T` as a signed difference with wrap guard: `val d = now - last; d < 0 or d > T`. Generated C computes `+`, `-`, and `*` in `int64_t` and casts back to `int32_t` (`slop_add`/`slop_sub`/`slop_mul`), so arithmetic wraps cleanly without undefined behavior.
- **Assignment with `or`.** Quint parses `x' = a or b` as `(x' = a) or b` (error `QNT200`). Always parenthesize boolean expressions on the right-hand side: `x' = (a or b)`.
- **Integer `nondet` choices.** Quint 0.35 requires a set from `to` for integer nondeterminism: `nondet v = oneOf(0.to(9))`.
- **Re-entrant or ISR events.** Model interrupts, DMA callbacks, or concurrent bus events (e.g. a NAK or ISR write) as an explicit named `action` in `any { ... }` that can interleave between two steps of the main loop body.
- **Constants above the step budget.** If a debounce, pulse, or timeout constant exceeds `[quint].max_steps`, bounded simulation or model checking cannot reach it. Raise `[quint].max_steps` (or `--max-steps`), and use `slop check --exhaustive` when a counterexample requires many consecutive rare steps.

### Glue contract

C, generated in `logic.h`:

```c
void    logic_init(logic_state_t *s);
void    logic_step(logic_state_t *s, const logic_input_t *in, logic_output_t *out);
uint8_t logic_state_id(const logic_state_t *s);
```

Rust, generated in `logic.rs` (`no_std`, no heap, no `unsafe`):

```rust
pub fn init() -> State;
pub fn step(s: &State, i: &Input) -> (State, Output);
pub fn state_id(s: &State) -> u8;
```

The plant model in `plant.h` uses the same scheme with the `plant` prefix: `plant_state_t`, `plant_input_t`, `plant_output_t`, `plant_init` and `plant_step`. It has no `plant_state_id`.

Type names follow the spec: `type TankLevel` becomes `logic_tank_level_t`, and its variants become `LOGIC_TANK_LEVEL_<VARIANT>`, numbered from 0 in spec order.

- Glue calls `step` on each received message and on a periodic tick. It passes `now_ms` from the board clock.
- After a step that changes the state id, glue sends a STATE message. LARP compares it with the trace.

## Hardware and case

Optional. Only a node on a custom board has these.
No custom board is in the repo yet. The rules below apply once one lands in `hardware/`.
The demo nodes use dev boards, so their glue keeps its own pin numbers.

- A custom board lives in `hardware/<node>/` as a KiCad 10 project. Scripts in the same folder generate the schematic and the PCB. Change a script, then regenerate.
- `slop hw check <node>` runs the KiCad electrical rule check (ERC), the design rule check (DRC) and a schematic and PCB parity check with `kicad-cli`.
- `slop gen` reads the board netlist and writes the pin map `pins.h`. Glue uses the names in `pins.h`. Never type a GPIO number in the glue of a node with a KiCad project.
- The report of such a node holds `hardware_sha256`.
- A case lives in `mechanical/<node>/` (planned). Its requirements come from the environment questions in the chat: temperature, sun, water, dust. For example, PLA softens near 60 °C, so a PLA case in direct sun can deform.
- RF simulation is out of scope for now. The demo boards use modules with certified antennas.

## Toolchain

| Tool | Version | Use |
| --- | --- | --- |
| Rust | stable, 1.94 or newer | the `slop` CLI and MCP server in `cli/` |
| Rust nightly with `rust-src` | pinned in the node's `rust-toolchain.toml` | Rust nodes on ESP32-C3 (`riscv32imc-esp-espidf`, `build-std`) |
| Node | 24 or newer | Quint, `app/` |
| pnpm | 12.29.0, pinned in `package.json` | JavaScript workspace and scripts. An older pnpm switches to the pinned version itself |
| Quint (`@informalsystems/quint`) | 0.35.0 | spec, simulation, traces |
| JDK | 21 or newer | `quint verify` only (Apalache) |
| Lean 4 with Veil | installed by Quint on the first `quint verify --backend veil` | `slop prove`, beta |
| ESP-IDF | v5.5.6 | all firmware, C and Rust. Targets `esp32s3` and `esp32c3` |
| `esp-emu` (Espressif emulator) | 1.5.0 | boot test of each firmware image, no radio between boards |
| KiCad (`kicad-cli`) | 10.0.x | custom boards: ERC, DRC, netlist, Gerbers, STEP |
| esptool-js | 0.7.1 | flash and check boards from the browser (Web Serial, Chrome or Edge) |
| `@viz-js/viz` | 3.x | draw the state diagrams from DOT in the browser |

Main Rust crates in `cli/`: `clap` (CLI), `rmcp` (MCP server), `serialport` (bench port), `ed25519-dalek` (signing), `cc` (build `logic.c` for the laptop).
`slop replay host` reads ITF traces itself: `quint-connect` cannot replay a given trace file. See `cli/src/replay/mod.rs`.
Rust nodes use `esp-idf-svc` 0.53, `esp-idf-hal` 0.47 and `esp-idf-sys` 0.38. This set works on ESP-IDF v5.5.5. Confirm it on v5.5.6 before you rely on it.
Rust nodes also need `ldproxy` and `espflash`. Install them with `cargo install` only after the maintainer agrees.
Check the latest version on crates.io when you add a crate.

Install ESP-IDF once per machine:

```sh
git clone -b v5.5.6 --recursive https://github.com/espressif/esp-idf.git ~/esp/esp-idf
~/esp/esp-idf/install.sh esp32s3,esp32c3
. ~/esp/esp-idf/export.sh
```

Install project dependencies:

```sh
pnpm install            # Quint, app
cargo build -p slop     # the CLI
```

The first `quint run` downloads the Quint Rust evaluator to `~/.quint`.
The first `quint verify` downloads Apalache, and it needs the JDK.
The first `quint verify --backend veil` installs Lean through `elan` and builds Veil. This takes minutes. Ask the maintainer before the first run on a machine.
`esp-emu` and KiCad are system tools. Ask the maintainer before you install them.
`esp-emu` has builds for Linux and for macOS on Apple silicon:

```sh
curl -fsSL https://raw.githubusercontent.com/espressif/esp-emulator/v1.5.0/install.sh | sh -s -- --version 1.5.0
```

## Commands

The `slop` CLI is the one entry point for the pipeline.
It reads `slop.toml` and calls `quint`, `idf.py` and `cargo` as child processes.
The MCP server (`slop mcp`) exposes most steps as tools: `check`, `trace`, `generate`, `generate_check`, `build`, `replay_host`, `report_sign`, `report_verify` and `ask_user`.
`devices` and `larp` are stubs that answer "not available yet", because `slop mcp` opens no serial port.
There is no MCP tool for `prove`, `hw check`, `emu`, `ota` or `usage`. Run them from the CLI.
Use `cargo run -p slop -- <command>`, or install the binary with `cargo install --path cli` after the maintainer agrees.
`slop` reads the nearest `slop.toml` in the current folder or a parent.
`--config <file>` reads another manifest.
`--spec <file>` replaces the spec from `slop.toml` for one command.
`--max-samples <n>`, `--max-steps <n>` and `--seed <n>` replace the `[quint]` values for one `check` or `trace`.
Without a seed, `slop check` runs random samples on every core. With one it repeats the same samples on one core, so a violation it finds comes back in every run.
`--invariant <name>` replaces the `invariant` of `slop.toml` for one `check` or `trace`. Its trace goes to `<spec name>.<invariant>.itf.json`, so it never replaces the trace of the manifest invariant. Pass the same flag to `slop trace --itf`: a trace does not say which invariant it violates.
`slop` finds Quint in the `QUINT` variable, then in `node_modules/.bin`, then on `PATH`.

```sh
slop check                                          # typecheck, test, run the invariant (add --verbose for full Quint output; --exhaustive for Apalache). Warns if `slop gen` does not accept the spec
slop check --spec quint/tank_pump/system_v1.qnt     # same, on v1
slop trace --spec quint/tank_pump/system_v1.qnt     # write the violating trace and its LARP script
slop trace --spec quint/tank_pump/system_v1.qnt --itf quint/traces/v1.itf.json   # LARP script of a committed trace
slop prove                                          # Lean proof with Veil (beta), writes out/proof.json
slop prove --spec quint/tank_pump/controller_proof_v1.qnt --inductive  # v1 (must fail)
slop prove --inductive | --synthesize | --proofs <file>    # override Veil proof mode or --invariant <name>
slop hw check <node>                                # KiCad ERC, DRC and parity for a custom board
slop gen                                            # write logic for every node, the plant model, pin maps, diagrams
slop gen --node tank                                # one node only
slop gen --check                                    # fail if a committed generated file is stale
slop build <node|bench>                             # build firmware, copy images and manifest.json to out/<node>/
slop build <node|bench> --json                      # same, print the manifest or the build errors as JSON
slop emu <node|bench>                               # boot out/<node>/ in esp-emu, check the boot log
slop devices                                        # list serial ports and chip IDs
slop replay host <trace> --node controller          # run the trace on the node logic, built for the laptop
slop larp <trace> --bench <port>                    # replay on the real boards
slop ota <node> --port <port> <app.bin>             # serial OTA into the running app of one node
slop report sign --node <node> | verify             # signed report for one board
slop usage [--round <id>] [--out <file>]            # tokens and estimated cost of the agent sessions (see Usage)
slop usage --rollup <usage.json>...                 # sum per-audit reports into one round report
slop mcp                                            # MCP server on stdio
```

### Exit codes

Defined once in `cli/src/exit.rs` (`exit::Code`):

| Code | Variant | Meaning |
| --- | --- | --- |
| `0` | `Code::Ok` | Command succeeded. |
| `1` | `Code::Fail` | Failure: invariant violation on `check`, no violation on `trace`, stale file on `gen --check`, replay/LARP fail, OTA refused/failed before `END`, or runtime/config error. |
| `2` | `Code::Usage` | Invalid CLI arguments (reserved for `clap`). |
| `3` | `Code::NoVerdict` | Outcome could not be decided: `slop larp` incomplete/setup error, `slop replay host` node restart, `slop ota` state unknown after `END`, or `slop prove` skipped because Lean/Veil is not available or gave no verdict (tool error or unsupported spec). |
| `<n>` | `Code::Child(n)` | Non-zero exit code forwarded from a child tool such as `quint` or `idf.py` (`0` maps to `1`). |

### Run ledger

Every `slop` command appends one JSON line when it ends. It is on by default. A write error prints a warning on stderr and never changes the exit code. Stdout stays byte for byte the same.

```json
{"type":"step","v":1,"command":"replay host","exit_code":3,"outcome":"no_verdict","verdict":"no_verdict","started_at":"2026-12-15T07:47:11.250Z","duration_ms":812,"slop_version":"0.1.0","run_id":"cc-1","node":"controller","target":"bdring/FluidNC"}
```

- `command`: the subcommand path, for example `check` or `report sign`, then the mode flags given, which change what the command does: `check --exhaustive`, `gen --check`, `prove --proofs`, `prove --inductive`, `prove --synthesize`, `trace --itf`. `prove` always records the mode it ran, also when it took it from `[prove] proofs` or the default. Only the flag name is recorded. Other arguments, flag values, paths and file contents are never recorded.
- `outcome`: the exit code by the table above: `ok`, `fail`, `usage`, `no_verdict`, `child_error`.
- `verdict`, `spec`, `invariant`, `node`: from the `--json` envelope when the command printed one. `verdict` is `null` otherwise.
- `run_id`: `SLOP_RUN_ID`, or a new `adhoc-<UTC time>-<random>` per command. `target`: `SLOP_TARGET`, when set.
- A usage error that `clap` rejects exits before the ledger starts and writes no line.

Where the line goes:

| Setting | File |
| --- | --- |
| Default | `<root>/v1/dt=YYYY-MM-DD/<run_id>.jsonl`, the date of the command's start in UTC. |
| `SLOP_RUN_DIR=<dir>` | Sets `<root>`. Default: `$XDG_DATA_HOME/slop/runs`, else `%LOCALAPPDATA%\slop\runs` on Windows, else `~/.local/share/slop/runs`. |
| `SLOP_RUN_LEDGER=<file>` | Appends to that one file instead. |
| `SLOP_RUN_LEDGER=off` | Writes nothing (`0`, `false`, `no` and `none` also work). |

The layout is the object key layout for S3 or R2: one object per run, Hive-style date partitions, and the schema version in the prefix. In the file name, characters outside `[A-Za-z0-9._-]` in `run_id` become `_`. A run that crosses midnight UTC has a file in each day. Ad-hoc commands get one object each, so two machines never write the same key; give each agent run its own `SLOP_RUN_ID` for the same reason. slop never uploads or deletes the files. To upload:

```bash
aws s3 sync <root> s3://<bucket>/slop/runs/                                # S3
aws s3 sync <root> s3://<bucket>/slop/runs/ \
  --endpoint-url https://<account_id>.r2.cloudflarestorage.com            # R2
rclone copy <root> r2:<bucket>/slop/runs                                   # rclone
```

To query, for example with DuckDB: `SELECT * FROM read_json_auto('s3://<bucket>/slop/runs/v1/*/*.jsonl', hive_partitioning = true)`.

`cargo test` and `cargo run` write under `target/slop-runs` (`.cargo/config.toml`). The observability dashboard (slopfirst/slopservability, private) reads these lines from its `runs/` folder or from the `run.steps` of a stamp.

### Usage

`slop usage` reads the logs of the agent and sums tokens and estimated cost per role, audit and round.
It reads only your own logs.
The report holds no local path and no raw session id: a run holds the first 12 hex characters of the SHA-256 of the id.
An error message can name a local path.
`--harness claude-code` (default) reads `~/.claude/projects/<folder>/` (or `$CLAUDE_CONFIG_DIR`) for `--project` or the current folder.
It takes the newest session with its subagent logs. `--session <file|id>` picks others.
`--harness antigravity` reads `~/.gemini/antigravity-cli/brain/<conversation>/.system_generated/logs/transcript.jsonl`.
It takes the newest conversation, or `--session <file|folder>`.
Antigravity logs no folder and no cache writes, so give the file when you run more than one project.
A subagent brief that holds a line `SLOP-AUDIT-TRACE: <round> | <owner/repo> | <role>` ties that subagent to an audit.
`--round` keeps the tagged subagents and the lead requests from the launch of the first one to the last one.
`--target` keeps one audit and drops the lead.
Untagged subagents count as role `other`, the main session as `lead`.
A request that a log repeats counts once, with its largest output count.
Cache writes of 5 minutes and of 1 hour have separate prices, so `cache_write_1h` is part of `cache_write`.
Reasoning or thinking tokens are reported as `reasoning`, which is part of `output` and billed at the output rate.
`--out <file>` writes the report (`usage.json`, `schema_version` 1). `--json` prints it in the envelope.
`--rollup <file>...` sums reports of one round and counts a run once. It adds the cost per `CONFIRMED` audit.
A run is the key `session_ref`, `agent_ref` and model, so two reports of one session with different `--since` values do not add up: do not mix them.
The prices live in `cli/src/usage/pricing.json` with a `version`. `--pricing <file>` overrides them.
A model without a price gives `null` and `cost_complete: false`: the total is then a lower bound.
The table holds Claude prices and the Gemini API prices.
The Antigravity ids `gemini-pro-orchestrator-neon` and `gemini-flash-worker-agy` price as `gemini-4-neon` and `gemini-4-hydrogen`; Antigravity does not publish this mapping, so check it when the picker changes.
Gemini cache writes have no separate price today, so they count at the input price.
The cost is an estimate at API list prices. It leaves out fast mode, batch discounts, regional pricing and web search.
Subscription plans bill differently.

### JSON output

`slop check`, `slop trace`, `slop gen` and `slop replay host` accept `--json`.
`slop build` and `slop devices` also take `--json`, with their own shapes: see `slop build` below, and `slop devices --json` prints the list of ports.
With `--json`, each command prints one JSON object to stdout on both success and failure, keeps human logs on stderr, and exits with the same code.

Common verdict envelope:

```json
{
  "ok": true,
  "command": "check",
  "verdict": "holds",
  "exit_code": 0,
  "spec": "quint/tank_pump/system_v2.qnt",
  "invariant": "safe",
  "message": "..."
}
```

- `ok`: `true` iff `exit_code == 0`.
- `command`: `"check"`, `"trace"`, `"gen"`, or `"replay host"`.
- `verdict`:
  - `check`: `"holds"` (`ok: true`), `"violated"` (`ok: false`), `"error"` (`ok: false`).
  - `trace`: `"violated"` (`ok: true`, adds `trace` and optional `script`), `"holds"` (`ok: false`), `"written"` (`--itf`, `ok: true`, adds `trace` and `script`), `"error"` (`ok: false`).
  - `gen`: `"written"` (`ok: true`, adds `check: false`, `files`, `diagrams`), `"fresh"` (`--check`, `ok: true`, adds `check: true`, `files`), `"stale"` (`--check`, `ok: false`, adds `check: true`, `stale`), `"error"` (`ok: false`). Optional `node` when `--node` is passed.
  - `replay host`: `"pass"` (`ok: true`), `"not_involved"` (`ok: true`), `"fail"` (`ok: false`), `"no_verdict"` (`ok: false`, `exit_code: 3`), `"error"` (`ok: false`). Always includes `node` and `trace`; adds `steps` and optional `divergence_step` when replay ran.
- `spec`, `invariant`, and `message` are omitted when not applicable.

`slop trace` passes `--seed` from `[quint]` in `slop.toml` (default `1`) and strips wall-clock metadata so repeated runs write the same ITF trace byte for byte. `--out <file>` overrides the output path. `slop trace --itf <trace>` writes only the script of a committed trace.

`slop larp <script or trace> --bench <port>`:

- Opening the bench port resets the bench. LARP writes no command until it hears a frame from the bench itself (`src` `bench`), so it never writes to another board's port.
- It waits until it hears every node, then measures when each sensor sends LEVEL. Only forwarded (`fwd`) LEVEL frames count here.
- It sends `set_plant` before the plant tick that comes before the next LEVEL of every sensor. The ack of that command is spec time 0.
- The sensors must send LEVEL within half a tick of each other. If they do not, LARP stops. Run `.agents/skills/boards/reset_sensors.py <tank> <cistern>`, wait 3 s and run again.
- It sends every later fault command at its spec time and waits for the ack. A lost ack is sent again with the same id, at most twice. A tick sends nothing.
- When judging a step, it reads state ids from STATE lines and outputs from their frames, for example PUMP_CMD, also when the bench drops the frame: a dropped frame still shows what the node did. A node sends STATE only on a change, so a state it has not reported shows as not seen and is not compared. The initial state is shown, not compared.
- The verdict mirrors `slop replay host`: on a counterexample the boards must follow it to the end (FAIL) or leave it within one tick of the step and on the node the host replay names (PASS). Any other divergence fails the run.
- On every exit, also an error or Ctrl-C, it sends `@C clear` and waits for the ack.
- It stops with no verdict when the bench prints no `@L` line for 3 s, when the run takes much longer than the script, or when it compared no field at all.
- Exit codes: 0 PASS, 1 FAIL, 3 no verdict (the run is incomplete, or a bench or setup error).
- The raw serial log goes to `out/larp/<name>.serial.log`.

On v1, `slop check` must fail the invariant and `slop trace` must write the violating trace.
On v2, the same invariant must hold.

`slop emu` boots the merged image from `slop build` and reads `firmware/<board>/emu.toml`:

```toml
ready = "logic init"   # console text that shows the app is up
console = "auto"       # optional: auto, uart0, usb-jtag or usb-cdc
i2c = ["0:0x20"]       # read-back I2C devices, as esp-emu --i2c-dev takes them
```

It passes when the ready line shows and the log has no crash.
The ready line is an ESP-IDF info line (`I (`) outside the bootloader that holds the `ready` text.
A second boot passes only when its `slop_boot` line says `reset=sw`, as after `esp_restart()` at the end of an OTA, the ROM reset line agrees, and the ready line shows again. At most 2 such restarts pass; more is a restart loop. A missing or other `reset=`, or a reboot after a panic, a watchdog or a brownout, fails.
It stops the emulator 2 s after the ready line, 1 s after a crash line, at `--timeout` (default 60 s) and on Ctrl-C. A restart after those 2 s is not observed.
Exit codes: 0 ready and settled for 2 s, 1 crash or setup error, 3 timeout or Ctrl-C, even after a ready line.
It writes the full log to `out/<board>.emu.log`.
It finds `esp-emu` in the `ESP_EMU` variable, then in `~/.local/bin`, then on `PATH`.
The emulator has no radio between instances. A board that needs ESP-NOW only shows that it boots.

Raw tool commands, for reference:

```sh
pnpm exec quint typecheck quint/tank_pump/system_v2.qnt
pnpm exec quint test quint/tank_pump/system_v2.qnt
pnpm exec quint run quint/tank_pump/system_v2.qnt --invariant=safe --max-samples=1000 --max-steps=100
pnpm exec quint run quint/tank_pump/system_v1.qnt --invariant=safe --max-steps=100 --mbt --out-itf=quint/traces/v1.itf.json
pnpm exec quint verify quint/tank_pump/system_v2.qnt --invariant=safe --max-steps=40
pnpm exec quint typecheck --out=out/controller_v2.json quint/tank_pump/controller_v2.qnt
pnpm exec quint verify quint/tank_pump/system_v2.qnt --backend=veil --inductive-invariant=safe
pnpm exec quint verify quint/tank_pump/system_v2.qnt --backend=veil --synthesize-invariant=safe
```

- `slop prove` never installs Lean. It checks `quint veil status` first. If that fails, it prints `skipped: Lean/Veil not available`, writes `out/proof.json` with `result` `skipped` and exits 3. Run `pnpm exec quint veil install` only after you ask the machine owner.
- It removes an old `out/proof.json` as soon as the spec, invariant and mode resolve, so a failed run never leaves a stale record.
- It marks every result as beta. It writes `out/proof.json` atomically with sorted keys: `{ backend, beta, invariant, result, scope, spec, spec_sha256 }`.
- `result` is `proved` (exit 0), `not_proved` (exit 1) or `skipped` (exit 3). A tool or refusal error (Veil gave no verdict) writes no record and exits 3. The message shows the child's exit code. A usage error exits 2.
- `spec_sha256` hashes the spec, its imports and the Lean proof file if one is used. A proof of an older spec shows as stale.
- Lean output `Veil could not check the proofs`, `Veil could not audit the proofs` or `is not proved` counts as `not_proved`. These markers are not yet checked against a real Lean run.
- A result counts as proved only when Lean checks it (`--proofs`, `--inductive` or `--synthesize`). `slop prove` leaves out Veil's `--symbolic` mode on purpose: it is bounded, so it is not a proof.
- `slop prove` reads `[prove]` from `slop.toml` (`spec`, `invariant`, `proofs`). It falls back to the top-level `spec` and `invariant`. The flags override them for one run.
- Use at most one of `--proofs`, `--inductive` and `--synthesize`. Without any, `[prove] proofs` is used, else `--inductive`.
- `[prove] proofs` pairs only with `[prove] spec`. With another `--spec`, pass `--proofs <file>` or `--inductive`, or `slop prove` stops with a usage error (exit 2).
- The Veil SMT encoding does not cover all of Quint. For example, it refuses a `nondet` over a set of integers and general list folds. If it refuses the spec, report the construct in the issue. Do not weaken the spec to get a proof.

- Always pass `--max-steps`. The default is 20 for `quint run` and 10 for `quint verify`. No timeout can expire in so few steps. See [Time](#time).
- Read a node module with `quint typecheck --out`. The output folder must exist. `quint compile` needs an `init` action and a `step` action, and a node module has no actions.
- `quint test` runs only the definitions whose names end with `Test`. It fails when the spec has none, so `slop check` skips it then.

C firmware (run `. ~/esp/esp-idf/export.sh` first).
Each project sets its target in `sdkconfig.defaults`.

```sh
idf.py -C firmware/controller build
idf.py -C firmware/tank build
idf.py -C firmware/controller -p <port> flash monitor
```

Rust node, for example the tank with `lang = "rust"`:

```sh
cd firmware/tank && cargo build --release
```

`slop build tank` also writes the merged image that esptool-js flashes at `0x0`.
It refuses stale generated logic and needs the ESP-IDF shell from `export.sh`.
It builds in place and never cleans, so a rebuild after a logic change takes seconds.
It refuses a second build of the same project while one runs: the lock is `<project>/build/slop-build.lock` and holds the PID. A lock whose PID is gone is removed.
It streams the `idf.py` output to stderr line by line, and also writes it to the build log.
`idf.py` gets `SLOP_BUILD_TIMEOUT` seconds, default 1800. On timeout `slop` kills its whole process group and exits 3. The JSON failure then has stage `build` and no `exit_code`.
It builds into `out/<node>.tmp/` and replaces `out/<node>/` only when every check passes, so a failure keeps the last good output.
`out/<node>/manifest.json` lists the offset, size, SHA-256 and MD5 of each image, the target and the ESP-IDF version.
It also has `spec_sha256` (the system spec and its imports, as in the report) and `logic_sha256` (the node's generated logic files, the plant files for the bench: SHA-256 of the `sha256sum` listing, sorted by path). A manifest whose hashes differ from the current files is stale.
On a failed build, `out/<node>.tmp/build.log` and `out/<node>.tmp/errors.json` hold the log and the compiler, linker and CMake errors. The exit code is the one `idf.py` returned.
With `--json`, a failure prints `{"ok": false, "node", "stage", "errors": [{"file"?, "line"?, "column"?, "message"}]}`.
`stage` is `setup` (before the build: board, ESP-IDF, stale logic), `build` (adds `exit_code`, `log` and `tail`, the last 20 log lines) or `check` (the build ran but its images failed a check; adds `log`).
Rust nodes do not build yet.

Rust CLI and app:

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
pnpm --filter app dev
pnpm test
node scripts/validate-skills.mjs   # the plugin skills: question files, tool names against slop mcp, Quint excerpts, bundle limits
node scripts/check-readme-markers.mjs   # README marker pairs
```

The text between `<!-- slop:<name>:start -->` and `<!-- slop:<name>:end -->` markers in `README.md` is updated by a bot.
Edit the source, not the text between the markers.

## Add a new system

The demo is one system.
Add another one like this:

1. Write the node modules in `quint/<system>/`, one per node. Follow the [spec rules for node modules](#spec-rules-for-node-modules).
2. Write a plant module for the bench and a system spec that imports every module. Name every action and add the invariant.
3. Write a `slop.toml` with the spec, the invariant, each node and the bench. Set `[quint] max_steps` so every timeout can expire.
4. Run `slop check`. Run `slop check --spec <file>` and `slop trace --spec <file>` on a spec version that must break the invariant.
5. Add one ESP-IDF project per node in `firmware/<node>/`, with glue only. Then run `slop gen`, `slop build <node>`, `slop larp` and `slop report sign`.

Keep the `slop.toml` at the repo root, or pass `--config <file>` to every command.
The version 0 interfaces name the demo signals, for example LEVEL and PUMP_CMD.
A system with other signals changes them through an issue.
`cli/tests/fixtures/thermostat/` is a small example.

## Components

- The pipeline can start before a spec exists. The chat agent helps the user design the system: the boards, the sensors, the actuators, the nodes and the firmware split.
- The agent decides from the chat if the system needs new boards. If yes, the board design comes first: today from KiCad scripts, later from the agent (planned). A case is planned. If no, it goes straight to the spec.
- Then the agent writes the Quint spec and `slop.toml`. Then the pipeline runs: check and prove, generate logic, build, flash, LARP, report. The agent never writes safety logic.
- The app shows each stage with its state. The user can go back to any stage and forward again. A change in one stage marks every later stage stale. The agent runs a stale stage again before it moves on.
- The test target is the whole system: how sensors, network, controller and actuators interact. The bench board is test equipment. It collects all traffic and logs, injects faults and can cut a board's 5 V feed.
- The `slop` CLI holds all pipeline logic: check, trace, generate, build, replay, LARP, report.
- The app backend spawns an agent process and gives it the `slop mcp` tools. One adapter per agent CLI.
- The chat agent calls MCP tools. It does not run shell commands.
- The chat agent asks the user safety questions before it proposes a spec. The questions come from `plugins/slop/skills/` and follow IEC 61508, IEC 61511 and IEC 60730 themes.
- The server reads the bench serial port and signs reports. It never opens another board's port.
- The browser flashes and checks the controller and the nodes with esptool-js. Flash the bench with `idf.py`, because the server holds its port.
- The app draws one diagram per node and one for the system, from the DOT files that `slop gen` writes.

## Interfaces

These are version 0. Change one only through an issue, and update this file in the same pull request.

### ESP-NOW network

- Every board uses Wi-Fi channel 1 in station mode. No board joins an access point.
- The bench broadcasts HELLO once per second. Each board learns the bench MAC from it and answers with its own HELLO.
- After that, every board sends unicast to the bench MAC only.
- Every board accepts frames only from the bench MAC. So no node hears another node directly, and bench faults always apply.

Every message has this layout, little endian, 6 bytes:

```c
typedef struct __attribute__((packed)) {
    uint8_t  ver;    // protocol version, now 1
    uint8_t  type;   // see the table below
    uint8_t  src;    // node id from slop.toml: 1 tank, 2 cistern, 3 controller, 4 bench
    uint8_t  seq;    // per-source counter, wraps at 255
    uint16_t value;  // LEVEL, SIM: permille 0..1000. PUMP_*: 0 off, 1 on. STATE: state id. HELLO: 0
} slop_msg_t;
```

| Type | Sender | The bench sends it to |
| --- | --- | --- |
| 1 LEVEL | tank, cistern | controller |
| 2 PUMP_CMD | controller | itself. It drives the pump relay. |
| 3 PUMP_STATE | bench | controller. It reports the real relay state. |
| 4 HELLO | every board | itself, or broadcast when the bench sends it |
| 5 STATE | every node | itself. Log only. |
| 6 SIM | bench | tank, cistern. It carries the simulated sensor value. |

- The C header lives in `firmware/common/`. A Rust node mirrors it with `#[repr(C, packed)]`. A host test checks both against the same bytes.
- No message carries a timestamp. Each receiver measures message age with its own clock.
- SIM stands for the physical world, not the network. Network faults never touch SIM.

### Plant model

- The bench simulates the tank and the cistern. The model comes from the `plant` module of the system spec.
- The pump relay drives the plant. The relay is part of the plant model: it follows the last PUMP_CMD and drops out when no PUMP_CMD came for the plant's timeout. A `stuck_pump` fault holds the relay, timeout included, so it changes the plant too.
- The bench sends each sensor node its true level as SIM. The controller knows only what reaches it.
- The web app shows the true levels from the `plant` log lines. An overflow shows there, not on the controller screen.

### Time

- Spec time is in milliseconds. The system spec moves time forward with a named `tick` action of fixed size, for example 100 ms.
- A check covers at most `max-steps` times the tick size of spec time. With a 100 ms tick, the 3 s rule needs more than 30 `tick` steps before it can fire. Choose a step budget that lets every timeout in the spec expire.
- LARP maps spec time to bench time one to one. A step matches if it happens within one tick of its expected time.

### Bench serial log

The bench prints one event per line on USB serial.
Event lines start with `@L ` and carry one JSON object.
Every other line is free-text ESP-IDF log output. The server ignores it.

```
@L {"t":1234,"ev":"msg","src":"tank","dst":"controller","type":"LEVEL","seq":7,"val":420,"act":"fwd"}
@L {"t":1300,"ev":"relay","ch":3,"on":true}
@L {"t":1400,"ev":"plant","tank":930,"cistern":410,"pump":true}
@L {"t":1450,"ev":"fault","kind":"node_down","node":"tank","on":true}
@L {"t":1451,"ev":"ack","id":12,"ok":true}
@L {"t":2050,"ev":"relay","ch":1,"on":true}
@L {"t":2050,"ev":"fault","kind":"power","node":"tank","on":true}
@L {"t":2051,"ev":"ack","id":16,"ok":true}
```

- `t` is bench uptime in milliseconds.
- `act` is one of `fwd`, `drop`, `delay`, `dup`, `reorder`.
- `plant` comes every 100 ms. It holds the true levels.
- Line limits: the bench reads `@C` command lines into a 256-byte buffer (at most 255 bytes before `\n`, stripping a trailing `\r`); longer lines are dropped with a warning and get no `ack`. The host drops any incoming serial log line longer than 4096 bytes without a `\n`, discarding the rest up to the next `\n`.
- HELLO bind rule: first sender wins. The bench binds each node id to the first MAC that sends `HELLO` for it and accepts frames for that id only from the bound MAC (frames from other MACs are dropped with `act` `drop`). A `HELLO` from another MAC for an already-bound id is ignored until the bound MAC has been silent for more than 10 s (`REBIND_SILENCE_US`); after that, the bench rebinds the id to the new MAC, deletes the old peer if no other node id uses it, and resets that node's sequence tracker.

The server sends commands on the same port. Command lines start with `@C `:

```
@C {"id":12,"cmd":"fault","kind":"node_down","node":"tank","on":true}
@C {"id":13,"cmd":"relay","ch":3,"on":true}
@C {"id":14,"cmd":"plant","tank":200,"cistern":800}
@C {"id":15,"cmd":"clear"}
@C {"id":16,"cmd":"fault","kind":"power","node":"tank","on":true}
```

- Every command carries an integer `id` in `0..2^32-1`. The bench answers every `@C` line with a readable integer `id` with exactly one `ack` (`"ok":false` on bad JSON, unknown `cmd`, or invalid arguments). A line with no readable integer `id` gets no `ack`.
- LARP waits for the ack before the next step.
- Fault command schema: `@C {"id":<u32>,"cmd":"fault","kind":"<kind>","node":"<node>","on":true|false}` (omit `"node"` when not scoping to one node). Every fault is deterministic; none uses random numbers.
- Fault kinds: `node_down`, `stuck_pump`, `drop`, `delay`, `dup`, `reorder`, `power`. `on` is boolean.
- `node` scoping: `node` is required for `node_down` (any node name from `slop.toml`: `tank`, `cistern`, `controller`) and `power` (`tank` or `cistern` only); optional for `drop`, `delay`, `dup`, `reorder` (when present, matches frames from or to that node; when omitted, applies to every node); and rejected (`ok` false) for `stuck_pump`. Bench id `4` (`bench`) never matches a node on its own.
- On success, `fault` prints `@L {"t":...,"ev":"fault","kind":"<kind>",...,"on":true|false}` before the `ack`, repeating `node` only when the command included it.
- Network fault precedence when several faults match: `node_down` and `drop` first (checked together in one bitmask check, producing `drop`), then `delay`, then `reorder`, then `dup`, otherwise `fwd`.
- Frame applicability: network faults (`drop`, `delay`, `reorder`, `dup`) apply only to `LEVEL`, `PUMP_CMD`, and `PUMP_STATE`. They do not apply to `STATE` or `HELLO` frames; only `node_down` drops `STATE` and `HELLO` (`act` `drop`). `SIM` stands for the physical world and never goes through any fault, not even `node_down`.
- The `act` of a `msg` line is decided when the frame arrives; delayed or reordered frames emit no second `msg` line when released.
- `node_down`: drops every frame from the node and every network frame to it (`act` `drop`), including `HELLO` and `STATE`, while bench bookkeeping (`last_heard`, learning on `HELLO`, and sequence tracking) still runs.
- `drop`: drops every matching frame (`act` `drop`).
- `delay`: holds every matching frame for 500 ms (`FAULT_DELAY_MS`) in a 16-slot ring (`HOLD_LEN`), then sends it (`act` `delay`). When the ring is full, the arriving frame is dropped and its `act` is `drop`.
- `reorder`: holds one matching frame per destination (`act` `reorder`) and sends it right after the next matching frame to the same destination (the overtaking frame gets `act` `fwd`, or `drop` if delivery fails). A held frame is released anyway after at most 2000 ms (`FAULT_REORDER_MAX_HOLD_MS`) or when `reorder` no longer applies to that `(src, dst)` pair.
- `dup`: sends every matching frame twice (`act` `dup`, or `drop` if the first send fails).
- `stuck_pump`: holds the pump relay (channel 3) in its current state, ignoring `PUMP_CMD` and its timeout until released; on release, the next plant tick sets the relay from the last fresh `PUMP_CMD`. Not a network fault.
- The pump relay is channel 3. Channels 1 and 2 feed the 5 V of the tank and the cistern through their NC contacts (`POWER_RELAY_*` in `firmware/bench/main/relays.h`; the bench schematic is not in the repo yet). Relay on opens the feed.
- `power` needs `node` `tank` or `cistern`. `on` true switches that node's feed relay on, so the node loses power and sends nothing. `on` false switches it off, and the node boots again in its init state. `clear` restores power to every node and prints one `fault` event per node, with `node`. A failed relay write acks `ok` false, and `clear` then prints events only for the nodes it restored. Only the `power` fault drives channels 1 and 2: `@C relay` on channel 1 or 2 acks `ok` false. A bench reboot switches every relay off, so it restores every node's power without a `fault` event.
- `clear` turns off every active fault and emits one `fault` event (`"on":false`, no `node`) per non-power fault kind that was active, plus one `fault` event with `node` per node whose `power` feed was restored. It also resets the plant state to `init` (dropping any pending `PUMP_CMD`) and answers with its `ack` carrying bench uptime `t`, so LARP does not rely on a port-open reset.
- `relay` takes integer `ch` in `1..8` and boolean `on`. `relay` on channel 3 lasts at most one plant tick (100 ms). The plant output drives channel 3 every tick, so a manual `@C relay` with `ch` 3 holds only while `stuck_pump` is on. Other channels keep what `@C relay` sets.
- `plant` takes integer `tank` and `cistern` in `0..1000` (permille; boot values are 500 and 500) and sets the true levels. It keeps the rest of the plant state, including the last PUMP_CMD and its age.
- Spec action to `@C` command mapping in LARP scripts:

| Spec action (`mbt::actionTaken`) | Bench `@C` command | Notes |
| --- | --- | --- |
| `set_plant` | `@C {"id":...,"cmd":"plant","tank":...,"cistern":...}` | Establishes spec time `0` (`ack.t`). |
| `fault_on` | `@C {"id":...,"cmd":"fault","kind":...,"node":...,"on":true}` | `node` omitted for global faults. |
| `fault_off` | `@C {"id":...,"cmd":"fault","kind":...,"node":...,"on":false}` | `node` omitted for global faults. |
| `tick` | none | Advances spec time by one fixed `tick_ms`. |
| any other action | unbound (none) | Listed in `unbound_actions` with its step index; `slop larp` reports `no_verdict` (exit 3) if run on a bench. |

- `set_plant` takes `tank` and `cistern` from int nondet picks of those names. `fault_on` and `fault_off` take `kind` and `node` from a nondet pick `fault`: `NodeDown(Tank)` gives `"kind":"node_down","node":"tank"`. A step whose trace lacks these picks, for example a fault held in a bool variable, is listed in `unbound_actions` with its index and empty `args`, and `slop trace` prints the reason.
- `expect` holds per node `state`, the tag of `mode` in the node's state record: the variable named `<node>`, `<node>_node` or `<node>_state`, or the only record with `mode` in a one-node system. Each field of the node module's `type Output` binds to the first bool or int variable named `<node>_<field>`, `<state var>_<field>` or `<field>`. An output with none is not compared. If the only match holds another type, for example a plant record of the same name, `slop trace` says so.
- Only these stop the whole script: an unnamed step, a state without `now_ms`, a trace without a `tick` step, a `tick` that does not move time, ticks of different sizes, a node with no state record, and a bound `set_plant`, `fault_on` or `fault_off` that moves time. `tick_ms` is a required positive field, so a spec that moves time only in other actions gets no script. `slop trace` then keeps the ITF trace, prints `no LARP script for this trace: <reason>` and exits 0. `slop trace --itf` exits 1.

### Serial OTA

A node takes a new app over its console port while its app runs. The controller console is UART0 through the CH343 bridge. The ESP32-C3 nodes use USB Serial/JTAG. No radio is used: ESP-NOW holds channel 1, and the nodes join no access point.
`firmware/common/slop_ota` is the board side. `slop ota` is the host side. The bench is not updated this way: the server holds its port.

The host sends frames. Integers are little endian:

```
"SOTA"  type u8  seq u16  len u16  payload[len]  crc32 u32
```

| Type | seq | Payload |
| --- | --- | --- |
| 1 BEGIN | 0 | size u32, then the SHA-256 of the image (32 bytes). 36 bytes in all. |
| 2 DATA | 1 to n | the next `len` bytes of the image, 1 to 1024 |
| 3 END | n + 1 | none |
| 4 ABORT | 0 | none. The board drops the transfer. |

- `crc32` is the zlib CRC-32 of type, seq, len and payload.
- The board answers each frame with one line: `@O {"seq":3,"ok":true}`, or `@O {"seq":3,"ok":false,"err":"crc"}`. BEGIN and END add `"slot":"ota_1"`.
- `err` is one of `crc`, `len`, `type`, `state`, `seq`, `size`, `slot`, `pending_verify`, `begin`, `write`, `sha256`, `image`, `end`, `boot`. After `crc` or `len` the host sends the same frame again. Every other error ends the transfer.
- The parser refuses a header with `len` above 1024 at once (`len`). After a bad CRC it looks for the magic again from the next byte, so a cut frame can take the next frame with it. The host resends both.
- Stop and wait: the host sends the next frame only after the answer. A repeated DATA frame is acked again and not written twice. A new BEGIN starts over.
- The board writes the inactive slot with `esp_ota_begin`, `esp_ota_write` and `esp_ota_end`. At END it checks the size and the SHA-256, then `esp_ota_end` checks the image. Only then it calls `esp_ota_set_boot_partition`, answers and restarts.
- The new slot boots `PENDING_VERIFY`. The node's health check marks it valid and prints `@O {"valid":"ota_1"}` with the running slot. Otherwise the bootloader rolls back at the next reset.
- Opening or closing the port can reset the board, and a reset of a `PENDING_VERIFY` app rolls it back. So `slop ota` keeps the port open after END until the `valid` line of the new slot, for at most 60 s. A `valid` line of the old slot means the new app failed and the board rolled back.
- `slop ota` exits 0 when the new slot is valid, 1 when the board refused or the transfer failed and the board still runs its old app, and 3 when END was sent but the outcome is unknown. After an error before END it sends ABORT. After END it never does.
- The board refuses BEGIN with `pending_verify` while its running app is not marked valid yet.
- The board drops a frame that stops for 500 ms, and a transfer with no good frame for 30 s.
- ESP log lines and `@O` lines share the port with the frames. The host reads only `@O` lines. The board finds frames by the magic and the CRC.
- No authentication: anyone with the USB cable can flash the board, as with esptool. The SHA-256 guards the transfer, not the source.
- The OTA code makes no safety decision and is not a fault or a test hook. The logic keeps running during a transfer.

### Trace

Traces come from `quint run --mbt --out-itf` in the ITF JSON format.
Do not invent another raw format.
`quint run --out-itf` also writes a trace when it finds no violation. `slop trace` fails unless `quint run` reports a violation of the invariant.
`slop trace` writes the trace to `quint/traces/<system folder>/<spec name>.itf.json`, for example `quint/traces/tank_pump/system_v1.itf.json`. The system folder is the folder of the spec. Two systems with the same spec file name write two files.
State 0 is the initial state. Do not read its `mbt::actionTaken`.
`slop trace` turns one ITF trace into a LARP script:

```json
{
  "spec": "quint/tank_pump/system_v1.qnt",
  "spec_sha256": "<hex>",
  "invariant": "safe",
  "tick_ms": 100,
  "steps": [
    { "i": 1, "t_ms": 0, "action": "set_plant", "args": { "tank": 200, "cistern": 800 },
      "expect": { "controller": { "state": "idle", "pump": false } } }
  ]
}
```

`expect` holds what each node must show after the step: its state id and its outputs.
`unbound_actions` lists `{ "i": <step>, "action": <name> }` for every step with no bench `@C` command. It is left out when empty.
See the spec action to `@C` command mapping in [Bench serial log](#bench-serial-log) for how each field is read from the trace.

### Report

The server signs one JSON object per board. Keys are sorted. No extra whitespace.

| Field | Meaning |
| --- | --- |
| `version` | Report format version. Now 1. |
| `created_at` | RFC 3339 time. |
| `node`, `lang` | Node name and logic language from `slop.toml`. |
| `spec_sha256` | Hash of the system spec file and every file it imports, sorted by path. |
| `hardware_sha256` | Hash of the board's KiCad schematic and PCB files, sorted by path. Only for a node with a KiCad project. |
| `logic_sha256` | Hash of the node's generated logic file. |
| `firmware_sha256`, `firmware_md5`, `firmware_size` | Hashes and size of the app image that `slop build` made. |
| `chip_id` | Base MAC from eFuse, read over USB. |
| `quint_version`, `idf_version`, `rustc_version`, `gen_version` | Tool versions. `rustc_version` only for Rust nodes. `gen_version` is the generator version from the first line of the generated file. |
| `invariants` | List of `{ name, result }`. |
| `proof` | Optional. `{ backend, spec, invariant, scope, result, beta, spec_sha256 }`. `backend` is `veil`. `spec` and `scope` state what the proof covers. `result` is `proved` or `not_proved`; a `skipped` record is left out. `beta` is `true`. A `spec_sha256` that differs from the current spec and proof files marks the proof stale. |
| `traces` | List of `{ id, result, steps, divergence, test_level? }`. `result` is `pass` or `fail`. `test_level` is optional: `model`, `emulator`, `dev_board`, or `made_board`. |
| `not_tested` | Optional list of strings naming what was not tested. Left out when empty. |
| `known_risks` | Optional list of strings naming known risks. Left out when empty. |
| `verdict` | `pass` only if every trace passes. |
| `key_id`, `signature` | Ed25519 signature over the canonical JSON. |

Each LARP run maps its named outcome to the report `result` and CLI exit code in one table:

| Outcome | Meaning | Report `result` | Exit code |
| --- | --- | --- | --- |
| `reproduces_bug` | Counterexample trace: boards followed the trace to the end. | `fail` | `1` |
| `leaves_trace` | Counterexample trace: boards left the trace within one tick of the host-replay divergence step and on the node host replay names. | `pass` | `0` |
| `matches` | Non-counterexample trace: boards followed the trace to the end. | `pass` | `0` |
| `differs` | Boards diverged from a non-counterexample trace, or diverged from a counterexample at a different step or on a different node than host replay. | `fail` | `1` |
| `no_verdict` | Run incomplete, bench/setup error, zero compared fields, or compared step ratio below 50%. | none | `3` |

The web app checks a report against the board:

1. It checks the Ed25519 signature in the page, over the canonical JSON of the report, with `signing.pub` from the key folder of `slop report sign`. The `key_id` must name that key.
2. It connects with esptool-js. This resets the board.
3. It reads the chip ID, the partition table and `otadata`, to find the app slot that boots.
4. It runs `flashMd5sum` over `firmware_size` bytes of that slot. The flasher stub computes the hash, not the app.
5. It compares the chip ID and the MD5 with the report. A mismatch shows the report as red.

The page shows green only when every check passes. A check that cannot run, for example a browser without Ed25519, leaves the report unverified. A signed `verdict` of `fail` is red even when the board matches.

## How to work

1. **Issue first.** Search open and closed issues and pull requests before you start:

   ```sh
   gh issue list --state all --search "<words>"
   gh pr list --state all --search "<words>"
   ```

   Use the issue you find. Create a new one only if none exists.
2. **Assign.** Assign an issue to the person who works on it, and a pull request to its author.
   An issue with no assignee is an open idea, question or problem. Anyone can take it: assign yourself first.
3. **One issue per pull request.** Keep the diff small. Put `Closes #<n>` in the body.
4. **Before the merge.** Rebase on `main`, regenerate, pass [local hooks and cloud CI](#local-hooks-and-cloud-ci) and run a review that matches the risk of the change: one reviewer for a small change, a full review for security, OTA, signing, the bench or a v0 interface. Fix every blocker it finds.
5. **Merge.** Run `gh pr merge --squash --delete-branch`.
6. **Stop and ask a person** for an install, a hardware action, a secret or a v0 interface change.

The labels `must`, `should` and `nice` give the priority. Work on `must` first.

### Shared files

- **`cli/src/main.rs`.** A new command adds one enum variant and one match arm that calls `<module>::run`. Put all other code in the module.
- **Lockfiles and generated files.** Regenerate them after a rebase: `cargo update -w`, `pnpm install`, `slop gen`. Never merge them by hand.
- **v0 interfaces.** The ESP-NOW frame, the bench log line, the trace JSON and the report fields live in this file. A change gets the `interface` label, a `!` in the commit type and a person's approval.
- **The rig.** It is not always connected. Run `slop devices` first. If a board is missing, stop and ask a person; never treat a missing board as a pass. One agent uses the boards at a time.

### Lessons

- A spec or generator change rewrites the banner of every generated file. Regenerate after every rebase.
- Opening a serial port resets the board. Keep one port open and wait for the boot line before you send a command.
- The first `quint run` downloads the Rust evaluator from GitHub without a token. A shared IP can hit the rate limit (`QNT516`). Keep `~/.quint` and retry later.
- Merge through GitHub, never with a local merge and a push to `main`. A local merge leaves the pull request closed while its code is on `main`.

### Open questions

Answer a question in the issue that touches it, then remove it here.

1. `slop larp` verifies `@L {"t":...,"ev":"fw","node":"...","sha256":"..."}` against `out/<node>/manifest.json` (and enforces it with `--require-firmware-match`). Firmware emission of `ev:"fw"` on the real boards still waits for the next rig flash and OTA run.
2. `now_ms` is a 32-bit millisecond counter. It wraps after 24.8 days.
3. HELLO and OTA frames have no authentication.
4. The spec restarts a node on the next tick. A real board needs 1 s or more.
5. Once `hardware/tank` lands, its PCB pins IO3 and IO4 need a check on the real board.
6. Which test points and faults must every custom board expose? For example: power cut, sensor open or short, stuck output, reset line.
7. Should the test gateway become a custom board with relays and a logic analyzer? Deferred: the Waveshare bench serves for now.
8. How does LARP drive a board with no ESP-NOW gateway?
9. Which off-the-shelf parts does SLOP support first, and where does that list live?
10. Which manufacturers does SLOP prepare files for?
11. `slop ui` (planned): one local page served by the CLI, for many fast iterations by developers and end users. It shows each stage as done, stale or blocked, with its test level. It flashes and tests boards and holds the agent chat with the SLOP tools and skills. No hosted app and no separate download.
12. Board view (planned): an interactive 3D view of the board from the KiCad files. A click sends the agent structured context: reference, footprint, pad, net and test point. Never a screenshot. How does it share data with the KiCad plugin?
13. Starter kit (planned): a simple SLOP test board with an ESP32, a logic analyzer input and relays or isolated switches. It replaces the Waveshare bench for fault injection. Which analyzer chip, and how many channels?

## Commits and pull requests

Use [Conventional Commits 1.0.0](https://www.conventionalcommits.org/en/v1.0.0/):

```
<type>(<scope>): <subject>

<body>

<footer>
```

- Types: `feat`, `fix`, `docs`, `refactor`, `test`, `build`, `ci`, `chore`, `perf`. Use `ci` for the CI workflow, git hooks and local check scripts.
- Scope: the part you changed: `quint`, `cli`, `app`, `plugins`, `controller`, `tank`, `cistern`, `bench`, `common`, `hardware`, `mechanical`. Leave it out when the change touches many parts.
- Subject: imperative mood, lower case, no period, at most 50 characters.
- Body: wrap at 72 columns. Say what changed and why, not how.
- A change to a version 0 interface adds `!` after the scope and a `BREAKING CHANGE:` footer.
- Put `Closes #<issue>` in the footer.
- Commit a regenerated file in the same commit as the spec or generator change that caused it.
- The pull request title uses the same format as the commit subject. Pull requests merge with squash, so the title becomes the commit on `main`.

Examples:

```
feat(quint): add 3 s freshness rule to controller v2
fix(bench): send an ack for a command that fails to parse
refactor(common)!: widen the slop_msg_t value to 32 bits
docs: add commit rules to AGENTS.md
```

## Definition of done

A change is done when all of these hold:

1. `slop check` passes for the spec in `slop.toml`. The v1 trace still fails.
2. `slop gen --check` passes.
3. `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` pass if `cli/` or `firmware/common/slop_ota` changed. `cargo test` also runs the C host tests of `slop_ota` (`firmware/common/slop_ota/host_test/run.sh`).
4. Every changed firmware project builds: `idf.py build` for C, `cargo build --release` for Rust.
5. `slop hw check <node>` passes for every changed board in `hardware/`.
6. The trace replay result is in the pull request: which traces pass and fail, on `slop replay host` for each changed node, and on the boards if the change touches firmware or the bench. When the rig is not connected, the pull request says which test level it reached (model or emulator) and links the issue for the board run.
7. The pull request lists the exact commands you ran.

An item that does not exist yet skips its check. For example, item 5 skips until a board lands in `hardware/`.

### Local hooks and cloud CI

GitHub Actions runs `.github/workflows/ci.yml` on pull requests, pushes to `main` and a daily schedule.
Git hooks in `.githooks/` run fast local checks before commits and pushes.
`pnpm install` turns the hooks on with `git config core.hooksPath .githooks`.

- On pull requests, CI filters by changed paths and runs `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, Rust unit and integration tests split across three parallel jobs, `slop gen --check`, `scripts/validate-skills.mjs`, `scripts/validate-skills.test.mjs` and `pnpm --filter app test`.
- On `main` and the daily schedule, CI also runs `slow-e2e`: the full `tank_pump` v1 trace test and `slop check`.
- Firmware builds (`idf.py`), `slop emu`, `slop prove` and `slop hw check` do not run in CI; run them locally and record the results in the pull request body.
- `pre-commit` checks the staged files in a few seconds: no secret or key, `cargo fmt --check` for Rust, `quint typecheck` for Quint, a syntax check for JavaScript and Python, and `slop gen --check` when a spec, the manifest, the generator or a generated file changes.
- `pre-push` shares `CARGO_TARGET_DIR` across worktrees under `.git/slop-target` and caches passing subtree hashes under `.git/slop-hook-cache` when the checked paths are clean (set `SLOP_NO_HOOK_CACHE=1` to bypass).
- For Rust changes, `pre-push` runs `cargo clippy`, `cargo test --bins` and the integration test binaries affected by the changed modules; CI runs the full Rust test matrix.
- `pre-push` also runs `pnpm --filter app test` for `app`, `node --test scripts/validate-skills.test.mjs` for `plugins/`, the MCP server or Quint specs, and `slop check` for `quint/` or `slop.toml`.
- The hooks print which `slop` binary they run. Rebuild it after a rebase.
- A missing tool prints `skip:` and the reason. A hook never passes or fails silently.
- Keep tests lean but hard on the rules. Run the minimal useful check first: build, then the fast tests of the part you changed. Add a test only when it guards a hard rule or a v0 interface. Do not overtest.
- `--no-verify` is for a draft pull request only. Never merge a pull request whose last push skipped the hooks or whose CI is red.
- Hardware evidence (a board replay, a relay click, an OTA run) goes in the pull request body.

## Honest limits

Keep these true in docs and in the UI:

- The check is against the model. It is not a proof of the firmware.
- The Lean proof is also about the model. Quint's Veil backend is new, so every proof result is beta.
- `slop prove` proves `pump_fresh` on the controller_v2 wrapper only. It does not prove the system invariant `safe`, the network, the plant or the firmware.
- The emulator boots an image. It does not model the radio between boards. Only the real bench tests the network.
- KiCad rule checks find rule errors. They do not find a wrong circuit idea.
- Replay covers only the traces we choose.
- The C and Rust generators are not verified. A host replay of both on one trace is a cross-check, not a proof.
- Spec integers are unbounded. Generated code uses 32-bit integers. The spec must keep values in range.
- The plant is a simulation. Analog behavior and fine timing are out of scope.
- A signed report is evidence. It is not a certification.
- The bench relay drops out 1 s (`CMD_TIMEOUT_MS`) after the last PUMP_CMD, so a silent controller is not exempt from `safe`. Only `stuck_pump` is exempt while it is on: a stuck contact defeats the timeout.
- Time on the boards is an int32 in milliseconds and wraps after about 24.8 days. The spec keeps every age it compares within that range: the plant forgets a stale PUMP_CMD, so a wrapped age cannot revive it.
- The spec models a power cut and restart of the tank and the cistern (`power`). It does not model a restart of the controller or the bench.
- In the spec a node whose power returns reports on the next tick. A real node must boot and hear a bench HELLO first, about 1 s or more. A LARP step right after power returns has this known timing gap. `slop replay host` gives no verdict on such a trace (exit code 3): it cannot restart the node logic.
- `slop replay host` reads each node input from the first source that applies, per action that calls `step`: `now_ms` (its value after the step), a literal in the call, a `nondet` pick of the step, a system variable (its value before the step), a value that replay computes from these, then a node state field with the same name and type.
- Quint keeps one pick per `nondet` name and step. A name that one step can bind more than once, in the action, around it, beside it in an `all` or in a condition, counts as an input that replay does not know: the pick may be the other one. So does a name that a `nondet` in a `val` or a `def` of the step binds. Give the bindings different names.
- A pick or a system variable wins over a node state field with the same name. A `val`, a `nondet` or a parameter that hides a system variable is not that variable.
- When the verdict depends on any other input, replay names the input and gives no verdict (exit code 3). A sum-type input of that kind, and a pick or a variable that does not fit its input, stop at once with exit code 3.
- An input that the action computes is not in the trace. Replay computes it from system variables before the step, picks of the step and literals: `+`, `-`, `*`, comparisons, `and`, `or`, `not`, `implies`, `iff`, `if`, `match`, records and their fields, `val`, constants, helper calls, the `step` of another module, and an input record built outside the call. It also follows an action that several actions share, with the arguments of each. Ints are exact in 64 bits.
- Replay does not compute sets, maps, lists, `/`, `%`, `^`, `next`, `==` on records, a variant with a payload, an operator passed as a value, an int beyond 64 bits, an input outside 32 bits, a `nondet` that the trace holds no pick for, a `nondet` name that one step can bind more than once, or anything built on what the `step` under test returns. It also computes nothing when the action does not store the state of exactly one `step` call: under an `any`, under an `if` it cannot decide, with two calls that differ, or when a part that it does not compute can call `step` too. If one step of an action in the trace fails, the input counts as not computed on all of them.
- To make such an input readable, write the input record inline in the action that calls `step` and pick exactly that value: `nondet x = Set(expr).oneOf()`, then pass `x`. The model does not change. A system variable works only for a value the state before the step already holds: one set in the same action feeds the step one tick late.
- Replay can still give a false `PASS` when the action does not store the state that `step` returns, as in `node' = if (powered) r.state else node`, and in three rarer cases (#239). `slop check` of the new spec does not have this limit.
- A trace names one action per step. When an action around it or beside it in an `all` can also call the `step` of the node, replay gives no verdict (exit code 3).
- For an int or bool input that stays unknown, replay tries a few sample values. A sample is not a proof, so there is no verdict (exit code 3) even when all of them agree. Two verdicts do not depend on the value and stay: the node logic is the same in both specs (`NOT INVOLVED`), and the logic of the spec that made a counterexample follows it to the violation (`FAIL`).
- Replay gives the logic what `--spec` passes. For an input that the spec of the trace also has, that can be another value: a new limit, another variable, the fixed logic of another node. Then, up to the step that decides, the run does not show what the logic does with it: no verdict (exit code 3). An input that the spec of the trace lacks is judged only when the trace holds its value, so not when it is a literal, a constant or a computed value. This holds for a trace without a violation too: when `--spec` passes such a value, the trace must name a spec of this project in `#meta.source`. The same node logic in both specs still gets its verdict.
- A trace of an older spec can lack fields that `--spec` added to the node `State`. `slop replay host` then takes the node state from the variable that the system spec declares as the node's `State`, starts the new fields from the `init` of the node module, and compares only the fields the trace has. It prints the others as `not compared`: a field missing from the trace cannot be judged.
- It does so only when the system spec gives the new fields the values the logic gives them: action `init` sets the variable to `<alias>::init` as it is, and each action in the trace sets it to `<alias>::step(<var>, ...).state` where replay steps the node and keeps it unchanged elsewhere. A `.with`, a spread, an `if` or any other write gives no verdict (exit code 3), with the missing fields and the action.
- The spec holds reorder and delay frames more simply than the bench. A held frame goes out after its hold time. The delay queue has no size limit.
