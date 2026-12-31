<h1 align="center"><img src="docs/assets/slop-banner.svg" width="100%" alt="SLOP: Spec, Logic, Observe, Prove"></h1>

<p align="center">
  <a href="https://slopfirst.com"><img alt="Website" src="https://img.shields.io/badge/website-slopfirst.com-2a6a9b?style=flat-square"></a>
  <a href="docs/claude-code-plugin.md"><img alt="Claude Code plugin" src="https://img.shields.io/badge/Claude_Code-plugin-2a6a9b?style=flat-square"></a>
  <a href="https://quint.sh"><img alt="Spec in Quint" src="https://img.shields.io/badge/spec-Quint-2a6a9b?style=flat-square"></a>
  <a href="cli/"><img alt="CLI in Rust" src="https://img.shields.io/badge/cli-Rust-2a6a9b?style=flat-square&logo=rust"></a>
  <a href="firmware/"><img alt="Firmware on ESP-IDF" src="https://img.shields.io/badge/firmware-ESP--IDF-2a6a9b?style=flat-square&logo=espressif"></a>
  <a href="https://slopfirst.com/reported/"><img alt="Receipts of the fixes merged upstream" src="https://img.shields.io/badge/merged_upstream-see_the_receipts-17171a?style=flat-square"></a>
</p>

<p align="center"><b>Firmware verification and audits for makers of embedded products.</b><br>
A safety spec in. Firmware logic, a fault-injected test on real boards and a signed report out.</p>

<!-- slop:audit-record:start -->
<p align="center"><a href="https://slopfirst.com/reported/"><img src="docs/assets/audit-record.svg" width="100%" alt="Audit record: 142 projects audited, 830k GitHub stars combined, 174 results stamped (87 confirmed), 107 fix PRs opened upstream, 32 merged, 15 issues accepted. Numbers as of 2026-12-31."></a></p>

We pointed it at open-source firmware: 142 projects audited, 107 fix PRs opened upstream, 32 merged so far.

Audit record: 142 projects audited, 830k GitHub stars combined, 174 results stamped (87 confirmed), 107 fix PRs opened upstream, 32 merged, 15 issues accepted. Numbers as of 2026-12-31.
<!-- slop:audit-record:end -->

## Audit your firmware

SLOP looks for safety bugs in the firmware you already have, and proves each one on your real source.
It reads C, C++ and Rust, for any chip.
You get the bugs, the fixes, and a record of what was tested and what was not.

These are the standards we work toward.
No ready rule pack exists yet for any of them:

| Standard | What it covers | Rule pack |
| --- | --- | --- |
| IEC 60730 Annex H | Software in appliance controls | Planned |
| EN 18031 | Cybersecurity of radio equipment sold in the EU | Planned |
| CRA Annex I | Cybersecurity of products with digital elements sold in the EU | Planned |

Today we write the rules for each product by hand.
The result is evidence for your test lab, not a certification.
Only an accredited body certifies.

[What you get, how it works and what it does not cover](https://slopfirst.com/firmware-audit/).
To ask for an audit, write to [contact@slopfirst.com](mailto:contact@slopfirst.com).

## How SLOP works

SLOP turns a safety spec into firmware logic.
It then tests that firmware on real boards, with injected faults.
Every board gets a signed test report.

SLOP tests the whole system, not one board alone.
Sensors, network, controller and actuators run together, and the test checks how they interact.

SLOP is a generic pipeline.
The tank and pump system in `quint/tank_pump/` is only the [demo](#demo-tank-and-pump).
Any system works: one Quint module per node, a system spec and a `slop.toml`.

Today the pipeline starts from a Quint spec: check and prove, generate logic, build, flash, LARP, report.
The agent never writes the safety logic.
A deterministic generator writes the logic from the spec, for each board, in C or Rust.

In the app you can go back to any stage.
A change in one stage marks every later stage as stale, and the agent runs them again.

## Where SLOP is going

The end goal is a full engineering pipeline, from a vague idea to a tested board.
Most of it does not exist yet.
This table shows what runs today and what is planned.

| Stage | Today | Planned |
| --- | --- | --- |
| Idea and questions | The chat asks safety questions before a spec | Requirements, a block diagram and draft invariants in plain words |
| Board design | `slop hw check` runs the KiCad rule checks. No custom board is in the repo yet | The agent designs from supported parts and reference blocks. A KiCad plugin connects to SLOP |
| Test points | None | The agent finds where the board can fail and suggests test points with a reason. A person decides |
| Spec and check | Quint check, trace and a beta Lean proof | The same, earlier for an audit |
| Firmware | Generated logic in C or Rust, glue by the agent, `esp-emu` boot | The same |
| Manufacturing | None | Files for a manufacturer. Files only, no order |
| Tests | Trace replay and fault injection on the demo bench | Tests on the made board through its test points |
| Report | Signed, with traces and hashes | Adds the test level of each result, what was not tested and the known risks |
| Local app | Stage states, flashing and board checks in the web app | `slop ui`: one local page from the CLI. It shows each stage as done, stale or blocked, with its test level. It flashes and tests boards, and it has the agent chat with the SLOP tools and skills |
| Starter kit | The Waveshare relay bench from the demo | A simple SLOP test board: an ESP32, a logic analyzer input and relays or isolated switches for power cuts and glitches. It shows in the 3D board view |
| Board view | None | An interactive 3D view of the board. A click sends the agent the part, pad, net and test point from the KiCad files, not an image |

Audit is a product on its own, and it works today.
Point SLOP at an existing firmware project.
It models the safety decision in Quint, proves the bug on the real source with a host harness and `esp-emu`, and drafts a fix.
An independent agent tries to refute each finding before anything goes upstream.
<!-- slop:audit-summary:start -->
So far: 142 projects audited, 107 fix PRs upstream, 32 merged (as of 2026-12-31). Receipts for merged fixes: [slopfirst.com/reported](https://slopfirst.com/reported/).
<!-- slop:audit-summary:end -->

Two paths share the pipeline:

- **Design:** a new board or system. The agent and KiCad come first. Quint then checks the firmware of the system, for example a sensor mesh.
- **Audit:** an existing project. Quint comes first. Works today. Planned: fault injection on the real board, through the starter kit.

Two labels stay separate:

- **Maturity** of a design: Concept, Prototype (dev board) or Product (made board).
- **Test level** of a result: model, emulator, dev board or made board. A result never claims a higher level than it reached.

Scope of the design path: ESP32 only, because `esp-emu` can boot its firmware.
Other boards are out of scope for now.
An audit has no such limit: the proof runs in a host harness on a computer, so it takes firmware for any chip.
Only firmware for the ESP32 also boots in the emulator.

## Pipeline

```mermaid
flowchart TD
  A["1 Idea<br/>what the system does, where it lives,<br/>safety questions"]
  Q{"New boards<br/>needed?"}
  subgraph HW["HARDWARE, optional"]
    H1["2 Schematic and PCB<br/>KiCad, rule checks, pin map"]
    H2["3 Case, if asked (planned)<br/>material from the environment"]
  end
  subgraph S["SPEC"]
    B["4 Spec<br/>Quint model and invariants"]
    C["5 Check and prove<br/>find a breaking trace,<br/>Lean proof (beta)"]
  end
  subgraph L["LOGIC"]
    D["6 Generate<br/>logic per board, C or Rust,<br/>state diagrams"]
    E["7 Compile<br/>ESP-IDF, boot test in the emulator"]
    F["8 Flash<br/>esptool-js from Chrome"]
  end
  subgraph O["OBSERVE"]
    G["9 LARP replay<br/>whole system on real boards,<br/>trace and faults"]
  end
  subgraph P["PROVE"]
    R["10 Signed report<br/>spec, hardware, firmware, chip, verdict"]
  end
  A --> Q
  Q -- yes --> H1 --> H2 --> B
  Q -- no --> B
  B --> C --> D --> E --> F --> G --> R
  G -. "board differs from trace: fix the spec" .-> B

  classDef agent fill:#fde68a,stroke:#b45309,color:#000
  classDef tool fill:#dbeafe,stroke:#1d4ed8,color:#000
  classDef board fill:#bbf7d0,stroke:#15803d,color:#000
  class A,Q,H1,H2,B agent
  class C,D,E,R tool
  class F,G board
```

- Amber: an AI agent works here. It never writes safety logic.
- Blue: a deterministic tool works here.
- Green: a real board takes part.

| Phase | What happens |
| --- | --- |
| Hardware | Only when the system needs its own boards. A board comes from scripts in [KiCad](https://www.kicad.org); no custom board is in the repo yet, and an agent design flow is planned. KiCad checks the electrical and layout rules. The pin map for the firmware comes from the netlist, so no agent types a pin number. A case is planned. Its material will follow the environment: for example, a PLA case in the sun on a farm can soften. |
| Spec | You design the system in chat with the agent: boards, sensors, actuators, nodes and the firmware split. The agent asks safety questions. It writes a [Quint](https://quint.sh) spec and the `slop.toml`. Quint searches for a trace that breaks an invariant. A Lean proof through Quint's Veil backend (beta) shows that the invariant holds in every reachable state. |
| Logic | Each board has its own part of the spec. A generator turns each part into C or Rust logic and a state diagram. `slop build` compiles the firmware and `slop emu` boots each image in Espressif's emulator. The browser flashes it. |
| Observe | **LARP** (Live-Action Replay of Proof traces) replays the trace on the real boards, as one system. It injects faults. The web app shows board and trace side by side. |
| Prove | The server signs a report: spec hash, hardware hash, firmware hash, chip ID, tool versions, proof, invariants and trace results. The web app checks the report against the board. |

## Bench

The bench below runs the demo. A person sets it up for demos and board runs; it is not connected all the time.
Another system has other nodes and another plant model.

```mermaid
flowchart LR
  Browser["Browser<br/>chat, diagram, live log"]
  Server["Server<br/>agent, Quint, build, signing"]
  Browser <-->|WebSocket| Server

  subgraph Rig["Bench rig: ESP-NOW radio, one shared 5 V bus"]
    Tank["Tank node<br/>ESP32-C3<br/>runs its logic"]
    Cistern["Cistern node<br/>ESP32-C3<br/>runs its logic"]
    Bench["Bench board<br/>ESP32-S3-ETH-8DI-8RO<br/>hub, log, plant model, faults,<br/>pump relay, power relays"]
    Ctrl["Controller<br/>ESP32-S3 with 7 inch screen<br/>runs its logic"]
    Tank <--> Bench
    Cistern <--> Bench
    Bench <--> Ctrl
  end

  Server <-->|"USB serial<br/>log and commands"| Bench
  Browser -->|"USB flash<br/>Web Serial"| Ctrl
```

The bench board is test equipment, not part of the product.
It does three things:

- It collects all information in one place. All ESP-NOW traffic goes through it. It logs every message to the server.
- It injects faults. It can drop, delay, duplicate or reorder a message, or silence a node.
- It can switch boards off. Its relays can cut a board's 5 V feed, to test a real power loss.

The test is about how the sensors, the network and the controller interact:

- The bench simulates the tank and the cistern. It sends each sensor node its simulated level.
- The bench relay is the pump. It clicks when the controller asks for the pump.
- Each board runs logic generated from its own part of the spec, in C or Rust.
- The two C3 nodes and the controller share one 5 V bus.
- Faults live in the bench firmware. They never live in node logic.

## Demo: tank and pump

- **Invariant:** the pump runs only if the tank reading is fresh and below the maximum, and the cistern is above the minimum.
- **v1:** LARP silences the tank node while the pump runs. The controller keeps the last low reading. The web app shows the true tank level from the bench, and the tank overflows there.
- **v2:** the spec adds a rule. With no fresh tank data for 3 s, the pump stops. The same trace now passes.
- **OTA check:** an untested firmware update changes the firmware hash. The report no longer matches the board and turns red.

## Repo layout

| Folder | Content |
| --- | --- |
| `slop.toml` | Manifest: the system spec and each board with its language. |
| `app/` | Web app: chat, diagram, code view, live log, devices. |
| `quint/` | Quint specs, one folder per system, and trace fixtures. |
| `cli/` | Rust `slop` CLI and MCP server. It runs every pipeline step. |
| `plugins/slop/` | Claude Code and Antigravity plugin, holding the pipeline skills and data (`plugins/slop/skills/`). |
| `firmware/` | ESP-IDF projects, one per board. The demo has controller, tank, cistern and bench. |
| `hardware/` | KiCad projects, one per custom board, with the scripts that generate them. None yet. |
| `mechanical/` | Cases, one per custom board. Planned. |
| `.agents/skills/` | Skills for agents that work on this repo. |

## Limits

- The check and the Lean proof are about the model. They do not prove the firmware.
- The Lean proof uses Quint's Veil backend, which is new. We mark every proof result as beta.
- Replay covers only the traces we choose.
- The C and Rust generators are not verified.
- Spec integers are unbounded. Generated code uses 32-bit integers.
- The plant is a simulation. Analog behavior and fine timing are out of scope.
- The emulator boots each image, but it does not model the radio between boards. Only the real bench tests the network.
- KiCad rule checks find rule errors. They do not find a wrong circuit idea.
- A signed report is evidence. It is not a certification.

## Use SLOP from Claude Code, Antigravity or MCP

SLOP is also a plugin and an MCP server that check embedded firmware for safety bugs.
They work in any repository, with Claude Code, Antigravity or another MCP-compatible agent, without the web app. See
[docs/claude-code-plugin.md](docs/claude-code-plugin.md) for install and
quickstart instructions (`claude plugin marketplace add slopfirst/SLOP` or
`agy plugin install https://github.com/slopfirst/SLOP/tree/main/plugins/slop`).

## Contributing

Tasks live in GitHub issues.
[AGENTS.md](AGENTS.md) has the repo layout, toolchain, commands, interfaces and rules.
It also shows how to add a new system.
For anything else, write to [contact@slopfirst.com](mailto:contact@slopfirst.com).

## License

SLOP is licensed under the [Apache License 2.0](LICENSE).
Third-party files that ship with their own license file keep that license.
