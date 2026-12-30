// Plannotator-style Review drawer: shows any pending review request from an agent or lets the user
// annotate the current spec/invariants/trace, approve or request changes, and copy/send the review.
import { h } from './dom.js';
import { formatReviewMarkdown } from '../lib/review.mjs';

export function createReviewDrawer({ pill, drawer, api, request, onOpenTrace, onSendToChat }) {
  let open = false;
  let pending = null;
  let history = [];
  let annotations = [];
  let lastDecision = null;
  let statusText = '';
  let submitting = false;
  let loadSeq = 0;

  const targetInput = h('input', { type: 'text', placeholder: 'Target (e.g. invariant safe, controller.qnt:42, step 4)' });
  const noteInput = h('input', { type: 'text', placeholder: 'Annotation note…' });
  const commentInput = h('textarea', { rows: '3', placeholder: 'Overall review comment (what to change or why it looks good)…' });

  function updatePill() {
    pill.textContent = pending ? 'Review (1)' : 'Review';
    pill.dataset.state = pending ? 'pending' : '';
    pill.setAttribute('aria-expanded', open ? 'true' : 'false');
    drawer.hidden = !open;
  }

  function addAnnotation() {
    const note = noteInput.value.trim();
    if (!note) return;
    annotations.push({ target: targetInput.value.trim() || 'general', note });
    targetInput.value = '';
    noteInput.value = '';
    draw();
  }

  async function submitDecision(verdict) {
    if (submitting) return;
    const comment = commentInput.value.trim();
    if (verdict === 'request_changes' && !comment && annotations.length === 0) {
      statusText = 'Add a comment or at least one annotation before requesting changes.';
      draw();
      return;
    }
    submitting = true;
    statusText = 'Sending decision…';
    const submittedId = pending?.id;
    const submittedTitle = pending?.title ?? 'Spec & trace review';
    draw();
    try {
      const res = await request({
        type: 'review_decision',
        id: submittedId,
        title: submittedTitle,
        verdict,
        comment,
        annotations: [...annotations],
      });
      lastDecision = res?.decision ?? { title: submittedTitle, verdict, comment, annotations: [...annotations] };
      if (submittedId && pending?.id === submittedId) pending = null;
      annotations = [];
      commentInput.value = '';
      statusText = verdict === 'approve' ? 'Approved.' : 'Changes requested.';
    } catch (err) {
      statusText = err.message;
    } finally {
      submitting = false;
      draw();
    }
  }

  function draw() {
    updatePill();
    if (!open) return;

    const head = h('div', { class: 'review-head' },
      h('div', {},
        h('h2', {}, pending ? `Pending review: ${pending.title}` : 'Interactive review'),
        h('p', { class: 'muted' }, pending?.summary ?? 'Annotate specs, invariants, or counterexample steps, then approve or send structured feedback back to your agent.'),
      ),
      h('button', { type: 'button', class: 'quiet', onclick: () => { open = false; updatePill(); } }, 'Close'),
    );

    const blocks = [head];

    if (pending) {
      if (pending.trace) {
        blocks.push(h('p', { class: 'review-trace-link' },
          'Counterexample trace: ',
          h('code', {}, pending.trace),
          ' ',
          h('button', { type: 'button', class: 'quiet', onclick: () => { open = false; updatePill(); onOpenTrace?.(pending.trace); } }, 'Open trace timeline'),
        ));
      }
      if (pending.items?.length) {
        blocks.push(h('div', { class: 'review-items' },
          ...pending.items.map((item) => h('details', { class: 'review-item', open: '' },
            h('summary', {}, item.label, item.path && item.path !== item.label ? ` (${item.path})` : ''),
            item.content ? h('pre', { class: 'code' }, item.content) : null,
          )),
        ));
      }
    }

    const annList = annotations.length
      ? h('ul', { class: 'review-anns' }, ...annotations.map((a, idx) => h('li', {},
          h('code', {}, a.target),
          h('span', {}, ` — ${a.note}`),
          h('button', { type: 'button', class: 'quiet', onclick: () => { annotations.splice(idx, 1); draw(); } }, 'Remove'),
        )))
      : h('p', { class: 'muted' }, 'No annotations yet.');

    const annForm = h('form', {
      class: 'review-ann-form',
      onsubmit: (e) => { e.preventDefault(); addAnnotation(); },
    }, targetInput, noteInput, h('button', { type: 'submit', class: 'quiet' }, 'Add note'));

    const actions = h('div', { class: 'review-actions' },
      h('button', { type: 'button', class: 'review-approve', disabled: submitting ? true : null, onclick: () => submitDecision('approve') }, 'Approve'),
      h('button', { type: 'button', class: 'review-changes', disabled: submitting ? true : null, onclick: () => submitDecision('request_changes') }, 'Request changes'),
    );

    blocks.push(h('div', { class: 'review-compose' },
      h('h3', {}, 'Annotations'),
      annList,
      annForm,
      h('h3', {}, 'Summary comment'),
      commentInput,
      actions,
      statusText ? h('p', { class: 'muted', role: 'status' }, statusText) : null,
    ));

    if (lastDecision) {
      const md = formatReviewMarkdown(lastDecision);
      const copyBtn = h('button', {
        type: 'button',
        class: 'quiet',
        onclick: () => {
          navigator.clipboard?.writeText(md).then(() => {
            copyBtn.textContent = 'Copied';
            setTimeout(() => { copyBtn.textContent = 'Copy for agent'; }, 1400);
          }).catch(() => {});
        },
      }, 'Copy for agent');
      blocks.push(h('div', { class: 'review-last' },
        h('div', { class: 'review-last-head' },
          h('strong', {}, `Last decision: ${lastDecision.verdict === 'approve' ? 'Approved' : 'Changes requested'}`),
          h('div', { class: 'review-last-btns' },
            copyBtn,
            h('button', { type: 'button', class: 'quiet', onclick: () => { onSendToChat?.(md); open = false; updatePill(); } }, 'Send to chat'),
          ),
        ),
        h('pre', { class: 'code' }, md),
      ));
    }

    if (history.length > 0) {
      blocks.push(h('details', { class: 'review-history' },
        h('summary', {}, `Recent reviews (${history.length})`),
        h('ul', {}, ...history.slice(0, 6).map((d) => h('li', {},
          h('strong', {}, d.verdict === 'approve' ? 'APPROVED' : 'CHANGES'),
          ` · ${d.title}`,
          d.comment ? ` — ${d.comment}` : '',
        ))),
      ));
    }

    drawer.replaceChildren(...blocks);
  }

  pill.addEventListener('click', () => {
    open = !open;
    draw();
  });

  return {
    reset() {
      loadSeq += 1;
      pending = null;
      history = [];
      annotations = [];
      lastDecision = null;
      statusText = '';
      submitting = false;
      targetInput.value = '';
      noteInput.value = '';
      commentInput.value = '';
      open = false;
      draw();
    },
    async load() {
      const seq = ++loadSeq;
      try {
        const data = await api('/api/review');
        if (seq !== loadSeq) return;
        pending = data.pending ?? null;
        history = data.history ?? [];
        if (pending) open = true;
        draw();
      } catch {
        // leave current state
      }
    },
    onEvent(m) {
      if (m.event === 'opened') {
        pending = m.review;
        statusText = '';
        open = true;
        draw();
      } else if (m.event === 'decided') {
        if (pending?.id === m.decision.id) pending = null;
        lastDecision = m.decision;
        history = [m.decision, ...history.filter((d) => d.id !== m.decision.id)].slice(0, 20);
        draw();
      }
    },
  };
}
