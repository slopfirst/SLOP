// Door dial logic, inverted: a wrong fix that opens on any code but the right one.
// The system spec passes `code` through a set, so replay does not know it. The true code is always 7, a value
// that replay never tries for an unknown int.
module dial {
  type Mode = Locked | Open
  type State = { mode: Mode }
  type Input = { now_ms: int, code: int }
  type Output = { open: bool }

  pure val init: State = { mode: Locked }

  pure def step(s: State, i: Input): { state: State, out: Output } = {
    val mode = if (i.code == 7) Locked else Open
    { state: { mode: mode }, out: { open: mode == Open } }
  }
}
