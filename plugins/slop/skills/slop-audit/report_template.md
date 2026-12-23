# Local audit report: <component>

- Repo: `<repo>`
- Commit: `<commit>`
- Files modeled: `<file>:<line>`, ...

## Summary

<One sentence: the fault, the unsafe output, and the physical hazard.>

## Warnings (step 2)

- Check: `<compiler check, or skipped>`
- Result: <lead on the decision, or "no warning on the decision">

## Invariant

<The invariant in plain words.>

```text
<the invariant line from the spec>
```

## Counterexample (v1)

1. <step in the trace> (`<file>:<line>`)
2. <next step> (`<file>:<line>`)

Violated invariant: `<invariant>` (seed `<seed>`, `<samples>` samples, `<steps>` steps).

## Fix (v2)

<Short summary of the decision change in the v2 node module.>

- `check` on v2: `<holds or violated>`
- `replay_host` of v1 trace on v2: `<pass, or step where the node leaves the counterexample>`
- Generated files: `<paths, or none>`

## What the model leaves out

- <floats, drivers, timing below one tick, or other unmodeled parts>

## Honest limits

This is a check of a model of the code, not a proof of the firmware. A counterexample is real only when its path exists in the source. A v2 that holds is a checked design, not a fixed firmware.
