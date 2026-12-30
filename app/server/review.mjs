// Interactive Plannotator-style review service for specs, invariants, and counterexample traces.
// An agent or hook can POST /api/review (optionally with wait: true) to open a review in the browser
// and receive a structured approve / request_changes decision with annotations. A human can also
// record standalone review annotations at any time without an active agent request.
import { randomUUID } from 'node:crypto';

const JSON_TYPE = 'application/json; charset=utf-8';
const MAX_BODY_BYTES = 256 * 1024;
const MAX_HISTORY = 20;
const MAX_ITEMS = 32;
const MAX_ANNOTATIONS = 64;
const DEFAULT_WAIT_TIMEOUT_MS = 15 * 60 * 1000;
const MAX_WAIT_TIMEOUT_MS = 60 * 60 * 1000;

function sendJson(res, status, value) {
  const body = JSON.stringify(value);
  res.writeHead(status, {
    'content-type': JSON_TYPE,
    'content-length': Buffer.byteLength(body),
    'cache-control': 'no-store',
    'x-content-type-options': 'nosniff',
    'referrer-policy': 'no-referrer',
  });
  res.end(body);
}

function readJsonBody(req) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    let bytes = 0;
    let settled = false;
    const fail = (err) => {
      if (settled) return;
      settled = true;
      reject(err);
    };
    req.on('data', (chunk) => {
      if (settled) return;
      bytes += chunk.length;
      if (bytes > MAX_BODY_BYTES) {
        fail(Object.assign(new Error('request body too large'), { status: 413 }));
        req.resume();
        return;
      }
      chunks.push(chunk);
    });
    req.on('end', () => {
      if (settled) return;
      settled = true;
      const raw = Buffer.concat(chunks).toString('utf8').trim();
      if (!raw) return reject(Object.assign(new Error('JSON body required'), { status: 400 }));
      try {
        const parsed = JSON.parse(raw);
        if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
          return reject(Object.assign(new Error('JSON object required'), { status: 400 }));
        }
        resolve(parsed);
      } catch {
        reject(Object.assign(new Error('invalid JSON body'), { status: 400 }));
      }
    });
    req.on('error', () => fail(Object.assign(new Error('request aborted'), { status: 400 })));
    req.on('close', () => {
      if (!req.complete) fail(Object.assign(new Error('request aborted'), { status: 400 }));
    });
  });
}

function cleanText(val, maxLen = 8000) {
  if (typeof val !== 'string') return '';
  return val.trim().slice(0, maxLen);
}

function cleanItems(raw) {
  if (!Array.isArray(raw)) return [];
  const out = [];
  for (const item of raw.slice(0, MAX_ITEMS)) {
    if (!item || typeof item !== 'object') continue;
    const label = cleanText(item.label ?? item.path ?? '', 200);
    const path = cleanText(item.path ?? '', 300);
    const content = cleanText(item.content ?? '', 32000);
    if (!label && !path && !content) continue;
    out.push({ label: label || path || 'item', path: path || null, content: content || null });
  }
  return out;
}

function cleanAnnotations(raw) {
  if (!Array.isArray(raw)) return [];
  const out = [];
  for (const a of raw.slice(0, MAX_ANNOTATIONS)) {
    if (!a || typeof a !== 'object') continue;
    const target = cleanText(a.target ?? '', 200) || 'general';
    const note = cleanText(a.note ?? '', 4000);
    if (!note) continue;
    out.push({ target, note });
  }
  return out;
}

export function createReviewService({ hub, projects, defaultWaitTimeoutMs = DEFAULT_WAIT_TIMEOUT_MS }) {
  const states = new Map(); // project id -> { pending, waiters: Map<id, Set<resolve>>, history: [] }
  let closed = false;

  const project = (id) => {
    const p = projects.find((x) => x.id === (id ?? projects[0].id));
    if (!p) throw Object.assign(new Error(`unknown project ${JSON.stringify(id)}`), { status: 404 });
    return p;
  };

  const stateOf = (id) => {
    if (!states.has(id)) states.set(id, { pending: null, waiters: new Map(), history: [] });
    return states.get(id);
  };

  function resolveWaiters(st, reviewId, decision) {
    const set = st.waiters.get(reviewId);
    if (!set) return;
    st.waiters.delete(reviewId);
    for (const fn of set) fn(decision);
  }

  function openReview(projectId, body) {
    if (closed) throw Object.assign(new Error('server is shutting down'), { status: 503 });
    const title = cleanText(body.title, 240);
    if (!title) throw Object.assign(new Error('title is required'), { status: 400 });
    const st = stateOf(projectId);
    // Replace any older pending review so the browser always shows the latest request.
    if (st.pending) {
      const superseded = {
        id: st.pending.id,
        title: st.pending.title,
        verdict: 'cancelled',
        comment: 'Superseded by a newer review request.',
        annotations: [],
        decidedAt: new Date().toISOString(),
      };
      resolveWaiters(st, st.pending.id, superseded);
    }
    const review = {
      id: randomUUID(),
      title,
      summary: cleanText(body.summary, 4000) || null,
      items: cleanItems(body.items),
      trace: cleanText(body.trace, 300) || null,
      createdAt: new Date().toISOString(),
    };
    st.pending = review;
    hub.publish({ type: 'review', project: projectId, event: 'opened', review });
    return review;
  }

  function waitForDecision(projectId, reviewId, timeoutMs, signal) {
    const st = stateOf(projectId);
    if (!st.pending || st.pending.id !== reviewId) {
      const past = st.history.find((d) => d.id === reviewId);
      if (past) return Promise.resolve(past);
      return Promise.resolve({ id: reviewId, verdict: 'cancelled', comment: 'Review is no longer pending.', annotations: [], decidedAt: new Date().toISOString() });
    }
    const bounded = Math.max(100, Math.min(Number(timeoutMs) || defaultWaitTimeoutMs, MAX_WAIT_TIMEOUT_MS));
    return new Promise((resolve) => {
      let set = st.waiters.get(reviewId);
      if (!set) {
        set = new Set();
        st.waiters.set(reviewId, set);
      }
      const finish = (decision) => {
        clearTimeout(timer);
        signal?.removeEventListener('abort', onAbort);
        set.delete(finish);
        if (set.size === 0) st.waiters.delete(reviewId);
        resolve(decision);
      };
      const onAbort = () => finish({ id: reviewId, verdict: 'cancelled', comment: 'Caller disconnected.', annotations: [], decidedAt: new Date().toISOString() });
      const timer = setTimeout(() => {
        finish({ id: reviewId, verdict: 'timeout', comment: `No decision after ${Math.round(bounded / 1000)} s.`, annotations: [], decidedAt: new Date().toISOString() });
      }, bounded);
      timer.unref();
      signal?.addEventListener('abort', onAbort, { once: true });
      set.add(finish);
    });
  }

  function recordDecision(projectId, body) {
    const verdict = body.verdict;
    if (verdict !== 'approve' && verdict !== 'request_changes') {
      throw Object.assign(new Error('verdict must be "approve" or "request_changes"'), { status: 400 });
    }
    const st = stateOf(projectId);
    // Only resolve an active pending review when the caller explicitly names its id, so a manual
    // standalone review can never accidentally approve an unseen agent request.
    const matchesPending = Boolean(st.pending && typeof body.id === 'string' && body.id === st.pending.id);
    const review = matchesPending ? st.pending : null;
    const decision = {
      id: review?.id ?? (typeof body.id === 'string' && body.id ? body.id : randomUUID()),
      title: review?.title ?? (cleanText(body.title, 240) || 'Manual review'),
      verdict,
      comment: cleanText(body.comment, 8000),
      annotations: cleanAnnotations(body.annotations),
      decidedAt: new Date().toISOString(),
    };
    if (review) {
      st.pending = null;
      resolveWaiters(st, review.id, decision);
    }
    st.history.unshift(decision);
    if (st.history.length > MAX_HISTORY) st.history.length = MAX_HISTORY;
    hub.publish({ type: 'review', project: projectId, event: 'decided', decision });
    return decision;
  }

  hub.status('reviews', () =>
    Object.fromEntries(projects.map((p) => [p.id, { pending: stateOf(p.id).pending, historyCount: stateOf(p.id).history.length }])),
  );

  hub.handle('review_decision', async (m) => {
    const p = project(m.project);
    const decision = recordDecision(p.id, m);
    return { decision };
  });

  const api = {
    '/api/review': async (url) => {
      const p = project(url.searchParams.get('project'));
      const st = stateOf(p.id);
      return { pending: st.pending, history: st.history };
    },
  };

  const postApi = {
    '/api/review': async (req, res, url) => {
      try {
        const p = project(url.searchParams.get('project'));
        const body = await readJsonBody(req);
        const review = openReview(p.id, body);
        const shouldWait = body.wait === true || url.searchParams.get('wait') === '1';
        if (!shouldWait) return sendJson(res, 200, { review });
        if (res.destroyed || res.writableEnded) return;
        const ac = new AbortController();
        res.on('close', () => {
          if (!res.writableEnded) ac.abort();
        });
        const decision = await waitForDecision(p.id, review.id, body.timeoutMs, ac.signal);
        if (!res.writableEnded) return sendJson(res, 200, { review, decision });
      } catch (err) {
        if (!res.writableEnded) return sendJson(res, err?.status ?? 500, { error: err?.message ?? 'server error' });
      }
    },
    '/api/review/decision': async (req, res, url) => {
      try {
        const p = project(url.searchParams.get('project'));
        const body = await readJsonBody(req);
        const decision = recordDecision(p.id, body);
        return sendJson(res, 200, { decision });
      } catch (err) {
        return sendJson(res, err?.status ?? 500, { error: err?.message ?? 'server error' });
      }
    },
  };

  return {
    api,
    postApi,
    close() {
      closed = true;
      for (const [, st] of states) {
        if (st.pending) {
          resolveWaiters(st, st.pending.id, {
            id: st.pending.id,
            title: st.pending.title,
            verdict: 'cancelled',
            comment: 'The SLOP app closed before a decision was made.',
            annotations: [],
            decidedAt: new Date().toISOString(),
          });
          st.pending = null;
        }
      }
    },
  };
}
