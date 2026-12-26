// Remote MCP Streamable HTTP (2025-03-26) endpoint at `/mcp`.
//
// Each remote MCP client (Claude Code, Claude Desktop, Antigravity, curl, etc.) connects with its own
// subscription and tokens — zero local SLOP or Quint install needed. On `initialize`, this module spawns
// `slop --config <project>/slop.toml mcp` in its own process group with an allowlisted environment,
// bridges JSON-RPC messages over stdin/stdout, streams server notifications over SSE (`GET /mcp`), and
// publishes live tool calls/results onto `hub` so the web UI updates in real time.
import { spawn } from 'node:child_process';
import { randomBytes, randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { agentEnv } from './agents/session.mjs';
import { createLineSplitter } from './lines.mjs';

export const MAX_MCP_BODY = 1024 * 1024;
export const DEFAULT_MAX_SESSIONS = 8;
export const DEFAULT_IDLE_TIMEOUT_MS = 30 * 60 * 1000;
export const DEFAULT_REQUEST_TIMEOUT_MS = 15 * 60 * 1000;
const KILL_GRACE_MS = 2000;
const MAX_STDOUT_LINE = 8 * 1024 * 1024;
const SSE_KEEPALIVE_MS = 25 * 1000;
const MAX_RECENT_EVENTS = 50;
const GROUP = process.platform !== 'win32';

const JSON_TYPE = 'application/json; charset=utf-8';
const TEXT_TYPE = 'text/plain; charset=utf-8';

function jsonRpcError(id, code, message) {
  return { jsonrpc: '2.0', id: id ?? null, error: { code, message } };
}

function sendJson(res, status, payload, extra = {}) {
  if (res.writableEnded) return;
  res.writeHead(status, {
    'content-type': JSON_TYPE,
    'x-content-type-options': 'nosniff',
    'cache-control': 'no-store',
    ...extra,
  });
  res.end(JSON.stringify(payload));
}

function sendEmpty(res, status, extra = {}) {
  if (res.writableEnded) return;
  res.writeHead(status, {
    'x-content-type-options': 'nosniff',
    'cache-control': 'no-store',
    ...extra,
  });
  res.end();
}

function sendText(res, status, text, extra = {}) {
  if (res.writableEnded) return;
  res.writeHead(status, {
    'content-type': TEXT_TYPE,
    'x-content-type-options': 'nosniff',
    'cache-control': 'no-store',
    ...extra,
  });
  res.end(text);
}

function isJsonContentType(header) {
  if (typeof header !== 'string') return false;
  const media = header.split(';', 1)[0].trim().toLowerCase();
  return media === 'application/json';
}

function readBody(req, maxBytes = MAX_MCP_BODY) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    let total = 0;
    let settled = false;
    const fail = (err) => {
      if (settled) return;
      settled = true;
      reject(err);
    };
    req.on('data', (chunk) => {
      if (settled) return;
      total += chunk.length;
      if (total > maxBytes) {
        const err = Object.assign(new Error('request body too large'), { status: 413 });
        req.resume();
        return fail(err);
      }
      chunks.push(chunk);
    });
    req.on('end', () => {
      if (settled) return;
      settled = true;
      resolve(Buffer.concat(chunks).toString('utf8'));
    });
    req.on('error', (err) => fail(err));
  });
}

function idKey(id) {
  return `${typeof id}:${String(id)}`;
}

function hasId(msg) {
  return msg !== null && typeof msg === 'object' && Object.hasOwn(msg, 'id') && msg.id !== null && msg.id !== undefined;
}

function extractToolText(resp) {
  if (resp?.error) return String(resp.error.message ?? 'MCP error');
  const content = resp?.result?.content;
  if (!Array.isArray(content)) return '';
  return content
    .filter((c) => c && c.type === 'text' && typeof c.text === 'string')
    .map((c) => c.text)
    .join('\n');
}

function isToolOk(resp) {
  return !resp?.error && resp?.result?.isError !== true;
}

function spawnSlopMcp({ slopBin, projectDir }) {
  const childEnv = agentEnv(process.env);
  return spawn(slopBin, ['--config', join(projectDir, 'slop.toml'), 'mcp'], {
    cwd: projectDir,
    env: childEnv,
    stdio: ['pipe', 'pipe', 'pipe'],
    shell: false,
    detached: GROUP,
  });
}

export function createRemoteMcpService({
  hub,
  projects,
  slopBin,
  maxSessions = DEFAULT_MAX_SESSIONS,
  idleTimeoutMs = DEFAULT_IDLE_TIMEOUT_MS,
  requestTimeoutMs = DEFAULT_REQUEST_TIMEOUT_MS,
  spawnChild = spawnSlopMcp,
  sseKeepaliveMs = SSE_KEEPALIVE_MS,
}) {
  const byId = new Map(projects.map((p) => [p.id, p]));
  const fallbackProject = projects[0] ?? null;
  const sessions = new Map(); // full sessionId -> session object
  const recent = []; // ring buffer of recent remote MCP events for newly opened browsers

  function recordRecent(entry) {
    recent.push(entry);
    if (recent.length > MAX_RECENT_EVENTS) recent.splice(0, recent.length - MAX_RECENT_EVENTS);
  }

  function resolveProject(url) {
    const id = url.searchParams.get('project');
    if (!id) return fallbackProject;
    return byId.get(id) ?? null;
  }

  function signalChild(child, sig) {
    if (!child?.pid) return;
    try {
      if (GROUP) process.kill(-child.pid, sig);
      else child.kill(sig);
    } catch {
      // process group already exited
    }
  }

  function startSession(project, clientName = null) {
    const id = randomBytes(24).toString('hex');
    const shortId = id.slice(0, 8);
    const child = spawnChild({ slopBin, projectDir: project.dir });
    const session = {
      id,
      shortId,
      project: project.id,
      client: clientName,
      createdAt: Date.now(),
      lastUsedAt: Date.now(),
      child,
      closed: false,
      pending: new Map(), // idKey(rpcId) -> { resolve, reject, timer, rpcId, toolMeta? }
      streams: new Set(), // active SSE response objects
      killTimer: null,
    };

    const closeStreams = () => {
      for (const s of session.streams) {
        clearInterval(s.keepalive);
        if (!s.res.writableEnded) s.res.end();
      }
      session.streams.clear();
    };

    const failPending = (reason) => {
      for (const p of session.pending.values()) {
        clearTimeout(p.timer);
        p.cleanupListener?.();
        if (p.toolMeta) {
          const durationMs = Date.now() - p.toolMeta.startedAt;
          const ev = {
            type: 'tool_result',
            id: p.toolMeta.callId,
            tool: p.toolMeta.tool,
            ok: false,
            text: `${p.toolMeta.tool}: error\n${reason}`,
            durationMs,
            source: 'remote_mcp',
            sessionId: session.shortId,
          };
          hub.publish({ type: 'agent', project: session.project, event: ev });
          recordRecent({ ts: Date.now(), project: session.project, sessionId: session.shortId, kind: 'tool_result', tool: p.toolMeta.tool, ok: false, text: ev.text, durationMs, callId: p.toolMeta.callId });
        }
        p.reject(new Error(reason));
      }
      session.pending.clear();
    };

    const cleanup = (reason = 'session closed') => {
      if (session.closed) return;
      session.closed = true;
      sessions.delete(session.id);
      closeStreams();
      failPending(reason);
      hub.publish({
        type: 'mcp',
        project: session.project,
        event: { type: 'session_close', sessionId: session.shortId, reason },
      });
    };

    const lines = createLineSplitter((line) => {
      if (!line.trim()) return;
      let msg;
      try {
        msg = JSON.parse(line);
      } catch {
        return;
      }
      if (hasId(msg)) {
        const key = idKey(msg.id);
        const pending = session.pending.get(key);
        if (pending) {
          session.pending.delete(key);
          clearTimeout(pending.timer);
          pending.cleanupListener?.();
          session.lastUsedAt = Date.now();
          if (pending.toolMeta) {
            const ok = isToolOk(msg);
            const text = extractToolText(msg);
            const durationMs = Date.now() - pending.toolMeta.startedAt;
            const ev = {
              type: 'tool_result',
              id: pending.toolMeta.callId,
              tool: pending.toolMeta.tool,
              ok,
              text,
              durationMs,
              source: 'remote_mcp',
              sessionId: session.shortId,
            };
            hub.publish({ type: 'agent', project: session.project, event: ev });
            recordRecent({
              ts: Date.now(),
              project: session.project,
              sessionId: session.shortId,
              kind: 'tool_result',
              tool: pending.toolMeta.tool,
              ok,
              text,
              durationMs,
              callId: pending.toolMeta.callId,
            });
          }
          pending.resolve(msg);
          return;
        }
      }
      // Server-initiated notification or unmatched message -> forward to any open SSE stream.
      const frame = `event: message\ndata: ${JSON.stringify(msg)}\n\n`;
      for (const s of session.streams) {
        if (!s.res.writableEnded) s.res.write(frame);
      }
    }, { maxLine: MAX_STDOUT_LINE });

    child.stdout.on('data', (chunk) => lines.push(chunk));
    child.stderr.resume();
    child.on('error', (err) => cleanup(`slop mcp failed to start: ${err.message}`));
    child.on('close', (code, sig) => {
      clearTimeout(session.killTimer);
      cleanup(sig ? `slop mcp exited (${sig})` : `slop mcp exited (code ${code ?? 'unknown'})`);
    });

    session.write = (msg) => {
      if (session.closed || child.stdin.destroyed || !child.stdin.writable) {
        throw new Error('MCP session is closed');
      }
      child.stdin.write(`${JSON.stringify(msg)}\n`);
    };

    session.request = (msg, { res } = {}) => {
      if (session.closed) return Promise.reject(new Error('MCP session is closed'));
      const key = idKey(msg.id);
      if (session.pending.has(key)) {
        return Promise.resolve(jsonRpcError(msg.id, -32600, `duplicate in-flight request id ${JSON.stringify(msg.id)}`));
      }
      session.lastUsedAt = Date.now();

      let toolMeta = null;
      if (msg.method === 'tools/call' && typeof msg.params?.name === 'string') {
        const callId = `mcp-${randomUUID().slice(0, 8)}`;
        const tool = msg.params.name;
        const input = msg.params.arguments && typeof msg.params.arguments === 'object' ? msg.params.arguments : {};
        toolMeta = { callId, tool, input, startedAt: Date.now() };
        hub.publish({
          type: 'agent',
          project: session.project,
          event: {
            type: 'tool_call',
            id: callId,
            server: 'slop',
            tool,
            input,
            source: 'remote_mcp',
            sessionId: session.shortId,
          },
        });
        recordRecent({
          ts: toolMeta.startedAt,
          project: session.project,
          sessionId: session.shortId,
          kind: 'tool_call',
          tool,
          input,
          callId,
        });
      }

      return new Promise((resolve, reject) => {
        const sendCancel = (reason) => {
          try {
            session.write({
              jsonrpc: '2.0',
              method: 'notifications/cancelled',
              params: { requestId: msg.id, reason },
            });
          } catch {
            // stdin already closed
          }
        };

        const timer = setTimeout(() => {
          const entry = session.pending.get(key);
          if (!entry) return;
          session.pending.delete(key);
          sendCancel('request timed out');
          if (entry.toolMeta) {
            const durationMs = Date.now() - entry.toolMeta.startedAt;
            const text = `${entry.toolMeta.tool}: timeout`;
            hub.publish({
              type: 'agent',
              project: session.project,
              event: {
                type: 'tool_result',
                id: entry.toolMeta.callId,
                tool: entry.toolMeta.tool,
                ok: false,
                text,
                durationMs,
                source: 'remote_mcp',
                sessionId: session.shortId,
              },
            });
            recordRecent({
              ts: Date.now(),
              project: session.project,
              sessionId: session.shortId,
              kind: 'tool_result',
              tool: entry.toolMeta.tool,
              ok: false,
              text,
              durationMs,
              callId: entry.toolMeta.callId,
            });
          }
          resolve(jsonRpcError(msg.id, -32603, 'MCP request timed out'));
        }, requestTimeoutMs);
        timer.unref();

        // If the HTTP client disconnects before the response is written, cancel the in-flight tool.
        // Note: req.complete is already true once readBody() finishes, so we must watch `res.close`.
        const onResClose = () => {
          if (res.writableEnded) return;
          if (!session.pending.has(key)) return;
          sendCancel('client disconnected');
        };
        const cleanupListener = () => {
          if (res) res.removeListener('close', onResClose);
        };
        if (res) res.once('close', onResClose);

        session.pending.set(key, { resolve, reject, timer, rpcId: msg.id, toolMeta, cleanupListener });
        try {
          session.write(msg);
        } catch (err) {
          session.pending.delete(key);
          clearTimeout(timer);
          cleanupListener();
          reject(err);
        }
      });
    };

    session.terminate = (reason = 'session terminated', graceMs = KILL_GRACE_MS) => {
      cleanup(reason);
      try {
        child.stdin.end();
      } catch {
        // ignore
      }
      signalChild(child, 'SIGTERM');
      if (!session.killTimer) {
        session.killTimer = setTimeout(() => signalChild(child, 'SIGKILL'), graceMs);
        session.killTimer.unref();
      }
    };

    sessions.set(id, session);
    return session;
  }

  // Periodically reap idle sessions that have no in-flight requests.
  const sweepMs = Math.max(50, Math.min(Math.floor(idleTimeoutMs / 2), 60 * 1000));
  const reaper = setInterval(() => {
    const now = Date.now();
    for (const s of [...sessions.values()]) {
      if (s.pending.size === 0 && now - s.lastUsedAt >= idleTimeoutMs) {
        s.terminate('session expired due to inactivity');
      }
    }
  }, sweepMs);
  reaper.unref();

  async function handlePost(req, res, url) {
    if (!isJsonContentType(req.headers['content-type'])) {
      return sendText(res, 415, 'Content-Type must be application/json\n');
    }
    let raw;
    try {
      raw = await readBody(req, MAX_MCP_BODY);
    } catch (err) {
      if (err?.status === 413) return sendText(res, 413, 'request body too large\n');
      return sendText(res, 400, 'failed to read request body\n');
    }

    let body;
    try {
      body = JSON.parse(raw);
    } catch {
      return sendJson(res, 400, jsonRpcError(null, -32700, 'Parse error: invalid JSON'));
    }

    const sessionHeader = req.headers['mcp-session-id'];
    const sessionId = typeof sessionHeader === 'string' && sessionHeader.trim() ? sessionHeader.trim() : null;

    // Handle JSON-RPC batch (array).
    if (Array.isArray(body)) {
      if (body.length === 0) return sendJson(res, 400, jsonRpcError(null, -32600, 'Invalid Request: empty batch'));
      if (!sessionId) return sendJson(res, 400, jsonRpcError(null, -32600, 'Mcp-Session-Id header is required'));
      const session = sessions.get(sessionId);
      if (!session) return sendText(res, 404, 'unknown or expired MCP session\n');
      const requests = [];
      for (const item of body) {
        if (!item || typeof item !== 'object' || typeof item.method !== 'string') {
          requests.push(Promise.resolve(jsonRpcError(item?.id ?? null, -32600, 'Invalid Request')));
        } else if (hasId(item)) {
          requests.push(session.request(item, { res }).catch((e) => jsonRpcError(item.id, -32603, e.message)));
        } else {
          try {
            session.write(item);
          } catch (e) {
            return sendJson(res, 500, jsonRpcError(null, -32603, e.message));
          }
        }
      }
      if (requests.length === 0) return sendEmpty(res, 202);
      const responses = await Promise.all(requests);
      return sendJson(res, 200, responses);
    }

    if (!body || typeof body !== 'object' || typeof body.method !== 'string') {
      return sendJson(res, 400, jsonRpcError(body?.id ?? null, -32600, 'Invalid Request: missing method'));
    }

    // Initialization request: creates a new session and spawns `slop mcp`.
    if (body.method === 'initialize') {
      if (sessionId) {
        return sendJson(res, 400, jsonRpcError(body.id ?? null, -32600, 'Invalid Request: session is already initialized'));
      }
      if (!slopBin) {
        return sendJson(res, 503, jsonRpcError(body.id, -32603, 'slop binary is not built: run `cargo build -p slop`'));
      }
      const project = resolveProject(url);
      if (!project) return sendText(res, 400, 'unknown project\n');
      if (sessions.size >= maxSessions) {
        return sendJson(res, 503, jsonRpcError(body.id, -32603, `maximum remote MCP sessions (${maxSessions}) reached`));
      }
      if (!hasId(body)) {
        return sendJson(res, 400, jsonRpcError(null, -32600, 'initialize must be a JSON-RPC request with an id'));
      }
      const clientInfo = body.params?.clientInfo;
      const clientName = typeof clientInfo?.name === 'string'
        ? (typeof clientInfo.version === 'string' ? `${clientInfo.name} ${clientInfo.version}` : clientInfo.name)
        : null;

      let session;
      try {
        session = startSession(project, clientName);
      } catch (err) {
        return sendJson(res, 500, jsonRpcError(body.id, -32603, `cannot start slop mcp: ${err.message}`));
      }

      try {
        const resp = await session.request(body, { res });
        if (resp?.error) {
          session.terminate('initialize failed');
          return sendJson(res, 400, resp);
        }
        hub.publish({
          type: 'mcp',
          project: session.project,
          event: { type: 'session_open', sessionId: session.shortId, client: session.client },
        });
        return sendJson(res, 200, resp, { 'mcp-session-id': session.id });
      } catch (err) {
        session.terminate('initialize error');
        return sendJson(res, 500, jsonRpcError(body.id, -32603, err.message));
      }
    }

    if (!sessionId) {
      return sendJson(res, 400, jsonRpcError(body.id ?? null, -32600, 'Mcp-Session-Id header is required'));
    }
    const session = sessions.get(sessionId);
    if (!session) return sendText(res, 404, 'unknown or expired MCP session\n');

    // Notification (no `id`): forward to child and return 202 Accepted.
    if (!hasId(body)) {
      try {
        session.lastUsedAt = Date.now();
        session.write(body);
        return sendEmpty(res, 202);
      } catch (err) {
        return sendJson(res, 500, jsonRpcError(null, -32603, err.message));
      }
    }

    // Standard JSON-RPC request.
    try {
      const resp = await session.request(body, { res });
      return sendJson(res, 200, resp);
    } catch (err) {
      return sendJson(res, 500, jsonRpcError(body.id, -32603, err.message));
    }
  }

  function handleGet(req, res) {
    const accept = String(req.headers.accept ?? '');
    if (!accept.includes('text/event-stream')) {
      return sendText(res, 406, 'Accept header must include text/event-stream\n');
    }
    const sessionHeader = req.headers['mcp-session-id'];
    const sessionId = typeof sessionHeader === 'string' && sessionHeader.trim() ? sessionHeader.trim() : null;
    if (!sessionId) return sendText(res, 400, 'Mcp-Session-Id header is required\n');
    const session = sessions.get(sessionId);
    if (!session) return sendText(res, 404, 'unknown or expired MCP session\n');

    session.lastUsedAt = Date.now();
    res.writeHead(200, {
      'content-type': 'text/event-stream; charset=utf-8',
      'cache-control': 'no-store',
      'x-content-type-options': 'nosniff',
      connection: 'keep-alive',
    });
    res.write(': connected\n\n');

    const keepalive = setInterval(() => {
      if (!res.writableEnded) res.write(': keepalive\n\n');
    }, sseKeepaliveMs);
    keepalive.unref();

    const entry = { res, keepalive };
    session.streams.add(entry);
    req.on('close', () => {
      clearInterval(keepalive);
      session.streams.delete(entry);
    });
  }

  function handleDelete(req, res) {
    const sessionHeader = req.headers['mcp-session-id'];
    const sessionId = typeof sessionHeader === 'string' && sessionHeader.trim() ? sessionHeader.trim() : null;
    if (!sessionId) return sendText(res, 400, 'Mcp-Session-Id header is required\n');
    const session = sessions.get(sessionId);
    if (!session) return sendText(res, 404, 'unknown or expired MCP session\n');
    session.terminate('client closed session');
    return sendEmpty(res, 204);
  }

  function handler(req, res, url) {
    if (req.method === 'POST') return handlePost(req, res, url);
    if (req.method === 'GET') return handleGet(req, res);
    if (req.method === 'DELETE') return handleDelete(req, res);
    return sendText(res, 405, 'method not allowed\n', { allow: 'GET, POST, DELETE' });
  }

  function status() {
    return {
      enabled: slopBin !== null,
      endpoint: '/mcp',
      sessions: [...sessions.values()].map((s) => ({
        id: s.shortId,
        project: s.project,
        client: s.client,
        createdAt: s.createdAt,
        inFlight: s.pending.size,
      })),
      recent: recent.slice(),
    };
  }

  hub.status('mcp', status);

  return {
    handler,
    status,
    async close() {
      clearInterval(reaper);
      const list = [...sessions.values()];
      for (const s of list) s.terminate('server shutting down', 500);
      await Promise.all(
        list.map((s) => new Promise((resolve) => {
          if (s.child.exitCode !== null || s.child.signalCode !== null) return resolve();
          const t = setTimeout(resolve, 1000);
          t.unref();
          s.child.once('close', () => {
            clearTimeout(t);
            resolve();
          });
        })),
      );
    },
    killNow() {
      clearInterval(reaper);
      for (const s of [...sessions.values()]) {
        signalChild(s.child, 'SIGKILL');
        s.terminate('killed', 0);
      }
    },
  };
}
