// Remote MCP Streamable HTTP endpoint (/mcp) and interactive web UI helpers:
// protocol lifecycle, auth/Origin/Host security, SSE notifications, concurrency, timeouts,
// idle reaping, crash recovery, real `slop mcp` E2E, and DOT graph inspector parsing.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { request } from 'node:http';
import { spawn } from 'node:child_process';
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import WebSocket from 'ws';
import { createHub } from '../server/hub.mjs';
import { startAppServer } from '../server/http.mjs';
import { createRemoteMcpService } from '../server/mcp.mjs';
import { findSlopBin } from '../server/config.mjs';
import { formatClaudeMcpCommand, formatDuration, formatMcpJsonConfig, mcpEndpointUrl, nodeInspectorData, parseDotGraph } from '../public/lib/mcp-ui.mjs';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '../..');
const TOKEN = 'remote-mcp-test-token-0123456789';
const AUTH = { authorization: `Bearer ${TOKEN}` };

// Tiny inline Node script simulating `slop mcp` over stdio for deterministic edge-case tests.
const FAKE_MCP_SCRIPT = `
const readline = require('node:readline');
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
const pending = new Map();
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
    process.stdout.write(JSON.stringify({
      jsonrpc: '2.0',
      id: msg.id,
      result: {
        protocolVersion: '2025-03-26',
        capabilities: { tools: {} },
        serverInfo: { name: 'fake-slop', version: '0.1.0' },
      },
    }) + '\\n');
    return;
  }
  if (msg.method === 'notifications/cancelled') {
    const id = msg.params && msg.params.requestId;
    const t = pending.get(id);
    if (t) { clearTimeout(t); pending.delete(id); }
    process.stdout.write(JSON.stringify({
      jsonrpc: '2.0',
      method: 'notifications/message',
      params: { level: 'info', data: 'cancelled:' + id },
    }) + '\\n');
    return;
  }
  if (msg.method === 'tools/list') {
    process.stdout.write(JSON.stringify({
      jsonrpc: '2.0',
      id: msg.id,
      result: { tools: [{ name: 'check', description: 'fake check', inputSchema: { type: 'object' } }] },
    }) + '\\n');
    return;
  }
  if (msg.method === 'tools/call') {
    const name = msg.params && msg.params.name;
    const args = (msg.params && msg.params.arguments) || {};
    if (name === 'notify_then_ok') {
      process.stdout.write(JSON.stringify({
        jsonrpc: '2.0',
        method: 'notifications/progress',
        params: { progress: 1, total: 2 },
      }) + '\\n');
    }
    if (name === 'slow') {
      const ms = Number(args.ms || 500);
      const t = setTimeout(() => {
        pending.delete(msg.id);
        process.stdout.write(JSON.stringify({
          jsonrpc: '2.0',
          id: msg.id,
          result: { content: [{ type: 'text', text: 'check: holds' }], isError: false },
        }) + '\\n');
      }, ms);
      pending.set(msg.id, t);
      return;
    }
    if (name === 'crash') {
      process.exit(42);
    }
    if (name === 'fail_tool') {
      process.stdout.write(JSON.stringify({
        jsonrpc: '2.0',
        id: msg.id,
        result: { content: [{ type: 'text', text: 'check: violated\\nstep 4' }], isError: true },
      }) + '\\n');
      return;
    }
    process.stdout.write(JSON.stringify({
      jsonrpc: '2.0',
      id: msg.id,
      result: { content: [{ type: 'text', text: name + ': holds\\nall good' }], isError: false },
    }) + '\\n');
    return;
  }
  if (msg.id !== undefined) {
    process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: msg.id, result: { ok: true } }) + '\\n');
  }
});
`;

function spawnFakeMcp() {
  return spawn(process.execPath, ['-e', FAKE_MCP_SCRIPT], {
    stdio: ['pipe', 'pipe', 'pipe'],
    shell: false,
    detached: process.platform !== 'win32',
  });
}

function httpReq(app, { method = 'GET', path = '/mcp', headers = {}, body = null } = {}) {
  return new Promise((resolve, reject) => {
    const req = request({ host: '127.0.0.1', port: app.address.port, method, path, headers }, (res) => {
      let data = '';
      res.on('data', (d) => (data += d));
      res.on('end', () => resolve({ status: res.statusCode, headers: res.headers, body: data }));
    });
    req.on('error', reject);
    if (body !== null) req.write(body);
    req.end();
  });
}

function connectWs(url, headers = {}) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(url, { headers });
    const msgs = [];
    const waiters = [];
    ws.on('message', (d) => {
      const m = JSON.parse(d.toString());
      const at = waiters.findIndex((w) => w.pred(m));
      if (at < 0) return msgs.push(m);
      waiters.splice(at, 1)[0].resolve(m);
    });
    ws.next = (pred, timeoutMs = 5000) => {
      const at = msgs.findIndex(pred);
      if (at >= 0) return Promise.resolve(msgs.splice(at, 1)[0]);
      return new Promise((res, rej) => {
        const timer = setTimeout(() => rej(new Error('timed out waiting for WS message')), timeoutMs);
        waiters.push({ pred, resolve: (m) => { clearTimeout(timer); res(m); } });
      });
    };
    ws.once('open', () => resolve(ws));
    ws.once('error', reject);
    ws.once('unexpected-response', (_req, res) => reject(new Error(`HTTP ${res.statusCode}`)));
  });
}

async function setupFake(t, opts = {}) {
  const root = mkdtempSync(join(tmpdir(), 'slop-mcp-test-'));
  const pub = join(root, 'public');
  mkdirSync(pub);
  writeFileSync(join(pub, 'index.html'), '<!doctype html><title>SLOP</title>');
  const hub = createHub();
  const mcp = createRemoteMcpService({
    hub,
    projects: [{ id: '.', dir: root }],
    slopBin: opts.slopBin === undefined ? '/fake/slop' : opts.slopBin,
    spawnChild: opts.spawnChild ?? spawnFakeMcp,
    maxSessions: opts.maxSessions ?? 4,
    idleTimeoutMs: opts.idleTimeoutMs ?? 60_000,
    requestTimeoutMs: opts.requestTimeoutMs ?? 5_000,
    sseKeepaliveMs: 60_000,
  });
  const app = await startAppServer({
    hub,
    publicDir: pub,
    mcp: mcp.handler,
    publicHosts: opts.publicHosts ?? [],
    host: '127.0.0.1',
    port: 0,
    token: TOKEN,
  });
  t.after(async () => {
    await mcp.close();
    await app.close();
    rmSync(root, { recursive: true, force: true });
  });
  return { app, hub, mcp, root };
}

test('remote MCP enforces auth, Host, Origin DNS-rebinding guard, Content-Type, and body size', async (t) => {
  const { app } = await setupFake(t);
  const initBody = JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: {} });

  // No token / wrong token -> 401.
  assert.equal((await httpReq(app, { method: 'POST', headers: { 'content-type': 'application/json' }, body: initBody })).status, 401);
  assert.equal((await httpReq(app, { method: 'POST', headers: { authorization: 'Bearer wrong-token-000000', 'content-type': 'application/json' }, body: initBody })).status, 401);

  // Wrong Host -> 403.
  assert.equal((await httpReq(app, { method: 'POST', headers: { ...AUTH, host: 'evil.example', 'content-type': 'application/json' }, body: initBody })).status, 403);

  // Foreign Origin (DNS rebinding / CSRF) -> 403.
  assert.equal((await httpReq(app, { method: 'POST', headers: { ...AUTH, origin: 'https://evil.example', 'content-type': 'application/json' }, body: initBody })).status, 403);

  // Bad Content-Type -> 415.
  assert.equal((await httpReq(app, { method: 'POST', headers: { ...AUTH, 'content-type': 'text/plain' }, body: initBody })).status, 415);

  // Invalid JSON -> 400 with JSON-RPC -32700.
  const badJson = await httpReq(app, { method: 'POST', headers: { ...AUTH, 'content-type': 'application/json' }, body: '{bad' });
  assert.equal(badJson.status, 400);
  assert.equal(JSON.parse(badJson.body).error.code, -32700);

  // Unsupported method -> 405.
  assert.equal((await httpReq(app, { method: 'PUT', headers: AUTH })).status, 405);

  // Oversize body (> 1 MiB) -> 413.
  const huge = 'x'.repeat(1024 * 1024 + 64);
  assert.equal((await httpReq(app, { method: 'POST', headers: { ...AUTH, 'content-type': 'application/json' }, body: huge })).status, 413);
});

test('SLOP_PUBLIC_HOSTS allows reverse-proxy Host, https Origin, and Secure launch cookie', async (t) => {
  const { app } = await setupFake(t, { publicHosts: ['app.slopfirst.com'] });
  const initBody = JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: {} });

  const res = await httpReq(app, {
    method: 'POST',
    headers: { ...AUTH, host: 'app.slopfirst.com', origin: 'https://app.slopfirst.com', 'content-type': 'application/json' },
    body: initBody,
  });
  assert.equal(res.status, 200);
  assert.ok(res.headers['mcp-session-id']);

  const launchCode = new URL(app.launchUrl()).searchParams.get('launch');
  const launched = await httpReq(app, {
    method: 'GET',
    path: `/?launch=${launchCode}`,
    headers: { host: 'app.slopfirst.com', 'x-forwarded-proto': 'https' },
  });
  assert.equal(launched.status, 303);
  assert.match(String(launched.headers['set-cookie']), /;\s*Secure\b/);
});

test('remote MCP session lifecycle publishes live WS events, streams SSE, and hides full session id from /api/status', async (t) => {
  const { app } = await setupFake(t);
  const ws = await connectWs(app.wsUrl, AUTH);
  t.after(() => ws.close());

  // 1. Initialize creates a session.
  const initRes = await httpReq(app, {
    method: 'POST',
    headers: { ...AUTH, 'content-type': 'application/json' },
    body: JSON.stringify({
      jsonrpc: '2.0',
      id: 1,
      method: 'initialize',
      params: { protocolVersion: '2025-03-26', capabilities: {}, clientInfo: { name: 'claude-code', version: '2.0' } },
    }),
  });
  assert.equal(initRes.status, 200);
  const sid = initRes.headers['mcp-session-id'];
  assert.ok(sid && sid.length >= 32, 'returns random Mcp-Session-Id');
  const opened = await ws.next((m) => m.type === 'mcp' && m.event?.type === 'session_open');
  assert.equal(opened.event.client, 'claude-code 2.0');
  assert.equal(opened.event.sessionId, sid.slice(0, 8));

  // /api/status exposes only the short prefix, never the full secret session id.
  const statusRes = await httpReq(app, { path: '/api/status', headers: AUTH });
  assert.ok(!statusRes.body.includes(sid), 'full Mcp-Session-Id must never leak in /api/status');
  const status = JSON.parse(statusRes.body);
  assert.equal(status.mcp.sessions.length, 1);
  assert.equal(status.mcp.sessions[0].id, sid.slice(0, 8));

  // 2. Notification returns 202 Accepted.
  const notif = await httpReq(app, {
    method: 'POST',
    headers: { ...AUTH, 'content-type': 'application/json', 'mcp-session-id': sid },
    body: JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }),
  });
  assert.equal(notif.status, 202);

  // 3. GET /mcp requires Accept: text/event-stream, then streams server notifications.
  assert.equal((await httpReq(app, { method: 'GET', headers: { ...AUTH, 'mcp-session-id': sid } })).status, 406);
  const sseChunks = [];
  const sseReq = request({
    host: '127.0.0.1',
    port: app.address.port,
    method: 'GET',
    path: '/mcp',
    headers: { ...AUTH, accept: 'text/event-stream', 'mcp-session-id': sid },
  });
  const sseOpen = new Promise((resolve) => {
    sseReq.on('response', (res) => {
      assert.equal(res.statusCode, 200);
      res.on('data', (d) => sseChunks.push(d.toString()));
      resolve(res);
    });
  });
  sseReq.end();
  await sseOpen;

  // 4. tools/call emits SSE notification AND live WS tool_call + tool_result events.
  const callRes = await httpReq(app, {
    method: 'POST',
    headers: { ...AUTH, 'content-type': 'application/json', 'mcp-session-id': sid },
    body: JSON.stringify({
      jsonrpc: '2.0',
      id: 2,
      method: 'tools/call',
      params: { name: 'notify_then_ok', arguments: { spec: 'quint/demo.qnt' } },
    }),
  });
  assert.equal(callRes.status, 200);
  const parsedCall = JSON.parse(callRes.body);
  assert.equal(parsedCall.result.isError, false);

  const wsCall = await ws.next((m) => m.type === 'agent' && m.event?.type === 'tool_call');
  const wsRes = await ws.next((m) => m.type === 'agent' && m.event?.type === 'tool_result');
  assert.equal(wsCall.event.source, 'remote_mcp');
  assert.equal(wsCall.event.tool, 'notify_then_ok');
  assert.equal(wsRes.event.source, 'remote_mcp');
  assert.equal(wsRes.event.ok, true);
  assert.equal(wsRes.event.id, wsCall.event.id);

  // Wait briefly for SSE chunk delivery.
  await new Promise((r) => setTimeout(r, 40));
  assert.match(sseChunks.join(''), /notifications\/progress/, 'SSE stream received server notification');
  sseReq.destroy();

  // 5. Batch request (array of two requests) returns array of two responses.
  const batchRes = await httpReq(app, {
    method: 'POST',
    headers: { ...AUTH, 'content-type': 'application/json', 'mcp-session-id': sid },
    body: JSON.stringify([
      { jsonrpc: '2.0', id: 10, method: 'tools/list' },
      { jsonrpc: '2.0', id: 11, method: 'tools/call', params: { name: 'fail_tool', arguments: {} } },
    ]),
  });
  assert.equal(batchRes.status, 200);
  const batch = JSON.parse(batchRes.body);
  assert.equal(batch.length, 2);
  assert.equal(batch[1].result.isError, true);

  // Duplicate initialize with an existing Mcp-Session-Id is refused.
  const dupInit = await httpReq(app, {
    method: 'POST',
    headers: { ...AUTH, 'content-type': 'application/json', 'mcp-session-id': sid },
    body: JSON.stringify({ jsonrpc: '2.0', id: 50, method: 'initialize', params: {} }),
  });
  assert.equal(dupInit.status, 400);
  assert.equal(JSON.parse(dupInit.body).error.code, -32600);

  // 6. DELETE /mcp terminates the session and subsequent calls get 404.
  const del = await httpReq(app, { method: 'DELETE', headers: { ...AUTH, 'mcp-session-id': sid } });
  assert.equal(del.status, 204);
  const closed = await ws.next((m) => m.type === 'mcp' && m.event?.type === 'session_close');
  assert.equal(closed.event.sessionId, sid.slice(0, 8));

  const afterDel = await httpReq(app, {
    method: 'POST',
    headers: { ...AUTH, 'content-type': 'application/json', 'mcp-session-id': sid },
    body: JSON.stringify({ jsonrpc: '2.0', id: 99, method: 'tools/list' }),
  });
  assert.equal(afterDel.status, 404);
});

test('remote MCP handles maxSessions cap, request timeout cancellation, child crash, and missing slop binary', async (t) => {
  // Missing slop binary -> 503.
  const noBin = await setupFake(t, { slopBin: null });
  const r503 = await httpReq(noBin.app, {
    method: 'POST',
    headers: { ...AUTH, 'content-type': 'application/json' },
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: {} }),
  });
  assert.equal(r503.status, 503);

  // maxSessions = 1, short requestTimeoutMs = 120ms.
  const { app } = await setupFake(t, { maxSessions: 1, requestTimeoutMs: 120 });
  const init1 = await httpReq(app, {
    method: 'POST',
    headers: { ...AUTH, 'content-type': 'application/json' },
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: {} }),
  });
  assert.equal(init1.status, 200);
  const sid1 = init1.headers['mcp-session-id'];

  // Second session refused with 503 while first is active.
  const init2 = await httpReq(app, {
    method: 'POST',
    headers: { ...AUTH, 'content-type': 'application/json' },
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: {} }),
  });
  assert.equal(init2.status, 503);

  // Slow tool times out cleanly with JSON-RPC -32603.
  const timedOut = await httpReq(app, {
    method: 'POST',
    headers: { ...AUTH, 'content-type': 'application/json', 'mcp-session-id': sid1 },
    body: JSON.stringify({ jsonrpc: '2.0', id: 2, method: 'tools/call', params: { name: 'slow', arguments: { ms: 2000 } } }),
  });
  assert.equal(timedOut.status, 200);
  assert.equal(JSON.parse(timedOut.body).error.code, -32603);

  // Child crash mid-request returns 500 and frees the session slot.
  const crashed = await httpReq(app, {
    method: 'POST',
    headers: { ...AUTH, 'content-type': 'application/json', 'mcp-session-id': sid1 },
    body: JSON.stringify({ jsonrpc: '2.0', id: 3, method: 'tools/call', params: { name: 'crash', arguments: {} } }),
  });
  assert.equal(crashed.status, 500);

  // Slot is now free for a new session.
  const init3 = await httpReq(app, {
    method: 'POST',
    headers: { ...AUTH, 'content-type': 'application/json' },
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: {} }),
  });
  assert.equal(init3.status, 200);
});

test('client disconnect cancels in-flight tool and idle reaper closes only idle sessions', async (t) => {
  const { app } = await setupFake(t, { idleTimeoutMs: 180, requestTimeoutMs: 5000 });
  const init = await httpReq(app, {
    method: 'POST',
    headers: { ...AUTH, 'content-type': 'application/json' },
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: {} }),
  });
  const sid = init.headers['mcp-session-id'];

  // Open SSE stream so we observe the fake child's `cancelled:<id>` notification.
  const sseChunks = [];
  const sseReq = request({
    host: '127.0.0.1',
    port: app.address.port,
    method: 'GET',
    path: '/mcp',
    headers: { ...AUTH, accept: 'text/event-stream', 'mcp-session-id': sid },
  });
  await new Promise((resolve) => {
    sseReq.on('response', (res) => {
      res.on('data', (d) => sseChunks.push(d.toString()));
      resolve();
    });
    sseReq.end();
  });

  // Start a slow request and destroy the client socket mid-flight.
  const slowReq = request({
    host: '127.0.0.1',
    port: app.address.port,
    method: 'POST',
    path: '/mcp',
    headers: { ...AUTH, 'content-type': 'application/json', 'mcp-session-id': sid },
  });
  slowReq.on('error', () => {});
  slowReq.write(JSON.stringify({ jsonrpc: '2.0', id: 77, method: 'tools/call', params: { name: 'slow', arguments: { ms: 1500 } } }));
  slowReq.end();
  await new Promise((r) => setTimeout(r, 40));
  slowReq.destroy();

  // Child should receive notifications/cancelled for id 77.
  await new Promise((r) => setTimeout(r, 80));
  assert.match(sseChunks.join(''), /cancelled:77/, 'disconnect sent notifications/cancelled to child');
  sseReq.destroy();

  // Wait for the idle reaper (> 180ms + sweep) on a fresh idle session.
  const initIdle = await httpReq(app, {
    method: 'POST',
    headers: { ...AUTH, 'content-type': 'application/json' },
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: {} }),
  });
  const sidIdle = initIdle.headers['mcp-session-id'];
  await new Promise((r) => setTimeout(r, 340));
  const afterIdle = await httpReq(app, {
    method: 'POST',
    headers: { ...AUTH, 'content-type': 'application/json', 'mcp-session-id': sidIdle },
    body: JSON.stringify({ jsonrpc: '2.0', id: 2, method: 'tools/list' }),
  });
  assert.equal(afterIdle.status, 404, 'idle session was reaped');
});

test('real slop mcp end-to-end handshake, tools/list, and tools/call over Streamable HTTP', async (t) => {
  let slopBin;
  try {
    slopBin = findSlopBin({ root: REPO_ROOT });
  } catch {
    t.skip('slop binary is not built');
    return;
  }
  const pub = join(REPO_ROOT, 'app/public');
  const hub = createHub();
  const mcp = createRemoteMcpService({
    hub,
    projects: [{ id: '.', dir: REPO_ROOT }],
    slopBin,
    requestTimeoutMs: 30_000,
  });
  const app = await startAppServer({ hub, publicDir: pub, mcp: mcp.handler, host: '127.0.0.1', port: 0, token: TOKEN });
  t.after(async () => {
    await mcp.close();
    await app.close();
  });

  const ws = await connectWs(app.wsUrl, AUTH);
  t.after(() => ws.close());

  const init = await httpReq(app, {
    method: 'POST',
    headers: { ...AUTH, 'content-type': 'application/json' },
    body: JSON.stringify({
      jsonrpc: '2.0',
      id: 1,
      method: 'initialize',
      params: { protocolVersion: '2025-03-26', capabilities: {}, clientInfo: { name: 'e2e-test', version: '1.0' } },
    }),
  });
  assert.equal(init.status, 200, init.body);
  const sid = init.headers['mcp-session-id'];
  assert.ok(sid);
  const initJson = JSON.parse(init.body);
  assert.ok(initJson.result?.serverInfo?.name, 'real slop mcp answered initialize');

  const notif = await httpReq(app, {
    method: 'POST',
    headers: { ...AUTH, 'content-type': 'application/json', 'mcp-session-id': sid },
    body: JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }),
  });
  assert.equal(notif.status, 202);

  const list = await httpReq(app, {
    method: 'POST',
    headers: { ...AUTH, 'content-type': 'application/json', 'mcp-session-id': sid },
    body: JSON.stringify({ jsonrpc: '2.0', id: 2, method: 'tools/list', params: {} }),
  });
  assert.equal(list.status, 200, list.body);
  const tools = JSON.parse(list.body).result.tools.map((x) => x.name);
  assert.ok(tools.includes('check'), `expected check in ${tools}`);
  assert.ok(tools.includes('generate'), `expected generate in ${tools}`);
  assert.ok(tools.includes('replay_host'), `expected replay_host in ${tools}`);

  // Run a real `generate_check` call through remote MCP and verify live WS updates.
  const genCheck = await httpReq(app, {
    method: 'POST',
    headers: { ...AUTH, 'content-type': 'application/json', 'mcp-session-id': sid },
    body: JSON.stringify({ jsonrpc: '2.0', id: 3, method: 'tools/call', params: { name: 'generate_check', arguments: {} } }),
  });
  assert.equal(genCheck.status, 200, genCheck.body);
  const genBody = JSON.parse(genCheck.body);
  assert.equal(genBody.result?.isError, false, genCheck.body);
  const wsCall = await ws.next((m) => m.type === 'agent' && m.event?.type === 'tool_call' && m.event?.tool === 'generate_check');
  const wsRes = await ws.next((m) => m.type === 'agent' && m.event?.type === 'tool_result' && m.event?.id === wsCall.event.id);
  assert.equal(wsRes.event.source, 'remote_mcp');
  assert.equal(wsRes.event.tool, 'generate_check');
  assert.equal(wsRes.event.ok, true);

  const del = await httpReq(app, { method: 'DELETE', headers: { ...AUTH, 'mcp-session-id': sid } });
  assert.equal(del.status, 204);
});

test('mcp-ui helpers build safe connect snippets and parse reference DOT graphs', () => {
  assert.equal(mcpEndpointUrl('https://app.slopfirst.com/', '.'), 'https://app.slopfirst.com/mcp');
  assert.equal(mcpEndpointUrl('https://app.slopfirst.com', 'tank'), 'https://app.slopfirst.com/mcp?project=tank');
  assert.match(formatClaudeMcpCommand('https://app.slopfirst.com', '.'), /^claude mcp add --transport http slop "https:\/\/app\.slopfirst\.com\/mcp"/);
  assert.ok(!formatClaudeMcpCommand('https://app.slopfirst.com').includes(TOKEN));
  const cfg = JSON.parse(formatMcpJsonConfig('https://app.slopfirst.com', '.'));
  assert.equal(cfg.mcpServers.slop.type, 'http');
  assert.equal(cfg.mcpServers.slop.url, 'https://app.slopfirst.com/mcp');

  assert.equal(formatDuration(45), '45 ms');
  assert.equal(formatDuration(2350), '2.4 s');

  const dot = readFileSync(join(REPO_ROOT, 'app/server/reference/controller.dot'), 'utf8');
  const graph = parseDotGraph(dot);
  assert.ok(graph.nodes.size >= 2, 'parsed controller states');
  assert.ok(graph.edges.length >= 1, 'parsed controller transitions');
  const firstNode = [...graph.nodes.keys()][0];
  const info = nodeInspectorData(graph, firstNode);
  assert.equal(info.id, firstNode);
  assert.ok(Array.isArray(info.incoming) && Array.isArray(info.outgoing));

  // Malformed / empty DOT never throws.
  assert.equal(parseDotGraph('').nodes.size, 0);
  assert.equal(parseDotGraph('/* comment */').edges.length, 0);
});
