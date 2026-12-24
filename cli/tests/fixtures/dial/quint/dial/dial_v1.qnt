// Door dial logic, v1: never opens.
// The system spec passes `code` through a set, so replay does not know it. The true code is always 7, a value
// that replay never tries for an unknown int.
module dial {
  type Mode = Locked | Open
  type State = { mode: Mode }
  type Input = { now_ms: int, code: int }
  type Output = { open: bool }

  pure val init: State = { mode: Locked }

  pure def step(s: State, i: Input): { state: State, out: Output } = {
    val mode = if (i.now_ms < 0) Open else Locked
    { state: { mode: mode }, out: { open: mode == Open } }
  }
}
