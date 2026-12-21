---
name: slop-audit
description: Find and fix a safety bug in an existing C, C++ or Rust firmware repo with SLOP. The generated logic is C. Use when the user points at firmware they did not write with SLOP and asks whether it is safe, or asks to audit it. It triages the code, models its current logic as a v1 spec, gets a counterexample trace, checks a fixed v2 spec and generates drop-in logic.
---

# SLOP audit

You audit firmware that already exists. You do not prove the firmware.
You copy one small part of it, its safety decision, into a Quint spec.
The check then searches that model for a fault sequence that breaks a safety
rule.
A counterexample counts only after you find the same path in the real source.

Follow the rules of the `slop-pipeline` skill: its tools, how to ask, how to
recover from a failed step and its honest limits.
Write every spec with the `quint-spec` skill.

## 1. Triage

Read the repo before you model anything.
The tools in `tools.json` cannot read files.
Ask the user to paste each file you need, one file per message.

Look for a discrete safety decision that drives an actuator:

- a relay, a contactor, an SSR or a heater output
- an interlock (door, lid, flow, cover)
- a battery or charge rule that opens or closes a path
- a watchdog, a timeout or a failsafe mode
- a mode change that a user, a remote command or a profile can start

Skip code outside the generator subset of the `quint-spec` skill:

- floating-point PID, filter or DSP loops (model only their on and off
  result, as a `bool` input)
- parsers, buffers, pointer and heap logic
- the RTOS, the network stack and the drivers

Write down, for each candidate:

- the file and the function that decide the output
- the chip, because an ESP32-S3 or ESP32-C3 firmware can boot in the
  Espressif emulator
- the inputs, in integer units (for example `°C`, `mV`, `ms`)
- the actuator and the state that is safe for it
- the hazard, in one sentence

Pick one candidate. Tell the user which one and why. Ask before you go on.

## 2. Run a cheap lint

A linter is a lead, not a proof.
It finds only a bug that one expression shows, such as a 16-bit overflow.
It does not model time, state, event order or faults.
Do this step only if the user can run commands in the repo.
Use only tools that are already present. Never ask the user to install one.

Ask the user to run these on the files of the chosen candidate and to paste
the warnings that touch the decision:

- `clang -fsyntax-only -Wall -Wextra -Wconversion -Wsign-conversion -Wfloat-conversion -Wshorten-64-to-32 <file>`.
  Without `clang`, use `gcc` with the same flags except the last one.
- `cppcheck --enable=warning <file>`, only if `cppcheck` is already present.
- `semgrep --config <local-rules> <file>` for a deadline compare that can
  wrap and for an ignored scheduler return, only if `semgrep` and local rules
  are already present. Do not use remote rules; skip this step if none are
  installed.

Read each warning for the chosen output:

- A narrowing assignment, a sign mix or a float cast on an input or a limit
  is a lead. Check it in the source.
- Skip warnings in code outside the decision.
- Keep the result for the report: the command, and the lead or "no warning
  on the decision".

Model a lead in step 4, or confirm it by hand in the source.
Never report a warning as a bug.

## 3. Check every caller

Before you call it a bug, look for an outer guard.
Read, for the chosen output:

- every caller of the decision function
- every task, interrupt or timer that writes the same output
- every early `return`, `continue` or `break` that skips the write
- hardware watchdogs and their timeouts
- what the pin does on a reset, and whether a reset can come
- the docs and the setting descriptions for this behavior
- the same decision in a sibling: the original project of a fork, another
  port, an older release

Documented behavior is a design choice, not a bug.
Report it only when a default or a common setting makes it unsafe.
A sibling that handles the case shows the fix and makes it easier to accept.

A skipped write is a common bug: the output keeps its last level.
State what holds the output in the failure state, with file and line.

## 4. Model the current logic (v1)

Work in a SLOP project that the app lists, with its own `slop.toml`.
Never replace the `slop.toml` of another system.
If no free project exists, ask the user to add one.
Propose every file as the "Files" section of the `slop-pipeline` skill says.

Put the specs in `quint/<system>/`.
Use one node per board that decides, and one plant module for the physical
part (temperature, voltage, level).

In `slop.toml`:

- `spec` names the v2 system spec. Pass v1 with the `spec` parameter.
- Set `lang = "c"` on every node. A C++ or Rust firmware can link the C
  logic: `logic.h` has `extern "C"` guards.
- `target` accepts only `esp32s3` and `esp32c3`. If the audited firmware
  runs on one of them, use that chip. For any other chip, use `esp32s3` and
  tell the user that it is a placeholder.
- Set each node `project` to a folder of its own, for example `slop/<node>`.
- Add the `[bench]` table with `module`, `target` and `project`, for example
  `slop/bench`. `generate` writes the plant model there.

These folders keep `generate` out of the firmware under audit.

Copy the decision as it is, bug included.
Do not fix anything in v1.
Copy the thresholds and the timeouts from the source, scaled to integers.
Turn every skipped write into a step that keeps the old output.

This small system from the `slop` tests shows the pattern.
On a missing reading, the heater keeps the last temperature it saw:

<!-- source: cli/tests/fixtures/thermostat/quint/thermostat/heater_v1.qnt -->
```quint
  pure def step(s: State, i: Input): { state: State, out: Output } = {
    val temp = if (i.has_temp) i.temp else s.temp
```

Then add the faults that the real board can meet, as named actions:

- sensor disconnect or a fault flag
- a stale or a frozen reading
- a lost, late or repeated message
- a user or remote command during a fault
- a restart, and a 32-bit timer wrap

Each fault is a named action that sets a flag, plus one that clears it:

<!-- source: cli/tests/fixtures/thermostat/quint/thermostat/system_v1.qnt -->
```quint
  action sensor_break = all {
    sensor_ok, sensor_ok' = false,
    now_ms' = now_ms, heater' = heater, heat' = heat, room' = room,
  }
```

Write the invariant on the true physical value or on the actuator, not on what
the node believes.
State it in plain words for the user.

## 5. Find the counterexample

Call `check` on the v1 system spec. Expect `violated`.
Then call `trace` on it. It writes the ITF trace.

If `check` holds on v1, follow "When a step fails" in the `slop-pipeline`
skill.
If it still holds, the v1 model does not show the bug.
Then say so. Do not report a bug.

Walk the trace back to the source, step by step.
For each step, name the line in the firmware that does the same thing.
Report the bug only if every step has a line.
If one step needs a line that does not exist, the model is wrong: fix v1 and
run the check again.

## 6. Fix and generate (v2)

Change only the decision in a v2 node module.
Keep the plant, the faults and the invariant of v1.
For the example above, an implausible reading means a broken sensor, so heat
stops:

<!-- source: cli/tests/fixtures/thermostat/quint/thermostat/heater_v2.qnt -->
```quint
    val plausible = temp >= SENSOR_MIN and temp <= SENSOR_MAX
    val mode =
      if (not(plausible)) Fault
```

Then:

1. Call `check` on the v2 system spec. Expect `holds`.
2. Call `generate`, then `generate_check`.
3. Call `replay_host` with the v1 trace on the v2 node. The node must leave
   the counterexample.
4. Do not call `build`. `slop/<node>` holds no ESP-IDF project.

The generated logic is a drop-in for the decision only.
The firmware keeps its drivers.
Its glue reads the inputs, calls `step` and writes the outputs.
The glue makes no safety decision.

## 7. Report

Give the user:

- the repo, the commit and the files you modeled
- the lint result of step 2
- the invariant, in plain words
- the counterexample, step by step, each step with its source line
- the v2 change, and the `check` result on v2
- the generated files
- what the model leaves out (floats, drivers, timing below one tick)

For a public project, and only when the user asks for it, you may draft a
SLOP stamp v1 comment for
[slopfirst/SLOP#98](https://github.com/slopfirst/SLOP/issues/98). Show the
comment to the user first and wait for a yes before anything is posted. Never
post results for private or proprietary code. Only a `CONFIRMED` result, or a
`LATENT` one worded as a defensive fix, goes upstream, after an independent
refuter in a clean context and a person's OK.

Then draft the upstream issue from [report_template.md](report_template.md).
The maintainers do not know SLOP, so keep it short and plain:

- Put the bug, the file and line, and the steps to reproduce first.
- Write the steps as a user of the device would do them, not as spec actions.
- Put the model check in its fold. The `check` tool returns only the
  verdict. Ask the user to run `slop check --verbose` on the v1 spec and to
  paste its end. Keep only the violation lines and the trace fields that
  matter.
- Keep the "Generated logic" fold only when you offer the generated code as
  the fix. Otherwise remove it.
- Keep the "Emulator" fold only when the firmware runs on an ESP32-S3 or an
  ESP32-C3. You have no emulator tool. Ask the user to build the fixed
  firmware with the repo's own build, boot its image in `esp-emu` and paste
  the ready line. Remove the fold if it does not boot or nobody ran it.
- End with the stamp line. Copy the `slop` version (`<ver>+<hash>`) as it is
  from the first line of the generated logic file.
- Use no SLOP terms outside the folds: no v1, v2, node, plant or LARP.

Show the draft to the user.
Never post an issue or a pull request to the audited repo yourself.
The user decides.

## What the audit cost (optional)

After the audit, ask the user to run
`slop usage --round <round id> --target <owner/repo> --out out/usage.json`
in the audited repo.
The command reads their own agent logs.
It prints tokens and an estimated cost at API list prices.
When you start subagents, put this line first in each brief, so their usage is counted per audit:

`SLOP-AUDIT-TRACE: <round id> | <owner/repo> | <role>`

Keep `usage.json` local.
Add only the totals to the stamp or the report.

## Honest limits

- The check is against your model of the code, not against the code.
- A counterexample is real only when its path exists in the source.
- A v2 that holds is a checked design, not a fixed firmware. The firmware is
  fixed only after the generated logic replaces the old decision and the board
  passes its tests.
- A lint warning is a lead. A clean lint says nothing about time or faults.
- The check covers only the faults you model and the steps you allow.
