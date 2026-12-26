//! Bench `@L` log parser, `@C` command formatter, and serial transport abstraction.

use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use serialport::SerialPort;

/// Incoming serial log lines longer than this without `\n` are discarded.
pub const MAX_LINE_BYTES: usize = 4096;
/// Bench `@C` command buffer holds at most 255 bytes before `\n`.
pub const MAX_CMD_BYTES: usize = 255;

const LOG_PREFIX: &str = "@L ";
const CMD_PREFIX: &str = "@C ";
const BAUD_RATE: u32 = 115_200;

/// One structured event emitted by the bench on `@L `.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "ev", rename_all = "lowercase")]
pub enum Event {
    Msg {
        t: i64,
        src: String,
        dst: String,
        #[serde(rename = "type")]
        kind: String,
        seq: u8,
        val: u16,
        act: String,
    },
    Plant {
        t: i64,
        tank: u16,
        cistern: u16,
        pump: bool,
    },
    Ack {
        t: i64,
        id: u32,
        ok: bool,
    },
    Fault {
        t: i64,
        kind: String,
        #[serde(default)]
        node: Option<String>,
        on: bool,
    },
    Relay {
        t: i64,
        ch: i32,
        on: bool,
    },
    /// Firmware SHA-256 reported by a board or the bench.
    Fw {
        t: i64,
        node: String,
        sha256: String,
    },
}

impl Event {
    pub fn t_ms(&self) -> i64 {
        match self {
            Event::Msg { t, .. }
            | Event::Plant { t, .. }
            | Event::Ack { t, .. }
            | Event::Fault { t, .. }
            | Event::Relay { t, .. }
            | Event::Fw { t, .. } => *t,
        }
    }
}

/// Parses one raw serial line. Non-`@L` lines and lines over `MAX_LINE_BYTES`
/// return `Ok(None)`. Malformed `@L ` JSON returns an error.
pub fn parse_line(line: &str) -> Result<Option<Event>> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed.len() > MAX_LINE_BYTES {
        return Ok(None);
    }
    let Some(payload) = trimmed.strip_prefix(LOG_PREFIX) else {
        return Ok(None);
    };
    let ev: Event = serde_json::from_str(payload)
        .with_context(|| format!("invalid @L event JSON: {payload}"))?;
    Ok(Some(ev))
}

/// Formats a LARP step action (or `"clear"`) into a bench `@C ` command line
/// ending with `\n`.
pub fn format_cmd(id: u32, action: &str, args: &Map<String, Value>) -> Result<String> {
    let payload = match action {
        "set_plant" => {
            let tank = req_u16(args, "tank")?;
            let cistern = req_u16(args, "cistern")?;
            json!({
                "id": id,
                "cmd": "plant",
                "tank": tank,
                "cistern": cistern,
            })
        }
        "fault_on" | "fault_off" => {
            let kind = req_str(args, "kind")?;
            let on = action == "fault_on";
            let mut obj = Map::new();
            obj.insert("id".into(), json!(id));
            obj.insert("cmd".into(), json!("fault"));
            obj.insert("kind".into(), json!(kind));
            if let Some(node) = args.get("node") {
                let name = node
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("{action}: `node` must be a string"))?;
                obj.insert("node".into(), json!(name));
            }
            obj.insert("on".into(), json!(on));
            Value::Object(obj)
        }
        "clear" => json!({
            "id": id,
            "cmd": "clear",
        }),
        other => bail!("unsupported bench command action `{other}`"),
    };

    let body = format!("{CMD_PREFIX}{payload}");
    ensure!(
        body.len() <= MAX_CMD_BYTES,
        "bench command exceeds {MAX_CMD_BYTES} bytes ({} bytes): {body}",
        body.len()
    );
    Ok(format!("{body}\n"))
}

fn req_u16(args: &Map<String, Value>, key: &str) -> Result<u16> {
    let raw = args
        .get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| anyhow::anyhow!("missing integer argument `{key}`"))?;
    u16::try_from(raw).with_context(|| format!("argument `{key}` out of u16 range: {raw}"))
}

fn req_str<'a>(args: &'a Map<String, Value>, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("missing string argument `{key}`"))
}

/// Transport between `slop larp` and the bench (real serial port or fake bench).
pub trait Link {
    /// Reads the next line (without trailing `\r\n`), returning `Ok(None)` if
    /// `timeout` expires before a full line arrives.
    fn read_line(&mut self, timeout: Duration) -> Result<Option<String>>;
    /// Writes a complete `@C ...\n` line to the bench.
    fn write_line(&mut self, line: &str) -> Result<()>;
}

/// Real USB serial link to the bench board at 115200 baud.
pub struct SerialLink {
    port: Box<dyn SerialPort>,
    buf: Vec<u8>,
    discard_until_nl: bool,
}

impl SerialLink {
    pub fn open(path: &str) -> Result<Self> {
        let port = serialport::new(path, BAUD_RATE)
            .timeout(Duration::from_millis(25))
            .open()
            .with_context(|| format!("cannot open bench serial port {path}"))?;
        Ok(Self {
            port,
            buf: Vec::with_capacity(256),
            discard_until_nl: false,
        })
    }
}

impl Link for SerialLink {
    fn read_line(&mut self, timeout: Duration) -> Result<Option<String>> {
        let deadline = Instant::now() + timeout;
        let mut chunk = [0u8; 256];

        loop {
            if let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let raw: Vec<u8> = self.buf.drain(..=pos).collect();
                if self.discard_until_nl {
                    self.discard_until_nl = false;
                    continue;
                }
                let mut slice = raw.as_slice();
                if let Some(rest) = slice.strip_suffix(b"\n") {
                    slice = rest;
                }
                if let Some(rest) = slice.strip_suffix(b"\r") {
                    slice = rest;
                }
                return Ok(Some(String::from_utf8_lossy(slice).into_owned()));
            }

            if self.buf.len() > MAX_LINE_BYTES {
                self.buf.clear();
                self.discard_until_nl = true;
            }

            if Instant::now() >= deadline {
                return Ok(None);
            }

            match self.port.read(&mut chunk) {
                Ok(0) => {}
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(err)
                    if err.kind() == io::ErrorKind::TimedOut
                        || err.kind() == io::ErrorKind::WouldBlock => {}
                Err(err) => return Err(err).context("serial read failed"),
            }
        }
    }

    fn write_line(&mut self, line: &str) -> Result<()> {
        self.port
            .write_all(line.as_bytes())
            .context("serial write failed")?;
        self.port.flush().context("serial flush failed")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_line_handles_all_event_variants_and_ignores_logs() {
        assert_eq!(parse_line("I (123) bench: ready").unwrap(), None);

        let msg = parse_line(
            r#"@L {"t":1234,"ev":"msg","src":"tank","dst":"controller","type":"LEVEL","seq":7,"val":420,"act":"fwd"}"#,
        )
        .unwrap();
        assert_eq!(
            msg,
            Some(Event::Msg {
                t: 1234,
                src: "tank".into(),
                dst: "controller".into(),
                kind: "LEVEL".into(),
                seq: 7,
                val: 420,
                act: "fwd".into(),
            })
        );

        let plant =
            parse_line(r#"@L {"t":1400,"ev":"plant","tank":930,"cistern":410,"pump":true}"#)
                .unwrap();
        assert_eq!(
            plant,
            Some(Event::Plant {
                t: 1400,
                tank: 930,
                cistern: 410,
                pump: true,
            })
        );

        let ack = parse_line(r#"@L {"t":1451,"ev":"ack","id":12,"ok":true}"#).unwrap();
        assert_eq!(
            ack,
            Some(Event::Ack {
                t: 1451,
                id: 12,
                ok: true,
            })
        );

        let fault =
            parse_line(r#"@L {"t":1450,"ev":"fault","kind":"node_down","node":"tank","on":true}"#)
                .unwrap();
        assert_eq!(
            fault,
            Some(Event::Fault {
                t: 1450,
                kind: "node_down".into(),
                node: Some("tank".into()),
                on: true,
            })
        );

        let relay = parse_line(r#"@L {"t":1300,"ev":"relay","ch":3,"on":true}"#).unwrap();
        assert_eq!(
            relay,
            Some(Event::Relay {
                t: 1300,
                ch: 3,
                on: true,
            })
        );

        let fw_hash = "a".repeat(64);
        let fw = parse_line(&format!(
            r#"@L {{"t":1310,"ev":"fw","node":"controller","sha256":"{fw_hash}"}}"#
        ))
        .unwrap();
        assert_eq!(
            fw,
            Some(Event::Fw {
                t: 1310,
                node: "controller".into(),
                sha256: fw_hash,
            })
        );
    }

    #[test]
    fn parse_line_drops_overlong_lines() {
        let huge = format!("@L {}", "x".repeat(MAX_LINE_BYTES + 10));
        assert_eq!(parse_line(&huge).unwrap(), None);
    }

    #[test]
    fn format_cmd_encodes_plant_fault_and_clear() {
        let mut plant_args = Map::new();
        plant_args.insert("tank".into(), json!(400));
        plant_args.insert("cistern".into(), json!(1000));
        let plant = format_cmd(1, "set_plant", &plant_args).unwrap();
        assert!(plant.starts_with("@C "));
        assert!(plant.ends_with('\n'));
        let v: Value = serde_json::from_str(plant.strip_prefix("@C ").unwrap().trim()).unwrap();
        assert_eq!(
            v,
            json!({"id": 1, "cmd": "plant", "tank": 400, "cistern": 1000})
        );

        let mut fault_args = Map::new();
        fault_args.insert("kind".into(), json!("node_down"));
        fault_args.insert("node".into(), json!("tank"));
        let fault = format_cmd(2, "fault_on", &fault_args).unwrap();
        let v: Value = serde_json::from_str(fault.strip_prefix("@C ").unwrap().trim()).unwrap();
        assert_eq!(
            v,
            json!({"id": 2, "cmd": "fault", "kind": "node_down", "node": "tank", "on": true})
        );

        let mut global_fault = Map::new();
        global_fault.insert("kind".into(), json!("stuck_pump"));
        let off = format_cmd(3, "fault_off", &global_fault).unwrap();
        let v: Value = serde_json::from_str(off.strip_prefix("@C ").unwrap().trim()).unwrap();
        assert_eq!(
            v,
            json!({"id": 3, "cmd": "fault", "kind": "stuck_pump", "on": false})
        );

        let clear = format_cmd(4, "clear", &Map::new()).unwrap();
        let v: Value = serde_json::from_str(clear.strip_prefix("@C ").unwrap().trim()).unwrap();
        assert_eq!(v, json!({"id": 4, "cmd": "clear"}));
    }
}
