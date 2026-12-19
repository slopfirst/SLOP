//! Fake bench child process speaking `@L` and `@C` using the generated plant
//! and node logic, so `slop larp <trace> --bench fake` runs end-to-end on a
//! laptop without hardware.
//!
//! The fake bench runs in lockstep with `slop larp`: it advances one tick only
//! when `FakeBenchLink::read_line` finds nothing left to read and no command
//! waiting for its ack, so every command lands at the tick the driver sent it
//! on, however loaded the host.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use tempfile::TempDir;

use crate::generate::Rendered;
use crate::larp::bench::{self, Event, Link};

/// Host-to-fake line that advances simulated time by one tick. Same as
/// `TICK_LINE` in `FAKE_BENCH_C`. Internal to the fake: never sent to a real bench.
const TICK_LINE: &str = "@T\n";

const CTRL_WRAP_C: &str = r#"#define logic_init ctrl_logic_init
#define logic_step ctrl_logic_step
#define logic_state_id ctrl_logic_state_id
#include "logic.c"

static logic_state_t g_ctrl_state;

void ctrl_wrap_init(void) {
    logic_init(&g_ctrl_state);
}

void ctrl_wrap_step(int32_t now_ms, bool tank_msg, int32_t tank,
                    bool cistern_msg, int32_t cistern,
                    bool *out_pump, uint8_t *out_state_id) {
    logic_input_t in = {0};
    in.now_ms = now_ms;
    in.tank_msg = tank_msg;
    in.tank = tank;
    in.cistern_msg = cistern_msg;
    in.cistern = cistern;
    logic_output_t out = {0};
    logic_step(&g_ctrl_state, &in, &out);
    *out_pump = out.pump;
    *out_state_id = logic_state_id(&g_ctrl_state);
}
"#;

const TANK_WRAP_C: &str = r#"#define logic_init tank_logic_init
#define logic_step tank_logic_step
#define logic_state_id tank_logic_state_id
#include "logic.c"

static logic_state_t g_tank_state;

void tank_wrap_init(void) {
    logic_init(&g_tank_state);
}

void tank_wrap_step(int32_t now_ms, int32_t sim,
                    bool *out_send, int32_t *out_level, uint8_t *out_state_id) {
    logic_input_t in = {0};
    in.now_ms = now_ms;
    in.sim = sim;
    logic_output_t out = {0};
    logic_step(&g_tank_state, &in, &out);
    *out_send = out.send;
    *out_level = out.level;
    *out_state_id = logic_state_id(&g_tank_state);
}
"#;

const CISTERN_WRAP_C: &str = r#"#define logic_init cistern_logic_init
#define logic_step cistern_logic_step
#define logic_state_id cistern_logic_state_id
#include "logic.c"

static logic_state_t g_cistern_state;

void cistern_wrap_init(void) {
    logic_init(&g_cistern_state);
}

void cistern_wrap_step(int32_t now_ms, int32_t sim,
                       bool *out_send, int32_t *out_level, uint8_t *out_state_id) {
    logic_input_t in = {0};
    in.now_ms = now_ms;
    in.sim = sim;
    logic_output_t out = {0};
    logic_step(&g_cistern_state, &in, &out);
    *out_send = out.send;
    *out_level = out.level;
    *out_state_id = logic_state_id(&g_cistern_state);
}
"#;

const FAKE_BENCH_C: &str = r#"#include <inttypes.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "plant.h"

extern void ctrl_wrap_init(void);
extern void ctrl_wrap_step(int32_t now_ms, bool tank_msg, int32_t tank,
                           bool cistern_msg, int32_t cistern,
                           bool *out_pump, uint8_t *out_state_id);

extern void tank_wrap_init(void);
extern void tank_wrap_step(int32_t now_ms, int32_t sim,
                           bool *out_send, int32_t *out_level, uint8_t *out_state_id);

extern void cistern_wrap_init(void);
extern void cistern_wrap_step(int32_t now_ms, int32_t sim,
                              bool *out_send, int32_t *out_level, uint8_t *out_state_id);

#define NODE_TANK    (1u << 0)
#define NODE_CISTERN (1u << 1)
#define NODE_CTRL    (1u << 2)
#define NODE_ALL     (NODE_TANK | NODE_CISTERN | NODE_CTRL)

#define DELAY_MS     500
#define REORDER_MAX  2000
#define HOLD_LEN     16

/* Host-to-fake line that advances one tick. Same as `TICK_LINE` in fake.rs. */
#define TICK_LINE    "@T\n"

typedef struct {
    bool used;
    int64_t due_ms;
    unsigned src_bit;
    int32_t val;
} held_t;

static plant_state_t g_plant;
static bool g_prev_pump = false;
static uint8_t g_tank_sid = 255;
static uint8_t g_cistern_sid = 255;
static uint8_t g_ctrl_sid = 255;
static uint8_t g_seq[3] = {0, 0, 0};

static unsigned g_node_down = 0;
static unsigned g_drop = 0;
static unsigned g_delay = 0;
static unsigned g_reorder = 0;
static unsigned g_dup = 0;
static unsigned g_power = 0;
static bool g_stuck_pump = false;

static held_t g_delay_q[HOLD_LEN];
static bool g_reorder_valid = false;
static unsigned g_reorder_src = 0;
static int32_t g_reorder_val = 0;
static int64_t g_reorder_until = 0;

static held_t g_cmd_delay_q[HOLD_LEN];
static bool g_cmd_reorder_valid = false;
static bool g_cmd_reorder_val = false;
static int64_t g_cmd_reorder_until = 0;

static unsigned node_bit(const char *name) {
    if (!name || !name[0]) return NODE_ALL;
    if (strcmp(name, "tank") == 0) return NODE_TANK;
    if (strcmp(name, "cistern") == 0) return NODE_CISTERN;
    if (strcmp(name, "controller") == 0) return NODE_CTRL;
    return 0;
}

static bool extract_int(const char *line, const char *key, int64_t *out) {
    char pat[64];
    snprintf(pat, sizeof pat, "\"%s\":", key);
    const char *p = strstr(line, pat);
    if (!p) return false;
    p += strlen(pat);
    while (*p == ' ' || *p == '\t') p++;
    char *end = NULL;
    long long v = strtoll(p, &end, 10);
    if (end == p) return false;
    *out = (int64_t)v;
    return true;
}

static bool extract_bool(const char *line, const char *key, bool *out) {
    char pat[64];
    snprintf(pat, sizeof pat, "\"%s\":", key);
    const char *p = strstr(line, pat);
    if (!p) return false;
    p += strlen(pat);
    while (*p == ' ' || *p == '\t') p++;
    if (strncmp(p, "true", 4) == 0) { *out = true; return true; }
    if (strncmp(p, "false", 5) == 0) { *out = false; return true; }
    return false;
}

static bool extract_str(const char *line, const char *key, char *out, size_t cap) {
    char pat[64];
    snprintf(pat, sizeof pat, "\"%s\":\"", key);
    const char *p = strstr(line, pat);
    if (!p) return false;
    p += strlen(pat);
    size_t i = 0;
    while (*p && *p != '"' && i + 1 < cap) {
        out[i++] = *p++;
    }
    out[i] = '\0';
    return *p == '"';
}

static void emit_ack(int64_t t_ms, uint32_t id, bool ok) {
    printf("@L {\"t\":%" PRId64 ",\"ev\":\"ack\",\"id\":%" PRIu32 ",\"ok\":%s}\n",
           t_ms, id, ok ? "true" : "false");
    fflush(stdout);
}

static void emit_msg(int64_t t_ms, const char *src, const char *dst,
                     const char *type, uint8_t seq, uint16_t val, const char *act) {
    printf("@L {\"t\":%" PRId64 ",\"ev\":\"msg\",\"src\":\"%s\",\"dst\":\"%s\","
           "\"type\":\"%s\",\"seq\":%u,\"val\":%u,\"act\":\"%s\"}\n",
           t_ms, src, dst, type, (unsigned)seq, (unsigned)val, act);
}

static void emit_plant(int64_t t_ms, int32_t tank, int32_t cistern, bool pump) {
    printf("@L {\"t\":%" PRId64 ",\"ev\":\"plant\",\"tank\":%d,\"cistern\":%d,\"pump\":%s}\n",
           t_ms, (int)tank, (int)cistern, pump ? "true" : "false");
}

static void emit_fault(int64_t t_ms, const char *kind, const char *node, bool on) {
    if (node && node[0]) {
        printf("@L {\"t\":%" PRId64 ",\"ev\":\"fault\",\"kind\":\"%s\",\"node\":\"%s\",\"on\":%s}\n",
               t_ms, kind, node, on ? "true" : "false");
    } else {
        printf("@L {\"t\":%" PRId64 ",\"ev\":\"fault\",\"kind\":\"%s\",\"on\":%s}\n",
               t_ms, kind, on ? "true" : "false");
    }
}

static void clear_all_faults(void) {
    if (g_power & NODE_TANK) {
        tank_wrap_init();
        g_tank_sid = 255;
    }
    if (g_power & NODE_CISTERN) {
        cistern_wrap_init();
        g_cistern_sid = 255;
    }
    g_node_down = 0;
    g_drop = 0;
    g_delay = 0;
    g_reorder = 0;
    g_dup = 0;
    g_power = 0;
    g_stuck_pump = false;
    memset(g_delay_q, 0, sizeof g_delay_q);
    g_reorder_valid = false;
    memset(g_cmd_delay_q, 0, sizeof g_cmd_delay_q);
    g_cmd_reorder_valid = false;
    plant_init(&g_plant);
    g_prev_pump = false;
}

static void handle_cmd(int64_t t_ms, const char *line) {
    if (strncmp(line, "@C ", 3) != 0) return;
    int64_t id_val = 0;
    if (!extract_int(line, "id", &id_val) || id_val < 0) return;
    uint32_t id = (uint32_t)id_val;

    char cmd[32] = {0};
    if (!extract_str(line, "cmd", cmd, sizeof cmd)) {
        emit_ack(t_ms, id, false);
        return;
    }

    if (strcmp(cmd, "plant") == 0) {
        int64_t tank = 0, cistern = 0;
        if (!extract_int(line, "tank", &tank) || !extract_int(line, "cistern", &cistern)) {
            emit_ack(t_ms, id, false);
            return;
        }
        g_plant.tank = (int32_t)tank;
        g_plant.cistern = (int32_t)cistern;
        emit_ack(t_ms, id, true);
        return;
    }

    if (strcmp(cmd, "clear") == 0) {
        clear_all_faults();
        emit_ack(t_ms, id, true);
        return;
    }

    if (strcmp(cmd, "fault") == 0) {
        char kind[32] = {0};
        char node[32] = {0};
        bool on = false;
        if (!extract_str(line, "kind", kind, sizeof kind) || !extract_bool(line, "on", &on)) {
            emit_ack(t_ms, id, false);
            return;
        }
        bool has_node = extract_str(line, "node", node, sizeof node);
        unsigned bit = has_node ? node_bit(node) : NODE_ALL;
        if (has_node && bit == 0) {
            emit_ack(t_ms, id, false);
            return;
        }
        if (strcmp(kind, "node_down") == 0) {
            if (on) g_node_down |= bit; else g_node_down &= ~bit;
        } else if (strcmp(kind, "drop") == 0) {
            if (on) g_drop |= bit; else g_drop &= ~bit;
        } else if (strcmp(kind, "delay") == 0) {
            if (on) g_delay |= bit; else g_delay &= ~bit;
        } else if (strcmp(kind, "reorder") == 0) {
            if (on) g_reorder |= bit; else g_reorder &= ~bit;
        } else if (strcmp(kind, "dup") == 0) {
            if (on) g_dup |= bit; else g_dup &= ~bit;
        } else if (strcmp(kind, "stuck_pump") == 0) {
            g_stuck_pump = on;
        } else if (strcmp(kind, "power") == 0) {
            unsigned prev = g_power;
            if (on) g_power |= bit; else g_power &= ~bit;
            if ((prev & NODE_TANK) && !(g_power & NODE_TANK)) {
                tank_wrap_init();
                g_tank_sid = 255;
            }
            if ((prev & NODE_CISTERN) && !(g_power & NODE_CISTERN)) {
                cistern_wrap_init();
                g_cistern_sid = 255;
            }
        } else {
            emit_ack(t_ms, id, false);
            return;
        }
        emit_fault(t_ms, kind, has_node ? node : NULL, on);
        emit_ack(t_ms, id, true);
        return;
    }

    emit_ack(t_ms, id, false);
}

static bool enqueue_held(held_t *q, int64_t due_ms, unsigned src_bit, int32_t val) {
    for (int i = 0; i < HOLD_LEN; i++) {
        if (!q[i].used) {
            q[i].used = true;
            q[i].due_ms = due_ms;
            q[i].src_bit = src_bit;
            q[i].val = val;
            return true;
        }
    }
    return false;
}

static void route_level(int64_t t_ms, unsigned src_bit, const char *src_name,
                        uint8_t seq, int32_t level,
                        bool *got_tank, int32_t *tank_lvl,
                        bool *got_cistern, int32_t *cistern_lvl) {
    unsigned ends = src_bit | NODE_CTRL;
    const char *act = "fwd";
    bool deliver_now = true;
    bool release_held = false;
    unsigned held_src = 0;
    int32_t held_val = 0;

    if ((g_node_down & ends) || (g_drop & ends)) {
        act = "drop";
        deliver_now = false;
    } else if (g_delay & ends) {
        if (enqueue_held(g_delay_q, t_ms + DELAY_MS, src_bit, level)) {
            act = "delay";
        } else {
            act = "drop";
        }
        deliver_now = false;
    } else if (g_reorder & ends) {
        if (!g_reorder_valid) {
            g_reorder_valid = true;
            g_reorder_src = src_bit;
            g_reorder_val = level;
            g_reorder_until = t_ms + REORDER_MAX;
            act = "reorder";
            deliver_now = false;
        } else {
            act = "fwd";
            deliver_now = true;
            release_held = true;
            held_src = g_reorder_src;
            held_val = g_reorder_val;
            g_reorder_valid = false;
        }
    } else if (g_dup & ends) {
        act = "dup";
    }

    emit_msg(t_ms, src_name, "controller", "LEVEL", seq, (uint16_t)level, act);
    if (deliver_now) {
        if (src_bit == NODE_TANK) {
            *got_tank = true;
            *tank_lvl = level;
        } else if (src_bit == NODE_CISTERN) {
            *got_cistern = true;
            *cistern_lvl = level;
        }
    }
    /* Held frame arrives after the overtaking frame. */
    if (release_held) {
        if (held_src == NODE_TANK) {
            *got_tank = true;
            *tank_lvl = held_val;
        } else if (held_src == NODE_CISTERN) {
            *got_cistern = true;
            *cistern_lvl = held_val;
        }
    }
}

static void route_pump_cmd(int64_t t_ms, uint8_t seq, bool pump,
                           bool *cmd_msg, bool *cmd_val) {
    unsigned ends = NODE_CTRL;
    const char *act = "fwd";
    bool deliver_now = true;
    bool release_held = false;
    bool held_val = false;

    if ((g_node_down & ends) || (g_drop & ends)) {
        act = "drop";
        deliver_now = false;
    } else if (g_delay & ends) {
        if (enqueue_held(g_cmd_delay_q, t_ms + DELAY_MS, NODE_CTRL, pump ? 1 : 0)) {
            act = "delay";
        } else {
            act = "drop";
        }
        deliver_now = false;
    } else if (g_reorder & ends) {
        if (!g_cmd_reorder_valid) {
            g_cmd_reorder_valid = true;
            g_cmd_reorder_val = pump;
            g_cmd_reorder_until = t_ms + REORDER_MAX;
            act = "reorder";
            deliver_now = false;
        } else {
            act = "fwd";
            deliver_now = true;
            release_held = true;
            held_val = g_cmd_reorder_val;
            g_cmd_reorder_valid = false;
        }
    } else if (g_dup & ends) {
        act = "dup";
    }

    emit_msg(t_ms, "controller", "bench", "PUMP_CMD", seq, pump ? 1 : 0, act);
    if (deliver_now) {
        *cmd_msg = true;
        *cmd_val = pump;
    }
    if (release_held) {
        *cmd_msg = true;
        *cmd_val = held_val;
    }
}

static void step_once(int64_t t_ms) {
    bool got_tank = false;
    int32_t tank_lvl = 0;
    bool got_cistern = false;
    int32_t cistern_lvl = 0;

    /* 1. Release due delayed/reordered frames */
    for (int i = 0; i < HOLD_LEN; i++) {
        if (g_delay_q[i].used && t_ms >= g_delay_q[i].due_ms) {
            if (g_delay_q[i].src_bit == NODE_TANK) {
                got_tank = true;
                tank_lvl = g_delay_q[i].val;
            } else if (g_delay_q[i].src_bit == NODE_CISTERN) {
                got_cistern = true;
                cistern_lvl = g_delay_q[i].val;
            }
            g_delay_q[i].used = false;
        }
    }
    if (g_reorder_valid && t_ms >= g_reorder_until) {
        if (g_reorder_src == NODE_TANK) {
            got_tank = true;
            tank_lvl = g_reorder_val;
        } else if (g_reorder_src == NODE_CISTERN) {
            got_cistern = true;
            cistern_lvl = g_reorder_val;
        }
        g_reorder_valid = false;
    }

    /* 2. Step tank sensor */
    if (!(g_power & NODE_TANK)) {
        bool send = false;
        int32_t level = 0;
        uint8_t sid = 0;
        tank_wrap_step((int32_t)t_ms, g_plant.tank, &send, &level, &sid);
        if (sid != g_tank_sid) {
            g_tank_sid = sid;
            const char *act = (g_node_down & NODE_TANK) ? "drop" : "fwd";
            emit_msg(t_ms, "tank", "bench", "STATE", ++g_seq[0], sid, act);
        }
        if (send) {
            route_level(t_ms, NODE_TANK, "tank", ++g_seq[0], level,
                        &got_tank, &tank_lvl, &got_cistern, &cistern_lvl);
        }
    }

    /* 3. Step cistern sensor */
    if (!(g_power & NODE_CISTERN)) {
        bool send = false;
        int32_t level = 0;
        uint8_t sid = 0;
        cistern_wrap_step((int32_t)t_ms, g_plant.cistern, &send, &level, &sid);
        if (sid != g_cistern_sid) {
            g_cistern_sid = sid;
            const char *act = (g_node_down & NODE_CISTERN) ? "drop" : "fwd";
            emit_msg(t_ms, "cistern", "bench", "STATE", ++g_seq[1], sid, act);
        }
        if (send) {
            route_level(t_ms, NODE_CISTERN, "cistern", ++g_seq[1], level,
                        &got_tank, &tank_lvl, &got_cistern, &cistern_lvl);
        }
    }

    /* 4. Step controller and route PUMP_CMD */
    bool pump = false;
    uint8_t ctrl_sid = 0;
    ctrl_wrap_step((int32_t)t_ms, got_tank, tank_lvl, got_cistern, cistern_lvl,
                   &pump, &ctrl_sid);
    if (ctrl_sid != g_ctrl_sid) {
        g_ctrl_sid = ctrl_sid;
        const char *act = (g_node_down & NODE_CTRL) ? "drop" : "fwd";
        emit_msg(t_ms, "controller", "bench", "STATE", ++g_seq[2], ctrl_sid, act);
    }

    bool cmd_msg = false;
    bool cmd_val = false;
    for (int i = 0; i < HOLD_LEN; i++) {
        if (g_cmd_delay_q[i].used && t_ms >= g_cmd_delay_q[i].due_ms) {
            cmd_msg = true;
            cmd_val = g_cmd_delay_q[i].val != 0;
            g_cmd_delay_q[i].used = false;
        }
    }
    if (g_cmd_reorder_valid && t_ms >= g_cmd_reorder_until) {
        cmd_msg = true;
        cmd_val = g_cmd_reorder_val;
        g_cmd_reorder_valid = false;
    }
    route_pump_cmd(t_ms, ++g_seq[2], pump, &cmd_msg, &cmd_val);

    /* 5. Step plant */
    plant_input_t pin = {0};
    pin.now_ms = (int32_t)t_ms;
    pin.cmd_msg = cmd_msg;
    pin.cmd = cmd_val;
    pin.relay = g_prev_pump;
    pin.stuck = g_stuck_pump;
    plant_output_t pout = {0};
    plant_step(&g_plant, &pin, &pout);
    g_prev_pump = pout.pump;
    emit_plant(t_ms, pout.tank, pout.cistern, pout.pump);
    fflush(stdout);
}

int main(void) {
    setvbuf(stdout, NULL, _IOLBF, 0);
    plant_init(&g_plant);
    ctrl_wrap_init();
    tank_wrap_init();
    cistern_wrap_init();

    int64_t t_ms = 0;
    char line[512];

    /* Lockstep: simulated time moves one 100 ms tick per TICK_LINE from the
     * host, never on a wall-clock timer, so CPU load cannot shift a command
     * to a later tick. */
    while (fgets(line, sizeof line, stdin)) {
        if (strcmp(line, TICK_LINE) == 0) {
            t_ms += 100;
            step_once(t_ms);
        } else {
            handle_cmd(t_ms, line);
        }
    }
    return 0;
}
"#;

/// A running fake bench child process implementing `bench::Link`.
pub struct FakeBenchLink {
    _dir: TempDir,
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<std::io::Result<String>>,
    _reader: Option<JoinHandle<()>>,
    /// A tick was requested and its closing `plant` line is not read yet.
    tick_pending: bool,
    /// `@C` commands written whose `ack` line is not read yet.
    unacked: usize,
}

impl FakeBenchLink {
    /// Compiles the fake bench process from `rendered` C logic and spawns it
    /// with piped stdin/stdout.
    pub fn spawn(rendered: &[Rendered]) -> Result<Self> {
        let sources: Vec<(&str, &[(PathBuf, String)])> = rendered
            .iter()
            .map(|r| (r.label.as_str(), r.files.as_slice()))
            .collect();
        Self::spawn_sources(&sources)
    }

    fn spawn_sources(sources: &[(&str, &[(PathBuf, String)])]) -> Result<Self> {
        let dir = TempDir::new().context("cannot create temp dir for fake bench")?;
        let program = build_fake_bench(dir.path(), sources)?;

        let mut child = Command::new(&program)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| format!("cannot spawn fake bench {}", program.display()))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("fake bench stdin unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("fake bench stdout unavailable"))?;

        let (tx, rx) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut br = BufReader::new(stdout);
            let mut buf = String::new();
            loop {
                buf.clear();
                match br.read_line(&mut buf) {
                    Ok(0) => break,
                    Ok(_) => {
                        let trimmed = buf.trim_end_matches(['\r', '\n']).to_owned();
                        if tx.send(Ok(trimmed)).is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(Err(err));
                        break;
                    }
                }
            }
        });

        Ok(Self {
            _dir: dir,
            child,
            stdin: Some(stdin),
            rx,
            _reader: Some(reader),
            tick_pending: false,
            unacked: 0,
        })
    }

    fn send(&mut self, line: &str) -> Result<()> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| anyhow!("fake bench stdin closed"))?;
        stdin
            .write_all(line.as_bytes())
            .context("fake bench write failed")?;
        stdin.flush().context("fake bench flush failed")?;
        Ok(())
    }
}

impl Link for FakeBenchLink {
    fn read_line(&mut self, timeout: Duration) -> Result<Option<String>> {
        // The driver reads only once it has sent every command due at the
        // current bench time, so an idle fake with nothing left to read may
        // take the next tick.
        let received = match self.rx.try_recv() {
            Ok(received) => received,
            Err(TryRecvError::Disconnected) => return Ok(None),
            Err(TryRecvError::Empty) => {
                if !self.tick_pending && self.unacked == 0 {
                    self.send(TICK_LINE)?;
                    self.tick_pending = true;
                }
                match self.rx.recv_timeout(timeout) {
                    Ok(received) => received,
                    Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                        return Ok(None);
                    }
                }
            }
        };
        let line = received.context("fake bench read failed")?;
        match bench::parse_line(&line) {
            // `step_once` ends every tick with the plant line.
            Ok(Some(Event::Plant { .. })) => self.tick_pending = false,
            Ok(Some(Event::Ack { .. })) => self.unacked = self.unacked.saturating_sub(1),
            _ => {}
        }
        Ok(Some(line))
    }

    fn write_line(&mut self, line: &str) -> Result<()> {
        self.send(line)?;
        self.unacked += 1;
        Ok(())
    }
}

impl Drop for FakeBenchLink {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(handle) = self._reader.take() {
            let _ = handle.join();
        }
    }
}

fn build_fake_bench(dir: &Path, sources: &[(&str, &[(PathBuf, String)])]) -> Result<PathBuf> {
    let plant = find_source(sources, "bench")?;
    let controller = find_source(sources, "controller")?;
    let tank = find_source(sources, "tank")?;
    let cistern = find_source(sources, "cistern")?;

    let plant_dir = dir.join("plant");
    let ctrl_dir = dir.join("controller");
    let tank_dir = dir.join("tank");
    let cistern_dir = dir.join("cistern");
    for d in [&plant_dir, &ctrl_dir, &tank_dir, &cistern_dir] {
        fs::create_dir_all(d)?;
    }

    write_c_files(&plant_dir, "bench", plant)?;
    write_c_files(&ctrl_dir, "controller", controller)?;
    write_c_files(&tank_dir, "tank", tank)?;
    write_c_files(&cistern_dir, "cistern", cistern)?;

    fs::write(ctrl_dir.join("wrap.c"), CTRL_WRAP_C)?;
    fs::write(tank_dir.join("wrap.c"), TANK_WRAP_C)?;
    fs::write(cistern_dir.join("wrap.c"), CISTERN_WRAP_C)?;
    let main_c = dir.join("fake_bench.c");
    fs::write(&main_c, FAKE_BENCH_C)?;

    let target = env!("SLOP_HOST_TARGET");
    let compiler = cc::Build::new()
        .target(target)
        .host(target)
        .opt_level(0)
        .debug(false)
        .cargo_metadata(false)
        .cargo_warnings(false)
        .emit_rerun_if_env_changed(false)
        .try_get_compiler()
        .context("cannot find a C compiler for fake bench. Install one, or set CC")?;
    ensure!(
        !compiler.is_like_msvc(),
        "fake bench does not support MSVC yet. Use clang or gcc, or set CC"
    );

    let mut objs = Vec::new();
    let compile_obj = |src: PathBuf, inc: &Path, obj: PathBuf| -> Result<PathBuf> {
        let mut cmd = compiler.to_command();
        cmd.args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-c"])
            .arg("-I")
            .arg(inc)
            .arg(&src)
            .arg("-o")
            .arg(&obj);
        let out = crate::proc::output(&mut cmd)?;
        ensure!(
            out.status.success(),
            "fake bench C compile failed on {}:\n{}",
            src.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(obj)
    };

    objs.push(compile_obj(
        plant_dir.join("plant.c"),
        &plant_dir,
        dir.join("plant.o"),
    )?);
    objs.push(compile_obj(
        ctrl_dir.join("wrap.c"),
        &ctrl_dir,
        dir.join("ctrl_wrap.o"),
    )?);
    objs.push(compile_obj(
        tank_dir.join("wrap.c"),
        &tank_dir,
        dir.join("tank_wrap.o"),
    )?);
    objs.push(compile_obj(
        cistern_dir.join("wrap.c"),
        &cistern_dir,
        dir.join("cistern_wrap.o"),
    )?);
    objs.push(compile_obj(main_c, &plant_dir, dir.join("fake_bench.o"))?);

    let program = dir.join(if cfg!(windows) {
        "fake_bench.exe"
    } else {
        "fake_bench"
    });
    let mut link = compiler.to_command();
    link.args(&objs).arg("-o").arg(&program);
    let out = crate::proc::output(&mut link)?;
    ensure!(
        out.status.success(),
        "fake bench link failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(program)
}

fn find_source<'a>(
    sources: &[(&str, &'a [(PathBuf, String)])],
    label: &str,
) -> Result<&'a [(PathBuf, String)]> {
    sources
        .iter()
        .find(|(name, _)| *name == label)
        .map(|(_, files)| *files)
        .ok_or_else(|| {
            anyhow!("fake bench requires the `{label}` module in slop.toml (tank_pump demo system)")
        })
}

fn write_c_files(dir: &Path, label: &str, files: &[(PathBuf, String)]) -> Result<()> {
    let mut wrote = false;
    for (rel, content) in files {
        let Some(name) = rel.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.ends_with(".c") || name.ends_with(".h") {
            fs::write(dir.join(name), content)?;
            wrote = true;
        }
    }
    if !wrote {
        bail!("fake bench requires C logic for `{label}` (no .c/.h files generated)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load_component(root: &Path, rel_dir: &str) -> Vec<(PathBuf, String)> {
        let dir = root.join(rel_dir);
        let mut files = Vec::new();
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if matches!(path.extension().and_then(|e| e.to_str()), Some("c" | "h")) {
                let text = fs::read_to_string(&path).unwrap();
                files.push((path, text));
            }
        }
        files
    }

    fn spawn_demo_fake() -> FakeBenchLink {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let bench = load_component(&root, "firmware/bench/components/plant");
        let ctrl = load_component(&root, "firmware/controller/components/logic");
        let tank = load_component(&root, "firmware/tank/components/logic");
        let cistern = load_component(&root, "firmware/cistern/components/logic");
        let sources: [(&str, &[(PathBuf, String)]); 4] = [
            ("bench", &bench),
            ("controller", &ctrl),
            ("tank", &tank),
            ("cistern", &cistern),
        ];
        let _serial = crate::proc::CANCEL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        FakeBenchLink::spawn_sources(&sources).unwrap()
    }

    fn read_event(link: &mut FakeBenchLink) -> Event {
        let line = link
            .read_line(Duration::from_secs(2))
            .unwrap()
            .expect("expected line from fake bench");
        bench::parse_line(&line)
            .unwrap()
            .expect("expected @L event from fake bench")
    }

    #[test]
    fn fake_bench_holds_time_across_driver_pauses() {
        let mut link = spawn_demo_fake();

        let t1 = loop {
            if let Event::Plant { t, .. } = read_event(&mut link) {
                break t;
            }
        };
        assert_eq!(t1, 100);

        // Pause longer than the old 10 ms timer; simulated time must stay at 100.
        thread::sleep(Duration::from_millis(80));
        link.write_line("@C {\"id\":1,\"cmd\":\"plant\",\"tank\":200,\"cistern\":800}\n")
            .unwrap();
        assert_eq!(
            read_event(&mut link),
            Event::Ack {
                t: 100,
                id: 1,
                ok: true,
            }
        );

        let t2 = loop {
            if let Event::Plant { t, .. } = read_event(&mut link) {
                break t;
            }
        };
        assert_eq!(t2, 200);

        // Mid-tick command before the closing plant line (as in drive_session).
        let first_t3 = read_event(&mut link);
        assert_eq!(first_t3.t_ms(), 300);
        assert!(!matches!(first_t3, Event::Plant { .. }));

        thread::sleep(Duration::from_millis(80));
        link.write_line(
            "@C {\"id\":2,\"cmd\":\"fault\",\"kind\":\"node_down\",\"node\":\"tank\",\"on\":true}\n",
        )
        .unwrap();

        let mut saw_plant = false;
        let mut saw_fault = false;
        loop {
            match read_event(&mut link) {
                Event::Plant { t, .. } => {
                    assert_eq!(t, 300);
                    saw_plant = true;
                }
                Event::Fault { t, kind, .. } => {
                    assert_eq!(t, 300);
                    assert_eq!(kind, "node_down");
                    saw_fault = true;
                }
                Event::Ack { t, id: 2, ok: true } => {
                    assert_eq!(t, 300);
                    assert!(saw_plant, "plant line must arrive before command ack");
                    assert!(saw_fault, "fault line must arrive before command ack");
                    break;
                }
                other => assert_eq!(other.t_ms(), 300, "unexpected tick before ack: {other:?}"),
            }
        }

        let t4 = loop {
            if let Event::Plant { t, .. } = read_event(&mut link) {
                break t;
            }
        };
        assert_eq!(t4, 400);
    }
}
