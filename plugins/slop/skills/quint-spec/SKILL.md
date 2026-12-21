---
name: quint-spec
description: Write the Quint spec of a SLOP system from the safety answers - one node module per board in the generator subset, a plant module and a system spec with named actions and the invariants. Use after the user agrees to the invariant list, and whenever a spec change is needed.
---

# Quint spec

You write spec text. The generator turns each node module into firmware logic.
You never write the logic itself, and you never edit a generated file.

## Files

For a system called `<system>`, all in `quint/<system>/`:

- one node module per node, named like the node in `slop.toml`;
- one plant module, which the bench runs as its simulation;
- one system spec that imports them all, adds time, the network and faults,
  and holds the invariants.

Keep a version of the spec that must break the invariant, so the check can
show a real trace. The demo keeps `system_v1.qnt` (stale-reading bug) next to
`system_v2.qnt` (fixed). Both are thin wrappers over `system_common.qnt`,
which holds the shared model: the plant, the network, time, the faults and
the invariants. Only the controller module differs.

No tool writes these files. You propose the full text of each file, with its
path, and every `slop.toml` change in the chat. The app writes them only after
the user presses Apply. See "Files" in the `slop-pipeline` skill.

Every module and node name must match `^[a-z][a-z0-9_]{0,31}$`.

## Node module rules

The generator accepts only this subset. It rejects anything else with an
error that names the line.

- Define `type State`, `type Input`, `type Output`, `pure val init: State` and
  `pure def step(s: State, i: Input): { state: State, out: Output }`.
- `State` has a field `mode` of a named sum type, for example
  `type Mode = Off | On`. The state diagram draws one box per value.
- `Input` has `now_ms: int`. Time is an input. The logic never reads a clock.
- Types: `bool`, `int`, sum types without payload, records of these, and
  aliases such as `type Level = int`. No `str`, no inline sum types.
- Expressions: `+`, `-`, `*`, unary `-`, comparisons, `and`, `or`, `not`,
  `if`, `match`, record literals, field access and record update
  (`{ ...r, f: v }` and `r.with("f", v)`). No `/`, `%` or `^`.
- `==` and `!=` work on `bool`, `int` and sum types, not on records.
- A `match` covers every value, with one arm each or a final `_` arm.
- `pure val` and `pure def` helpers at module level are fine, with a type on
  every parameter. `val` bindings work at the top of a body or a branch, not
  in the middle of an expression. No local operators, no lambdas.
- No sets, maps, lists, `nondet`, actions or temporal operators. These belong
  in the system spec.
- No record field named like a C keyword or macro: `bool`, `true`, `false`,
  `NULL`, `int`, `typeof`, `INT32_MAX` and the like.
- `int` becomes a 32-bit signed integer, and integer literals must fit in 32
  bits. Keep every value far inside that range.
- No fault, test hook or debug switch in a node module. Faults live in the
  bench.

The plant module follows the same rules, except that it needs no `mode` and
no `now_ms`.

[node_template.qnt.txt](node_template.qnt.txt) follows these rules. Start from it.

## Map answers to the spec

| Answer | Spec part |
| --- | --- |
| `safe_state` | the first value of `Mode`, and the output in that mode |
| `sensor_loss` | a `has_<reading>: bool` field, false in `init` |
| `stale_data` | `FRESH_MS` in the node, `<reading>_at_ms` in `State`, `SAFE_FRESH_MS` in the system spec |
| `restart_state` | `init` |
| `hazard`, `timing_limits` | thresholds in the node, the limit in the plant, `TICK_MS` in the system spec |
| `comm_loss` | `CMD_TIMEOUT_MS` in the plant, fault actions in the system spec |
| `manual_override` | an `Input` field, and the invariant that still holds |

## Demo: tank and pump

These excerpts come from `quint/tank_pump/`. The skills check
(`scripts/validate-skills.mjs`) fails if one no longer matches its file.

A node that only reports. It makes no safety decision:

<!-- source: quint/tank_pump/tank.qnt -->
```quint
  pure def step(s: State, i: Input): { state: State, out: Output } =
    match s.mode {
      | Boot =>
        { state: { mode: Run, last_ms: i.now_ms }, out: { send: true, level: i.sim } }
      | Run =>
        if (i.now_ms - s.last_ms >= PERIOD_MS)
          { state: { mode: Run, last_ms: i.now_ms }, out: { send: true, level: i.sim } }
        else
          { state: s, out: { send: false, level: i.sim } }
    }
```

The controller. A reading counts only while it is fresh (`stale_data`), and
only after one has arrived (`sensor_loss`). The output carries each reading's
freshness, so the screen shows the same rule that stops the pump:

<!-- source: quint/tank_pump/controller_v2.qnt -->
```quint
  pure def step(s: State, i: Input): { state: State, out: Output } =
    val t = if (i.tank_msg) { ...s, tank: i.tank, tank_at_ms: i.now_ms, has_tank: true } else s
    val r = if (i.cistern_msg) { ...t, cistern: i.cistern, cistern_at_ms: i.now_ms, has_cistern: true } else t
    val tank_fresh = r.has_tank and i.now_ms - r.tank_at_ms <= FRESH_MS
    val cistern_fresh = r.has_cistern and i.now_ms - r.cistern_at_ms <= FRESH_MS
    val fresh = tank_fresh and cistern_fresh
    val tank_ok = match r.mode {
      | Off => r.tank < TANK_ON
      | On => r.tank < TANK_OFF
    }
    val pump_on = fresh and tank_ok and r.cistern > CISTERN_MIN
    val after = { ...r, mode: if (pump_on) On else Off }
    { state: after, out: { pump: pump_on, tank_fresh: tank_fresh, cistern_fresh: cistern_fresh } }
```

The system spec imports each node module under a name. `import controller.*`
fails, because every node module defines `State` and `step`. The shared model
imports the nodes that do not change between versions:

<!-- source: quint/tank_pump/system_common.qnt -->
```quint
  import tank as T from "./tank"
  import cistern as K from "./cistern"
  import plant as P from "./plant"
  import network.* from "./network"
```

Each version picks its controller and binds it to the shared actions:

<!-- source: quint/tank_pump/system_v2.qnt -->
```quint
  import controller as C from "./controller_v2"
  import plant as P from "./plant"
  import network.* from "./network"
  import system_common.* from "./system_common"

  action init = init_with(C::init)
  action tick = tick_with(C::step)
```

Every action has a name. An anonymous branch gives an empty action name in the
trace and breaks replay:

<!-- source: quint/tank_pump/system_v2.qnt -->
```quint
  action step = any {
    set_plant,
    tick,
    fault_on,
    fault_off,
  }
```

The invariants. `safe` reads the true level in the plant (`hazard`).
`pump_fresh` lists the conditions under which the pump may run (`safe_state`,
`sensor_loss`, `stale_data`):

<!-- source: quint/tank_pump/system_common.qnt -->
```quint
  val safe = overflow_exempt or plant.tank <= P::TANK_MAX

  // The pump is on only if the tank reading is fresh and below the maximum,
  // and the cistern reading is above the minimum. "Fresh" is the age since
  // the reading arrived, the only age the controller can measure.
  val pump_fresh =
    ctrl_pump implies all {
      ctrl.has_tank,
      now_ms - ctrl.tank_at_ms <= SAFE_FRESH_MS,
      ctrl.tank < P::TANK_MAX,
      ctrl.has_cistern,
      ctrl.cistern > SAFE_CISTERN_MIN,
    }
```

`overflow_exempt` is true while a fault that no controller can beat is on,
such as `stuck_pump`, and while its effects run out. Say this whenever you
explain `safe`.

The relay drops out when its commands stop (`comm_loss`):

<!-- source: quint/tank_pump/plant.qnt -->
```quint
  pure val CMD_TIMEOUT_MS = 1000
```

## Time and the step budget

- The system spec moves time with a named `tick` action of fixed size, for
  example `TICK_MS = 100`.
- A check covers at most `max_steps` times `TICK_MS` of spec time. Propose a
  `[quint] max_steps` in `slop.toml` so that every timeout in the spec can
  expire, with room for the hazard to develop. The demo uses 400 steps, 40 s:
  its v1 overflow needs about 25 s. Until the change is applied, pass the same
  value as `max_steps` to `check` and `trace`.

## Then

Show the user the spec text, the `slop.toml` changes and the invariants in
plain words. When they agree, every UNCONFIRMED value is confirmed or
replaced, and the files are in place, call `check`. Then follow the stages in
the `slop-pipeline` skill. If `check` or `generate` fails, follow "When a step
fails" there: at most 3 spec edits for one failing step.
