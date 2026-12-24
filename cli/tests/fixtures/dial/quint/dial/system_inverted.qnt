// System: door dial inverted and the lock. Time moves in 100 ms ticks.
// The dial input `code` goes through a set, which replay does not
// compute: replay cannot bind it.
module system {
  import dial as Dl from "./dial_inverted"
  import lock as L from "./lock"

  pure val TICK_MS = 100

  var now_ms: int
  var dial: Dl::State
  var open: bool
  var lock: L::State

  action init = all {
    now_ms' = 0, dial' = Dl::init, open' = false, lock' = L::init,
  }

  action tick = {
    val t = now_ms + TICK_MS
    val k = L::step(lock, { open: open }).state
    val r = Dl::step(dial, { now_ms: t, code: Set(k.code).fold(0, (_, c) => c) })
    all { now_ms' = t, dial' = r.state, open' = r.out.open, lock' = k }
  }

  action step = tick

  // The door opens within 3 ticks.
  val safe = lock.tries <= 3
}
