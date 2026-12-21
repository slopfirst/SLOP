// End to end, without a model: a safety question goes from the agent through the real `slop mcp` to the
// chat, and the user's next message reaches the agent as its answer. The agent is a script that speaks
// MCP (fixtures/mcp-agent.mjs). The test needs the built slop binary and is skipped without it.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createClaudeAdapter } from '../server/agents/claude.mjs';
import { createAgentPool } from '../server/agents/pool.mjs';
import { allowedTools, findSlopBin } from '../server/config.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '../..');
const AGENT = join(here, 'fixtures', 'mcp-agent.mjs');

function slopBin() {
  if (process.platform === 'win32') return null; // slop mcp needs a Unix system
  try {
    return findSlopBin({ root, env: { SLOP_BIN: process.env.SLOP_BIN } });
  } catch {
    return null;
  }
}
const bin = slopBin();

test('a safety question shows in the chat through slop mcp, and the answer reaches the agent', { skip: bin ? false : 'no built slop binary: run cargo build -p slop' }, async (t) => {
  const work = realpathSync(mkdtempSync(join(tmpdir(), 'slop-app-ask-')));
  t.after(() => rmSync(work, { recursive: true, force: true }));
  const systemPromptPath = join(work, 'prompt.md');
  writeFileSync(systemPromptPath, 'test');
  // The first question of the safety-questions skill, as the agent would ask it.
  const question = JSON.parse(readFileSync(join(root, 'plugins/slop/skills/safety-questions/questions.json'), 'utf8')).questions[0].prompt;

  const claude = createClaudeAdapter();
  const adapter = { ...claude, command: (turn) => ({ ...claude.command(turn), command: process.execPath, args: [AGENT, ...claude.command(turn).args] }) };
  const events = [];
  let ended = () => {};
  const pool = createAgentPool({
    projects: [{ id: '.', dir: root }],
    adapter,
    slopBin: bin,
    work,
    systemPromptPath,
    allowedTools: allowedTools(root),
    env: { AGENT_QUESTION: question },
    turnTimeoutMs: 60000,
    onEvent: (project, event) => {
      events.push(event);
      if (event.type === 'turn_end') ended(event);
    },
  });
  t.after(() => pool.killNow());
  const turn = (text) => new Promise((done) => {
    ended = done;
    pool.chat('.', text);
  });

  assert.equal((await turn('a tank with a pump')).ok, true, JSON.stringify(events));
  const results = events.filter((e) => e.type === 'tool_result');
  assert.match(results[0].text, /^ask_user: asked_in_chat\n/);
  assert.equal(results[0].ok, true);
  assert.deepEqual(events.find((e) => e.type === 'question'), { type: 'question', question, choices: ['yes', 'no'] });
  // In the same turn no step runs on a guessed answer.
  assert.match(results[1].text, /^check: waiting\n.*did not run/);
  assert.equal(results[1].ok, false);
  // A page that opens now learns the question from the status.
  assert.deepEqual(pool.questions('.'), [{ question, choices: ['yes', 'no'] }]);

  events.length = 0;
  assert.equal((await turn('it must never overflow')).ok, true, JSON.stringify(events));
  const got = events.find((e) => e.type === 'text').text;
  assert.ok(got.includes(`Question: ${question}\nAnswer of the user: it must never overflow`), got);
  // The turn of the answer has a new slop mcp: its tools run again.
  assert.match(events.find((e) => e.type === 'tool_result').text, /^build: error\n.*no node `no-such-node`/);
  assert.deepEqual(pool.questions('.'), []);
});
