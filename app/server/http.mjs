// HTTP and WebSocket server of the app. Every request needs an allowed Host and the session token.
// The token never rides in a URL and is never printed: the browser gets it as a cookie from a
// one-time launch link, and other clients send it as `authorization: Bearer`.
import { createServer } from 'node:http';
import { readFile, stat } from 'node:fs/promises';
import { extname, join, resolve, sep } from 'node:path';
import { randomBytes, timingSafeEqual } from 'node:crypto';
import { createRequire } from 'node:module';
import { WebSocketServer } from 'ws';

// The only files served from node_modules. Each is one ESM file with no imports of its own.
const require = createRequire(import.meta.url);
const VENDOR = {
  '/vendor/viz.js': () => require.resolve('@viz-js/viz').replace(/viz\.cjs$/, 'viz.js'),
  '/vendor/esptool.js': () => join(require.resolve('esptool-js/package.json'), '..', 'bundle.js'),
};

const TYPES = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.jpg': 'image/jpeg',
  '.ico': 'image/x-icon',
  '.wasm': 'application/wasm',
};
const JSON_TYPE = TYPES['.json'];
const HTML_TYPE = TYPES['.html'];

// Room for an apply message: 20 files of 256 KiB, plus the JSON around them.
export const MAX_WS_PAYLOAD = 6 * 1024 * 1024;
// A browser that reads slower than the events arrive is dropped, so its queue cannot grow without end.
export const MAX_BUFFERED_BYTES = 8 * 1024 * 1024;
export const HEARTBEAT_MS = 30 * 1000;
export const COOKIE_MAX_AGE_S = 7 * 24 * 60 * 60;

// viz.js compiles WebAssembly, and inline style attributes draw the plant levels. A board drawing is
// shown as an image from a blob, where its SVG can run no script.
const CSP = [
  "default-src 'self'",
  "script-src 'self' 'wasm-unsafe-eval'",
  "style-src 'self' 'unsafe-inline'",
  "img-src 'self' data: blob:",
  "connect-src 'self'",
  "object-src 'none'",
  "base-uri 'none'",
  "frame-ancestors 'none'",
].join('; ');

const NO_SESSION = (why) => `<!doctype html>
<html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>SLOP app: open the launch link</title>
<body style="font: 16px/1.5 system-ui, sans-serif; max-width: 34em; margin: 12vh auto; padding: 0 20px">
<h1 style="font-size: 1.4em">This browser has no session with the SLOP app.</h1>
<p>${why}</p>
<p>Open the one-time link that <code>pnpm --filter app dev</code> printed in its terminal. Press Enter there for a new link.</p>
</body></html>
`;

function sameSecret(given, secret) {
  if (typeof given !== 'string' || secret === null) return false;
  const a = Buffer.from(given);
  const b = Buffer.from(secret);
  return a.length === b.length && timingSafeEqual(a, b);
}

// Every value of the cookie: a page on another port of this host can add a second one with the same name.
function cookies(req, name) {
  const out = [];
  for (const part of (req.headers.cookie ?? '').split(';')) {
    const at = part.indexOf('=');
    if (at > 0 && part.slice(0, at).trim() === name) out.push(part.slice(at + 1).trim());
  }
  return out;
}

// A bad request line such as `//` does not parse. It must not take the server down.
function parseUrl(req) {
  try {
    return new URL(req.url, 'http://x');
  } catch {
    return null;
  }
}

function bearer(req) {
  const auth = req.headers.authorization;
  return typeof auth === 'string' && auth.startsWith('Bearer ') ? auth.slice(7) : null;
}

function send(res, status, body, type = 'text/plain; charset=utf-8', extra = {}) {
  res.writeHead(status, {
    'content-type': type,
    'x-content-type-options': 'nosniff',
    'cache-control': 'no-store',
    'referrer-policy': 'no-referrer',
    'content-security-policy': CSP,
    ...extra,
  });
  res.end(body);
}

async function serveFile(file, res, head, type) {
  try {
    if (!(await stat(file)).isFile()) return send(res, 404, 'not found\n');
    return send(res, 200, head ? '' : await readFile(file), type ?? TYPES[extname(file)] ?? 'application/octet-stream');
  } catch {
    return send(res, 404, 'not found\n');
  }
}

function serveStatic(root, pathname, res, head) {
  let rel;
  try {
    rel = decodeURIComponent(pathname);
  } catch {
    return send(res, 400, 'bad path\n');
  }
  if (rel.includes('\0') || rel.includes('\\') || rel.split('/').some((s) => s === '..' || (s.startsWith('.') && s !== ''))) {
    return send(res, 404, 'not found\n');
  }
  if (rel.endsWith('/')) rel += 'index.html';
  const file = resolve(join(root, rel));
  if (!file.startsWith(root + sep)) return send(res, 404, 'not found\n');
  return serveFile(file, res, head);
}

// api: a map from a path under /api/ to `async (url) => value`. The value is sent as JSON, or as bytes
// when it is a Buffer. A handler throws an error with `status: 404` for data that does not exist.
// streams: a map from a path under /api/ to `(req, res) => void` that keeps the response open (SSE).
// mcp: optional Streamable HTTP handler `(req, res, url) => Promise<void> | void` mounted at `/mcp`.
// publicHosts: optional extra Host values (e.g. reverse-proxy domain) allowed for remote access.
export async function startAppServer({ hub, publicDir, api = {}, postApi = {}, streams = {}, mcp = null, publicHosts = [], host = '127.0.0.1', port = 5173, token = randomBytes(32).toString('hex'), heartbeatMs = HEARTBEAT_MS }) {
  if (typeof token !== 'string' || token.length < 16) throw new Error('the session token must be a string of at least 16 characters');
  const root = resolve(publicDir);
  let allowedHosts = new Set();
  let cookieName = 'slop_session';
  let launchCode = null;

  const hasToken = (req) => cookies(req, cookieName).some((c) => sameSecret(c, token)) || sameSecret(bearer(req), token);
  const isAllowedOrigin = (origin) => origin === undefined || [...allowedHosts].some((h) => origin === `http://${h}` || (publicHosts.length > 0 && origin === `https://${h}`));

  // The launch link: trade the one-time code for the session cookie, then leave the code behind.
  function launch(req, res, code) {
    const fresh = sameSecret(code, launchCode);
    if (!fresh && !hasToken(req)) return send(res, 401, NO_SESSION('This launch link was already used, or it is not from this run of the app.'), HTML_TYPE);
    const headers = { location: '/' };
    if (fresh) {
      launchCode = null;
      const secure = publicHosts.length > 0 && req.headers['x-forwarded-proto'] === 'https' ? '; Secure' : '';
      headers['set-cookie'] = `${cookieName}=${token}; HttpOnly; SameSite=Lax; Path=/; Max-Age=${COOKIE_MAX_AGE_S}${secure}`;
    }
    return send(res, 303, '', undefined, headers);
  }

  async function serveApi(url, res, head) {
    const route = Object.hasOwn(api, url.pathname) ? api[url.pathname] : null;
    if (!route) return send(res, 404, 'not found\n');
    try {
      const value = await route(url);
      if (Buffer.isBuffer(value)) return send(res, 200, head ? '' : value, 'application/octet-stream');
      return send(res, 200, head ? '' : JSON.stringify(value), JSON_TYPE);
    } catch (err) {
      if (err?.status === 404 || err?.code === 'ENOENT') return send(res, 404, 'not found\n');
      // A refused request says why, in words the route chose. Nothing else of an error leaves the backend.
      if (err?.status === 400) return send(res, 400, head ? '' : `${err.message}\n`);
      return send(res, 500, 'server error\n');
    }
  }

  async function answer(req, res) {
    const url = parseUrl(req);
    const head = req.method === 'HEAD';
    if (!url) return send(res, 400, 'bad request\n');
    // Container/PaaS liveness probe: no auth, no internal state leaked.
    if (url.pathname === '/healthz' && (req.method === 'GET' || head)) {
      return send(res, 200, head ? '' : '{"ok":true}', JSON_TYPE);
    }
    const hostHeader = typeof req.headers.host === 'string' ? req.headers.host.toLowerCase() : '';
    if (!allowedHosts.has(hostHeader)) return send(res, 403, 'forbidden host\n');
    if (mcp && url.pathname === '/mcp') {
      if (!isAllowedOrigin(req.headers.origin)) return send(res, 403, 'forbidden origin\n');
      if (!hasToken(req)) return send(res, 401, 'token required\n');
      return mcp(req, res, url);
    }
    if (req.method === 'POST' && Object.hasOwn(postApi, url.pathname)) {
      if (!isAllowedOrigin(req.headers.origin)) return send(res, 403, 'forbidden origin\n');
      if (!hasToken(req)) return send(res, 401, 'token required\n');
      return postApi[url.pathname](req, res, url);
    }
    if (req.method !== 'GET' && !head) return send(res, 405, 'method not allowed\n');
    if (url.pathname === '/' && url.searchParams.has('launch')) return launch(req, res, url.searchParams.get('launch'));
    if (!hasToken(req)) {
      if (url.pathname.startsWith('/api/')) return send(res, 401, 'token required\n');
      return send(res, 401, head ? '' : NO_SESSION('The app keeps its session in a cookie, and this browser has none for this run.'), HTML_TYPE);
    }
    if (url.pathname === '/api/status') return send(res, 200, head ? '' : JSON.stringify(hub.readStatus()), JSON_TYPE);
    if (Object.hasOwn(VENDOR, url.pathname)) return serveFile(VENDOR[url.pathname](), res, head, TYPES['.js']);
    if (!head && Object.hasOwn(streams, url.pathname)) return streams[url.pathname](req, res);
    if (url.pathname.startsWith('/api/')) return serveApi(url, res, head);
    return serveStatic(root, url.pathname, res, head);
  }

  const server = createServer((req, res) => {
    answer(req, res).catch(() => {
      if (res.headersSent) res.destroy();
      else send(res, 500, 'server error\n');
    });
  });

  const wss = new WebSocketServer({ noServer: true, maxPayload: MAX_WS_PAYLOAD });
  server.on('upgrade', (req, socket, head) => {
    // Node listens for no socket errors during an upgrade. A reset here must not end the process.
    socket.on('error', () => {});
    const url = parseUrl(req);
    const origin = req.headers.origin;
    const hostHeader = typeof req.headers.host === 'string' ? req.headers.host.toLowerCase() : '';
    // A browser always sends Origin on a WebSocket. Another site's page fails here even with the cookie.
    const originOk = isAllowedOrigin(origin);
    if (url?.pathname !== '/ws' || !allowedHosts.has(hostHeader) || !originOk || !hasToken(req)) {
      socket.end('HTTP/1.1 403 Forbidden\r\nconnection: close\r\ncontent-length: 0\r\n\r\n', () => socket.destroy());
      return;
    }
    wss.handleUpgrade(req, socket, head, (ws) => {
      const conn = hub.connect({
        send(data) {
          if (ws.readyState !== ws.OPEN) return;
          if (ws.bufferedAmount > MAX_BUFFERED_BYTES) return ws.terminate();
          ws.send(data);
        },
      });
      ws.alive = true;
      ws.on('pong', () => {
        ws.alive = true;
      });
      ws.on('message', (data, isBinary) => {
        if (isBinary) return ws.send(JSON.stringify({ type: 'error', message: 'send text frames' }));
        conn.message(data.toString());
      });
      ws.on('close', conn.close);
      ws.on('error', () => ws.terminate());
    });
  });

  // Drop a browser that did not answer the last ping.
  const beat = setInterval(() => {
    for (const ws of wss.clients) {
      if (!ws.alive) {
        ws.terminate();
        continue;
      }
      ws.alive = false;
      ws.ping();
    }
  }, heartbeatMs);
  beat.unref();

  await new Promise((res, rej) => {
    server.once('error', rej);
    server.listen(port, host, res);
  });
  const address = server.address();
  const shown = address.family === 'IPv6' ? `[${address.address}]` : address.address;
  const names = [shown];
  if (address.address === '127.0.0.1' || address.address === '::1') names.push('localhost');
  allowedHosts = new Set([
    ...names.map((n) => `${n}:${address.port}`.toLowerCase()),
    ...publicHosts.map((h) => h.toLowerCase()),
  ]);
  // Cookies ignore the port, so the name carries it: two apps on one host keep two sessions.
  cookieName = `slop_session_${address.port}`;
  const url = `http://${shown}:${address.port}/`;

  return {
    address,
    url,
    wsUrl: `ws://${shown}:${address.port}/ws`,
    cookieName,
    /** A new one-time link. The link before it stops working. */
    launchUrl() {
      launchCode = randomBytes(16).toString('hex');
      return `${url}?launch=${launchCode}`;
    },
    async close() {
      clearInterval(beat);
      for (const c of wss.clients) c.terminate();
      wss.close();
      server.closeAllConnections?.();
      await new Promise((res) => server.close(() => res()));
    },
  };
}
