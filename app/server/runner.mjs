// Interactive pipeline runner for the web UI (`run_step` WebSocket message).
// Runs one allowlisted `slop` CLI command (`check`, `gen`, `trace`, `replay_host`) at a time per
// project, with no shell, allowlisted env, strict path checks, and live `tool_call`/`tool_result`
// broadcasts so every connected browser updates its stage rail, diagrams, spec, and traces in real time.
import { spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { realpath } from 'node:fs/promises';
import { join } from 'node:path';
import { agentEnv } from './agents/session.mjs';
import { safePath } from './project.mjs';

export const RUN_TIMEOUT_MS = 10 * 60 * 1000;
const OUTPUT_TAIL = 32 * 1024;
const KILL_GRACE_MS = 2000;
const GROUP = process.platform !== 'win32';
const NODE_NAME = /^[a-z][a-z0-9_]{0,31}$/;

const ALLOWED_STEPS = new Set(['check', 'generate', 'trace', 'replay_host']);

function cleanRel(raw, prefix, ext) {
  if (typeof raw !== 'string') throw new Error(`expected a path under ${prefix}`);
  const norm = raw.trim().replace(/\\/g, '/').replace(/^\/+/, '');
  if (!norm.startsWith(prefix) || !norm.endsWith(ext) || norm.includes('..') || norm.includes('\0')) {
    throw new Error(`path must be under ${prefix} and end with ${ext}`);
  }
  return norm;
}

function defaultSpawn({ slopBin, args, cwd }) {
  return spawn(slopBin, args, {
    cwd,
    env: agentEnv(process.env),
    stdio: ['ignore', 'pipe', 'pipe'],
    shell: false,
    detached: GROUP,
  });
}

export function createRunnerService({
  hub,
  projects,
  slopBin,
  busy = () => false,
  timeoutMs = RUN_TIMEOUT_MS,
  spawnStep = defaultSpawn,
}) {
  const byId = new Map(projects.map((p) => [p.id, p]));
  const running = new Map(); // project id -> { stop, kill }
  let closed = false;

  const signal = (child, sig) => {
    if (!child?.pid) return;
    try {
      if (GROUP) process.kill(-child.pid, sig);
      else child.kill(sig);
    } catch {
      // process group already gone
    }
  };

  async function buildArgs(projectDir, m) {
    const step = m?.step;
    if (!ALLOWED_STEPS.has(step)) {
      throw new Error(`unsupported step ${JSON.stringify(step)} (expected check, generate, trace, or replay_host)`);
    }
    const root = await realpath(projectDir);
    const base = ['--config', join(projectDir, 'slop.toml')];
    const input = {};

    if (m.spec) {
      const spec = cleanRel(m.spec, 'quint/', '.qnt');
      await safePath(root, spec);
      base.push('--spec', spec);
      input.spec = spec;
    }

    if (step === 'check') {
      return { tool: 'check', input, args: [...base, 'check'] };
    }
    if (step === 'generate') {
      return { tool: 'generate', input, args: [...base, 'gen'] };
    }
    if (step === 'trace') {
      return { tool: 'trace', input, args: [...base, 'trace'] };
    }
    // replay_host
    const node = typeof m.node === 'string' ? m.node.trim() : '';
    if (!NODE_NAME.test(node)) throw new Error('replay_host requires a valid node name');
    const trace = cleanRel(m.trace, 'quint/traces/', '.itf.json');
    await safePath(root, trace);
    input.node = node;
    input.trace = trace;
    return { tool: 'replay_host', input, args: [...base, 'replay', 'host', trace, '--node', node] };
  }

  hub.handle('run_step', async (m) => {
    if (closed) throw new Error('the app is shutting down');
    if (!slopBin) throw new Error('slop binary not found: run `cargo build -p slop` first');
    const p = byId.get(m.project ?? projects[0]?.id);
    if (!p) throw new Error(`unknown project ${JSON.stringify(m.project)}`);
    if (busy(p.id)) throw new Error('the agent is busy on this project: wait until the turn ends');
    if (running.has(p.id)) throw new Error('a pipeline step is already running on this project');

    const { tool, input, args } = await buildArgs(p.dir, m);
    const callId = `ui-${randomUUID().slice(0, 8)}`;
    const startedAt = Date.now();

    let child = null;
    let stopReason = null;
    let killTimer = null;
    let settled = false;

    const stop = (reason = 'stopped') => {
      if (stopReason) return;
      stopReason = reason;
      signal(child, 'SIGTERM');
      killTimer = setTimeout(() => signal(child, 'SIGKILL'), KILL_GRACE_MS);
      killTimer.unref();
    };

    running.set(p.id, { stop, kill: () => signal(child, 'SIGKILL') });
    hub.publish({
      type: 'agent',
      project: p.id,
      event: { type: 'tool_call', id: callId, server: 'slop', tool, input, source: 'web_ui' },
    });

    const timer = setTimeout(() => stop(`timed out after ${Math.round(timeoutMs / 1000)} s`), timeoutMs);
    timer.unref();

    const finish = (ok, code, rawText) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      clearTimeout(killTimer);
      running.delete(p.id);
      const durationMs = Date.now() - startedAt;
      const verdict = ok ? 'ok' : stopReason ? 'error' : 'failed';
      const body = rawText.trim();
      const text = body ? `${tool}: ${verdict}\n${body}` : `${tool}: ${verdict}`;
      hub.publish({
        type: 'agent',
        project: p.id,
        event: { type: 'tool_result', id: callId, tool, ok, code, text, durationMs, source: 'web_ui' },
      });
    };

    try {
      child = spawnStep({ slopBin, args, cwd: p.dir });
    } catch (err) {
      finish(false, null, `could not start slop: ${err.message}`);
      throw new Error(`could not start slop: ${err.message}`);
    }

    let out = '';
    const keep = (d) => (out = (out + d).slice(-OUTPUT_TAIL));
    child.stdout?.on('data', keep);
    child.stderr?.on('data', keep);
    child.once('error', (err) => finish(false, null, `could not start slop: ${err.message}`));
    child.once('close', (code, sig) => {
      if (stopReason) return finish(false, code, `${stopReason}\n${out}`);
      if (sig) return finish(false, code, `killed by ${sig}\n${out}`);
      finish(code === 0, code, out);
    });

    return { callId, tool };
  });

  return {
    busy: (id) => running.has(id),
    async close() {
      closed = true;
      for (const r of running.values()) r.stop('server shutting down');
    },
    killNow() {
      closed = true;
      for (const r of running.values()) r.kill();
      running.clear();
    },
  };
}
