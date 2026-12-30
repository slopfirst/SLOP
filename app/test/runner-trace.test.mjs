// Interactive Pipeline Runner (`run_step`), ITF Trace API (`/api/traces`, `/api/trace`),
// and pure ITF trace parser (`public/lib/itf.mjs`).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdtempSync, mkdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createHub } from '../server/hub.mjs';
import { createTraceApi } from '../server/traces.mjs';
import { createRunnerService } from '../server/runner.mjs';
import { formatCompact, summarizeTrace, unwrapItfValue } from '../public/lib/itf.mjs';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '../..');

test('ITF trace API lists and serves traces under quint/traces/ and rejects traversal or symlinks', async (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'slop-traces-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  mkdirSync(join(dir, 'quint/traces/demo'), { recursive: true });
  writeFileSync(join(dir, 'secret.itf.json'), '{"states":[]}');
  writeFileSync(
    join(dir, 'quint/traces/demo/v1.itf.json'),
    JSON.stringify({ '#meta': { source: 'quint/demo/v1.qnt', status: 'violation' }, states: [{ '#meta': { index: 0 } }] }),
  );
  symlinkSync(join(dir, 'secret.itf.json'), join(dir, 'quint/traces/link.itf.json'));

  const api = createTraceApi({ projects: [{ id: '.', dir }] });
  const list = await api['/api/traces'](new URL('http://x/api/traces'));
  assert.equal(list.length, 1);
  assert.equal(list[0].path, 'quint/traces/demo/v1.itf.json');
  assert.equal(list[0].status, 'violation');
  assert.equal(list[0].steps, 1);

  const trace = await api['/api/trace'](new URL('http://x/api/trace?path=quint/traces/demo/v1.itf.json'));
  assert.equal(trace.states.length, 1);

  // Traversal, outside quint/traces/, bad extension, and symlinks must be refused.
  await assert.rejects(api['/api/trace'](new URL('http://x/api/trace?path=../secret.itf.json')), { status: 400 });
  await assert.rejects(api['/api/trace'](new URL('http://x/api/trace?path=quint/traces/../../secret.itf.json')), { status: 400 });
  await assert.rejects(api['/api/trace'](new URL('http://x/api/trace?path=quint/traces/link.itf.json')), { status: 404 });
  await assert.rejects(api['/api/trace'](new URL('http://x/api/trace?path=quint/traces/demo/v1.larp.json')), { status: 400 });
});

test('pipeline runner validates inputs, serializes runs, and broadcasts live tool_call/tool_result events', async (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'slop-runner-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  mkdirSync(join(dir, 'quint/traces'), { recursive: true });
  writeFileSync(join(dir, 'slop.toml'), 'spec = "quint/sys.qnt"\n');
  writeFileSync(join(dir, 'quint/sys.qnt'), 'module sys {}\n');
  writeFileSync(join(dir, 'quint/traces/v1.itf.json'), '{"states":[]}');

  const hub = createHub();
  const events = [];
  const conn = hub.connect({ send: (raw) => events.push(JSON.parse(raw)) });
  t.after(() => conn.close());

  const spawnStep = ({ args }) => spawn(process.execPath, ['-e', `console.log(${JSON.stringify(args.join(' '))});`], {
    stdio: ['ignore', 'pipe', 'pipe'],
    shell: false,
  });

  const runner = createRunnerService({
    hub,
    projects: [{ id: '.', dir }],
    slopBin: '/fake/slop',
    spawnStep,
  });
  t.after(() => runner.close());

  // Unsupported step rejected.
  await conn.message(JSON.stringify({ req: 1, type: 'run_step', step: 'rm_rf' }));
  assert.equal(events.find((e) => e.req === 1).type, 'error');

  // Path traversal on spec rejected.
  await conn.message(JSON.stringify({ req: 2, type: 'run_step', step: 'check', spec: 'quint/../../etc/passwd.qnt' }));
  assert.equal(events.find((e) => e.req === 2).type, 'error');

  // Valid `check` succeeds and publishes tool_call + tool_result with source='web_ui'.
  await conn.message(JSON.stringify({ req: 3, type: 'run_step', step: 'check', spec: 'quint/sys.qnt' }));
  assert.equal(events.find((e) => e.req === 3).type, 'ok');
  await new Promise((r) => setTimeout(r, 120));

  const call = events.find((e) => e.type === 'agent' && e.event?.type === 'tool_call' && e.event?.tool === 'check');
  const res = events.find((e) => e.type === 'agent' && e.event?.type === 'tool_result' && e.event?.id === call?.event.id);
  assert.ok(call, 'published tool_call');
  assert.ok(res, 'published tool_result');
  assert.equal(res.event.source, 'web_ui');
  assert.equal(res.event.ok, true);
  assert.match(res.event.text, /--spec quint\/sys\.qnt check/);

  // Valid `replay_host` passes trace and node arguments.
  await conn.message(JSON.stringify({ req: 4, type: 'run_step', step: 'replay_host', node: 'controller', trace: 'quint/traces/v1.itf.json' }));
  assert.equal(events.find((e) => e.req === 4).type, 'ok');
  await new Promise((r) => setTimeout(r, 120));
  const replayRes = events.find((e) => e.type === 'agent' && e.event?.type === 'tool_result' && e.event?.tool === 'replay_host');
  assert.ok(replayRes?.event.ok);
  assert.match(replayRes.event.text, /replay host quint\/traces\/v1\.itf\.json --node controller/);
});

test('ITF helper unwraps Quint encodings and summarizes the committed v1 counterexample trace', () => {
  assert.equal(unwrapItfValue({ '#bigint': '420' }), 420);
  assert.equal(unwrapItfValue({ tag: 'On', value: { '#tup': [] } }), 'On');
  assert.equal(
    unwrapItfValue({ tag: 'NodeDown', value: { tag: 'Controller', value: { '#tup': [] } } }),
    'NodeDown(Controller)',
  );
  assert.deepEqual(unwrapItfValue({ '#set': [{ tag: 'Drop', value: { '#tup': [] } }] }), ['Drop']);
  assert.equal(formatCompact({ a: 1, b: true }), '{ a: 1, b: true }');

  const raw = JSON.parse(readFileSync(join(REPO_ROOT, 'quint/traces/v1.itf.json'), 'utf8'));
  const summary = summarizeTrace(raw);
  assert.equal(summary.status, 'violation');
  assert.equal(summary.source, 'quint/tank_pump/system_v1.qnt');
  assert.ok(summary.states.length > 50);
  assert.equal(summary.states[0].action, 'init');
  assert.equal(summary.states[0].plant.tank, 500);
  assert.ok(summary.states[1].changedKeys.includes('plant'), 'step 1 marks plant as changed');
});
