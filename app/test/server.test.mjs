// The session rules of the backend: Host on every request, Origin on the WebSocket, the token on
// every route, and a launch link that works one time.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { request } from 'node:http';
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import WebSocket from 'ws';
import { createHub, notYet } from '../server/hub.mjs';
import { startAppServer } from '../server/http.mjs';

const TOKEN = 'test-token-0123456789';
const WRONG = 'test-token-012345678X'; // same length, so the compare itself decides
const AUTH = { authorization: `Bearer ${TOKEN}` };

async function setup(t) {
  const root = mkdtempSync(join(tmpdir(), 'slop-app-srv-'));
  const pub = join(root, 'public');
  mkdirSync(pub);
  writeFileSync(join(pub, 'index.html'), '<!doctype html><title>SLOP</title>');
  writeFileSync(join(pub, 'app.js'), 'console.log(1)');
  writeFileSync(join(pub, '.hidden'), 'no');
  writeFileSync(join(root, 'secret.txt'), 'no');
  const hub = createHub();
  hub.status('slop', () => true);
  hub.handle('echo', async (m) => ({ text: m.text }));
  hub.handle('boom', async () => {
    throw 'not an Error';
  });
  hub.handle('chat', notYet(37));
  const api = {
    '/api/thing': async (url) => ({ name: url.searchParams.get('name') }),
    '/api/bytes': async () => Buffer.from([1, 2, 3]),
    '/api/refused': async () => {
      throw Object.assign(new Error('path not allowed: "x"'), { status: 400 });
    },
    '/api/broken': async () => {
      throw new Error('a secret detail');
    },
    '/api/missing': async () => {
      throw Object.assign(new Error('no'), { status: 404 });
    },
  };
  const app = await startAppServer({ hub, publicDir: pub, api, host: '127.0.0.1', port: 0, token: TOKEN });
  t.after(async () => {
    await app.close();
    rmSync(root, { recursive: true, force: true });
  });
  return { app, hub };
}

// fetch cannot set Host, so the Host checks use node:http.
function get(app, path, headers = {}) {
  return new Promise((resolve, reject) => {
    const req = request({ host: '127.0.0.1', port: app.address.port, path, headers }, (res) => {
      let body = '';
      res.on('data', (d) => (body += d));
      res.on('end', () => resolve({ status: res.statusCode, headers: res.headers, body }));
    });
    req.on('error', reject);
    req.end();
  });
}

function connect(url, headers = {}) {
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
    ws.next = (pred) => {
      const at = msgs.findIndex(pred);
      if (at >= 0) return Promise.resolve(msgs.splice(at, 1)[0]);
      return new Promise((res) => waiters.push({ pred, resolve: res }));
    };
    ws.once('open', () => resolve(ws));
    ws.once('error', reject);
    ws.once('unexpected-response', (_req, res) => reject(new Error(`HTTP ${res.statusCode}`)));
  });
}

const ROUTES = ['/', '/index.html', '/app.js', '/nope.html', '/api/status', '/api/thing', '/api/unknown', '/vendor/viz.js', '/vendor/esptool.js'];

test('every route refuses a request with no token', async (t) => {
  const { app } = await setup(t);
  for (const path of ROUTES) {
    assert.equal((await get(app, path)).status, 401, path);
    assert.equal((await get(app, path, { authorization: `Bearer ${WRONG}` })).status, 401, `${path} with a wrong token`);
    assert.equal((await get(app, path, { cookie: `${app.cookieName}=${WRONG}` })).status, 401, `${path} with a wrong cookie`);
  }
  const page = await get(app, '/');
  assert.match(page.body, /one-time link/);
  assert.ok(!page.body.includes(TOKEN));
  assert.equal((await get(app, '/api/status')).body, 'token required\n');
  await assert.rejects(connect(app.wsUrl), /HTTP 403/, 'WebSocket with no token');
  await assert.rejects(connect(app.wsUrl, { authorization: `Bearer ${WRONG}` }), /HTTP 403/);
  await assert.rejects(connect(`${app.wsUrl}?token=${TOKEN}`), /HTTP 403/, 'the token does not work in the URL');
  assert.equal((await get(app, `/?token=${TOKEN}`)).status, 401, 'the token does not work in the URL');
});

test('with the token every route answers', async (t) => {
  const { app } = await setup(t);
  const health = await get(app, '/healthz');
  assert.equal(health.status, 200);
  assert.deepEqual(JSON.parse(health.body), { ok: true });
  const index = await get(app, '/', AUTH);
  assert.equal(index.status, 200);
  assert.match(index.body, /SLOP/);
  assert.match(index.headers['content-type'], /text\/html/);
  const csp = index.headers['content-security-policy'];
  assert.match(csp, /script-src 'self' 'wasm-unsafe-eval'(;|$)/, 'no inline script');
  assert.match(csp, /frame-ancestors 'none'/);
  assert.equal(index.headers['referrer-policy'], 'no-referrer');
  assert.equal((await get(app, '/app.js', AUTH)).headers['content-type'], 'text/javascript; charset=utf-8');
  assert.deepEqual(JSON.parse((await get(app, '/api/status', AUTH)).body), { slop: true });
  assert.deepEqual(JSON.parse((await get(app, '/api/thing?name=tank', AUTH)).body), { name: 'tank' });
  assert.equal((await get(app, '/api/bytes', AUTH)).headers['content-type'], 'application/octet-stream');
  assert.equal((await get(app, '/api/missing', AUTH)).status, 404);
  assert.equal((await get(app, '/api/unknown', AUTH)).status, 404);
  // A refused request says why. Any other failure says nothing of the backend.
  const refused = await get(app, '/api/refused', AUTH);
  assert.deepEqual([refused.status, refused.body], [400, 'path not allowed: "x"\n']);
  const broken = await get(app, '/api/broken', AUTH);
  assert.deepEqual([broken.status, broken.body], [500, 'server error\n']);
  for (const lib of ['/vendor/viz.js', '/vendor/esptool.js']) {
    const res = await get(app, lib, AUTH);
    assert.equal(res.status, 200, lib);
    assert.ok(res.body.length > 1000, lib);
  }
  assert.equal((await get(app, '/vendor/other.js', AUTH)).status, 404);
});

test('it serves only the public folder, and only GET and HEAD', async (t) => {
  const { app } = await setup(t);
  assert.equal(app.address.address, '127.0.0.1');
  for (const path of ['/../secret.txt', '/%2e%2e/secret.txt', '/..%2fsecret.txt', '/.hidden', '/nope.html']) {
    assert.equal((await get(app, path, AUTH)).status, 404, path);
  }
  assert.equal((await fetch(app.url, { method: 'POST', headers: AUTH })).status, 405);
  const head = await fetch(app.url, { method: 'HEAD', headers: AUTH });
  assert.equal(head.status, 200);
  assert.equal(await head.text(), '');
});

test('a request for another Host is refused, with or without the token', async (t) => {
  const { app } = await setup(t);
  for (const host of ['evil.example', `evil.example:${app.address.port}`, '127.0.0.1', `127.0.0.1:${app.address.port + 1}`]) {
    assert.equal((await get(app, '/', { ...AUTH, host })).status, 403, host);
    assert.equal((await get(app, '/api/status', { ...AUTH, host })).status, 403, host);
  }
  assert.equal((await get(app, '/', { ...AUTH, host: `localhost:${app.address.port}` })).status, 200, 'localhost names the loopback address');
  await assert.rejects(connect(app.wsUrl, { ...AUTH, Host: 'evil.example' }), /HTTP 403/);
});

test('a WebSocket from another origin is refused, even with the session', async (t) => {
  const { app } = await setup(t);
  const own = app.url.replace(/\/$/, '');
  const cookie = `${app.cookieName}=${TOKEN}`;
  await assert.rejects(connect(app.wsUrl, { cookie, Origin: 'https://evil.example' }), /HTTP 403/);
  await assert.rejects(connect(app.wsUrl, { cookie, Origin: own.replace('127.0.0.1', 'evil.example') }), /HTTP 403/);
  await assert.rejects(connect(app.wsUrl.replace('/ws', '/other'), { cookie, Origin: own }), /HTTP 403/);
  const ws = await connect(app.wsUrl, { cookie, Origin: own });
  ws.close();
});

test('the launch link works one time and leaves the token in a cookie', async (t) => {
  const { app } = await setup(t);
  const link = app.launchUrl();
  assert.match(link, /^http:\/\/127\.0\.0\.1:\d+\/\?launch=[0-9a-f]{32}$/);
  assert.ok(!link.includes(TOKEN), 'the link carries a code, not the token');
  const path = link.slice(app.url.length - 1);

  assert.equal((await get(app, '/?launch=0123456789abcdef0123456789abcdef')).status, 401, 'a wrong code');
  const first = await get(app, path);
  assert.equal(first.status, 303);
  assert.equal(first.headers.location, '/');
  const [setCookie] = first.headers['set-cookie'];
  assert.match(setCookie, new RegExp(`^${app.cookieName}=${TOKEN}; `));
  for (const flag of ['HttpOnly', 'SameSite=Lax', 'Path=/']) assert.ok(setCookie.split('; ').includes(flag), flag);
  assert.equal(app.cookieName, `slop_session_${app.address.port}`, 'the cookie name carries the port');

  // The browser now has the session: the plain address opens the app, as the SLOP button on the website does.
  const cookie = setCookie.split(';')[0];
  assert.equal((await get(app, '/', { cookie })).status, 200);
  assert.equal((await get(app, '/', { cookie: `other=1; ${cookie}; more=2` })).status, 200);
  // A page on another port of this host can add a cookie with the same name. It must not lock the user out.
  assert.equal((await get(app, '/', { cookie: `${app.cookieName}=${WRONG}; ${cookie}` })).status, 200);
  const ws = await connect(app.wsUrl, { cookie, Origin: app.url.replace(/\/$/, '') });
  ws.close();

  // The code is spent. A browser with no session gets nothing from it.
  const second = await get(app, path);
  assert.equal(second.status, 401);
  assert.equal(second.headers['set-cookie'], undefined);
  // The same browser may reload the link.
  assert.equal((await get(app, path, { cookie })).status, 303);

  // A new link ends the one before it.
  const a = app.launchUrl().slice(app.url.length - 1);
  const b = app.launchUrl().slice(app.url.length - 1);
  assert.notEqual(a, b);
  assert.equal((await get(app, a)).status, 401);
  assert.equal((await get(app, b)).status, 303);
});

test('a run without a given token makes its own, and never shows it', async (t) => {
  const hub = createHub();
  const pub = mkdtempSync(join(tmpdir(), 'slop-app-pub-'));
  writeFileSync(join(pub, 'index.html'), 'x');
  const app = await startAppServer({ hub, publicDir: pub, port: 0 });
  t.after(async () => {
    await app.close();
    rmSync(pub, { recursive: true, force: true });
  });
  assert.equal(app.token, undefined);
  const first = await get(app, app.launchUrl().slice(app.url.length - 1));
  const token = first.headers['set-cookie'][0].split(';')[0].split('=')[1];
  assert.match(token, /^[0-9a-f]{64}$/);
  assert.ok(![app.url, app.wsUrl, app.cookieName].some((s) => s.includes(token)));
});

test('the hub routes a message to its handler and sends events to every browser', async (t) => {
  const { app, hub } = await setup(t);
  const a = await connect(app.wsUrl, AUTH);
  const b = await connect(app.wsUrl, AUTH);
  t.after(() => {
    a.close();
    b.close();
  });
  a.send(JSON.stringify({ type: 'echo', text: 'hi', req: 1 }));
  assert.deepEqual(await a.next((m) => m.req === 1), { type: 'ok', text: 'hi', req: 1 });
  hub.publish({ type: 'agent', event: { type: 'text', text: 'hello' } });
  for (const ws of [a, b]) assert.deepEqual(await ws.next((m) => m.type === 'agent'), { type: 'agent', event: { type: 'text', text: 'hello' } });

  a.send('not json');
  assert.match((await a.next((m) => m.type === 'error')).message, /JSON/);
  a.send(JSON.stringify({ type: 'shell', cmd: 'rm -rf /', req: 3 }));
  assert.match((await a.next((m) => m.req === 3)).message, /unknown message type "shell"/);
  a.send(JSON.stringify({ type: 'constructor', req: 4 }));
  assert.match((await a.next((m) => m.req === 4)).message, /unknown message type/);
  a.send(JSON.stringify({ type: 'chat', text: 'hi', req: 5 }));
  assert.deepEqual(await a.next((m) => m.req === 5), { type: 'error', message: 'not implemented yet: #37', req: 5 });
  a.send(Buffer.from([1, 2]), { binary: true });
  assert.match((await a.next((m) => m.type === 'error')).message, /text frames/);
  a.send(JSON.stringify({ type: 'boom', req: 6 }));
  assert.deepEqual(await a.next((m) => m.req === 6), { type: 'error', message: 'not an Error', req: 6 });
});

test('a request line that does not parse is refused and the server keeps running', async (t) => {
  const { app } = await setup(t);
  for (const path of ['//', '///', '//[', '/\\\\']) assert.equal((await get(app, path, AUTH)).status, 400, path);
  await assert.rejects(connect(app.wsUrl.replace('/ws', '//'), AUTH), /HTTP 403/);
  assert.equal((await get(app, '/', AUTH)).status, 200);
});

test('a short token is refused at start', async () => {
  await assert.rejects(startAppServer({ hub: createHub(), publicDir: '.', port: 0, token: '' }), /at least 16 characters/);
});
