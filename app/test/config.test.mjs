import { test } from 'node:test';
import assert from 'node:assert/strict';
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { delimiter, dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { DEFAULT_HOST, DEFAULT_PORT, TURN_TIMEOUT_MS, allowedTools, findSlopBin, mcpConfig, parseProjectDirArg, readConfig, systemPrompt } from '../server/config.mjs';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const EXE = process.platform === 'win32' ? 'slop.exe' : 'slop';

function tempRoot(t) {
  const root = realpathSync(mkdtempSync(join(tmpdir(), 'slop-app-cfg-')));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  return root;
}

function program(file) {
  mkdirSync(dirname(file), { recursive: true });
  writeFileSync(file, '#!/bin/sh\n');
  chmodSync(file, 0o755);
  return file;
}

test('readConfig defaults to 127.0.0.1:5173 and the claude agent', () => {
  const c = readConfig({ env: {}, root: ROOT });
  assert.deepEqual([c.host, c.port, c.agent, c.slopBin, c.turnTimeoutMs], ['127.0.0.1', 5173, 'claude', null, TURN_TIMEOUT_MS]);
  assert.equal(c.publicDir, join(ROOT, 'app/public'));
  const c2 = readConfig({ env: { PORT: '8080', HOST: '::1', SLOP_AGENT: 'other', SLOP_BIN: '/b', SLOP_AGENT_BIN: '/c', SLOP_AGENT_MODEL: 'm', SLOP_TURN_TIMEOUT_MS: '60000' }, root: ROOT });
  assert.deepEqual([c2.port, c2.host, c2.agent, c2.slopBin, c2.agentBin, c2.agentModel, c2.turnTimeoutMs], [8080, '::1', 'other', '/b', '/c', 'm', 60000]);
  for (const PORT of ['70000', 'abc', '-1', '1.5']) assert.throws(() => readConfig({ env: { PORT }, root: ROOT }), /PORT must be/);
  for (const v of ['5s', '999']) assert.throws(() => readConfig({ env: { SLOP_TURN_TIMEOUT_MS: v }, root: ROOT }), /SLOP_TURN_TIMEOUT_MS must be/);
});

test('the default address stays http://127.0.0.1:5173/', () => {
  // The SLOP button on https://slopfirst.com opens this address. That site lives in its own repository.
  assert.equal(`http://${DEFAULT_HOST}:${DEFAULT_PORT}/`, 'http://127.0.0.1:5173/');
});

test('findSlopBin takes SLOP_BIN, then the cargo target folders, then PATH', (t) => {
  const root = tempRoot(t);
  const onPath = program(join(root, 'bin', EXE));
  const env = { PATH: join(root, 'bin') };
  assert.equal(findSlopBin({ root, env }), onPath);
  const release = program(join(root, 'target/release', EXE));
  assert.equal(findSlopBin({ root, env }), release);
  const debug = program(join(root, 'target/debug', EXE));
  assert.equal(findSlopBin({ root, env }), debug);
  const own = program(join(root, 'own', EXE));
  assert.equal(findSlopBin({ root, env: { ...env, SLOP_BIN: own } }), own);
  assert.equal(findSlopBin({ root, env: { ...env, SLOP_BIN: `own/${EXE}` } }), own, 'a relative SLOP_BIN is relative to the repo');
});

test('findSlopBin skips a folder named slop and a relative PATH entry', (t) => {
  const root = tempRoot(t);
  mkdirSync(join(root, 'target/debug', EXE), { recursive: true });
  assert.throws(() => findSlopBin({ root, env: { PATH: ['', '.', 'bin'].join(delimiter) } }), /slop binary not found/);
});

test('a missing slop binary is a clear error, never a cargo run', (t) => {
  const root = tempRoot(t);
  assert.throws(() => findSlopBin({ root, env: { PATH: '' } }), /slop binary not found: run `cargo build -p slop`, or set SLOP_BIN/);
  assert.throws(() => findSlopBin({ root, env: { SLOP_BIN: '/nowhere/slop' } }), /SLOP_BIN is "\/nowhere\/slop", but no program is there/);
  assert.throws(() => mcpConfig({ root, slopBin: null }), /needs the path of a built slop binary/);
});

test('the projects come from SLOP_PROJECTS, each a folder of the repo with a slop.toml', (t) => {
  const root = tempRoot(t);
  assert.deepEqual(readConfig({ env: {}, root }).projects, [{ id: '.', dir: root }]);
  for (const dir of ['.', 'systems/heater']) {
    mkdirSync(join(root, dir), { recursive: true });
    writeFileSync(join(root, dir, 'slop.toml'), '');
  }
  assert.deepEqual(readConfig({ env: { SLOP_PROJECTS: 'systems/heater, .' }, root }).projects, [
    { id: 'systems/heater', dir: join(root, 'systems/heater') },
    { id: '.', dir: root },
  ]);
  assert.throws(() => readConfig({ env: { SLOP_PROJECTS: '../other' }, root }), /"\.\.\/other" is outside the repo/);
  assert.throws(() => readConfig({ env: { SLOP_PROJECTS: 'systems' }, root }), /"systems" has no slop\.toml/);
  assert.throws(() => readConfig({ env: { SLOP_PROJECTS: '., ./' }, root }), /listed twice/);
  assert.throws(() => readConfig({ env: { SLOP_PROJECTS: ' , ' }, root }), /names no folder/);
  assert.deepEqual(readConfig({ env: { SLOP_PROJECTS: '' }, root }).projects, [{ id: '.', dir: root }], 'empty means not set');
});

test('the agent gets the tools of tools.json and every skill as its prompt', () => {
  const tools = JSON.parse(readFileSync(join(ROOT, 'plugins/slop/skills/slop-pipeline/tools.json'), 'utf8'));
  assert.deepEqual(allowedTools(ROOT), tools.tools.map((x) => x.name));
  for (const stub of tools.not_available) assert.ok(!allowedTools(ROOT).includes(stub.name), `${stub.name} is not available yet`);
  const prompt = systemPrompt(ROOT);
  const at = (file) => prompt.indexOf(`===== plugins/slop/skills/${file} =====`);
  for (const file of ['slop-pipeline/SKILL.md', 'slop-pipeline/tools.json', 'hardware-intake/questions.json', 'quint-spec/node_template.qnt.txt', 'safety-questions/SKILL.md', 'safety-questions/questions.json']) {
    assert.ok(at(file) > 0, file);
  }
  assert.ok(at('slop-pipeline/SKILL.md') < at('hardware-intake/SKILL.md'), 'the pipeline skill comes first');
  assert.ok(!prompt.includes('plugin.json'), 'only skill folders are in the prompt');
});

test('mcpConfig runs the built slop on the project manifest, as an arg array', () => {
  assert.deepEqual(mcpConfig({ root: '/r', slopBin: '/bin/slop' }), {
    // SLOP_ASK=chat: slop mcp sends an ask_user question to the chat of the page.
    mcpServers: { slop: { type: 'stdio', command: '/bin/slop', args: ['--config', join('/r', 'slop.toml'), 'mcp'], env: { SLOP_ASK: 'chat' } } },
  });
});

test('SLOP_PROJECT_DIR and --dir open an external firmware repository', (t) => {
  const root = tempRoot(t);
  const ext = tempRoot(t);
  const file = join(ext, 'not-a-dir.txt');
  writeFileSync(file, 'hi');

  assert.equal(parseProjectDirArg(['--dir', ext]), ext);
  assert.equal(parseProjectDirArg([`--dir=${ext}`]), ext);
  assert.equal(parseProjectDirArg([]), null);
  assert.throws(() => parseProjectDirArg(['--dir']), /--dir requires a folder path/);
  assert.throws(() => parseProjectDirArg(['--dir=']), /--dir requires a folder path/);

  const fromEnv = readConfig({ env: { SLOP_PROJECT_DIR: ext }, root });
  assert.equal(fromEnv.projectDir, ext);
  assert.equal(fromEnv.projects.length, 1);
  assert.equal(fromEnv.projects[0].dir, ext);
  assert.ok(fromEnv.projects[0].id.startsWith('slop-app-cfg-'));
  assert.equal(fromEnv.publicDir, join(root, 'app/public'));

  const fromArg = readConfig({ env: {}, root, argv: ['--dir', ext] });
  assert.equal(fromArg.projectDir, ext);
  assert.equal(fromArg.projects[0].dir, ext);

  assert.throws(() => readConfig({ env: { SLOP_PROJECT_DIR: join(ext, 'missing') }, root }), /does not exist/);
  assert.throws(() => readConfig({ env: { SLOP_PROJECT_DIR: file }, root }), /is not a directory/);
});
