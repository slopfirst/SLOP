// Heater logic: trusts every reading, so a broken sensor keeps it heating.
module heater {
  type Mode = Off | Heating
  type State = { mode: Mode, temp: int }
  type Input = { now_ms: int, temp: int }
  type Output = { heat: bool, vent: bool }

  pure val TEMP_LOW = 18
  pure val TEMP_HIGH = 22

  pure val init: State = { mode: Off, temp: 20 }

  pure def step(s: State, i: Input): { state: State, out: Output } = {
    val mode = match s.mode {
      | Off => if (i.temp < TEMP_LOW) Heating else Off
      | Heating => if (i.temp >= TEMP_HIGH) Off else Heating
    }
    { state: { mode: mode, temp: i.temp }, out: { heat: mode == Heating, vent: i.temp > TEMP_HIGH } }
  }
}
