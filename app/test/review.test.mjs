import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createHub } from '../server/hub.mjs';
import { startAppServer } from '../server/http.mjs';
import { createReviewService } from '../server/review.mjs';
import { formatReviewMarkdown } from '../public/lib/review.mjs';

test('formatReviewMarkdown renders approve and request_changes decisions cleanly', () => {
  const md = formatReviewMarkdown({
    title: 'Tank pump invariants',
    verdict: 'request_changes',
    comment: 'Timeout is too long for dry-run protection.',
    annotations: [
      { target: 'controller.qnt:42', note: 'Reduce FRESH_MS from 5000 to 3000.' },
      { target: 'step 4', note: 'Pump stays ON after sensor drop.' },
    ],
  });
  assert.match(md, /## SLOP Review: CHANGES REQUESTED/);
  assert.match(md, /- \*\*Target:\*\* Tank pump invariants/);
  assert.match(md, /Timeout is too long/);
  assert.match(md, /- \*\*`controller\.qnt:42`\*\*: Reduce FRESH_MS from 5000 to 3000\./);
  assert.match(md, /- \*\*`step 4`\*\*: Pump stays ON after sensor drop\./);

  const ok = formatReviewMarkdown({ title: 'v2 spec', verdict: 'approve', comment: '', annotations: [] });
  assert.match(ok, /## SLOP Review: APPROVED/);
  assert.doesNotMatch(ok, /### Annotations/);
});

test('review service supports blocking wait, decision broadcast, history, auth, and shutdown', async (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'slop-review-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  writeFileSync(join(dir, 'index.html'), '<h1>ok</h1>');

  const hub = createHub();
  const events = [];
  hub.connect({ send: (raw) => events.push(JSON.parse(raw)) });
  const review = createReviewService({ hub, projects: [{ id: 'thesis', dir }], defaultWaitTimeoutMs: 5000 });
  const token = 'test-token-1234567890';
  const server = await startAppServer({
    hub,
    publicDir: dir,
    api: review.api,
    postApi: review.postApi,
    port: 0,
    token,
  });
  t.after(async () => {
    review.close();
    await server.close();
  });

  const authHeaders = {
    authorization: `Bearer ${token}`,
    'content-type': 'application/json',
  };

  // Auth and origin guards are enforced on POST /api/review.
  const unauth = await fetch(`${server.url}api/review`, { method: 'POST', body: '{}' });
  assert.equal(unauth.status, 401);

  const badOrigin = await fetch(`${server.url}api/review`, {
    method: 'POST',
    headers: { ...authHeaders, origin: 'https://evil.example' },
    body: JSON.stringify({ title: 'bad' }),
  });
  assert.equal(badOrigin.status, 403);

  // Start a blocking review request (wait: true) as an agent/hook would.
  const waitPromise = fetch(`${server.url}api/review?project=thesis`, {
    method: 'POST',
    headers: authHeaders,
    body: JSON.stringify({
      title: 'Check safety invariants',
      summary: 'Review controller_v2.qnt before generating C logic.',
      items: [{ label: 'controller_v2.qnt', path: 'quint/controller_v2.qnt', content: 'module controller {}' }],
      trace: 'quint/traces/v1.itf.json',
      wait: true,
    }),
  });

  // Poll GET /api/review until pending appears.
  let state;
  for (let i = 0; i < 20; i += 1) {
    const r = await fetch(`${server.url}api/review?project=thesis`, { headers: { authorization: `Bearer ${token}` } });
    state = await r.json();
    if (state.pending) break;
    await new Promise((res) => setTimeout(res, 10));
  }
  assert.ok(state.pending, 'pending review should be visible via GET /api/review');
  assert.equal(state.pending.title, 'Check safety invariants');
  assert.equal(state.pending.trace, 'quint/traces/v1.itf.json');
  assert.ok(events.some((e) => e.type === 'review' && e.event === 'opened' && e.review.id === state.pending.id));

  // A standalone manual decision (without id) must NEVER silently resolve an active pending review.
  const orphanManual = await fetch(`${server.url}api/review/decision?project=thesis`, {
    method: 'POST',
    headers: authHeaders,
    body: JSON.stringify({ title: 'Unrelated manual note', verdict: 'approve', comment: 'Should not touch pending.' }),
  });
  assert.equal(orphanManual.status, 200);
  const stillPending = await (await fetch(`${server.url}api/review?project=thesis`, { headers: { authorization: `Bearer ${token}` } })).json();
  assert.equal(stillPending.pending?.id, state.pending.id, 'pending review must remain open until its exact id is decided');

  // Human submits a decision from the browser with the pending review id.
  const decRes = await fetch(`${server.url}api/review/decision?project=thesis`, {
    method: 'POST',
    headers: authHeaders,
    body: JSON.stringify({
      id: state.pending.id,
      verdict: 'request_changes',
      comment: 'Tighten watchdog bound.',
      annotations: [{ target: 'controller_v2.qnt', note: 'Cap timeout at 2000ms' }],
    }),
  });
  assert.equal(decRes.status, 200);
  assert.equal(decRes.headers.get('x-content-type-options'), 'nosniff');
  assert.equal(decRes.headers.get('referrer-policy'), 'no-referrer');

  // The blocking POST /api/review resolves with the exact decision.
  const waitRes = await waitPromise;
  assert.equal(waitRes.status, 200);
  const waitBody = await waitRes.json();
  assert.equal(waitBody.decision.verdict, 'request_changes');
  assert.equal(waitBody.decision.comment, 'Tighten watchdog bound.');
  assert.deepEqual(waitBody.decision.annotations, [{ target: 'controller_v2.qnt', note: 'Cap timeout at 2000ms' }]);
  assert.ok(events.some((e) => e.type === 'review' && e.event === 'decided' && e.decision.id === state.pending.id));

  // Standalone manual decision works even with no pending review.
  const manualRes = await fetch(`${server.url}api/review/decision?project=thesis`, {
    method: 'POST',
    headers: authHeaders,
    body: JSON.stringify({ title: 'Manual note', verdict: 'approve', comment: 'Looks good now.' }),
  });
  assert.equal(manualRes.status, 200);
  const after = await (await fetch(`${server.url}api/review?project=thesis`, { headers: { authorization: `Bearer ${token}` } })).json();
  assert.equal(after.pending, null);
  assert.equal(after.history.length, 3);
  assert.equal(after.history[0].verdict, 'approve');
});
