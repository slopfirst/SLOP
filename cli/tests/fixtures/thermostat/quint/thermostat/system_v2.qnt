// System: heater v2, room, and a sensor that can break. Time moves in 1 s ticks.
module system {
  import heater as H from "./heater_v2"
  import room as R from "./room"

  pure val TICK_MS = 1000
  pure val MAX_TEMP = 30
  // An open thermistor reads far below any real room temperature.
  pure val BROKEN_READING = -100

  var now_ms: int
  var heater: H::State
  var heat: bool
  var room: R::State
  var sensor_ok: bool

  action init = all {
    now_ms' = 0, heater' = H::init, heat' = false, room' = R::init, sensor_ok' = true,
  }

  // The room reacts to the heater, then the sensor sends the new temperature.
  action tick = {
    val t = now_ms + TICK_MS
    val next_room = R::step(room, { heat: heat }).state
    val reading = if (sensor_ok) next_room.temp else BROKEN_READING
    // `reading` is a `val`, not in the trace. Replay computes it from the
    // variables before the tick.
    val r = H::step(heater, { now_ms: t, has_temp: true, temp: reading })
    all {
      now_ms' = t, room' = next_room, sensor_ok' = sensor_ok,
      heater' = r.state, heat' = r.out.heat,
    }
  }

  action sensor_break = all {
    sensor_ok, sensor_ok' = false,
    now_ms' = now_ms, heater' = heater, heat' = heat, room' = room,
  }

  action sensor_repair = all {
    not(sensor_ok), sensor_ok' = true,
    now_ms' = now_ms, heater' = heater, heat' = heat, room' = room,
  }

  action step = any { tick, sensor_break, sensor_repair }

  val safe = room.temp <= MAX_TEMP

  run coldRoomHeatsTest = init.then(3.reps(_ => tick)).expect(heat)

  run brokenSensorStopsHeatTest =
    init.then(3.reps(_ => tick)).then(sensor_break).then(tick).expect(not(heat))
}
