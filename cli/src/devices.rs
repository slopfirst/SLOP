//! `slop devices` and board identity verification (`out/boards.json` + `esptool`).

use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serialport::{SerialPortInfo, SerialPortType};

use crate::config::{self, Project};
use crate::proc;

const BOARDS_FILE: &str = "out/boards.json";
const BY_ID_DIR: &str = "/dev/serial/by-id";
const ESPRESSIF_JTAG_PREFIX: &str = "usb-Espressif_USB_JTAG_serial_debug_unit_";
const CH34X_BY_ID_PREFIX: &str = "usb-1a86_";

const VID_ESPRESSIF: u16 = 0x303a;
const VID_WCH: u16 = 0x1a86;
const VID_SILABS: u16 = 0x10c4;
const VID_FTDI: u16 = 0x0403;

/// One entry in `out/boards.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardEntry {
    #[serde(default)]
    pub port: Option<String>,
    #[serde(default)]
    pub by_id: Option<String>,
    #[serde(default)]
    pub mac: Option<String>,
    #[serde(default)]
    pub chip: Option<String>,
}

/// Board identity map loaded from `out/boards.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoardMap(BTreeMap<String, BoardEntry>);

impl BoardMap {
    /// Loads `out/boards.json` relative to `root`, returning `None` if absent.
    pub fn load(root: &Path) -> Result<Option<Self>> {
        let path = root.join(BOARDS_FILE);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(err).with_context(|| format!("cannot read {}", path.display()));
            }
        };
        Self::parse(&text)
            .with_context(|| format!("invalid {}", path.display()))
            .map(Some)
    }

    /// Parses JSON text into a normalized `BoardMap`.
    pub fn parse(text: &str) -> Result<Self> {
        let mut raw: BTreeMap<String, BoardEntry> =
            serde_json::from_str(text).context("expected JSON object mapping board names")?;
        let mut seen_macs: HashMap<String, String> = HashMap::new();
        let mut seen_by_ids: Vec<(String, String)> = Vec::new();
        let mut seen_ports: Vec<(String, String)> = Vec::new();
        for (name, entry) in &mut raw {
            if let Some(mac) = entry.mac.take() {
                let norm = normalize_mac(&mac)
                    .with_context(|| format!("board `{name}` has invalid MAC `{mac}`"))?;
                if let Some(prev) = seen_macs.insert(norm.clone(), name.clone()) {
                    bail!("duplicate MAC `{norm}` in boards map: used by `{prev}` and `{name}`");
                }
                entry.mac = Some(norm);
            }
            if let Some(by_id) = entry.by_id.as_deref() {
                check_unique_board_path(&mut seen_by_ids, "by_id", name, by_id)?;
            }
            if let Some(port) = entry.port.as_deref() {
                check_unique_board_path(&mut seen_ports, "port", name, port)?;
            }
            if let Some(chip) = entry.chip.take() {
                let norm = normalize_chip(&chip);
                if !norm.is_empty() {
                    entry.chip = Some(norm);
                }
            }
        }
        Ok(Self(raw))
    }

    #[allow(dead_code)] // Used by slop larp (C6) and slop report (C9).
    pub fn entry(&self, name: &str) -> Option<&BoardEntry> {
        self.0.get(name)
    }

    pub fn board_for_mac(&self, mac: &str) -> Option<&str> {
        let norm = normalize_mac(mac)?;
        self.0
            .iter()
            .find(|(_, entry)| entry.mac.as_deref() == Some(norm.as_str()))
            .map(|(name, _)| name.as_str())
    }

    /// Finds the board name matching either `by_id` (checked first across all entries) or `port`.
    pub fn board_for_port(&self, port: &str, by_id: Option<&str>) -> Option<&str> {
        let find_by = |candidate: &str, use_by_id_field: bool| {
            self.0.iter().find_map(|(name, entry)| {
                let field = if use_by_id_field {
                    entry.by_id.as_deref()
                } else {
                    entry.port.as_deref()
                };
                path_matches_opt(field, candidate).then_some(name.as_str())
            })
        };
        if let Some(by_id) = by_id
            && let Some(name) = find_by(by_id, true).or_else(|| find_by(by_id, false))
        {
            return Some(name);
        }
        find_by(port, true).or_else(|| find_by(port, false))
    }
}

fn check_unique_board_path(
    seen: &mut Vec<(String, String)>,
    field: &str,
    board: &str,
    path: &str,
) -> Result<()> {
    if let Some((prev, _)) = seen
        .iter()
        .find(|(_, existing)| existing == path || same_device_path(existing, path))
    {
        bail!("duplicate {field} `{path}` in boards map: used by `{prev}` and `{board}`");
    }
    seen.push((board.to_string(), path.to_string()));
    Ok(())
}

fn path_matches_opt(field: Option<&str>, candidate: &str) -> bool {
    field.is_some_and(|p| p == candidate || same_device_path(p, candidate))
}

fn same_device_path(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let Ok(ca) = fs::canonicalize(a) else {
        return false;
    };
    let Ok(cb) = fs::canonicalize(b) else {
        return false;
    };
    ca == cb
}

/// Normalizes a 6-byte MAC (`AA:BB:CC:DD:EE:FF`, `aa-bb-...`, or 12 hex digits) to lowercase colon form.
pub fn normalize_mac(raw: &str) -> Option<String> {
    let s = raw.trim();
    let hex: String = if s.len() == 12 {
        if !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        s.to_ascii_lowercase()
    } else if s.len() == 17 {
        let sep = s.as_bytes()[2];
        if sep != b':' && sep != b'-' {
            return None;
        }
        let mut out = String::with_capacity(12);
        for (idx, b) in s.bytes().enumerate() {
            if idx % 3 == 2 {
                if b != sep {
                    return None;
                }
            } else if b.is_ascii_hexdigit() {
                out.push((b as char).to_ascii_lowercase());
            } else {
                return None;
            }
        }
        out
    } else {
        return None;
    };

    if hex == "000000000000" || hex == "ffffffffffff" {
        return None;
    }
    let b = hex.as_bytes();
    Some(format!(
        "{}{}:{}{}:{}{}:{}{}:{}{}:{}{}",
        b[0] as char,
        b[1] as char,
        b[2] as char,
        b[3] as char,
        b[4] as char,
        b[5] as char,
        b[6] as char,
        b[7] as char,
        b[8] as char,
        b[9] as char,
        b[10] as char,
        b[11] as char
    ))
}

/// Normalizes a chip model string like `"ESP32-S3"` to `"esp32s3"`.
pub fn normalize_chip(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn path_basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Extracts a normalized MAC from a Linux Espressif USB JTAG `/dev/serial/by-id` name.
pub fn mac_from_by_id(path: &str) -> Option<String> {
    let base = path_basename(path);
    let rest = base.strip_prefix(ESPRESSIF_JTAG_PREFIX)?;
    let (mac_part, interface) = rest.rsplit_once("-if")?;
    if interface.len() != 2 || !interface.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    normalize_mac(mac_part)
}

/// Returns true when a port or `by-id` path identifies a WCH CH34x USB-UART bridge (`usb-1a86_*`).
pub fn is_ch34x_by_id(path: &str) -> bool {
    let base = path_basename(path);
    base.as_bytes()
        .get(..CH34X_BY_ID_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(CH34X_BY_ID_PREFIX.as_bytes()))
}

/// Returns true when a macOS serial path identifies a WCH USB-UART bridge (`cu.wchusbserial*` / `tty.wchusbserial*`).
pub fn is_macos_wch_port(path: &str) -> bool {
    let base = path_basename(path).to_ascii_lowercase();
    base.starts_with("cu.wchusbserial") || base.starts_with("tty.wchusbserial")
}

/// Result returned by probing one port with `esptool chip_id`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProbeResult {
    pub chip: Option<String>,
    pub chip_id: Option<String>,
}

/// Parses `esptool chip_id` stdout for chip model and base MAC.
pub fn parse_esptool_chip_id(stdout: &str) -> ProbeResult {
    let mut chip_detect = None;
    let mut chip_is = None;
    let mut mac_plain = None;
    let mut mac_base = None;

    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("Chip is ") {
            if let Some(tok) = rest.split_whitespace().next() {
                let norm = normalize_chip(tok);
                if norm.starts_with("esp32") {
                    chip_is = Some(norm);
                }
            }
        } else if let Some(idx) = line.find("Detecting chip type...") {
            let rest = line[idx + "Detecting chip type...".len()..].trim();
            if let Some(tok) = rest.split_whitespace().next() {
                let norm = normalize_chip(tok);
                if norm.starts_with("esp32") {
                    chip_detect = Some(norm);
                }
            }
        }

        let upper = line.to_ascii_uppercase();
        if upper.starts_with("BASE MAC:") {
            if let Some(tok) = line[9..].split_whitespace().next() {
                mac_base = normalize_mac(tok);
            }
        } else if upper.starts_with("MAC:")
            && let Some(tok) = line[4..].split_whitespace().next()
        {
            mac_plain = normalize_mac(tok);
        }
    }

    ProbeResult {
        chip: chip_is.or(chip_detect),
        chip_id: mac_base.or(mac_plain),
    }
}

/// Raw OS serial port metadata before matching or probing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RawPort {
    pub port: String,
    pub by_id: Option<String>,
    pub vid: Option<u16>,
    pub pid: Option<u16>,
    pub serial: Option<String>,
    pub product: Option<String>,
    pub manufacturer: Option<String>,
}

/// Discovered serial device enriched with board mapping and probed chip identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Device {
    pub board: Option<String>,
    pub chip: Option<String>,
    pub chip_id: Option<String>,
    pub port: String,
    pub by_id: Option<String>,
    pub vid: Option<u16>,
    pub pid: Option<u16>,
    pub product: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mismatch: Option<String>,
}

/// Abstracts `esptool chip_id` probing so discovery and identity checks stay unit-testable.
pub trait Prober {
    fn probe(&self, port: &str) -> Result<Option<ProbeResult>>;
}

/// Live prober backed by `esptool`.
pub struct EsptoolProber;

/// Prober that never invokes `esptool` (used when `SLOP_DEVICES_NO_PROBE` is set on `slop devices`).
struct NoopProber;

impl Prober for NoopProber {
    fn probe(&self, _port: &str) -> Result<Option<ProbeResult>> {
        Ok(None)
    }
}

enum EsptoolInvocation {
    Direct(PathBuf),
    PythonModule(PathBuf),
}

impl EsptoolProber {
    fn find_invocation() -> Result<Option<(EsptoolInvocation, bool)>> {
        let env_val = env::var_os("ESPTOOL").filter(|v| !v.is_empty());
        let path_var = env::var_os("PATH");
        if env_val.is_some() {
            let prog = proc::locate(
                "esptool.py",
                "ESPTOOL",
                env_val,
                [],
                path_var,
                "Set ESPTOOL to a valid esptool binary",
            )?;
            return Ok(Some((EsptoolInvocation::Direct(prog), true)));
        }
        for bin in ["esptool.py", "esptool"] {
            if let Ok(prog) = proc::locate(bin, "ESPTOOL", None, [], path_var.clone(), "") {
                return Ok(Some((EsptoolInvocation::Direct(prog), false)));
            }
        }
        if let Ok(py) = proc::locate("python3", "PYTHON3", None, [], path_var, "") {
            return Ok(Some((EsptoolInvocation::PythonModule(py), false)));
        }
        Ok(None)
    }
}

impl Prober for EsptoolProber {
    fn probe(&self, port: &str) -> Result<Option<ProbeResult>> {
        let Some((inv, explicit_override)) = Self::find_invocation()? else {
            return Ok(None);
        };
        let mut cmd = match inv {
            EsptoolInvocation::Direct(prog) => Command::new(prog),
            EsptoolInvocation::PythonModule(py) => {
                let mut c = Command::new(py);
                c.args(["-m", "esptool"]);
                c
            }
        };
        cmd.args(["--port", port, "--after", "hard_reset", "chip_id"]);
        let out = match proc::output(&mut cmd) {
            Ok(out) => out,
            Err(err) if explicit_override => {
                return Err(err).with_context(|| format!("failed to run ESPTOOL on {port}"));
            }
            Err(_) => return Ok(None),
        };
        if !out.status.success() {
            return Ok(None);
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        Ok(Some(parse_esptool_chip_id(&stdout)))
    }
}

fn read_linux_by_id_links() -> Vec<(String, PathBuf)> {
    let Ok(entries) = fs::read_dir(BY_ID_DIR) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if let Ok(target) = fs::canonicalize(&path) {
            out.push((path.to_string_lossy().into_owned(), target));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Enumerates relevant USB/ESP serial ports on macOS and Linux.
pub fn enumerate_ports() -> Result<Vec<RawPort>> {
    let ports = serialport::available_ports().context("failed to list serial ports")?;
    let by_id_links = if cfg!(target_os = "linux") {
        read_linux_by_id_links()
    } else {
        Vec::new()
    };
    Ok(filter_and_enrich_ports(
        ports,
        &by_id_links,
        cfg!(target_os = "macos"),
    ))
}

fn is_ignored_port_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("bluetooth") || lower.contains("debug-console") || lower.contains("wlan-debug")
}

fn filter_and_enrich_ports(
    ports: Vec<SerialPortInfo>,
    by_id_links: &[(String, PathBuf)],
    is_macos: bool,
) -> Vec<RawPort> {
    let mut target_to_by_id: HashMap<PathBuf, String> = HashMap::new();
    for (by_id_path, target) in by_id_links {
        target_to_by_id
            .entry(target.clone())
            .or_insert_with(|| by_id_path.clone());
    }

    let mut out = Vec::new();
    for info in ports {
        let name = info.port_name;
        if is_ignored_port_name(&name) {
            continue;
        }
        if is_macos && name.starts_with("/dev/tty.") {
            continue;
        }

        let by_id = target_to_by_id.get(Path::new(&name)).cloned().or_else(|| {
            fs::canonicalize(&name)
                .ok()
                .and_then(|canon| target_to_by_id.get(&canon).cloned())
        });

        if matches!(info.port_type, SerialPortType::BluetoothPort) {
            continue;
        }

        let (is_usb, vid, pid, serial, product, manufacturer) = match info.port_type {
            SerialPortType::UsbPort(u) => (
                true,
                Some(u.vid),
                Some(u.pid),
                u.serial_number,
                u.product,
                u.manufacturer,
            ),
            _ => (false, None, None, None, None, None),
        };

        let keep = if is_macos {
            is_usb || name.starts_with("/dev/cu.usb") || name.starts_with("/dev/cu.wch")
        } else {
            is_usb
                || by_id.is_some()
                || name.starts_with("/dev/ttyACM")
                || name.starts_with("/dev/ttyUSB")
        };

        if keep {
            out.push(RawPort {
                port: name,
                by_id,
                vid,
                pid,
                serial,
                product,
                manufacturer,
            });
        }
    }
    out.sort_by(|a, b| a.port.cmp(&b.port));
    out
}

fn is_known_esp_vid(vid: Option<u16>) -> bool {
    matches!(vid, Some(VID_ESPRESSIF | VID_WCH | VID_SILABS | VID_FTDI))
}

/// Enriches enumerated ports with passive MACs, `boards.json` matching, and `esptool` probes.
pub fn discover_devices(
    raw_ports: &[RawPort],
    boards: Option<&BoardMap>,
    prober: &dyn Prober,
) -> Result<Vec<Device>> {
    let mut devices = Vec::with_capacity(raw_ports.len());
    for raw in raw_ports {
        let passive_mac = raw.by_id.as_deref().and_then(mac_from_by_id).or_else(|| {
            if raw.vid == Some(VID_ESPRESSIF) {
                raw.serial.as_deref().and_then(normalize_mac)
            } else {
                None
            }
        });

        let port_board = boards.and_then(|b| b.board_for_port(&raw.port, raw.by_id.as_deref()));
        let passive_board = boards
            .and_then(|b| passive_mac.as_deref().and_then(|m| b.board_for_mac(m)))
            .or(port_board);

        let mut chip = None;
        let mut chip_id = passive_mac;

        if (chip.is_none() || chip_id.is_none())
            && (is_known_esp_vid(raw.vid) || raw.vid.is_none() || passive_board.is_some())
        {
            let probe_target = raw.by_id.as_deref().unwrap_or(raw.port.as_str());
            if let Some(res) = prober.probe(probe_target)? {
                if res.chip.is_some() {
                    chip = res.chip;
                }
                if res.chip_id.is_some() {
                    chip_id = res.chip_id;
                }
            }
        }

        let mac_board = boards.and_then(|b| chip_id.as_deref().and_then(|m| b.board_for_mac(m)));
        let board = mac_board.or(port_board).map(str::to_string);

        let mismatch = detect_mismatch(
            &raw.port,
            boards,
            port_board,
            mac_board,
            chip_id.as_deref(),
            chip.as_deref(),
        );

        devices.push(Device {
            board,
            chip,
            chip_id,
            port: raw.port.clone(),
            by_id: raw.by_id.clone(),
            vid: raw.vid,
            pid: raw.pid,
            product: raw.product.clone(),
            mismatch,
        });
    }
    Ok(devices)
}

fn detect_mismatch(
    port: &str,
    boards: Option<&BoardMap>,
    port_board: Option<&str>,
    mac_board: Option<&str>,
    chip_id: Option<&str>,
    chip: Option<&str>,
) -> Option<String> {
    let boards = boards?;
    if let (Some(pb), Some(mb)) = (port_board, mac_board)
        && pb != mb
    {
        let mac = chip_id.unwrap_or("unknown");
        return Some(format!(
            "port {port} is mapped to `{pb}`, but chip_id {mac} belongs to `{mb}`"
        ));
    }
    if let (Some(pb), Some(mac)) = (port_board, chip_id)
        && let Some(expected) = boards.entry(pb).and_then(|e| e.mac.as_deref())
        && expected != mac
    {
        return Some(format!(
            "port {port} is mapped to `{pb}` (expected {expected}), but reported chip_id {mac}"
        ));
    }
    let board = mac_board.or(port_board);
    if let (Some(b), Some(got_chip)) = (board, chip)
        && let Some(exp_chip) = boards.entry(b).and_then(|e| e.chip.as_deref())
        && normalize_chip(got_chip) != normalize_chip(exp_chip)
    {
        return Some(format!(
            "port {port} for `{b}` reported chip {got_chip}, expected {exp_chip}"
        ));
    }
    None
}

/// Verified board identity returned by [`verify_board_identity`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // Used by slop larp (C6) and slop report (C9).
pub struct VerifiedBoard {
    pub board: String,
    pub port: String,
    pub chip_id: String,
    pub chip: Option<String>,
}

fn expected_manifest_chip(manifest: Option<&config::Manifest>, board: &str) -> Option<String> {
    let m = manifest?;
    if board == "bench" {
        return m.bench.as_ref()?.target.map(|t| t.to_string());
    }
    m.nodes
        .iter()
        .find(|n| n.name == board)?
        .target
        .map(|t| t.to_string())
}

/// Checks that `port` connects to `expected_board` and refuses swapped cables or wrong chips.
#[allow(dead_code)] // Used by slop larp (C6) and slop report (C9).
pub fn verify_board_identity(
    boards: Option<&BoardMap>,
    manifest: Option<&config::Manifest>,
    expected_board: &str,
    port: &str,
    discovered: &[Device],
    prober: &dyn Prober,
) -> Result<VerifiedBoard> {
    let dev = discovered.iter().find(|d| {
        d.port == port || d.by_id.as_deref() == Some(port) || same_device_path(&d.port, port)
    });
    let by_id = dev.and_then(|d| d.by_id.as_deref());

    if let Some(other) = boards.and_then(|b| b.board_for_port(port, by_id))
        && other != expected_board
    {
        bail!(
            "swapped cable: port {port} is mapped to `{other}` in {BOARDS_FILE}, \
             expected `{expected_board}`"
        );
    }

    if expected_board == "bench"
        && (is_ch34x_by_id(port)
            || is_macos_wch_port(port)
            || by_id.is_some_and(|b| is_ch34x_by_id(b) || is_macos_wch_port(b))
            || dev.is_some_and(|d| d.vid == Some(VID_WCH)))
    {
        bail!(
            "swapped cable: port {port} is a CH34x USB-UART bridge (controller), \
             not the `{expected_board}` native USB port"
        );
    }

    let mut chip = dev.and_then(|d| d.chip.clone());
    let mut chip_id = dev.and_then(|d| d.chip_id.clone());

    if chip_id.is_none() || chip.is_none() {
        let probe_target = by_id.unwrap_or(port);
        if let Some(res) = prober.probe(probe_target)? {
            if res.chip_id.is_some() {
                chip_id = res.chip_id;
            }
            if res.chip.is_some() {
                chip = res.chip;
            }
        }
    }

    let expected_mac = boards
        .and_then(|b| b.entry(expected_board))
        .and_then(|e| e.mac.as_deref());

    let Some(got_mac) = chip_id else {
        if let Some(exp) = expected_mac {
            bail!(
                "cannot verify identity of `{expected_board}` on {port}: \
                 {BOARDS_FILE} expects chip_id {exp}, but probing failed \
                 (is esptool installed and the board connected?)"
            );
        }
        bail!(
            "cannot verify identity of `{expected_board}` on {port}: \
             could not read chip_id (is esptool installed and the board connected?)"
        );
    };

    if let Some(other) = boards.and_then(|b| b.board_for_mac(&got_mac))
        && other != expected_board
    {
        bail!(
            "swapped cable: port {port} has chip_id {got_mac} (`{other}`), \
             expected `{expected_board}`"
        );
    }

    if let Some(exp) = expected_mac
        && exp != got_mac
    {
        bail!(
            "swapped cable: port {port} has chip_id {got_mac}, \
             expected `{expected_board}` ({exp})"
        );
    }

    let expected_chip = expected_manifest_chip(manifest, expected_board).or_else(|| {
        boards
            .and_then(|b| b.entry(expected_board))
            .and_then(|e| e.chip.as_deref())
            .map(normalize_chip)
    });

    if let Some(exp_chip) = expected_chip.as_deref() {
        let exp_norm = normalize_chip(exp_chip);
        match chip.as_deref() {
            Some(got_chip) if normalize_chip(got_chip) != exp_norm => {
                bail!(
                    "wrong chip on {port} for `{expected_board}`: found {}, expected {exp_norm}",
                    normalize_chip(got_chip)
                );
            }
            None if expected_mac.is_none() => {
                bail!(
                    "cannot verify identity of `{expected_board}` on {port}: \
                     expected chip {exp_norm} and no MAC is pinned in {BOARDS_FILE} \
                     (is esptool installed and the board connected?)"
                );
            }
            _ => {}
        }
    }

    Ok(VerifiedBoard {
        board: expected_board.to_string(),
        port: port.to_string(),
        chip_id: got_mac,
        chip,
    })
}

/// Entry point for `slop devices [--json]`.
pub fn run(config: Option<&Path>, json: bool) -> Result<()> {
    let project = match config {
        Some(path) => Some(Project::load(Some(path))?),
        None => Project::load(None).ok(),
    };
    let root = match &project {
        Some(p) => p.root.clone(),
        None => env::current_dir().context("cannot determine current directory")?,
    };
    let boards = BoardMap::load(&root)?;
    let raw_ports = enumerate_ports()?;
    let no_probe = env::var_os("SLOP_DEVICES_NO_PROBE").is_some_and(|v| v == "1" || v == "true");
    let prober: &dyn Prober = if no_probe {
        &NoopProber
    } else {
        &EsptoolProber
    };
    let devices = discover_devices(&raw_ports, boards.as_ref(), prober)?;

    if json {
        println!("{}", serde_json::to_string_pretty(&devices)?);
        return Ok(());
    }

    if devices.is_empty() {
        println!("no serial devices found");
        return Ok(());
    }

    let has_by_id = devices.iter().any(|d| d.by_id.is_some());
    if has_by_id {
        println!(
            "{:<12} {:<8} {:<18} {:<24} BY_ID",
            "BOARD", "CHIP", "CHIP_ID", "PORT"
        );
    } else {
        println!("{:<12} {:<8} {:<18} PORT", "BOARD", "CHIP", "CHIP_ID");
    }

    for d in &devices {
        let board = d.board.as_deref().unwrap_or("-");
        let chip = d.chip.as_deref().unwrap_or("-");
        let chip_id = d.chip_id.as_deref().unwrap_or("-");
        if has_by_id {
            let by_id = d.by_id.as_deref().unwrap_or("-");
            println!(
                "{:<12} {:<8} {:<18} {:<24} {}",
                board, chip, chip_id, d.port, by_id
            );
        } else {
            println!("{:<12} {:<8} {:<18} {}", board, chip, chip_id, d.port);
        }
        if let Some(warn) = &d.mismatch {
            eprintln!("warning: {warn}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serialport::UsbPortInfo;

    struct FakeProber {
        map: HashMap<String, ProbeResult>,
    }

    impl FakeProber {
        fn new(entries: &[(&str, &str, &str)]) -> Self {
            let mut map = HashMap::new();
            for (port, chip, mac) in entries {
                map.insert(
                    (*port).to_string(),
                    ProbeResult {
                        chip: Some((*chip).to_string()),
                        chip_id: Some((*mac).to_string()),
                    },
                );
            }
            Self { map }
        }
    }

    impl Prober for FakeProber {
        fn probe(&self, port: &str) -> Result<Option<ProbeResult>> {
            Ok(self.map.get(port).cloned())
        }
    }

    struct FailingProber;

    impl Prober for FailingProber {
        fn probe(&self, _port: &str) -> Result<Option<ProbeResult>> {
            Ok(None)
        }
    }

    fn usb_info(
        port_name: &str,
        vid: u16,
        pid: u16,
        serial: Option<&str>,
        product: Option<&str>,
    ) -> SerialPortInfo {
        SerialPortInfo {
            port_name: port_name.to_string(),
            port_type: SerialPortType::UsbPort(UsbPortInfo {
                vid,
                pid,
                serial_number: serial.map(str::to_string),
                manufacturer: None,
                product: product.map(str::to_string),
            }),
        }
    }

    fn boards_fixture() -> BoardMap {
        BoardMap::parse(
            r#"{
              "bench": {
                "mac": "44:1B:F6:DA:EB:58",
                "chip": "esp32s3",
                "port": "/dev/cu.usbmodem101",
                "by_id": "/dev/serial/by-id/usb-Espressif_USB_JTAG_serial_debug_unit_44:1b:f6:da:eb:58-if00"
              },
              "controller": {
                "mac": "AA:BB:CC:DD:EE:03",
                "chip": "esp32s3",
                "port": "/dev/cu.wchusbserial110",
                "by_id": "/dev/serial/by-id/usb-1a86_USB_Single_Serial_5738025096-if00"
              },
              "tank": {
                "mac": "DC:DA:0C:12:34:01",
                "chip": "esp32c3",
                "port": "/dev/cu.usbmodem102",
                "by_id": "/dev/serial/by-id/usb-Espressif_USB_JTAG_serial_debug_unit_dc:da:0c:12:34:01-if00"
              },
              "cistern": {
                "mac": "DC:DA:0C:12:34:02",
                "chip": "esp32c3",
                "port": "/dev/cu.usbmodem103",
                "by_id": "/dev/serial/by-id/usb-Espressif_USB_JTAG_serial_debug_unit_dc:da:0c:12:34:02-if00"
              }
            }"#,
        )
        .unwrap()
    }

    #[test]
    fn normalizes_macs_and_rejects_invalid() {
        assert_eq!(
            normalize_mac("44:1B:F6:DA:EB:58").as_deref(),
            Some("44:1b:f6:da:eb:58")
        );
        assert_eq!(
            normalize_mac("44-1b-f6-da-eb-58").as_deref(),
            Some("44:1b:f6:da:eb:58")
        );
        assert_eq!(
            normalize_mac("441BF6DAEB58").as_deref(),
            Some("44:1b:f6:da:eb:58")
        );
        assert_eq!(normalize_mac("00:00:00:00:00:00"), None);
        assert_eq!(normalize_mac("FF:FF:FF:FF:FF:FF"), None);
        assert_eq!(normalize_mac("44:1b:f6:da:eb"), None);
        assert_eq!(normalize_mac("gg:1b:f6:da:eb:58"), None);
        assert_eq!(normalize_mac("44:1b-f6:da:eb:58"), None);
    }

    #[test]
    fn parses_espressif_and_ch34x_by_id_paths() {
        assert_eq!(
            mac_from_by_id(
                "/dev/serial/by-id/usb-Espressif_USB_JTAG_serial_debug_unit_44:1B:F6:DA:EB:58-if00"
            )
            .as_deref(),
            Some("44:1b:f6:da:eb:58")
        );
        assert_eq!(
            mac_from_by_id("usb-Espressif_USB_JTAG_serial_debug_unit_DCDA0C123401-if00").as_deref(),
            Some("dc:da:0c:12:34:01")
        );
        assert_eq!(
            mac_from_by_id("/dev/serial/by-id/usb-1a86_USB_Single_Serial_5738025096-if00"),
            None
        );
        assert!(is_ch34x_by_id(
            "/dev/serial/by-id/usb-1a86_USB_Single_Serial_5738025096-if00"
        ));
        assert!(!is_ch34x_by_id(
            "/dev/serial/by-id/usb-Espressif_USB_JTAG_serial_debug_unit_44:1b:f6:da:eb:58-if00"
        ));
        assert!(!is_ch34x_by_id("usb-1a86é"));
        assert!(!is_ch34x_by_id("usb-1a8é_foo"));
        assert!(is_macos_wch_port("/dev/cu.wchusbserial110"));
        assert!(is_macos_wch_port("/dev/tty.WCHUSBSerial5738025096"));
        assert!(!is_macos_wch_port("/dev/cu.usbmodem101"));
    }

    #[test]
    fn parses_esptool_chip_id_outputs() {
        let s3 = "\
esptool.py v4.14.0
Serial port /dev/cu.usbmodem101
Connecting...
Detecting chip type... ESP32-S3
Chip is ESP32-S3 (QFN56) (revision v0.2)
Features: WiFi, BLE, Embedded PSRAM 8MB (AP_3v3)
Crystal is 40MHz
MAC: 44:1B:F6:DA:EB:58
Hard resetting via RTS pin...
";
        assert_eq!(
            parse_esptool_chip_id(s3),
            ProbeResult {
                chip: Some("esp32s3".to_string()),
                chip_id: Some("44:1b:f6:da:eb:58".to_string()),
            }
        );

        let c3 = "\
Detecting chip type... ESP32-C3
Chip is ESP32-C3 (QFN32) (revision v0.4)
MAC: dc:da:0c:12:34:01
BASE MAC: dc:da:0c:12:34:99
";
        assert_eq!(
            parse_esptool_chip_id(c3),
            ProbeResult {
                chip: Some("esp32c3".to_string()),
                chip_id: Some("dc:da:0c:12:34:99".to_string()),
            }
        );
    }

    #[test]
    fn lists_all_four_boards_on_macos() {
        let boards = boards_fixture();
        let os_ports = vec![
            SerialPortInfo {
                port_name: "/dev/cu.Bluetooth-Incoming-Port".to_string(),
                port_type: SerialPortType::Unknown,
            },
            SerialPortInfo {
                port_name: "/dev/cu.usbmodem-bt".to_string(),
                port_type: SerialPortType::BluetoothPort,
            },
            SerialPortInfo {
                port_name: "/dev/tty.usbmodem101".to_string(),
                port_type: SerialPortType::UsbPort(UsbPortInfo {
                    vid: VID_ESPRESSIF,
                    pid: 0x1001,
                    serial_number: Some("44:1B:F6:DA:EB:58".to_string()),
                    manufacturer: None,
                    product: None,
                }),
            },
            usb_info(
                "/dev/cu.usbmodem101",
                VID_ESPRESSIF,
                0x1001,
                Some("44:1B:F6:DA:EB:58"),
                Some("USB JTAG/serial debug unit"),
            ),
            usb_info(
                "/dev/cu.usbmodem102",
                VID_ESPRESSIF,
                0x1001,
                Some("DC:DA:0C:12:34:01"),
                Some("USB JTAG/serial debug unit"),
            ),
            usb_info(
                "/dev/cu.usbmodem103",
                VID_ESPRESSIF,
                0x1001,
                Some("DC:DA:0C:12:34:02"),
                Some("USB JTAG/serial debug unit"),
            ),
            usb_info(
                "/dev/cu.wchusbserial110",
                VID_WCH,
                0x55d4,
                Some("5738025096"),
                Some("USB Single Serial"),
            ),
        ];

        let raw = filter_and_enrich_ports(os_ports, &[], true);
        assert_eq!(raw.len(), 4);

        let prober = FakeProber::new(&[
            ("/dev/cu.usbmodem101", "esp32s3", "44:1b:f6:da:eb:58"),
            ("/dev/cu.usbmodem102", "esp32c3", "dc:da:0c:12:34:01"),
            ("/dev/cu.usbmodem103", "esp32c3", "dc:da:0c:12:34:02"),
            ("/dev/cu.wchusbserial110", "esp32s3", "aa:bb:cc:dd:ee:03"),
        ]);

        let devices = discover_devices(&raw, Some(&boards), &prober).unwrap();
        let found: BTreeMap<&str, (&str, &str)> = devices
            .iter()
            .map(|d| {
                (
                    d.board.as_deref().unwrap(),
                    (d.chip.as_deref().unwrap(), d.chip_id.as_deref().unwrap()),
                )
            })
            .collect();
        assert_eq!(
            found,
            BTreeMap::from([
                ("bench", ("esp32s3", "44:1b:f6:da:eb:58")),
                ("controller", ("esp32s3", "aa:bb:cc:dd:ee:03")),
                ("tank", ("esp32c3", "dc:da:0c:12:34:01")),
                ("cistern", ("esp32c3", "dc:da:0c:12:34:02")),
            ])
        );
        assert!(devices.iter().all(|d| d.mismatch.is_none()));
    }

    #[test]
    fn lists_all_four_boards_on_linux() {
        let boards = boards_fixture();
        let os_ports = vec![
            usb_info("/dev/ttyACM0", VID_ESPRESSIF, 0x1001, None, None),
            usb_info("/dev/ttyACM1", VID_ESPRESSIF, 0x1001, None, None),
            usb_info("/dev/ttyACM2", VID_ESPRESSIF, 0x1001, None, None),
            usb_info("/dev/ttyACM3", VID_WCH, 0x55d4, Some("5738025096"), None),
        ];
        let by_id_links = vec![
            (
                "/dev/serial/by-id/usb-Espressif_USB_JTAG_serial_debug_unit_44:1b:f6:da:eb:58-if00"
                    .to_string(),
                PathBuf::from("/dev/ttyACM0"),
            ),
            (
                "/dev/serial/by-id/usb-Espressif_USB_JTAG_serial_debug_unit_dc:da:0c:12:34:01-if00"
                    .to_string(),
                PathBuf::from("/dev/ttyACM1"),
            ),
            (
                "/dev/serial/by-id/usb-Espressif_USB_JTAG_serial_debug_unit_dc:da:0c:12:34:02-if00"
                    .to_string(),
                PathBuf::from("/dev/ttyACM2"),
            ),
            (
                "/dev/serial/by-id/usb-1a86_USB_Single_Serial_5738025096-if00".to_string(),
                PathBuf::from("/dev/ttyACM3"),
            ),
        ];

        let raw = filter_and_enrich_ports(os_ports, &by_id_links, false);
        assert_eq!(raw.len(), 4);

        let prober = FakeProber::new(&[
            (
                "/dev/serial/by-id/usb-Espressif_USB_JTAG_serial_debug_unit_44:1b:f6:da:eb:58-if00",
                "esp32s3",
                "44:1b:f6:da:eb:58",
            ),
            (
                "/dev/serial/by-id/usb-Espressif_USB_JTAG_serial_debug_unit_dc:da:0c:12:34:01-if00",
                "esp32c3",
                "dc:da:0c:12:34:01",
            ),
            (
                "/dev/serial/by-id/usb-Espressif_USB_JTAG_serial_debug_unit_dc:da:0c:12:34:02-if00",
                "esp32c3",
                "dc:da:0c:12:34:02",
            ),
            (
                "/dev/serial/by-id/usb-1a86_USB_Single_Serial_5738025096-if00",
                "esp32s3",
                "aa:bb:cc:dd:ee:03",
            ),
        ]);

        let devices = discover_devices(&raw, Some(&boards), &prober).unwrap();
        let found: BTreeMap<&str, (&str, &str)> = devices
            .iter()
            .map(|d| {
                (
                    d.board.as_deref().unwrap(),
                    (d.chip.as_deref().unwrap(), d.chip_id.as_deref().unwrap()),
                )
            })
            .collect();
        assert_eq!(
            found,
            BTreeMap::from([
                ("bench", ("esp32s3", "44:1b:f6:da:eb:58")),
                ("controller", ("esp32s3", "aa:bb:cc:dd:ee:03")),
                ("tank", ("esp32c3", "dc:da:0c:12:34:01")),
                ("cistern", ("esp32c3", "dc:da:0c:12:34:02")),
            ])
        );
        assert!(
            devices
                .iter()
                .all(|d| d.by_id.is_some() && d.mismatch.is_none())
        );
    }

    #[test]
    fn verifies_board_identity_and_refuses_swapped_cables() {
        let boards = boards_fixture();
        let manifest = config::Manifest::parse(
            r#"
spec = "quint/tank_pump/system_v2.qnt"
invariant = "safe"

[[node]]
name = "controller"
id = 3
target = "esp32s3"
lang = "c"
project = "firmware/controller"

[[node]]
name = "tank"
id = 1
target = "esp32c3"
lang = "c"
project = "firmware/tank"

[[node]]
name = "cistern"
id = 2
target = "esp32c3"
lang = "c"
project = "firmware/cistern"

[bench]
id = 4
module = "plant"
target = "esp32s3"
project = "firmware/bench"
"#,
        )
        .unwrap();

        let good_devices = vec![
            Device {
                board: Some("bench".into()),
                chip: Some("esp32s3".into()),
                chip_id: Some("44:1b:f6:da:eb:58".into()),
                port: "/dev/cu.usbmodem101".into(),
                by_id: None,
                vid: Some(VID_ESPRESSIF),
                pid: Some(0x1001),
                product: None,
                mismatch: None,
            },
            Device {
                board: Some("controller".into()),
                chip: Some("esp32s3".into()),
                chip_id: Some("aa:bb:cc:dd:ee:03".into()),
                port: "/dev/cu.wchusbserial110".into(),
                by_id: Some("/dev/serial/by-id/usb-1a86_USB_Single_Serial_5738025096-if00".into()),
                vid: Some(VID_WCH),
                pid: Some(0x55d4),
                product: None,
                mismatch: None,
            },
            Device {
                board: Some("tank".into()),
                chip: Some("esp32c3".into()),
                chip_id: Some("dc:da:0c:12:34:01".into()),
                port: "/dev/cu.usbmodem102".into(),
                by_id: None,
                vid: Some(VID_ESPRESSIF),
                pid: Some(0x1001),
                product: None,
                mismatch: None,
            },
            Device {
                board: Some("cistern".into()),
                chip: Some("esp32c3".into()),
                chip_id: Some("dc:da:0c:12:34:02".into()),
                port: "/dev/cu.usbmodem103".into(),
                by_id: None,
                vid: Some(VID_ESPRESSIF),
                pid: Some(0x1001),
                product: None,
                mismatch: None,
            },
        ];

        for (name, port) in [
            ("bench", "/dev/cu.usbmodem101"),
            ("controller", "/dev/cu.wchusbserial110"),
            ("tank", "/dev/cu.usbmodem102"),
            ("cistern", "/dev/cu.usbmodem103"),
        ] {
            let v = verify_board_identity(
                Some(&boards),
                Some(&manifest),
                name,
                port,
                &good_devices,
                &FailingProber,
            )
            .unwrap();
            assert_eq!(v.board, name);
            assert_eq!(v.port, port);
        }

        // Swapped MAC: tank's MAC observed on bench port.
        let tank_on_bench_prober =
            FakeProber::new(&[("/dev/cu.usbmodem999", "esp32c3", "dc:da:0c:12:34:01")]);
        let err = verify_board_identity(
            Some(&boards),
            Some(&manifest),
            "bench",
            "/dev/cu.usbmodem999",
            &[],
            &tank_on_bench_prober,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("tank") && err.contains("bench"), "{err}");

        // Swapped port path mapped in boards.json: cistern port passed as tank.
        let err = verify_board_identity(
            Some(&boards),
            Some(&manifest),
            "tank",
            "/dev/cu.usbmodem103",
            &good_devices,
            &FailingProber,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("cistern") && err.contains("tank"), "{err}");

        // Controller CH34x bridge passed as bench (even when unmapped in boards.json).
        let err = verify_board_identity(
            None,
            Some(&manifest),
            "bench",
            "/dev/serial/by-id/usb-1a86_USB_Single_Serial_999999-if00",
            &[],
            &FailingProber,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("CH34x"), "{err}");

        // Controller macOS WCH port path passed as bench (even without boards.json).
        let err = verify_board_identity(
            None,
            Some(&manifest),
            "bench",
            "/dev/cu.wchusbserial110",
            &[],
            &FailingProber,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("CH34x"), "{err}");

        // Controller CH34x bridge from boards.json passed as bench.
        let err = verify_board_identity(
            Some(&boards),
            Some(&manifest),
            "bench",
            "/dev/serial/by-id/usb-1a86_USB_Single_Serial_5738025096-if00",
            &[],
            &FailingProber,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("controller") && err.contains("bench"), "{err}");

        // Fail closed when no MAC is pinned in boards.json, manifest expects a chip, and esptool fails.
        let unpinned_c3_device = vec![Device {
            board: None,
            chip: None,
            chip_id: Some("dc:da:0c:12:34:01".into()),
            port: "/dev/cu.usbmodem102".into(),
            by_id: None,
            vid: Some(VID_ESPRESSIF),
            pid: Some(0x1001),
            product: None,
            mismatch: None,
        }];
        let err = verify_board_identity(
            None,
            Some(&manifest),
            "bench",
            "/dev/cu.usbmodem102",
            &unpinned_c3_device,
            &FailingProber,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("cannot verify identity") && err.contains("esp32s3"),
            "{err}"
        );

        // Wrong chip target (esp32s3 on tank which expects esp32c3).
        let wrong_chip =
            FakeProber::new(&[("/dev/cu.usbmodem888", "esp32s3", "dc:da:0c:12:34:99")]);
        let err = verify_board_identity(
            None,
            Some(&manifest),
            "tank",
            "/dev/cu.usbmodem888",
            &[],
            &wrong_chip,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("esp32s3") && err.contains("esp32c3"), "{err}");

        // Fail closed when boards.json expects a MAC and probe returns None.
        let err = verify_board_identity(
            Some(&boards),
            Some(&manifest),
            "tank",
            "/dev/cu.usbmodem777",
            &[],
            &FailingProber,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("cannot verify identity"), "{err}");
    }

    #[test]
    fn skips_probing_non_esp_usb_devices_and_propagates_probe_errors() {
        struct GuardedProber<'a> {
            unexpected_port: &'a str,
            inner: FakeProber,
        }

        impl Prober for GuardedProber<'_> {
            fn probe(&self, port: &str) -> Result<Option<ProbeResult>> {
                assert_ne!(
                    port, self.unexpected_port,
                    "unexpected probe of non-ESP USB device on {port}"
                );
                self.inner.probe(port)
            }
        }

        struct ErrProber;

        impl Prober for ErrProber {
            fn probe(&self, _port: &str) -> Result<Option<ProbeResult>> {
                bail!("bad ESPTOOL override")
            }
        }

        let raw = vec![
            RawPort {
                port: "/dev/ttyACM9".into(),
                by_id: None,
                vid: Some(0x2341), // Arduino, not an ESP/bridge VID
                pid: Some(0x0043),
                serial: None,
                product: Some("Arduino Uno".into()),
                manufacturer: None,
            },
            RawPort {
                port: "/dev/ttyACM0".into(),
                by_id: None,
                vid: Some(VID_ESPRESSIF),
                pid: Some(0x1001),
                serial: None,
                product: None,
                manufacturer: None,
            },
            RawPort {
                port: "/dev/ttyS0".into(),
                by_id: None,
                vid: None,
                pid: None,
                serial: None,
                product: None,
                manufacturer: None,
            },
        ];

        let prober = GuardedProber {
            unexpected_port: "/dev/ttyACM9",
            inner: FakeProber::new(&[("/dev/ttyACM0", "esp32s3", "44:1b:f6:da:eb:58")]),
        };
        let devices = discover_devices(&raw, None, &prober).unwrap();
        assert_eq!(devices.len(), 3);
        assert_eq!(devices[0].port, "/dev/ttyACM9");
        assert!(devices[0].chip.is_none() && devices[0].chip_id.is_none());
        assert_eq!(devices[1].chip.as_deref(), Some("esp32s3"));

        let err = discover_devices(&raw[1..2], None, &ErrProber)
            .unwrap_err()
            .to_string();
        assert!(err.contains("bad ESPTOOL override"), "{err}");
    }

    #[test]
    fn boards_map_prefers_by_id_and_rejects_duplicates() {
        let boards = boards_fixture();
        // `cistern` precedes `tank` alphabetically, and shares the old `/dev/ttyACM`-style port
        // slot in this synthetic check while `by_id` identifies `tank`.
        let swapped_ports = BoardMap::parse(
            r#"{
              "cistern": {
                "mac": "DC:DA:0C:12:34:02",
                "port": "/dev/ttyACM0",
                "by_id": "/dev/serial/by-id/usb-Espressif_USB_JTAG_serial_debug_unit_dc:da:0c:12:34:02-if00"
              },
              "tank": {
                "mac": "DC:DA:0C:12:34:01",
                "port": "/dev/ttyACM1",
                "by_id": "/dev/serial/by-id/usb-Espressif_USB_JTAG_serial_debug_unit_dc:da:0c:12:34:01-if00"
              }
            }"#,
        )
        .unwrap();
        assert_eq!(
            swapped_ports.board_for_port(
                "/dev/ttyACM0",
                Some(
                    "/dev/serial/by-id/usb-Espressif_USB_JTAG_serial_debug_unit_dc:da:0c:12:34:01-if00"
                ),
            ),
            Some("tank")
        );
        assert_eq!(
            boards.board_for_port("/dev/cu.usbmodem102", None),
            Some("tank")
        );

        for bad in [
            r#"{"a": {"mac": "dc:da:0c:12:34:01"}, "b": {"mac": "DCDA0C123401"}}"#,
            r#"{"a": {"by_id": "/dev/serial/by-id/same"}, "b": {"by_id": "/dev/serial/by-id/same"}}"#,
            r#"{"a": {"port": "/dev/ttyACM0"}, "b": {"port": "/dev/ttyACM0"}}"#,
        ] {
            let err = BoardMap::parse(bad).unwrap_err().to_string();
            assert!(err.contains("duplicate"), "{err}");
        }
    }
}
