<h1 align="center"><img src="docs/assets/slop-banner.svg" width="100%" alt="SLOP: Spec, Logic, Observe, Prove"></h1>

<p align="center">
  <a href="https://slopfirst.com"><img alt="Website" src="https://img.shields.io/badge/website-slopfirst.com-2a6a9b?style=flat-square"></a>
  <a href="docs/claude-code-plugin.md"><img alt="Claude Code plugin" src="https://img.shields.io/badge/Claude_Code-plugin-2a6a9b?style=flat-square"></a>
  <a href="https://quint.sh"><img alt="Spec in Quint" src="https://img.shields.io/badge/spec-Quint-2a6a9b?style=flat-square"></a>
  <a href="cli/"><img alt="CLI in Rust" src="https://img.shields.io/badge/cli-Rust-2a6a9b?style=flat-square&logo=rust"></a>
  <a href="firmware/"><img alt="Firmware on ESP-IDF" src="https://img.shields.io/badge/firmware-ESP--IDF-2a6a9b?style=flat-square&logo=espressif"></a>
  <a href="#audit-record"><img alt="92 projects audited" src="https://img.shields.io/badge/audited-92_projects-2a6a9b?style=flat-square"></a>
  <a href="#audit-record"><img alt="13 fixes merged upstream" src="https://img.shields.io/badge/merged_upstream-13-17171a?style=flat-square"></a>
</p>

<p align="center"><b>A safety spec in. Firmware logic, a fault-injected test on real boards and a signed report out.</b><br>
We pointed it at open-source firmware: 92 projects audited, 51 fix PRs opened upstream, 13 merged so far.</p>

<!-- slop:audit-record:start -->
<p align="center"><a href="#audit-record"><img src="docs/assets/audit-record.svg" width="100%" alt="Audit record: 93 projects audited, 431k GitHub stars combined, 115 results stamped (44 confirmed), 55 fix PRs opened upstream, 16 merged, 7 issues accepted. Numbers as of 2026-12-20."></a></p>

We pointed it at open-source firmware: 93 projects audited, 55 fix PRs opened upstream, 16 merged so far.

Audit record: 93 projects audited, 431k GitHub stars combined, 115 results stamped (44 confirmed), 55 fix PRs opened upstream, 16 merged, 7 issues accepted. Numbers as of 2026-12-20.
<!-- slop:audit-record:end -->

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
See the [audit record](#audit-record): 92 projects, 51 fix PRs upstream, 13 merged.

Two paths share the pipeline:

- **Design:** a new board or system. The agent and KiCad come first. Quint then checks the firmware of the system, for example a sensor mesh.
- **Audit:** an existing project. Quint comes first. Works today. Planned: fault injection on the real board, through the starter kit.

Two labels stay separate:

- **Maturity** of a design: Concept, Prototype (dev board) or Product (made board).
- **Test level** of a result: model, emulator, dev board or made board. A result never claims a higher level than it reached.

Scope: ESP32 only, because `esp-emu` can boot its firmware.
Other boards are out of scope for now.

## Audit record

We ran the [`slop-audit`](app-skills/slop-audit/SKILL.md) skill on open-source firmware that drives real actuators: flight controllers, 3D printers, CNC machines, chargers, insulin dosing and bootloaders.
Each result gets a SLOP stamp in [#98](https://github.com/slopfirst/SLOP/issues/98): the upstream commit, a harness on the real source, the fix, a duplicate search and an independent refuter.
Refuted results get a stamp too.
Rule 11 in [AGENTS.md](AGENTS.md#hard-rules) says what may go upstream.

Stars and PR states below are live badges. The numbers in the card above are from 2026-12-18.

### Merged upstream

Fixes merged in projects with 1,000 or more GitHub stars, most stars first.
Each merged fix gets a printed receipt on [slopfirst.com/reported](https://slopfirst.com/reported/).

<!-- slop:merged-upstream:start -->
| Project | Stars | What we checked | Fix | Receipt |
| --- | --- | --- | --- | --- |
| [arendst/Tasmota](https://github.com/arendst/Tasmota) | ![stars](https://img.shields.io/github/stars/arendst/Tasmota?style=flat-square&label=%E2%98%85&color=2a6a9b) | Fix Power0 toggle switching an interlocked relay on before the other is off | [![#25431](https://img.shields.io/github/pulls/detail/state/arendst/Tasmota/25431?style=flat-square&label=%2325431)](https://github.com/arendst/Tasmota/pull/25431) | [receipt](https://slopfirst.com/receipts/tasmota-25431.png) |
| [MarlinFirmware/Marlin](https://github.com/MarlinFirmware/Marlin) | ![stars](https://img.shields.io/github/stars/MarlinFirmware/Marlin?style=flat-square&label=%E2%98%85&color=2a6a9b) | 🐛 Arm hotend heating watch when AUTOTEMP sets a new target | [![#29022](https://img.shields.io/github/pulls/detail/state/MarlinFirmware/Marlin/29022?style=flat-square&label=%2329022)](https://github.com/MarlinFirmware/Marlin/pull/29022) | [receipt](https://slopfirst.com/receipts/marlin-29022.png) |
| [esphome/esphome](https://github.com/esphome/esphome) | ![stars](https://img.shields.io/github/stars/esphome/esphome?style=flat-square&label=%E2%98%85&color=2a6a9b) | [thermostat] Start min_cooling_off_time when leaving the drying action | [![#24277](https://img.shields.io/github/pulls/detail/state/esphome/esphome/24277?style=flat-square&label=%2324277)](https://github.com/esphome/esphome/pull/24277) | [receipt](https://slopfirst.com/receipts/esphome-24277.png) |
| [embassy-rs/embassy](https://github.com/embassy-rs/embassy) | ![stars](https://img.shields.io/github/stars/embassy-rs/embassy?style=flat-square&label=%E2%98%85&color=2a6a9b) | embassy-boot: check state in erase_dfu and write_dfu | [![#7827](https://img.shields.io/github/pulls/detail/state/embassy-rs/embassy/7827?style=flat-square&label=%237827)](https://github.com/embassy-rs/embassy/pull/7827) | [receipt](https://slopfirst.com/receipts/embassy-7827.png) |
| [adafruit/circuitpython](https://github.com/adafruit/circuitpython) | ![stars](https://img.shields.io/github/stars/adafruit/circuitpython?style=flat-square&label=%E2%98%85&color=2a6a9b) | espressif: don't raise IDFError when changing a running watchdog | [![#12121](https://img.shields.io/github/pulls/detail/state/adafruit/circuitpython/12121?style=flat-square&label=%2312121)](https://github.com/adafruit/circuitpython/pull/12121) | [receipt](https://slopfirst.com/receipts/circuitpython-12121.png) |
| [bdring/FluidNC](https://github.com/bdring/FluidNC) | ![stars](https://img.shields.io/github/stars/bdring/FluidNC?style=flat-square&label=%E2%98%85&color=2a6a9b) | Check the safety door after a soft reset | [![#1977](https://img.shields.io/github/pulls/detail/state/bdring/FluidNC/1977?style=flat-square&label=%231977)](https://github.com/bdring/FluidNC/pull/1977) | [receipt](https://slopfirst.com/receipts/fluidnc-1977.png) |
| [EdgeTX/edgetx](https://github.com/EdgeTX/edgetx) | ![stars](https://img.shields.io/github/stars/EdgeTX/edgetx?style=flat-square&label=%E2%98%85&color=2a6a9b) | fix(fw): no failsafe warning for the external module when the internal module is MULTI | [![#8281](https://img.shields.io/github/pulls/detail/state/EdgeTX/edgetx/8281?style=flat-square&label=%238281)](https://github.com/EdgeTX/edgetx/pull/8281) | [receipt](https://slopfirst.com/receipts/edgetx-8281.png) |
| [KartoffelToby/better_thermostat](https://github.com/KartoffelToby/better_thermostat) | ![stars](https://img.shields.io/github/stars/KartoffelToby/better_thermostat?style=flat-square&label=%E2%98%85&color=2a6a9b) | fix: exercise a direct valve TRV by setpoint under a mode that never writes the valve | [![#3118](https://img.shields.io/github/pulls/detail/state/KartoffelToby/better_thermostat/3118?style=flat-square&label=%233118)](https://github.com/KartoffelToby/better_thermostat/pull/3118) | [receipt](https://slopfirst.com/receipts/better-thermostat-3118.png) |
| [emsesp/EMS-ESP32](https://github.com/emsesp/EMS-ESP32) | ![stars](https://img.shields.io/github/stars/emsesp/EMS-ESP32?style=flat-square&label=%E2%98%85&color=2a6a9b) | fix: compare the Tx delay deadline in a wrap-safe way | [![#3602](https://img.shields.io/github/pulls/detail/state/emsesp/EMS-ESP32/3602?style=flat-square&label=%233602)](https://github.com/emsesp/EMS-ESP32/pull/3602) | [receipt](https://slopfirst.com/receipts/ems-esp32-3602.png) |
| [moggieuk/Happy-Hare](https://github.com/moggieuk/Happy-Hare) | ![stars](https://img.shields.io/github/stars/moggieuk/Happy-Hare?style=flat-square&label=%E2%98%85&color=2a6a9b) | fix(heater): turn the extruder off again after a load or unload in a locked pause | [![#1694](https://img.shields.io/github/pulls/detail/state/moggieuk/Happy-Hare/1694?style=flat-square&label=%231694)](https://github.com/moggieuk/Happy-Hare/pull/1694) | [receipt](https://slopfirst.com/receipts/happy-hare-1694.png) |
| [rtlopez/esp-fc](https://github.com/rtlopez/esp-fc) | ![stars](https://img.shields.io/github/stars/rtlopez/esp-fc?style=flat-square&label=%E2%98%85&color=2a6a9b) | Fix SBUS SIGNAL_LOSS resetting failsafe frame timer | [![#295](https://img.shields.io/github/pulls/detail/state/rtlopez/esp-fc/295?style=flat-square&label=%23295)](https://github.com/rtlopez/esp-fc/pull/295) | [receipt](https://slopfirst.com/receipts/esp-fc-295.png) |
| [grblHAL/core](https://github.com/grblHAL/core) | ![stars](https://img.shields.io/github/stars/grblHAL/core?style=flat-square&label=%E2%98%85&color=2a6a9b) | Fix safety door: do not resume or restore coolant with the door open | [![#1077](https://img.shields.io/github/pulls/detail/state/grblHAL/core/1077?style=flat-square&label=%231077)](https://github.com/grblHAL/core/pull/1077) | [receipt](https://slopfirst.com/receipts/grblhal-1077.png) |
| [reef-pi/reef-pi](https://github.com/reef-pi/reef-pi) | ![stars](https://img.shields.io/github/stars/reef-pi/reef-pi?style=flat-square&label=%E2%98%85&color=2a6a9b) | fix: switch the ATO pump off on Disable on alert instead of deadlocking the worker | [![#3408](https://img.shields.io/github/pulls/detail/state/reef-pi/reef-pi/3408?style=flat-square&label=%233408)](https://github.com/reef-pi/reef-pi/pull/3408) | [receipt](https://slopfirst.com/receipts/reef-pi-3408.png) |

Merged fixes as of 2026-12-20.
<!-- slop:merged-upstream:end -->

The rest of the upstream work, merged in smaller projects, still open or closed, is [at the end](#more-fixes-upstream).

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
| `app-skills/` | Skills and data for the agents that run the pipeline inside the app. |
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

## Claude Code plugin and MCP

Use SLOP from Claude Code or any MCP-compatible agent in another repository
without running the web app. See
[docs/claude-code-plugin.md](docs/claude-code-plugin.md) for install and
quickstart instructions (`claude plugin marketplace add slopfirst/SLOP`).

## More fixes upstream

<details>
<summary>Merged in smaller projects (4 PRs)</summary>

| Project | Stars | What we checked | Fix | Receipt |
| --- | --- | --- | --- | --- |
| [esp-fc](https://github.com/rtlopez/esp-fc), flight controller | ![stars](https://img.shields.io/github/stars/rtlopez/esp-fc?style=flat-square&label=%E2%98%85&color=2a6a9b) | SBUS signal loss resetting the failsafe timer | [![#295](https://img.shields.io/github/pulls/detail/state/rtlopez/esp-fc/295?style=flat-square&label=%23295)](https://github.com/rtlopez/esp-fc/pull/295) | not printed yet |
| [grblHAL](https://github.com/grblHAL/core), CNC controller | ![stars](https://img.shields.io/github/stars/grblHAL/core?style=flat-square&label=%E2%98%85&color=2a6a9b) | Resume and coolant restore with the safety door open | [![#1077](https://img.shields.io/github/pulls/detail/state/grblHAL/core/1077?style=flat-square&label=%231077)](https://github.com/grblHAL/core/pull/1077) | [receipt](https://slopfirst.com/receipts/grblhal-1077.png) |
| [reef-pi](https://github.com/reef-pi/reef-pi), aquariums | ![stars](https://img.shields.io/github/stars/reef-pi/reef-pi?style=flat-square&label=%E2%98%85&color=2a6a9b) | ATO pump left on when "Disable on alert" fires | [![#3408](https://img.shields.io/github/pulls/detail/state/reef-pi/reef-pi/3408?style=flat-square&label=%233408)](https://github.com/reef-pi/reef-pi/pull/3408) | [receipt](https://slopfirst.com/receipts/reef-pi-3408.png) |
| [kiln-controller](https://github.com/jbruce12000/kiln-controller), kilns | ![stars](https://img.shields.io/github/stars/jbruce12000/kiln-controller?style=flat-square&label=%E2%98%85&color=2a6a9b) | Autotune kept the elements on with a stale temperature reading | [![#321](https://img.shields.io/github/pulls/detail/state/jbruce12000/kiln-controller/321?style=flat-square&label=%23321)](https://github.com/jbruce12000/kiln-controller/pull/321) | [receipt](https://slopfirst.com/receipts/kiln-controller-321.png) |

</details>

<details>
<summary>Still open (16 PRs)</summary>

| Project | Stars | What we checked | Fix |
| --- | --- | --- | --- |
| [ESP-IDF](https://github.com/espressif/esp-idf), Espressif SDK | ![stars](https://img.shields.io/github/stars/espressif/esp-idf?style=flat-square&label=%E2%98%85&color=2a6a9b) | ESP-TEE rollback after a power cut during boot | [![#19649](https://img.shields.io/github/pulls/detail/state/espressif/esp-idf/19649?style=flat-square&label=%2319649)](https://github.com/espressif/esp-idf/pull/19649) |
| [zephyr](https://github.com/zephyrproject-rtos/zephyr), embedded RTOS | ![stars](https://img.shields.io/github/stars/zephyrproject-rtos/zephyr?style=flat-square&label=%E2%98%85&color=2a6a9b) | SBS charger driver: the charger mode write | [![#129509](https://img.shields.io/github/pulls/detail/state/zephyrproject-rtos/zephyr/129509?style=flat-square&label=%23129509)](https://github.com/zephyrproject-rtos/zephyr/pull/129509) |
| [ArduPilot](https://github.com/ArduPilot/ardupilot), drones | ![stars](https://img.shields.io/github/stars/ArduPilot/ardupilot?style=flat-square&label=%E2%98%85&color=2a6a9b) | Copter battery failsafe landing on a fence breach | [![#35655](https://img.shields.io/github/pulls/detail/state/ArduPilot/ardupilot/35655?style=flat-square&label=%2335655)](https://github.com/ArduPilot/ardupilot/pull/35655) |
| [IronOS](https://github.com/Ralim/IronOS), soldering irons | ![stars](https://img.shields.io/github/stars/Ralim/IronOS?style=flat-square&label=%E2%98%85&color=2a6a9b) | Thermal runaway check that could never trip | [![#2277](https://img.shields.io/github/pulls/detail/state/Ralim/IronOS/2277?style=flat-square&label=%232277)](https://github.com/Ralim/IronOS/pull/2277) |
| [INAV](https://github.com/iNavFlight/inav), drones and planes | ![stars](https://img.shields.io/github/stars/iNavFlight/inav?style=flat-square&label=%E2%98%85&color=2a6a9b) | RC-loss failsafe while soaring with the motor stopped | [![#12329](https://img.shields.io/github/pulls/detail/state/iNavFlight/inav/12329?style=flat-square&label=%2312329)](https://github.com/iNavFlight/inav/pull/12329) |
| [MCUboot](https://github.com/mcu-tools/mcuboot), bootloader | ![stars](https://img.shields.io/github/stars/mcu-tools/mcuboot?style=flat-square&label=%E2%98%85&color=2a6a9b) | Boot after an interrupted swap with unreadable headers | [![#3049](https://img.shields.io/github/pulls/detail/state/mcu-tools/mcuboot/3049?style=flat-square&label=%233049)](https://github.com/mcu-tools/mcuboot/pull/3049) |
| [OpenDTU](https://github.com/tbnobody/OpenDTU), solar inverters | ![stars](https://img.shields.io/github/stars/tbnobody/OpenDTU?style=flat-square&label=%E2%98%85&color=2a6a9b) | MQTT input for the inverter power limit | [![#3349](https://img.shields.io/github/pulls/detail/state/tbnobody/OpenDTU/3349?style=flat-square&label=%233349)](https://github.com/tbnobody/OpenDTU/pull/3349) |
| [CANopenNode](https://github.com/CANopenNode/CANopenNode), CAN stack | ![stars](https://img.shields.io/github/stars/CANopenNode/CANopenNode?style=flat-square&label=%E2%98%85&color=2a6a9b) | Heartbeat monitoring and RPDO timeouts | [![#675](https://img.shields.io/github/pulls/detail/state/CANopenNode/CANopenNode/675?style=flat-square&label=%23675)](https://github.com/CANopenNode/CANopenNode/pull/675) [![#676](https://img.shields.io/github/pulls/detail/state/CANopenNode/CANopenNode/676?style=flat-square&label=%23676)](https://github.com/CANopenNode/CANopenNode/pull/676) [![#677](https://img.shields.io/github/pulls/detail/state/CANopenNode/CANopenNode/677?style=flat-square&label=%23677)](https://github.com/CANopenNode/CANopenNode/pull/677) |
| [Crazyflie](https://github.com/bitcraze/crazyflie-firmware), nano drone | ![stars](https://img.shields.io/github/stars/bitcraze/crazyflie-firmware?style=flat-square&label=%E2%98%85&color=2a6a9b) | Emergency stop while the supervisor is in Landed | [![#1768](https://img.shields.io/github/pulls/detail/state/bitcraze/crazyflie-firmware/1768?style=flat-square&label=%231768)](https://github.com/bitcraze/crazyflie-firmware/pull/1768) |
| [ESP-Miner](https://github.com/bitaxeorg/ESP-Miner), bitcoin miner | ![stars](https://img.shields.io/github/stars/bitaxeorg/ESP-Miner?style=flat-square&label=%E2%98%85&color=2a6a9b) | Frequency raised again after repeated overheats | [![#2182](https://img.shields.io/github/pulls/detail/state/bitaxeorg/ESP-Miner/2182?style=flat-square&label=%232182)](https://github.com/bitaxeorg/ESP-Miner/pull/2182) |
| [oref0](https://github.com/openaps/oref0), insulin dosing | ![stars](https://img.shields.io/github/stars/openaps/oref0?style=flat-square&label=%E2%98%85&color=2a6a9b) | Temp basal age when glucose data is stale | [![#1492](https://img.shields.io/github/pulls/detail/state/openaps/oref0/1492?style=flat-square&label=%231492)](https://github.com/openaps/oref0/pull/1492) |
| [OpenEVSE](https://github.com/OpenEVSE/openevse_esp32_firmware), EV chargers | ![stars](https://img.shields.io/github/stars/OpenEVSE/openevse_esp32_firmware?style=flat-square&label=%E2%98%85&color=2a6a9b) | Load shaper failsafe when the live power feed goes stale | [![#1447](https://img.shields.io/github/pulls/detail/state/OpenEVSE/openevse_esp32_firmware/1447?style=flat-square&label=%231447)](https://github.com/OpenEVSE/openevse_esp32_firmware/pull/1447) |
| [homekit-ratgdo32](https://github.com/ratgdo/homekit-ratgdo32), garage doors | ![stars](https://img.shields.io/github/stars/ratgdo/homekit-ratgdo32?style=flat-square&label=%E2%98%85&color=2a6a9b) | Closing again after the opener reverses a close | [![#260](https://img.shields.io/github/pulls/detail/state/ratgdo/homekit-ratgdo32/260?style=flat-square&label=%23260)](https://github.com/ratgdo/homekit-ratgdo32/pull/260) |
| [reflow-oven](https://github.com/laenzlinger/reflow-oven), reflow oven | ![stars](https://img.shields.io/github/stars/laenzlinger/reflow-oven?style=flat-square&label=%E2%98%85&color=2a6a9b) | The SSR output after a thermocouple read error | [![#2](https://img.shields.io/github/pulls/detail/state/laenzlinger/reflow-oven/2?style=flat-square&label=%232)](https://github.com/laenzlinger/reflow-oven/pull/2) |

</details>

<details>
<summary>Closed without a merge (3 PRs)</summary>

| Project | Stars | What we checked | Fix |
| --- | --- | --- | --- |
| [WLED](https://github.com/wled/WLED), LED controller | ![stars](https://img.shields.io/github/stars/wled/WLED?style=flat-square&label=%E2%98%85&color=2a6a9b) | Current limiter estimate wrapping at 65535 mA | [![#6074](https://img.shields.io/github/pulls/detail/state/wled/WLED/6074?style=flat-square&label=%236074)](https://github.com/wled/WLED/pull/6074) |
| [F Prime](https://github.com/nasa/fprime), NASA flight software | ![stars](https://img.shields.io/github/stars/nasa/fprime?style=flat-square&label=%E2%98%85&color=2a6a9b) | Missed deadlines in the active phaser | [![#6554](https://img.shields.io/github/pulls/detail/state/nasa/fprime/6554?style=flat-square&label=%236554)](https://github.com/nasa/fprime/pull/6554) |
| [gaggimate](https://github.com/jniebuhr/gaggimate), espresso machines | ![stars](https://img.shields.io/github/stars/jniebuhr/gaggimate?style=flat-square&label=%E2%98%85&color=2a6a9b) | Thermocouple disconnect and thermal runaway | [![#1107](https://img.shields.io/github/pulls/detail/state/jniebuhr/gaggimate/1107?style=flat-square&label=%231107)](https://github.com/jniebuhr/gaggimate/pull/1107) |

</details>

<details>
<summary>Issues filed upstream (17)</summary>

- [espressif/esp-idf#19648](https://github.com/espressif/esp-idf/issues/19648)
- [nasa/fprime#6553](https://github.com/nasa/fprime/issues/6553)
- [vedderb/bldc#1009](https://github.com/vedderb/bldc/issues/1009)
- [mcu-tools/mcuboot#3048](https://github.com/mcu-tools/mcuboot/issues/3048)
- [CANopenNode/CANopenNode#672](https://github.com/CANopenNode/CANopenNode/issues/672), [#673](https://github.com/CANopenNode/CANopenNode/issues/673), [#674](https://github.com/CANopenNode/CANopenNode/issues/674)
- [mz-automation/libiec61850#635](https://github.com/mz-automation/libiec61850/issues/635)
- [openaps/oref0#1491](https://github.com/openaps/oref0/issues/1491)
- [reef-pi/reef-pi#3407](https://github.com/reef-pi/reef-pi/issues/3407), fixed by [#3408](https://github.com/reef-pi/reef-pi/pull/3408)
- [jbruce12000/kiln-controller#320](https://github.com/jbruce12000/kiln-controller/issues/320), fixed by [#321](https://github.com/jbruce12000/kiln-controller/pull/321)
- [OpenEVSE/openevse_esp32_firmware#1446](https://github.com/OpenEVSE/openevse_esp32_firmware/issues/1446)
- [laenzlinger/reflow-oven#1](https://github.com/laenzlinger/reflow-oven/issues/1)
- [EdgeTX/edgetx#8280](https://github.com/EdgeTX/edgetx/issues/8280), fixed by [#8281](https://github.com/EdgeTX/edgetx/pull/8281)
- [KartoffelToby/better_thermostat#3117](https://github.com/KartoffelToby/better_thermostat/issues/3117), fixed by [#3118](https://github.com/KartoffelToby/better_thermostat/pull/3118)
- [MitsubishiCN105ESPHome/MitsubishiCN105ESPHome#814](https://github.com/MitsubishiCN105ESPHome/MitsubishiCN105ESPHome/issues/814), fixed by [#815](https://github.com/MitsubishiCN105ESPHome/MitsubishiCN105ESPHome/pull/815)
- [moggieuk/Happy-Hare#1693](https://github.com/moggieuk/Happy-Hare/issues/1693), fixed by [#1694](https://github.com/moggieuk/Happy-Hare/pull/1694)

</details>

## Contributing

Tasks live in GitHub issues.
[AGENTS.md](AGENTS.md) has the repo layout, toolchain, commands, interfaces and rules.
It also shows how to add a new system.
For anything else, write to [contact@slopfirst.com](mailto:contact@slopfirst.com).

## License

SLOP is licensed under the [Apache License 2.0](LICENSE).
Third-party files that ship with their own license file keep that license.
