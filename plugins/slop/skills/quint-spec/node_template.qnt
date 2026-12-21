// Template of a node module for the SLOP generator.
//
// Copy it to quint/<system>/<node>.qnt, rename the module to the node name
// from slop.toml, then replace the example signal `reading` and the example
// actuator `out_on` with the node's own. It follows the generator subset in
// AGENTS.md ("Spec rules for node modules"). `node scripts/validate-skills.mjs`
// typechecks this file.
module node {
  // One box per value in the state diagram. The first value is the safe state.
  type Mode = Safe | Active

  type State = {
    mode: Mode,
    // Last reading and when it arrived, on this board's clock.
    reading: int,
    reading_at_ms: int,
    // False until the first reading arrives. A missing reading is not a zero.
    has_reading: bool,
  }

  type Input = {
    // Time is an input. Logic never reads a clock.
    now_ms: int,
    // A message with `reading` arrived in this step.
    reading_msg: bool,
    reading: int,
  }

  type Output = {
    out_on: bool,
  }

  // A reading older than this is lost. From the stale_data answer.
  pure val FRESH_MS = 3000
  // Switch on below ON_BELOW, stay on below OFF_AT. From the hazard and
  // timing_limits answers. The gap keeps the output from chattering.
  pure val ON_BELOW = 500
  pure val OFF_AT = 750

  // From the restart_state answer: start safe, with no reading.
  pure val init: State = {
    mode: Safe,
    reading: 0,
    reading_at_ms: 0,
    has_reading: false,
  }

  pure def is_fresh(s: State, now_ms: int): bool =
    s.has_reading and now_ms - s.reading_at_ms <= FRESH_MS

  pure def step(s: State, i: Input): { state: State, out: Output } =
    val r = if (i.reading_msg) { ...s, reading: i.reading, reading_at_ms: i.now_ms, has_reading: true } else s
    val below = match r.mode {
      | Safe => r.reading < ON_BELOW
      | Active => r.reading < OFF_AT
    }
    val on = is_fresh(r, i.now_ms) and below
    { state: { ...r, mode: if (on) Active else Safe }, out: { out_on: on } }
}
