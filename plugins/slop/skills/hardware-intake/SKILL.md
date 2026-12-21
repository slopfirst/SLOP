---
name: hardware-intake
description: Decide if a SLOP system needs new boards and a case, before the safety questions. Use at the start of a design chat, and again when the user changes a board, a sensor, an actuator or where a board sits.
---

# Hardware intake

Find out what each node does and where it lives. End with a clear decision:
new boards yes or no, case yes or no, and the reason. Then always go to the
`safety-questions` skill.

## Questions

The questions are in [questions.json](questions.json). The file format is in
the `slop-pipeline` skill, section "Question files". Ask them in file order,
one per `ask_user` call, and wait for each answer.

- `scope: "system"`: ask once.
- `scope: "node"`: ask once for each node named in the answer to `nodes`,
  in the order the user named them. Finish all node questions for one node
  before the next node.
- Build the `ask_user` input as the `slop-pipeline` skill says, in "Asking":
  `question` is the `prompt` with `{node}` replaced by the node name, then the
  `help`, then the unit if there is one. `choices` is `answer.choices` for a
  choice question, and left out otherwise.
- Handle each `ask_user` outcome as "Asking" says: `decline` or `cancel` stops
  this stage, and after `asked_in_chat` you end your turn: the user's next
  message is the answer.
- Node names must match `^[a-z][a-z0-9_]{0,31}$`. If the user gives another
  name, say why and ask `nodes` again.
- The environment questions after `env_location` ask about the harshest place.
  The case material and the IP target are chosen for that place, so they are
  safe for every board.
- If the user answers `unsure` to `stock_board_fit`, ask what the node needs
  that the board may lack, then ask `stock_board_fit` again. This counts as a
  re-ask. After 2 re-asks, record the answer as "no, assumed" and say so in
  the decision.
- An unanswered environment question takes the harsh outdoor choice (outdoors
  in the open, in sun, the widest temperature range the user gave, water jets)
  and is marked as an assumption in the decision. Immersion is never assumed:
  ask.

The stock boards:

| Board | Chip | Good for |
| --- | --- | --- |
| Waveshare ESP32-S3-Touch-LCD-7 | ESP32-S3 | a controller with a 7 inch 800x480 touch screen |
| ESP32-C3 mini board | ESP32-C3 | a small sensor or actuator node |
| Waveshare ESP32-S3-ETH-8DI-8RO | ESP32-S3 | 8 relays and 8 isolated digital inputs. The demo uses it as the bench |

## Decision

Apply the `decision` rules in [questions.json](questions.json). They hold the
material rule, the softening points and the IP table. Do not restate them
from memory: read them from the file.

Write the decision for the user in this form, then wait for them to agree:

```text
Hardware decision
- New boards: <yes or no>. <node>: <board, or what the stock board lacks>, ...
- Case: <yes, for <nodes>, or no>. Material: <material>, because <reason>.
- IP target: <code>, because <reason>. This is a target. Only a test gives a rating.
- Assumptions: <answers you assumed, or none>
- Follow-ups: <board design for <nodes>, or none>
- Next: safety questions.
```

If new boards is yes, record the board design as a follow-up and still go to
the safety questions. Board design is out of scope for these skills. The
safety questions and the spec need only the node names and their inputs and
outputs.

## Limits

- This stage picks boards and a case. It does not check a circuit. A custom
  board is a KiCad project in `hardware/<node>/`. The user checks it outside
  this chat: you have no tool for it. KiCad rule checks find rule errors.
  They do not find a wrong circuit idea.
- RF design is out of scope. The stock boards use modules with certified
  antennas.
