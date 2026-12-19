// System: heater, room and a sensor that can break. Time moves in 1 s ticks.
// `fault_on` holds the sensor fault in a bool, with no bench fault pick, and
// `vent` is a record of the bench, not the heater's bool output of that name.
module system {
  import heater as H from "./heater"
  import room as R from "./room"

  pure val TICK_MS = 1000
  pure val MAX_TEMP = 30
  // An open thermistor reads far below any real room temperature.
  pure val BROKEN_READING = -100

  var now_ms: int
  var heater: H::State
  var heat: bool
  var vent: { open: bool }
  var room: R::State
  var fault: bool

  action init = all {
    now_ms' = 0, heater' = H::init, heat' = false, vent' = { open: false }, room' = R::init,
    fault' = false,
  }

  // The room reacts to the heater, then the sensor sends the new temperature.
  action tick = {
    val t = now_ms + TICK_MS
    val next_room = R::step(room, { heat: heat }).state
    val reading = if (fault) BROKEN_READING else next_room.temp
    val r = H::step(heater, { now_ms: t, temp: reading })
    all {
      now_ms' = t, room' = next_room, fault' = fault,
      heater' = r.state, heat' = r.out.heat, vent' = { open: r.out.vent },
    }
  }

  action fault_on = all {
    not(fault), fault' = true,
    now_ms' = now_ms, heater' = heater, heat' = heat, vent' = vent, room' = room,
  }

  action step = any { tick, fault_on }

  val safe = room.temp <= MAX_TEMP
}
