Title: <component>: <what goes wrong, in plain words>

**<One sentence: the fault, the output that stays on, and the physical effect.>**

At `<commit>`, in `<file>:<line>`:

- <what the code does when the fault comes>
- <why the output keeps its unsafe level>
- <which guard does not run: stop, cutoff, timeout>

### Steps to reproduce

1. <normal start>
2. <the fault>
3. <the command or the wait that should stop it>

Expected: <the safe output>.
Actual: <the unsafe output, and for how long>.

### Suggested fix

<Two or three lines: what the decision must do on the fault. Add a short diff in the repo's own language only when it is clear.>

<details><summary>Quint model check</summary>

Rule checked: <the invariant in plain words>.

```text
<the invariant line from the spec>
```

The current logic breaks the rule (Quint simulation, <samples> samples x <steps> steps, seed <seed>):

```text
<the last state of the trace, trimmed to the fields that matter>
[violation] Found an issue (<time>).
  ❌ <invariant>
```

With the fix, the same check holds.

</details>

<details><summary>Generated logic</summary>

SLOP generated `logic.c` and `logic.h` from the fixed spec. The firmware keeps its drivers, reads its inputs, calls `logic_step` and writes the output.

```text
<the first line of logic.c>
```

</details>

<details><summary>Emulator</summary>

The firmware targets the <ESP32-S3 or ESP32-C3>. With the fix, its image boots in the Espressif emulator (`esp-emu` <version>): <the ready line>. This shows only that it boots. The emulator runs no sensor and no fault.

</details>

---

<sub>Found with [SLOP](https://github.com/slopfirst/SLOP) · `slop <version>` · [Quint](https://github.com/informalsystems/quint) 0.35.0 · <date>. This is a check of a model of the code, not a proof of the firmware.</sub>
