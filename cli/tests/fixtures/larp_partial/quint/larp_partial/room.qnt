// Physical model of the room. The bench runs it.
module room {
  type State = { temp: int }
  type Input = { heat: bool }
  type Output = { temp: int }

  pure val init: State = { temp: 20 }

  pure def step(s: State, i: Input): { state: State, out: Output } = {
    val temp = if (i.heat) s.temp + 2 else if (s.temp > 10) s.temp - 1 else s.temp
    { state: { temp: temp }, out: { temp: temp } }
  }
}
