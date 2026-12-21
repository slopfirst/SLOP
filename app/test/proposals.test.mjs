// The proposals of the agent in the chat: which text becomes a file for Apply, and the diff the user sees.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { allowedPath, parseProposals } from '../public/lib/proposals.mjs';
import { diffCounts, hunks, lineDiff } from '../public/lib/diff.mjs';
import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..');

test('the page reads the block that the slop-pipeline skill tells the agent to write', () => {
  const skill = readFileSync(resolve(root, 'plugins/slop/skills/slop-pipeline/SKILL.md'), 'utf8');
  // The skill shows the block inside an example block. As it stands there it is an example, not a proposal.
  assert.deepEqual(parseProposals(skill).filter((p) => p.kind === 'file'), []);
  const example = /^````text\n([\s\S]*?)^````$/m.exec(skill)?.[1];
  assert.ok(example, 'the Files section of the skill shows the block');
  assert.deepEqual(parseProposals(example), [{ kind: 'file', path: 'quint/<system>/<file>.qnt', text: '<the whole text of the file>\n' }]);
});

test('a fenced block with file=<path> is a proposed file, with its whole text', () => {
  const text = [
    'Here is the spec.',
    '',
    '```quint file=quint/tank_pump/system_v2.qnt',
    'module system_v2 {',
    '  val x = 1',
    '}',
    '```',
    'And the manifest:',
    '~~~~ file=slop.toml  ',
    'spec = "quint/tank_pump/system_v2.qnt"',
    '```',
    '~~~',
    '~~~~',
    'Done.',
  ].join('\n');
  assert.deepEqual(parseProposals(text), [
    { kind: 'text', text: 'Here is the spec.' },
    { kind: 'file', path: 'quint/tank_pump/system_v2.qnt', text: 'module system_v2 {\n  val x = 1\n}\n' },
    { kind: 'text', text: 'And the manifest:' },
    { kind: 'file', path: 'slop.toml', text: 'spec = "quint/tank_pump/system_v2.qnt"\n```\n~~~\n' },
    { kind: 'text', text: 'Done.' },
  ]);
});

test('text that only looks like a proposal stays text', () => {
  // A plain code block, a cut block and a path in running text are no files.
  for (const text of ['```quint\nmodule a {}\n```', '```quint file=quint/a/b.qnt\nmodule a {', 'Write file=slop.toml please', '', null]) {
    assert.deepEqual(parseProposals(text).filter((p) => p.kind === 'file'), [], String(text));
  }
  assert.deepEqual(parseProposals('```quint\nmodule a {}\n```'), [{ kind: 'text', text: '```quint\nmodule a {}\n```' }]);
  // The parser keeps a path that Apply refuses. The page shows it without an Apply button.
  assert.deepEqual(parseProposals('```c file=firmware/tank/main/logic.c\nint x;\n```'), [{ kind: 'file', path: 'firmware/tank/main/logic.c', text: 'int x;\n' }]);
  assert.equal(allowedPath('firmware/tank/main/logic.c'), false);
  assert.equal(allowedPath('quint/traces/v1.qnt'), false);
  assert.equal(allowedPath('quint/tank_pump/system_v2.qnt'), true);
  assert.equal(allowedPath('slop.toml'), true);
  assert.deepEqual(parseProposals('```file=slop.toml\n```'), [{ kind: 'file', path: 'slop.toml', text: '' }]);
  // A block inside another block is an example. A block after a cut block is part of the cut text.
  for (const text of ['````text\n```toml file=slop.toml\nx = 1\n```\n````', '```text\n~~~toml file=slop.toml\nx = 1\n~~~\n```', '```quint\nmodule a {\n\n```toml file=slop.toml\nx = 1']) {
    assert.deepEqual(parseProposals(text), [{ kind: 'text', text }], text);
  }
  // Line ends of the agent's text do not reach the file.
  assert.deepEqual(parseProposals('```toml file=slop.toml\r\nx = 1\r\n```\r\n'), [{ kind: 'file', path: 'slop.toml', text: 'x = 1\n' }]);
});

test('the diff shows what a proposal changes on disk', () => {
  const before = 'a\nb\nc\nd\ne\nf\ng\nh\n';
  const after = 'a\nb\nX\nd\ne\nf\ng\nh\ni\n';
  const diff = lineDiff(before, after);
  assert.deepEqual(diffCounts(diff), { added: 2, removed: 1 });
  assert.equal(diff.filter((d) => d.op !== '-').map((d) => d.text).join('\n') + '\n', after, 'the diff holds the new file');
  assert.equal(diff.filter((d) => d.op !== '+').map((d) => d.text).join('\n') + '\n', before, 'and the old one');
  assert.deepEqual(hunks(diff, 1), [
    { gap: 1, lines: [{ op: ' ', text: 'b' }, { op: '-', text: 'c' }, { op: '+', text: 'X' }, { op: ' ', text: 'd' }] },
    { gap: 3, lines: [{ op: ' ', text: 'h' }, { op: '+', text: 'i' }] },
  ]);
  // A new file, an emptied file and an equal file.
  assert.deepEqual(lineDiff(null, 'a\nb\n'), [{ op: '+', text: 'a' }, { op: '+', text: 'b' }]);
  assert.deepEqual(lineDiff('a\n', ''), [{ op: '-', text: 'a' }]);
  assert.deepEqual(hunks(lineDiff(before, before)), []);
  // Lines that moved: every line of both files is still there.
  const moved = lineDiff('a\nb\nc\n', 'c\na\nb\n');
  assert.deepEqual(diffCounts(moved), { added: 1, removed: 1 });
  // Two large files with nothing in common fall back to "all removed, all added".
  const big = (c) => Array.from({ length: 2100 }, (_, i) => `${c}${i}`).join('\n') + '\n';
  assert.deepEqual(diffCounts(lineDiff(big('a'), big('b'))), { added: 2100, removed: 2100 });
});
