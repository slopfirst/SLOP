---
name: safety-questions
description: Ask the user the safety questions of a SLOP system, one at a time, and turn the answers into a short list of invariants. Use after the hardware decision and before writing any spec. The themes follow IEC 61508, IEC 61511 and IEC 60730.
---

# Safety questions

Ask before you propose a spec. Never propose a spec, a threshold or a time
before the user has answered the question it comes from.

## How to ask

- The questions are in [questions.json](questions.json). The file format is in
  the `slop-pipeline` skill, section "Question files". Ask them in file order,
  one per `ask_user` call, and wait for each answer.
- Build the `ask_user` input as the `slop-pipeline` skill says, in "Asking":
  `question` is the `prompt`, then the `help`, then the unit if there is one.
  `choices` is `answer.choices` for a choice question, and left out otherwise.
- Handle each `ask_user` outcome as "Asking" says. `decline` or `cancel` stops
  this stage. After `asked_in_chat` you end your turn: the user's next message
  is the answer.
- Use the node names and the inputs and outputs from the hardware stage in
  your words. For example, say "the pump" rather than "the actuator".
- If an answer has no number where the question needs one, ask for the number.
- If an answer contradicts an earlier one, say which two answers clash and ask
  which one holds.
- Re-ask a question at most 2 times. Then record it as unanswered. If the
  question has `required: true`, stop and tell the user that the spec cannot
  be written without it. Otherwise go on and list it under "Not modelled".
- If the user does not know a value, you may offer the demo value as a
  starting point. Record it as UNCONFIRMED. It goes in the "Unconfirmed
  values" list below, and the user must confirm or replace it before `check`
  runs on the proposed spec.

## Themes

The themes are paraphrased. Name the standard, never quote it.

| Standard | Scope, in short | Themes used here |
| --- | --- | --- |
| IEC 61508 | Functional safety of electrical, electronic and programmable electronic safety-related systems. The base standard. | hazard, safe state, faults of sensors and communication, restart, timing, safety integrity level (SIL 1 to 4) |
| IEC 61511 | Functional safety of safety instrumented systems in the process industry. | the same themes for plant processes, plus bypass and manual override, and process safety time |
| IEC 60730 | Automatic electrical controls for household and similar use. | hazard of the controlled appliance, software classes A, B and C |

## Produces targets

Each question has a `produces` list: the spec parts its answer becomes. A
`target` must be one of these. `scripts/validate-skills.mjs` reads this table.

| Target | Spec part |
| --- | --- |
| `invariant` | a named `val` in the system spec. The invariant list holds these. |
| `invariant_condition` | one condition inside the `all { }` of an invariant. |
| `node_constant` | a `pure val` in a node module. See the `quint-spec` skill. |
| `node_state` | a field of `State` in a node module. |
| `node_input` | a field of `Input` in a node module. |
| `node_init` | the `init` value of a node module. |
| `node_type` | a type in a node module, such as `Mode`. |
| `plant` | a rule in the plant module, which the bench runs. |
| `plant_constant` | a `pure val` in the plant module. |
| `system_constant` | a `pure val` in the system spec. |
| `system_spec` | an action or a fault in the system spec. |
| `manifest` | a setting in `slop.toml`. You propose it in the chat; you do not write it. |
| `record` | a fact to keep in the chat. It does not change the spec. |

## From answers to invariants

When the last question is answered, build the list:

1. Keep it short: one invariant per hazard, plus one per actuator for the
   conditions under which it may leave its safe state.
2. State each invariant over values that exist in the spec. The hazard
   invariant reads the true value in the plant, never a sensor reading.
3. Give each invariant a name, one plain sentence, its Quint expression and the
   ids of the answers it came from.
4. Name the invariant that goes into `slop.toml`. For the demo it is `safe`.
5. If an answer asks for a feature the spec does not model, such as a restart
   in the middle of a run, say so in the list. Do not drop it silently.
6. List every UNCONFIRMED value with the question it belongs to.

Show the list to the user in this form, then wait for them to agree:

```text
Invariants
1. <name>: <one sentence>.
   Quint: <expression>
   From: <question ids>
Node rules (not invariants, but the invariants depend on them)
- <node>: <rule>. From: <question ids>
Not modelled
- <answer the spec does not cover, and why>
Unconfirmed values
- <NAME> = <value> (UNCONFIRMED, demo value). From: <question id>
Target level: <answer>. A goal, not an assessment.
```

If "Unconfirmed values" is not empty, ask the user to confirm or replace each
value. Mark each one confirmed only when the user says so. Then go to the
`quint-spec` skill.

## Limits

- These questions are a guide for a design chat. They are not a hazard and
  risk analysis, and they do not assign or confirm a safety integrity level.
- The invariants are checked against the model, not against the firmware.
