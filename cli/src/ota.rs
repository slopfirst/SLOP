//! `slop ota`: send an app image to a node over its console port, into the
//! running app. The board side is `firmware/common/slop_ota`. The frame
//! format and the exit codes live in AGENTS.md, Interfaces, Serial OTA.
//!
//! What this does not do: it proves nothing about the image beyond its
//! SHA-256, and it never writes the bootloader or the partition table.

use std::fmt;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::config::{Project, Target, need_target};
use crate::exit::{self, Code};

pub const MAGIC: &[u8; 4] = b"SOTA";
pub const MAX_PAYLOAD: usize = 1024;
/// Magic, type, seq and len.
pub const HEADER_LEN: usize = 9;
pub const CRC_LEN: usize = 4;
pub const BEGIN: u8 = 1;
pub const DATA: u8 = 2;
pub const END: u8 = 3;
pub const ABORT: u8 = 4;

/// The waits of one transfer. Tests use short ones on a fake clock.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// The board needs time to boot and start its receiver: opening a port
    /// can reset it. BEGIN is sent again until this runs out.
    pub begin_window: Duration,
    /// How long one BEGIN waits for its answer before it is sent again. After
    /// a `pending_verify` refusal the host also waits out the rest of it, so
    /// it sends at most one BEGIN per this time.
    pub begin_wait: Duration,
    /// A 1 KiB frame takes about 90 ms at 115200 baud, and a sector erase
    /// about 50 ms more. Two seconds leaves room for both.
    pub data_timeout: Duration,
    pub data_tries: u32,
    /// `esp_ota_end` reads back the whole image to check it.
    pub end_timeout: Duration,
    /// From the END ack to the `valid` line: the restart, the boot, the bench
    /// HELLO and one acked send.
    pub valid_timeout: Duration,
}

impl Timing {
    pub const REAL: Timing = Timing {
        begin_window: Duration::from_secs(20),
        begin_wait: Duration::from_secs(1),
        data_timeout: Duration::from_secs(2),
        data_tries: 5,
        end_timeout: Duration::from_secs(20),
        valid_timeout: Duration::from_secs(60),
    };
}

/// END was sent, but no answer says what the board did. It may run the old
/// app or the new one. `slop` exits 3 for it, apart from the exit code 1 of
/// a refusal, after which the board runs its old app.
#[derive(Debug)]
pub struct StateUnknown(pub String);

impl fmt::Display for StateUnknown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: the board may have switched; check the slot state once its app is \
             VALID or has rolled back",
            self.0
        )
    }
}

impl std::error::Error for StateUnknown {}

/// CRC-32 as in zlib: reflected polynomial 0xEDB88320, init and final xor
/// 0xFFFFFFFF. `crc32(b"123456789") == 0xCBF4_3926`.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// One frame: magic, type, seq, len, payload, then the CRC-32 of type to
/// payload. Integers are little endian.
pub fn encode(kind: u8, seq: u16, payload: &[u8]) -> Vec<u8> {
    assert!(payload.len() <= MAX_PAYLOAD, "payload too long");
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len() + CRC_LEN);
    out.extend_from_slice(MAGIC);
    out.push(kind);
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    out.extend_from_slice(payload);
    let crc = crc32(&out[MAGIC.len()..]);
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

/// BEGIN payload: image size, then its SHA-256.
pub fn begin_payload(image: &[u8]) -> Vec<u8> {
    let mut out = (image.len() as u32).to_le_bytes().to_vec();
    out.extend_from_slice(&Sha256::digest(image));
    out
}

/// The board's answer to one frame: `@O {"seq":3,"ok":true}`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Reply {
    pub seq: u16,
    pub ok: bool,
    #[serde(default)]
    pub err: Option<String>,
    #[serde(default)]
    pub slot: Option<String>,
}

impl Reply {
    fn err_is(&self, what: &str) -> bool {
        !self.ok && self.err.as_deref() == Some(what)
    }

    /// The board got a damaged frame: `crc`, or `len` for a header with a
    /// length above the limit. It did nothing with it, so a resend is safe.
    /// The seq of a damaged frame can be wrong, so this counts for any seq.
    fn damaged(&self) -> bool {
        self.err_is("crc") || self.err_is("len")
    }
}

/// One `@O` line from the board.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum Msg {
    Reply(Reply),
    /// `@O {"valid":"ota_1"}`: the app in that slot passed its health check.
    Valid {
        valid: String,
    },
}

/// Reads an `@O` line. Log text in front of the marker is ignored.
pub fn parse_line(line: &str) -> Option<Msg> {
    let at = line.rfind("@O ")?;
    serde_json::from_str(&line[at + 3..]).ok()
}

/// Checks that `image` is an ESP-IDF app image for `target`, not a merged
/// image or a bootloader. The board checks it again in `esp_ota_end`; this
/// fails before the transfer.
pub fn check_image(image: &[u8], target: Target) -> Result<()> {
    const APP_DESC_MAGIC: u32 = 0xABCD_5432;
    if image.len() < 36 || image[0] != 0xE9 {
        bail!("not an ESP-IDF image: the first byte is not 0xE9");
    }
    // The app description follows the 24-byte image header and the 8-byte
    // header of the first segment.
    if u32::from_le_bytes(image[32..36].try_into()?) != APP_DESC_MAGIC {
        bail!("not an app image: no app description. Pass the app .bin, not merged.bin");
    }
    let chip = u16::from_le_bytes([image[12], image[13]]);
    let want = match target {
        Target::Esp32c3 => 0x0005,
        Target::Esp32s3 => 0x0009,
    };
    if chip != want {
        bail!("image is for chip id {chip:#06x}, the node needs {want:#06x}");
    }
    Ok(())
}

/// The port as the transfer sees it, with its clock. A fake board with a fake
/// clock implements it in the tests, so no test sleeps.
pub trait Link {
    fn send(&mut self, frame: &[u8]) -> Result<()>;
    /// The next `@O` line, or `None` when `timeout` passes first.
    fn next(&mut self, timeout: Duration) -> Result<Option<Msg>>;
    /// Time since the link opened.
    fn now(&self) -> Duration;
    fn pause(&mut self, d: Duration);
}

/// How the transfer ended: the new slot, which passed its health check.
#[derive(Debug, PartialEq, Eq)]
pub struct Done {
    pub slot: String,
}

/// Sends `image`, waits until the board has selected the new slot, then until
/// the new app marks itself valid.
///
/// An error before END sends ABORT, so the board frees the slot at once; the
/// board runs its old app. After END it never sends ABORT: an END refusal
/// leaves the old app, and anything else is a [`StateUnknown`].
pub fn transfer(
    link: &mut dyn Link,
    image: &[u8],
    t: &Timing,
    progress: impl FnMut(usize, usize),
) -> Result<Done> {
    let seq_end = match send_image(link, image, t, progress) {
        Ok(seq) => seq,
        Err(e) => {
            link.send(&encode(ABORT, 0, &[])).ok();
            return Err(e);
        }
    };
    link.send(&encode(END, seq_end, &[]))?;
    // One try only: after a good END the board restarts, so a second END
    // would meet the new app and get "state". From here on the board may
    // have switched, so a port error is a StateUnknown too.
    let answer = wait_for(link, seq_end, t.end_timeout)
        .map_err(|e| StateUnknown(format!("waiting for the END answer: {e}")))?;
    let slot = match answer {
        Some(r) if r.ok => r.slot.unwrap_or_default(),
        Some(r) if r.seq == seq_end && !r.damaged() => {
            bail!(
                "END refused: {}. The board keeps its old app",
                r.err.unwrap_or_default()
            )
        }
        Some(r) => {
            return Err(StateUnknown(format!("END answered {}", r.err.unwrap_or_default())).into());
        }
        None => {
            return Err(
                StateUnknown(format!("no answer to END in {} s", t.end_timeout.as_secs())).into(),
            );
        }
    };
    wait_valid(link, &slot, t.valid_timeout)?;
    Ok(Done { slot })
}

/// BEGIN and every DATA frame. Gives the seq of END.
fn send_image(
    link: &mut dyn Link,
    image: &[u8],
    t: &Timing,
    mut progress: impl FnMut(usize, usize),
) -> Result<u16> {
    begin(link, image, t)?;
    let chunks: Vec<&[u8]> = image.chunks(MAX_PAYLOAD).collect();
    let mut sent = 0;
    for (i, chunk) in chunks.iter().enumerate() {
        let seq = u16::try_from(i + 1).context("image too large for 16-bit seq")?;
        exchange(
            link,
            &encode(DATA, seq, chunk),
            seq,
            t.data_timeout,
            t.data_tries,
        )
        .with_context(|| format!("DATA frame {seq}"))?;
        sent += chunk.len();
        progress(sent, image.len());
    }
    u16::try_from(chunks.len() + 1).context("image too large for 16-bit seq")
}

fn begin(link: &mut dyn Link, image: &[u8], t: &Timing) -> Result<()> {
    let frame = encode(BEGIN, 0, &begin_payload(image));
    let started = link.now();
    let mut last = String::from("no answer");
    while link.now() - started < t.begin_window {
        let sent_at = link.now();
        link.send(&frame)?;
        match wait_for(link, 0, t.begin_wait)? {
            Some(r) if r.ok => return Ok(()),
            // BEGIN has a fixed size, so "len" means the board expects
            // another BEGIN: resending cannot help.
            Some(r) if r.err_is("len") => bail!("BEGIN refused: len"),
            // The frame was damaged on the way: send it again at once.
            Some(r) if r.damaged() => {
                last = format!("board answered {}", r.err.unwrap_or_default())
            }
            // The app waits for its health check. That can clear by itself,
            // so try again, but at most once per `begin_wait`.
            Some(r) if r.err_is("pending_verify") => {
                last = "the running app is PENDING_VERIFY: it has not passed its health \
                        check yet (is the bench up?)"
                    .into();
                let spent = link.now() - sent_at;
                if spent < t.begin_wait {
                    link.pause(t.begin_wait - spent);
                }
            }
            Some(r) => bail!("BEGIN refused: {}", r.err.unwrap_or_default()),
            None => last = String::from("no answer"),
        }
    }
    bail!("BEGIN: {last} after {} s", t.begin_window.as_secs())
}

/// Sends `frame` until the board acks `seq`, at most `tries` times.
fn exchange(
    link: &mut dyn Link,
    frame: &[u8],
    seq: u16,
    timeout: Duration,
    tries: u32,
) -> Result<Reply> {
    let mut last = String::from("no answer");
    for _ in 0..tries {
        link.send(frame)?;
        match wait_for(link, seq, timeout)? {
            Some(r) if r.ok => return Ok(r),
            Some(r) if r.damaged() => {
                last = format!("board answered {}", r.err.unwrap_or_default());
            }
            Some(r) => bail!("board refused it: {}", r.err.unwrap_or_default()),
            None => last = format!("no answer in {} ms", timeout.as_millis()),
        }
    }
    bail!("{last}, {tries} tries")
}

/// The answer with this `seq`, or a damaged-frame answer with any seq.
fn wait_for(link: &mut dyn Link, seq: u16, timeout: Duration) -> Result<Option<Reply>> {
    let deadline = link.now() + timeout;
    loop {
        let left = deadline.saturating_sub(link.now());
        if left.is_zero() {
            return Ok(None);
        }
        match link.next(left)? {
            Some(Msg::Reply(r)) if r.seq == seq || r.damaged() => return Ok(Some(r)),
            Some(_) => {} // a late answer to an earlier frame
            None => return Ok(None),
        }
    }
}

/// Waits for the new app in `slot` to pass its health check. A `valid` line
/// from another slot means the bootloader rolled back.
fn wait_valid(link: &mut dyn Link, slot: &str, timeout: Duration) -> Result<()> {
    let deadline = link.now() + timeout;
    loop {
        let left = deadline.saturating_sub(link.now());
        if left.is_zero() {
            return Err(StateUnknown(format!(
                "{slot} was selected, but no app marked itself valid in {} s",
                timeout.as_secs()
            ))
            .into());
        }
        let msg = match link.next(left) {
            Ok(msg) => msg,
            Err(e) => return Err(StateUnknown(format!("{slot} was selected, then {e}")).into()),
        };
        match msg {
            Some(Msg::Valid { valid }) if valid == slot => return Ok(()),
            Some(Msg::Valid { valid }) => {
                bail!("the new app in {slot} failed; the board rolled back to {valid}")
            }
            Some(Msg::Reply(_)) => {}
            None => {}
        }
    }
}

/// Longest board line kept. A longer one is dropped up to its newline.
const MAX_LINE: usize = 512;

/// Splits the byte stream into lines, without the line end.
#[derive(Default)]
struct Lines {
    pending: Vec<u8>,
    skipping: bool,
}

impl Lines {
    fn push(&mut self, data: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        for &b in data {
            if b == b'\n' {
                if !self.skipping {
                    out.push(
                        String::from_utf8_lossy(&self.pending)
                            .trim_end()
                            .to_string(),
                    );
                }
                self.pending.clear();
                self.skipping = false;
            } else if !self.skipping {
                self.pending.push(b);
                if self.pending.len() > MAX_LINE {
                    self.pending.clear();
                    self.skipping = true;
                }
            }
        }
        out
    }
}

/// The real port. A reader thread splits lines; only `@O` lines reach the
/// transfer. With `echo`, the other lines (the board's log) go to stderr.
struct Serial {
    port: Box<dyn serialport::SerialPort>,
    lines: Receiver<Msg>,
    opened: Instant,
}

impl Serial {
    fn open(path: &str, echo: bool) -> Result<Self> {
        let mut port = serialport::new(path, 115_200)
            .timeout(Duration::from_millis(50))
            .open()
            .with_context(|| format!("cannot open {path}"))?;
        // Open raises DTR and RTS. RTS high with DTR low holds the chip in
        // reset (USB Serial/JTAG and the CH343 auto-reset circuit alike), so
        // drop RTS before DTR.
        port.write_request_to_send(false).ok();
        port.write_data_terminal_ready(false).ok();
        let mut reader = port.try_clone().context("cannot clone the port")?;
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut lines = Lines::default();
            let mut buf = [0u8; 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => {}
                    Ok(n) => {
                        for line in lines.push(&buf[..n]) {
                            match parse_line(&line) {
                                Some(m) => {
                                    if tx.send(m).is_err() {
                                        return;
                                    }
                                }
                                None if echo && !line.is_empty() => eprintln!("board: {line}"),
                                None => {}
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
                    Err(_) => return,
                }
            }
        });
        Ok(Self {
            port,
            lines: rx,
            opened: Instant::now(),
        })
    }
}

impl Link for Serial {
    fn send(&mut self, frame: &[u8]) -> Result<()> {
        self.port
            .write_all(frame)
            .context("cannot write to the port")?;
        self.port.flush().ok();
        Ok(())
    }

    fn next(&mut self, timeout: Duration) -> Result<Option<Msg>> {
        match self.lines.recv_timeout(timeout) {
            Ok(m) => Ok(Some(m)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(anyhow!("the port closed")),
        }
    }

    fn now(&self) -> Duration {
        self.opened.elapsed()
    }

    fn pause(&mut self, d: Duration) {
        thread::sleep(d);
    }
}

/// `slop ota <node> --port <port> <image>`.
pub fn command(project: &Project, node: &str, port: &str, image: &Path, log: bool) -> Result<()> {
    if node == "bench" {
        bail!("the bench is flashed with idf.py, not over serial OTA");
    }
    let found = project
        .manifest
        .nodes
        .iter()
        .find(|n| n.name == node)
        .ok_or_else(|| anyhow!("no node `{node}` in slop.toml"))?;
    let target = need_target(node, found.target)?;
    let bytes = fs::read(image).with_context(|| format!("cannot read {}", image.display()))?;
    check_image(&bytes, target).with_context(|| image.display().to_string())?;
    eprintln!(
        "slop: sending {} ({} bytes, sha256 {}) to {node} on {port}",
        image.display(),
        bytes.len(),
        hex(&Sha256::digest(&bytes))
    );
    let mut link = Serial::open(port, log)?;
    let started = Instant::now();
    let mut shown = 0;
    let done = transfer(&mut link, &bytes, &Timing::REAL, |sent, total| {
        let pct = sent * 100 / total;
        if pct >= shown + 10 || sent == total {
            shown = pct;
            eprintln!("slop: {pct}% ({sent} of {total} bytes)");
        }
    })
    .map_err(|e| match e.downcast_ref::<StateUnknown>() {
        Some(u) => exit::error(Code::NoVerdict, u.to_string()),
        None => e,
    })?;
    eprintln!(
        "slop: {node} runs the new app from {} and marked it valid ({:.1} s)",
        done.slot,
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    /// Test vectors shared with the C parser's host test.
    const VECTORS: &str = include_str!("../../firmware/common/slop_ota/host_test/vectors.txt");

    fn vector(name: &str) -> Vec<u8> {
        let line = VECTORS
            .lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(' '))
            .unwrap_or_else(|| panic!("no vector {name}"));
        (0..line.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&line[i..i + 2], 16).unwrap())
            .collect()
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Frame {
        kind: u8,
        seq: u16,
        payload: Vec<u8>,
    }

    /// What the parser makes of a byte stream, in order.
    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Event {
        Frame(Frame),
        BadCrc(u16),
        BadLen(u16),
    }

    /// The board's parser, byte for byte as `slop_ota_frame.c` consumes the
    /// stream: hunt the magic (a byte that breaks it may start it again), read
    /// the header, refuse a len above the limit right after the header, read
    /// payload and CRC, and after a bad CRC hunt again from the next byte. It
    /// never goes back into a frame it has read.
    fn decode_stream(bytes: &[u8]) -> Vec<Event> {
        let mut events = Vec::new();
        let mut i = 0;
        let mut got = 0;
        while i < bytes.len() {
            if got < MAGIC.len() {
                if bytes[i] == MAGIC[got] {
                    got += 1;
                } else {
                    got = usize::from(bytes[i] == MAGIC[0]);
                }
                i += 1;
                continue;
            }
            got = 0;
            let Some(head) = bytes.get(i..i + 5) else {
                break;
            };
            let seq = u16::from_le_bytes([head[1], head[2]]);
            let len = usize::from(u16::from_le_bytes([head[3], head[4]]));
            if len > MAX_PAYLOAD {
                events.push(Event::BadLen(seq));
                i += 5;
                continue;
            }
            let Some(rest) = bytes.get(i + 5..i + 5 + len + CRC_LEN) else {
                break;
            };
            let crc = u32::from_le_bytes(rest[len..].try_into().unwrap());
            if crc == crc32(&bytes[i..i + 5 + len]) {
                events.push(Event::Frame(Frame {
                    kind: head[0],
                    seq,
                    payload: rest[..len].to_vec(),
                }));
            } else {
                events.push(Event::BadCrc(seq));
            }
            i += 5 + len + CRC_LEN;
        }
        events
    }

    fn one_frame(bytes: &[u8]) -> Frame {
        match decode_stream(bytes).as_slice() {
            [Event::Frame(f)] => f.clone(),
            other => panic!("expected one frame, got {other:?}"),
        }
    }

    #[test]
    fn crc32_matches_zlib() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn encode_matches_the_shared_vectors() {
        assert_eq!(encode(DATA, 1, b"SLOP"), vector("data"));
        assert_eq!(encode(BEGIN, 0, &begin_payload(b"SLOP")), vector("begin"));
        assert_eq!(encode(END, 2, &[]), vector("end"));
        assert_eq!(encode(ABORT, 0, &[]), vector("abort"));
        let max: Vec<u8> = (0..MAX_PAYLOAD).map(|i| i as u8).collect();
        assert_eq!(encode(DATA, 3, &max), vector("data_max"));
        assert_eq!(encode(DATA, 1, &[]), vector("data_empty"));
    }

    #[test]
    fn decode_follows_the_c_rules_on_the_shared_vectors() {
        assert_eq!(one_frame(&vector("data_max")).payload.len(), MAX_PAYLOAD);
        assert_eq!(one_frame(&vector("data_empty")).payload, b"");
        // A len of 1025 is refused at the header, and the next frame parses.
        let mut bytes = vector("len_over");
        bytes.extend(vector("data"));
        assert_eq!(decode_stream(&bytes)[0], Event::BadLen(4));
        assert!(matches!(&decode_stream(&bytes)[1], Event::Frame(f) if f.seq == 1));
        // A bad CRC answers with the seq of the header.
        assert_eq!(decode_stream(&vector("bad_crc")), vec![Event::BadCrc(5)]);
        // A truncated frame takes the start of the next one as its CRC, so
        // that one is lost too; the one after parses.
        let mut bytes = vector("truncated");
        bytes.extend(vector("data"));
        bytes.extend(vector("data"));
        let events = decode_stream(&bytes);
        assert_eq!(events[0], Event::BadCrc(1));
        assert!(
            matches!(&events[1..], [Event::Frame(f)] if f.seq == 1),
            "{events:?}"
        );
    }

    #[test]
    fn decode_skips_log_text_and_reads_the_frame() {
        let mut bytes = b"I (12) boot: SOT SOTSO not a frame\r\n".to_vec();
        bytes.extend(encode(DATA, 7, b"abc"));
        bytes.extend(b"tail");
        assert_eq!(
            one_frame(&bytes),
            Frame {
                kind: DATA,
                seq: 7,
                payload: b"abc".to_vec()
            }
        );
    }

    #[test]
    fn parse_line_reads_both_kinds() {
        assert_eq!(
            parse_line("noise @O {\"seq\":3,\"ok\":false,\"err\":\"crc\"}"),
            Some(Msg::Reply(Reply {
                seq: 3,
                ok: false,
                err: Some("crc".into()),
                slot: None
            }))
        );
        assert_eq!(
            parse_line("@O {\"valid\":\"ota_1\"}"),
            Some(Msg::Valid {
                valid: "ota_1".into()
            })
        );
        assert_eq!(parse_line("I (5) ota: transfer"), None);
    }

    fn app_image(chip: u16) -> Vec<u8> {
        let mut image = vec![0u8; 64];
        image[0] = 0xE9;
        image[12..14].copy_from_slice(&chip.to_le_bytes());
        image[32..36].copy_from_slice(&0xABCD_5432u32.to_le_bytes());
        image
    }

    #[test]
    fn check_image_wants_an_app_for_the_right_chip() {
        assert!(check_image(&app_image(5), Target::Esp32c3).is_ok());
        assert!(check_image(&app_image(9), Target::Esp32s3).is_ok());
        assert!(check_image(&app_image(9), Target::Esp32c3).is_err());
        let mut merged = app_image(5);
        merged[32] = 0xFF;
        assert!(check_image(&merged, Target::Esp32c3).is_err());
        assert!(check_image(&[0u8; 64], Target::Esp32c3).is_err());
    }

    /// The real waits: the fake clock makes them free.
    const FAST: Timing = Timing::REAL;

    /// A board in memory that follows the firmware's rules, on a fake clock:
    /// waiting for an answer that does not come moves the clock by the whole
    /// timeout. `lose` loses the frame with that seq once, `corrupt` damages it
    /// once. `mute` drops every frame of that type.
    #[derive(Default)]
    struct FakeBoard {
        image: Vec<u8>,
        size: usize,
        sha: Vec<u8>,
        next: u16,
        out: VecDeque<Msg>,
        lose: Option<u16>,
        corrupt: Option<u16>,
        mute: Option<u8>,
        pending_verify: u32,
        lose_end_ack: bool,
        /// The slot that marks itself valid after a switch. `None`: the
        /// selected one.
        valid_slot: Option<String>,
        no_valid: bool,
        /// Answer every BEGIN with "len", as a receiver with another BEGIN
        /// size would.
        begin_len: bool,
        /// The port fails once END is sent, as when the board loses power.
        port_dies_after_end: bool,
        switched: Option<String>,
        sent: Vec<u8>,
        clock: Duration,
    }

    impl FakeBoard {
        fn ack(&mut self, seq: u16, err: Option<&str>, slot: Option<&str>) {
            self.out.push_back(Msg::Reply(Reply {
                seq,
                ok: err.is_none(),
                err: err.map(Into::into),
                slot: slot.map(Into::into),
            }));
        }

        fn count(&self, kind: u8) -> usize {
            self.sent.iter().filter(|&&k| k == kind).count()
        }
    }

    impl Link for FakeBoard {
        fn send(&mut self, bytes: &[u8]) -> Result<()> {
            let mut bytes = bytes.to_vec();
            let seq = u16::from_le_bytes([bytes[5], bytes[6]]);
            self.sent.push(bytes[4]);
            if self.mute == Some(bytes[4]) {
                return Ok(());
            }
            if self.lose == Some(seq) {
                self.lose = None;
                return Ok(());
            }
            if self.corrupt == Some(seq) {
                self.corrupt = None;
                let last = bytes.len() - 1;
                bytes[last] ^= 0xFF;
            }
            let f = match decode_stream(&bytes).pop() {
                Some(Event::Frame(f)) => f,
                Some(Event::BadCrc(s) | Event::BadLen(s)) => {
                    self.ack(s, Some("crc"), None);
                    return Ok(());
                }
                None => return Ok(()),
            };
            match f.kind {
                BEGIN if self.begin_len => self.ack(0, Some("len"), None),
                BEGIN if self.pending_verify > 0 => {
                    self.pending_verify -= 1;
                    self.ack(0, Some("pending_verify"), None);
                }
                BEGIN => {
                    self.size = u32::from_le_bytes(f.payload[..4].try_into()?) as usize;
                    self.sha = f.payload[4..].to_vec();
                    self.image.clear();
                    self.next = 1;
                    self.ack(0, None, Some("ota_1"));
                }
                DATA if f.seq != 0 && f.seq + 1 == self.next => self.ack(f.seq, None, None),
                DATA if f.seq == self.next => {
                    self.image.extend(&f.payload);
                    self.next += 1;
                    self.ack(f.seq, None, None);
                }
                END if self.image.len() == self.size
                    && Sha256::digest(&self.image).as_slice() == self.sha =>
                {
                    self.switched = Some("ota_1".into());
                    if !self.lose_end_ack {
                        self.ack(f.seq, None, Some("ota_1"));
                    }
                    if !self.no_valid {
                        let valid = self.valid_slot.clone().unwrap_or("ota_1".into());
                        self.out.push_back(Msg::Valid { valid });
                    }
                }
                END => self.ack(f.seq, Some("sha256"), None),
                ABORT => self.ack(f.seq, None, None),
                _ => self.ack(f.seq, Some("seq"), None),
            }
            Ok(())
        }

        fn next(&mut self, timeout: Duration) -> Result<Option<Msg>> {
            if self.port_dies_after_end && self.count(END) > 0 {
                bail!("the port closed");
            }
            let m = self.out.pop_front();
            if m.is_none() {
                self.clock += timeout;
            }
            Ok(m)
        }

        fn now(&self) -> Duration {
            self.clock
        }

        fn pause(&mut self, d: Duration) {
            self.clock += d;
        }
    }

    fn image(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 7 % 251) as u8).collect()
    }

    fn run(board: &mut FakeBoard, img: &[u8]) -> Result<Done> {
        transfer(board, img, &FAST, |_, _| {})
    }

    fn unknown(err: &anyhow::Error) -> bool {
        err.downcast_ref::<StateUnknown>().is_some()
    }

    #[test]
    fn transfer_writes_the_image_and_waits_for_valid() {
        let img = image(3 * MAX_PAYLOAD + 17);
        let mut board = FakeBoard::default();
        let mut last = 0;
        let done = transfer(&mut board, &img, &FAST, |sent, _| last = sent).unwrap();
        assert_eq!(done.slot, "ota_1");
        assert_eq!(board.image, img);
        assert_eq!(board.switched.as_deref(), Some("ota_1"));
        assert_eq!(last, img.len());
        assert_eq!(board.sent, vec![BEGIN, DATA, DATA, DATA, DATA, END]);
    }

    #[test]
    fn transfer_resends_a_damaged_frame() {
        let img = image(2 * MAX_PAYLOAD);
        let mut board = FakeBoard {
            corrupt: Some(2),
            ..Default::default()
        };
        run(&mut board, &img).unwrap();
        assert_eq!(board.image, img);
        assert_eq!(board.count(DATA), 3);
    }

    #[test]
    fn transfer_resends_a_lost_frame() {
        let img = image(2 * MAX_PAYLOAD);
        let mut board = FakeBoard {
            lose: Some(1),
            ..Default::default()
        };
        run(&mut board, &img).unwrap();
        assert_eq!(board.image, img);
        assert_eq!(board.count(DATA), 3);
    }

    #[test]
    fn begin_resends_a_damaged_begin() {
        let img = image(100);
        let mut board = FakeBoard {
            corrupt: Some(0),
            ..Default::default()
        };
        run(&mut board, &img).unwrap();
        assert_eq!(board.count(BEGIN), 2);
        assert_eq!(board.image, img);
    }

    #[test]
    fn a_len_answer_to_begin_fails_at_once() {
        let mut board = FakeBoard {
            begin_len: true,
            ..Default::default()
        };
        let err = run(&mut board, &image(100)).unwrap_err();
        assert!(!unknown(&err), "{err:#}");
        assert!(format!("{err:#}").contains("BEGIN refused: len"), "{err:#}");
        assert_eq!(board.count(BEGIN), 1);
        assert_eq!(board.count(DATA), 0);
    }

    #[test]
    fn begin_resends_after_a_stray_crc_answer() {
        let img = image(100);
        let mut board = FakeBoard::default();
        board.ack(9, Some("crc"), None);
        run(&mut board, &img).unwrap();
        assert_eq!(board.count(BEGIN), 2);
        assert_eq!(board.image, img);
    }

    #[test]
    fn begin_waits_out_pending_verify() {
        let img = image(100);
        let mut board = FakeBoard {
            pending_verify: 3,
            ..Default::default()
        };
        run(&mut board, &img).unwrap();
        assert_eq!(board.count(BEGIN), 4);
        // One BEGIN per begin_wait, not a flood.
        assert!(board.clock >= 3 * FAST.begin_wait, "{:?}", board.clock);
    }

    #[test]
    fn begin_gives_up_after_its_window() {
        let mut board = FakeBoard {
            mute: Some(BEGIN),
            ..Default::default()
        };
        let err = run(&mut board, &image(100)).unwrap_err();
        assert!(format!("{err:#}").contains("BEGIN: no answer"), "{err:#}");
        assert!(!unknown(&err));
        let tries = (FAST.begin_window.as_secs() / FAST.begin_wait.as_secs()) as usize;
        assert_eq!(board.count(BEGIN), tries);
        assert_eq!(board.sent.last(), Some(&ABORT));
    }

    #[test]
    fn begin_stops_on_pending_verify_that_never_clears() {
        let mut board = FakeBoard {
            pending_verify: u32::MAX,
            ..Default::default()
        };
        let err = run(&mut board, &image(100)).unwrap_err();
        assert!(format!("{err:#}").contains("PENDING_VERIFY"), "{err:#}");
        assert!(board.count(BEGIN) <= 20);
    }

    #[test]
    fn data_gives_up_after_its_tries_and_aborts() {
        let mut board = FakeBoard {
            mute: Some(DATA),
            ..Default::default()
        };
        let err = run(&mut board, &image(100)).unwrap_err();
        assert!(!unknown(&err), "{err:#}");
        assert_eq!(board.count(DATA), FAST.data_tries as usize);
        assert_eq!(board.sent.last(), Some(&ABORT));
        assert_eq!(board.count(END), 0);
    }

    #[test]
    fn a_lost_end_ack_is_unknown_state_without_abort() {
        let mut board = FakeBoard {
            lose_end_ack: true,
            no_valid: true,
            ..Default::default()
        };
        let err = run(&mut board, &image(100)).unwrap_err();
        assert!(unknown(&err), "{err:#}");
        assert!(format!("{err:#}").contains("may have switched"), "{err:#}");
        assert_eq!(board.count(END), 1);
        assert_eq!(board.count(ABORT), 0);
    }

    #[test]
    fn a_port_error_after_end_is_unknown_state_without_abort() {
        let mut board = FakeBoard {
            port_dies_after_end: true,
            ..Default::default()
        };
        let err = run(&mut board, &image(100)).unwrap_err();
        assert!(unknown(&err), "{err:#}");
        assert!(format!("{err:#}").contains("the port closed"), "{err:#}");
        assert_eq!(board.count(ABORT), 0);
    }

    #[test]
    fn no_valid_line_is_unknown_state() {
        let mut board = FakeBoard {
            no_valid: true,
            ..Default::default()
        };
        let err = run(&mut board, &image(100)).unwrap_err();
        assert!(unknown(&err), "{err:#}");
        assert_eq!(board.count(ABORT), 0);
    }

    #[test]
    fn a_rollback_is_a_refusal() {
        let mut board = FakeBoard {
            valid_slot: Some("ota_0".into()),
            ..Default::default()
        };
        let err = run(&mut board, &image(100)).unwrap_err();
        assert!(!unknown(&err), "{err:#}");
        assert!(
            format!("{err:#}").contains("rolled back to ota_0"),
            "{err:#}"
        );
    }

    #[test]
    fn transfer_stops_when_the_board_refuses_end() {
        let img = image(100);
        // The board sees a different image than the BEGIN hash says.
        let mut link = Tamper(FakeBoard::default());
        let err = transfer(&mut link, &img, &FAST, |_, _| {}).unwrap_err();
        assert!(format!("{err:#}").contains("sha256"), "{err:#}");
        assert!(!unknown(&err));
        assert!(link.0.switched.is_none());
        assert_eq!(link.0.count(ABORT), 0);
    }

    /// Changes one byte of every DATA payload and fixes its CRC, so only the
    /// image hash can catch it.
    struct Tamper(FakeBoard);

    impl Link for Tamper {
        fn send(&mut self, bytes: &[u8]) -> Result<()> {
            let f = one_frame(bytes);
            if f.kind == DATA {
                let mut payload = f.payload;
                payload[0] ^= 1;
                return self.0.send(&encode(DATA, f.seq, &payload));
            }
            self.0.send(bytes)
        }

        fn next(&mut self, timeout: Duration) -> Result<Option<Msg>> {
            self.0.next(timeout)
        }

        fn now(&self) -> Duration {
            self.0.now()
        }

        fn pause(&mut self, d: Duration) {
            self.0.pause(d);
        }
    }
}
