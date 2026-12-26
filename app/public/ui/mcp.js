// Remote MCP drawer UI: shows live connected external MCP clients, copyable Streamable HTTP
// connection snippets, and a real-time feed of remote MCP tool calls.
import { h } from './dom.js';
import { formatClaudeMcpCommand, formatDuration, formatMcpJsonConfig } from '../lib/mcp-ui.mjs';

export function createMcpDrawer({ pill, drawer, getOrigin, getProjectId }) {
  let state = { enabled: false, sessions: [], recent: [] };
  let open = false;
  let copyTimer = null;

  function renderPill() {
    const count = state.sessions.length;
    pill.textContent = !state.enabled
      ? 'Remote MCP: off'
      : count > 0
        ? `Remote MCP: ${count} connected`
        : 'Remote MCP: ready';
    pill.dataset.state = !state.enabled ? 'off' : count > 0 ? 'active' : 'ready';
    pill.setAttribute('aria-expanded', String(open));
  }

  function renderDrawer() {
    drawer.hidden = !open;
    if (!open) return;

    const origin = getOrigin();
    const projectId = getProjectId();
    const cmd = formatClaudeMcpCommand(origin, projectId);
    const jsonCfg = formatMcpJsonConfig(origin, projectId);

    const copyBtn = h('button', {
      type: 'button',
      class: 'quiet mcp-copy',
      onclick: async () => {
        try {
          await navigator.clipboard.writeText(cmd);
          copyBtn.textContent = 'Copied';
          clearTimeout(copyTimer);
          copyTimer = setTimeout(() => (copyBtn.textContent = 'Copy command'), 1800);
        } catch {
          copyBtn.textContent = 'Select & copy';
        }
      },
    }, 'Copy command');

    const sessionsList = state.sessions.length
      ? h('ul', { class: 'mcp-sessions' }, state.sessions.map((s) => h('li', {},
        h('span', { class: 'mcp-dot' }),
        h('strong', {}, s.client || 'MCP client'),
        ' ',
        h('code', {}, s.id),
        ` · project ${s.project === '.' ? 'default' : s.project}`,
        s.inFlight > 0 ? h('span', { class: 'mcp-badge running' }, `${s.inFlight} running`) : null)))
      : h('p', { class: 'empty' }, 'No remote MCP client connected yet.');

    // Pair tool_call and tool_result entries by callId (newest first).
    const items = [];
    const byCall = new Map();
    for (const ev of state.recent) {
      if (ev.kind === 'tool_call') {
        const item = { callId: ev.callId, tool: ev.tool, input: ev.input, sessionId: ev.sessionId, status: 'running', text: '', durationMs: null, ts: ev.ts };
        byCall.set(ev.callId, item);
        items.push(item);
      } else if (ev.kind === 'tool_result') {
        const existing = byCall.get(ev.callId);
        if (existing) {
          existing.status = ev.ok ? 'pass' : 'fail';
          existing.text = ev.text ?? '';
          existing.durationMs = ev.durationMs ?? null;
        } else {
          items.push({ callId: ev.callId, tool: ev.tool, input: null, sessionId: ev.sessionId, status: ev.ok ? 'pass' : 'fail', text: ev.text ?? '', durationMs: ev.durationMs ?? null, ts: ev.ts });
        }
      }
    }

    const feed = items.length
      ? h('ol', { class: 'mcp-feed' }, items.slice().reverse().slice(0, 20).map((it) => {
        const head = String(it.text || '').split('\n', 1)[0];
        const argText = it.input && Object.keys(it.input).length ? JSON.stringify(it.input) : '';
        return h('li', { class: `mcp-item ${it.status}` },
          h('div', { class: 'mcp-item-head' },
            h('span', { class: `mcp-badge ${it.status}` }, it.status === 'running' ? 'running' : it.status === 'pass' ? 'ok' : 'fail'),
            h('code', {}, it.tool),
            argText ? h('code', { class: 'mcp-args' }, argText) : null,
            it.durationMs !== null ? h('span', { class: 'mcp-dur' }, formatDuration(it.durationMs)) : null,
            it.sessionId ? h('span', { class: 'mcp-sid' }, `#${it.sessionId}`) : null),
          head ? h('p', { class: 'mcp-item-sum' }, head) : null,
          it.text && it.text.includes('\n') ? h('details', {}, h('summary', {}, 'Full output'), h('pre', {}, it.text)) : null);
      }))
      : h('p', { class: 'empty' }, 'No remote MCP tool calls yet. Run a tool from your connected Claude CLI to see live updates here.');

    drawer.replaceChildren(
      h('div', { class: 'mcp-drawer-head' },
        h('div', {},
          h('h2', {}, 'Remote MCP (Streamable HTTP)'),
          h('p', { class: 'note' }, 'Connect your own Claude CLI or MCP client. Your subscription pays for tokens; Quint and SLOP run on this server, and this page updates live.')),
        h('button', { type: 'button', class: 'quiet', onclick: () => { open = false; renderPill(); renderDrawer(); } }, 'Close')),
      !state.enabled
        ? h('p', { class: 'caution' }, 'Remote MCP is off because the slop binary is not built. Run `cargo build -p slop` on the server.')
        : h('div', { class: 'mcp-grid' },
          h('div', { class: 'mcp-box' },
            h('h3', {}, '1. Connect your client'),
            h('pre', { class: 'mcp-cmd', tabindex: 0 }, cmd),
            h('div', { class: 'mcp-actions' }, copyBtn, h('span', { class: 'note' }, 'Replace <SLOP_TOKEN> with the server SLOP_TOKEN.')),
            h('details', {},
              h('summary', {}, 'JSON config (Claude Desktop / other MCP clients)'),
              h('pre', { class: 'mcp-cmd', tabindex: 0 }, jsonCfg)),
            h('h3', { class: 'mcp-sub' }, `Connected sessions (${state.sessions.length})`),
            sessionsList),
          h('div', { class: 'mcp-box' },
            h('h3', {}, '2. Live remote tool calls'),
            feed)),
    );
  }

  pill.addEventListener('click', () => {
    open = !open;
    renderPill();
    renderDrawer();
  });

  return {
    setStatus(mcpStatus) {
      if (!mcpStatus) return;
      state = {
        enabled: Boolean(mcpStatus.enabled),
        sessions: Array.isArray(mcpStatus.sessions) ? mcpStatus.sessions : [],
        recent: Array.isArray(mcpStatus.recent) ? mcpStatus.recent : [],
      };
      renderPill();
      renderDrawer();
    },
    onMcpEvent(msg) {
      const ev = msg.event;
      if (!ev) return;
      if (ev.type === 'session_open') {
        if (!state.sessions.some((s) => s.id === ev.sessionId)) {
          state.sessions = [...state.sessions, { id: ev.sessionId, project: msg.project, client: ev.client ?? null, createdAt: Date.now(), inFlight: 0 }];
        }
      } else if (ev.type === 'session_close') {
        state.sessions = state.sessions.filter((s) => s.id !== ev.sessionId);
      }
      renderPill();
      renderDrawer();
    },
    onRemoteToolEvent(msg) {
      const ev = msg.event;
      if (!ev || ev.source !== 'remote_mcp') return;
      if (ev.type === 'tool_call') {
        state.recent = [...state.recent, { ts: Date.now(), project: msg.project, sessionId: ev.sessionId, kind: 'tool_call', tool: ev.tool, input: ev.input, callId: ev.id }].slice(-50);
        state.sessions = state.sessions.map((s) => (s.id === ev.sessionId ? { ...s, inFlight: (s.inFlight ?? 0) + 1 } : s));
      } else if (ev.type === 'tool_result') {
        state.recent = [...state.recent, { ts: Date.now(), project: msg.project, sessionId: ev.sessionId, kind: 'tool_result', tool: ev.tool ?? '', ok: ev.ok, text: ev.text, durationMs: ev.durationMs, callId: ev.id }].slice(-50);
        state.sessions = state.sessions.map((s) => (s.id === ev.sessionId ? { ...s, inFlight: Math.max(0, (s.inFlight ?? 1) - 1) } : s));
      }
      renderPill();
      renderDrawer();
    },
    refresh() {
      renderPill();
      renderDrawer();
    },
  };
}
