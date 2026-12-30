// SLOP web app, the container: it holds the state, talks to the backend and hands plain data to the
// views in ui/views.js. The decisions live in lib/*.mjs and have tests. Text from the agent and from
// project files is always set as text, never as HTML.
import { $, h } from './ui/dom.js';
import { createLink } from './ui/net.js';
import { railButtons, panelHead, notYetPanel, diagramFigures, specPanel, logicPanel, hardwarePanel, buildPanel, proofPanel } from './ui/views.js';
import { initialResults, reduceResults, stageViews } from './lib/stages.mjs';
import { createFlasher } from './ui/flasher.js';
import { createReporter } from './ui/reporter.js';
import { parseProposals } from './lib/proposals.mjs';
import { createBenchView } from './ui/bench.js';
import { checkEntry, createProposalGroup } from './ui/proposals.js';
import { createMcpDrawer } from './ui/mcp.js';
import { createReviewDrawer } from './ui/review.js';
import { createPipelineBar, createTraceExplorer } from './ui/trace.js';

const WIDE = matchMedia('(min-width: 900px)');

const app = {
  status: { slop: false, agent: null, projects: [] },
  projectId: null,
  project: null, // /api/project of the chosen project, or null without a slop.toml
  disk: null, // /api/stages
  loadError: null, // why the project data could not be read
  chats: new Map(), // project id -> { log, results, calls, asked, busy, spec, proposals }
  selected: 'chat', // the stage chosen in the rail
  shown: 'diagram', // the stage in the panel. On a wide screen the chat sits next to it.
  logicNode: null,
  link: null,
};

// `spec` is the spec of the project's slop.toml, once the page has read it. `proposals` holds the file
// cards of the chat, one group per message of the agent.
function chatOf(id = app.projectId) {
  if (!app.chats.has(id)) app.chats.set(id, { log: h('ol', { class: 'chat-log', 'aria-live': 'polite' }), results: initialResults(), calls: new Map(), asked: new Set(), busy: false, spec: null, proposals: [] });
  return app.chats.get(id);
}

async function api(path, params = {}) {
  const query = new URLSearchParams({ ...params, ...(app.projectId ? { project: app.projectId } : {}) });
  const res = await fetch(`${path}?${query}`);
  if (!res.ok) throw Object.assign(new Error(`${path}: ${res.status}`), { status: res.status });
  return res.json();
}

const request = (msg) => app.link.request({ ...msg, project: app.projectId });

// The file on disk, for the diff of a proposal. The backend says in plain text why it refuses a path.
async function loadFile(id, path) {
  const res = await fetch(`/api/file?${new URLSearchParams({ project: id, path })}`);
  if (res.status === 400) throw new Error((await res.text()).trim() || 'the backend refused the path');
  if (!res.ok) throw Object.assign(new Error(`/api/file: ${res.status}`), { status: res.status });
  return res.json();
}

// ---------- connection ----------

function setLink(text, state) {
  $('link').textContent = text;
  $('link').dataset.state = state;
}

function onLinkState(s) {
  if (s.state === 'open') {
    refreshStatus();
    if (s.reconnected) {
      // Whatever ran during the gap is lost: no tool_result will come.
      for (const [id, chat] of app.chats) {
        chat.results = reduceResults(chat.results, { type: 'reconnected' });
        chat.calls.clear();
        addChat('system', 'Connected again. Anything that ran during the gap is not shown.', id);
      }
      loadProject();
    }
  } else if (s.state === 'session') {
    setLink('No session', 'down');
    $('nosession').hidden = false;
    $('work').hidden = true;
    $('rail-box').hidden = true;
  } else {
    setLink(`Disconnected. Retrying in ${Math.round(s.delayMs / 1000)} s`, 'down');
  }
}

async function refreshStatus() {
  try {
    const res = await fetch('/api/status');
    if (!res.ok) return;
    app.status = await res.json();
    const projects = app.status.projects ?? [];
    app.projectId ??= projects[0]?.id ?? null;
    // A page that opens in the middle of a turn still offers "Stop the turn".
    for (const p of projects) {
      const chat = chatOf(p.id);
      chat.busy = p.busy;
      for (const g of chat.proposals) g.draw();
    }
    // A question that came while this page was away still waits: the next message answers it.
    for (const p of projects) for (const q of p.questions ?? []) onServer({ type: 'agent', project: p.id, event: { type: 'question', ...q } });
    renderChatState();
    $('project-box').hidden = projects.length < 2 && !(projects.length === 1 && projects[0].id !== '.');
    $('project').replaceChildren(...projects.map((p) => h('option', { value: p.id, selected: p.id === app.projectId ? true : null }, p.id === '.' ? 'this repo' : p.id)));
    mcpDrawer.setStatus(app.status.mcp);
    if (app.status.demo) setLink('Demo data. No agent, no tool and no board ran.', 'demo');
    else setLink(app.status.agent ? `Connected. Agent ${app.status.agent}.` : 'Connected. The agent is off: build slop with cargo build -p slop.', 'ok');
    renderRail();
  } catch {
    // the status line keeps its last text
  }
}

function onServer(m) {
  if (m.type === 'bench') return bench.add(m.line);
  if (m.type === 'mcp') return mcpDrawer.onMcpEvent(m);
  if (m.type === 'review') return (m.project === app.projectId || !m.project) && reviewDrawer.onEvent(m);
  if (m.type === 'error') return addChat('error', m.message);
  if (m.type === 'files' || m.type === 'check') return onApplied(m);
  if (m.type !== 'agent' || !m.event) return;
  if (m.event.source === 'remote_mcp') mcpDrawer.onRemoteToolEvent(m);
  const id = m.project ?? app.projectId;
  const chat = chatOf(id);
  const before = chat.results;
  chat.results = reduceResults(before, m, { projectSpec: chat.spec });
  onAgent(m.event, id);
  if (id !== app.projectId) return;
  if (chat.results !== before) renderRail();
  // A turn may have written files: a spec, generated logic, a build. The panel is drawn again only when
  // the turn ends, when a remote MCP tool finishes, or when a tool of the shown stage passed.
  if (m.event.type === 'turn_end') loadProject();
  else if (m.event.type === 'tool_result' && (m.event.source === 'remote_mcp' || m.event.source === 'web_ui')) loadProject({ panel: true });
  else if (m.event.type === 'tool_result' && m.event.ok) loadProject({ panel: before.calls[m.event.id]?.stage === app.shown });
}

// An Apply wrote files (`files`), and the backend runs slop check on them (`check`). Every browser gets
// these, also one that did not press Apply.
function onApplied(m) {
  const id = m.project ?? app.projectId;
  const chat = chatOf(id);
  const before = chat.results;
  chat.results = reduceResults(before, m);
  if (m.type === 'files') {
    const files = Array.isArray(m.files) ? m.files : [];
    for (const g of chat.proposals) g.onFiles(files);
    if (files.length > 0) addChat('system', `Written: ${files.map((f) => f.path).join(', ')}`, id);
  } else if (m.state === 'running') addChat('system', 'slop check runs on the files on disk…', id);
  else if (m.state === 'done') appendChat(checkEntry(m), id);
  if (id !== app.projectId) return;
  if (chat.results !== before) renderRail();
  // The spec panel shows these files.
  if (m.type === 'files') loadProject();
}

// ---------- stages ----------

const views = () => stageViews(app.disk, chatOf().results, { agent: app.status.agent });

function select(id) {
  app.selected = id;
  if (id !== 'chat') app.shown = id;
  document.body.dataset.stage = id;
  // On a phone the list of stages closes, so the stage itself is on the screen.
  const closed = !WIDE.matches && $('rail-box').open;
  if (closed) $('rail-box').open = false;
  renderRail();
  if (id === 'chat') return $('chat-input').focus({ preventScroll: true });
  if (closed) $('rail-summary').focus({ preventScroll: true });
  renderPanel();
}

function renderRail() {
  const all = views();
  const rail = $('rail');
  // The buttons are made again, so the one with the keyboard focus gets it back.
  const focused = rail.contains(document.activeElement) ? document.activeElement.dataset.stage : null;
  rail.replaceChildren(...railButtons(all, app.selected, app.shown, select));
  if (focused) rail.querySelector(`[data-stage="${focused}"]`)?.focus({ preventScroll: true });
  const now = all.find((v) => v.id === app.selected);
  $('rail-summary').replaceChildren(h('span', {}, `Stage ${now.n} of ${all.length}: ${now.label}`), h('span', { class: `s ${now.status}` }, now.text));
  const shown = all.find((v) => v.id === app.shown);
  $('panel-head').replaceChildren(...panelHead(shown));
}

let vizPromise = null;
function viz() {
  // A failed import is not kept, so the next visit can try again.
  vizPromise ??= import('/vendor/viz.js').then((m) => m.instance()).catch((err) => {
    vizPromise = null;
    throw err;
  });
  return vizPromise;
}

// The board drawings of the panel that is on screen. A new draw reads the files again, so an old
// drawing never stays next to a new hash.
const boardUrls = [];
async function boardImage(board, file) {
  const { svg } = await api('/api/hardware/svg', { node: board.node, file });
  // As an image, an SVG runs no script and loads nothing.
  const url = URL.createObjectURL(new Blob([svg], { type: 'image/svg+xml' }));
  boardUrls.push(url);
  return url;
}

const flasher = createFlasher({
  imageUrl: (node) => `/api/flash/image?${new URLSearchParams({ node, ...(app.projectId ? { project: app.projectId } : {}) })}`,
});

const reporter = createReporter({
  fetchNode: (node) => api('/api/report/node', { node }),
});

// The bench log lives across redraws of the LARP panel. Commands go through the WebSocket.
const bench = createBenchView({
  send: (cmd) => app.link.request({ type: 'bench_cmd', cmd }),
  load: async () => (await app.link.request({ type: 'bench_log' })).lines,
});

const mcpDrawer = createMcpDrawer({
  pill: $('mcp-pill'),
  drawer: $('mcp-drawer'),
  getOrigin: () => location.origin,
  getProjectId: () => app.projectId,
});

const reviewDrawer = createReviewDrawer({
  pill: $('review-pill'),
  drawer: $('review-drawer'),
  api,
  request,
  onOpenTrace: () => {
    select('spec');
  },
  onSendToChat: (text) => {
    const input = $('chat-input');
    input.value = text;
    select('chat');
    input.focus();
  },
});

const LOADERS = {
  larp: () => bench.show(app.status.bench),
  async diagram() {
    const list = await api('/api/diagrams');
    const v = list.length ? await viz() : null;
    const nodeNames = [...(app.project?.nodes ?? []).map((n) => n.name), ...(app.project?.bench ? ['bench'] : [])];
    return diagramFigures(list.map((d) => {
      const r = v.render(d.dot, { format: 'svg' });
      return { ...d, svg: r.status === 'success' ? r.output : null, errors: r.errors };
    }), {
      nodeNames,
      onInspectLogic: (node) => {
        app.logicNode = node;
        select('logic');
      },
    });
  },
  async spec() {
    const [spec, traces] = await Promise.all([
      api('/api/spec'),
      api('/api/traces').catch(() => []),
    ]);
    const nodes = (app.project?.nodes ?? []).map((n) => n.name);
    return [
      createPipelineBar({
        enabled: Boolean(app.status.slop),
        onRun: (msg) => request({ type: 'run_step', ...msg }),
        nodes,
        traces,
      }),
      createTraceExplorer({
        traces,
        loadTrace: (path) => api('/api/trace', { path }),
      }),
      ...specPanel(spec),
    ];
  },
  async logic() {
    const nodes = [...(app.project?.nodes ?? []).map((n) => n.name), ...(app.project?.bench ? ['bench'] : [])];
    if (!nodes.includes(app.logicNode)) app.logicNode = nodes[0] ?? null;
    const src = app.logicNode ? await api('/api/sources', { node: app.logicNode }) : null;
    return logicPanel(nodes, app.logicNode, src, (node) => {
      app.logicNode = node;
      renderPanel();
    });
  },
  async hardware() {
    const boards = await api('/api/hardware');
    for (const url of boardUrls.splice(0)) URL.revokeObjectURL(url);
    return hardwarePanel(boards, boardImage);
  },
  build: async () => buildPanel(await api('/api/build')),
  flash: async () => (flasher.busy ? flasher.panel(null) : flasher.panel(await api('/api/flash'))),
  report: async () => (reporter.busy ? reporter.panel(null) : reporter.panel(await api('/api/report'))),
  proof: async () => proofPanel(await api('/api/proof').catch((err) => (err.status === 404 ? null : Promise.reject(err)))),
};

let drawing = 0;
async function renderPanel() {
  const view = views().find((v) => v.id === app.shown);
  const body = $('panel-body');
  const turn = ++drawing;
  const say = (text) => body.replaceChildren(h('p', { class: 'empty' }, text));
  body.dataset.stage = view.id;
  if (!LOADERS[view.id]) return body.replaceChildren(notYetPanel(view));
  if (app.loadError) return say(`Could not read the project: ${app.loadError}. The page tries again every 5 s.`);
  if (app.project?.problem) return say(`${app.project.problem}. Fix slop.toml, or ask the agent in the chat.`);
  try {
    const kids = await LOADERS[view.id]();
    if (turn === drawing) body.replaceChildren(...kids);
  } catch (err) {
    if (turn !== drawing) return;
    say(err.status === 404 ? 'This project has no slop.toml yet. Describe the system in the chat first.' : `Could not load this stage: ${err.message}`);
  }
}

// ---------- chat ----------

function appendChat(li, id = app.projectId) {
  const { log } = chatOf(id);
  log.append(li);
  log.scrollTop = log.scrollHeight;
  return li;
}

function addChat(kind, text, id = app.projectId) {
  return appendChat(h('li', { class: `msg ${kind}` }, h('p', {}, text)), id);
}

// A text of the agent with file proposals: the words stay chat messages, each file becomes a card with
// its diff and an Apply button. The page writes nothing by itself.
function addProposals(parts, id) {
  const chat = chatOf(id);
  const group = createProposalGroup({
    loadFile: (path) => loadFile(id, path),
    apply: (files) => app.link.request({ type: 'apply', files, project: id }),
    busy: () => chat.busy,
  });
  const last = parts.findLastIndex((p) => p.kind === 'file');
  parts.forEach((p, i) => {
    if (p.kind === 'text') addChat('agent', p.text, id);
    else appendChat(group.add(p), id);
    // "Apply all" sits right under the last card, above any words that follow.
    const all = i === last ? group.finish() : null;
    if (all) appendChat(all, id);
  });
  chat.proposals.push(group);
}

function renderChatState() {
  const chat = chatOf();
  const onPage = $('chat-log');
  if (onPage !== chat.log) {
    onPage.removeAttribute('id');
    chat.log.id = 'chat-log';
    onPage.replaceWith(chat.log);
  }
  $('chat-send').disabled = chat.busy;
  $('chat-cancel').disabled = !chat.busy;
}

function onAgent(e, id) {
  const chat = chatOf(id);
  switch (e.type) {
    case 'text': {
      const parts = parseProposals(e.text);
      if (parts.some((p) => p.kind === 'file')) addProposals(parts, id);
      else addChat('agent', e.text, id);
      break;
    }
    case 'tool_call': {
      const name = e.server ? `${e.server} ${e.tool}` : e.tool;
      // The question of ask_user gets its own message, from the `question` event.
      const args = e.tool !== 'ask_user' && Object.keys(e.input ?? {}).length ? JSON.stringify(e.input) : '';
      chat.calls.set(e.id, addChat('tool', `${name} ${args}`.trim(), id));
      break;
    }
    case 'tool_result': {
      const head = String(e.text ?? '').split('\n', 1)[0];
      const li = chat.calls.get(e.id);
      chat.calls.delete(e.id);
      if (li) li.append(h('p', { class: e.ok ? 'res ok' : 'res fail' }, head || (e.ok ? 'ok' : 'error')));
      else addChat('tool', head, id);
      break;
    }
    case 'question': {
      // slop mcp sent the question to the chat: the next message of the user is the answer.
      if (chat.asked.has(e.question)) break; // the status and the event may both bring it
      chat.asked.add(e.question);
      const li = addChat('question', e.question, id);
      li.prepend(h('p', { class: 'who' }, 'The agent asks'));
      const choices = Array.isArray(e.choices) ? e.choices : [];
      if (choices.length) li.append(h('p', { class: 'choices' }, choices.map((c) => h('button', { type: 'button', class: 'quiet', onclick: () => draftAnswer(c) }, c))));
      li.append(h('p', { class: 'hint' }, choices.length ? 'Pick one or type another answer, then send it.' : 'Type your answer below and send it.'));
      break;
    }
    case 'turn_start':
      chat.busy = true;
      chat.asked.clear(); // the message of this turn answered them
      break;
    case 'turn_end':
      chat.busy = false;
      // A tool call with no result by now was cut. Say so, or the line looks as if it still runs.
      for (const li of chat.calls.values()) li.append(h('p', { class: 'res fail' }, 'no result: the turn ended'));
      chat.calls.clear();
      break;
    case 'error':
      if (e.message) addChat('error', e.message, id);
      break;
    case 'reset':
      chat.log.replaceChildren();
      chat.calls.clear();
      chat.proposals = [];
      chat.asked.clear();
      chat.busy = false;
      addChat('system', 'A new chat. The agent has forgotten the last one.', id);
      break;
    default:
      break;
  }
  // Apply waits for the end of a turn.
  if (e.type === 'turn_start' || e.type === 'turn_end') for (const g of chat.proposals) g.draw();
  if (id === app.projectId) renderChatState();
}

// A choice goes into the message box. The user still sends it, and may change it first.
function draftAnswer(text) {
  const input = $('chat-input');
  input.value = text;
  input.focus();
}

function setupChat() {
  $('chat-form').addEventListener('submit', async (ev) => {
    ev.preventDefault();
    const input = $('chat-input');
    const text = input.value.trim();
    if (!text) return;
    addChat('user', text);
    input.value = '';
    try {
      await request({ type: 'chat', text });
    } catch (err) {
      addChat('error', err.message);
    }
  });
  $('chat-input').addEventListener('keydown', (ev) => {
    if (ev.key === 'Enter' && (ev.ctrlKey || ev.metaKey)) $('chat-form').requestSubmit();
  });
  const send = (type) => () => request({ type }).catch((err) => addChat('error', err.message));
  $('chat-cancel').addEventListener('click', send('cancel'));
  $('chat-reset').addEventListener('click', send('reset'));
}

// ---------- start ----------

let retryTimer = null;
let loading = 0;
// Reads the manifest and the stage statuses of the chosen project. An answer that arrives after a newer
// load started, or after the project changed, is dropped.
async function loadProject({ panel = true } = {}) {
  clearTimeout(retryTimer);
  const turn = ++loading;
  try {
    const project = await api('/api/project').catch((err) => (err.status === 404 ? null : Promise.reject(err)));
    const disk = await api('/api/stages');
    if (turn !== loading) return;
    const failed = app.loadError !== null;
    Object.assign(app, { project, disk, loadError: null });
    chatOf().spec = project?.spec ?? null;
    reviewDrawer.load();
    renderRail();
    if (panel || failed) await renderPanel();
  } catch (err) {
    if (turn !== loading || err.status === 401) return;
    // The reason shows in the panel. The chat is not filled with one line per try.
    Object.assign(app, { disk: null, loadError: err.message });
    renderRail();
    renderPanel();
    retryTimer = setTimeout(() => loadProject(), 5000);
  }
}

async function start() {
  // The link exists before anything can use it. It opens after the first load.
  app.link = createLink({ onMessage: onServer, onState: onLinkState });
  setupChat();
  $('project').addEventListener('change', (ev) => {
    app.projectId = ev.target.value;
    Object.assign(app, { project: null, disk: null, loadError: null, logicNode: null });
    mcpDrawer.refresh();
    reviewDrawer.reset();
    renderChatState();
    renderRail();
    $('panel-body').replaceChildren(h('p', { class: 'empty' }, 'Loading.'));
    loadProject();
  });
  // A wide screen always lists the stages. A phone opens the list on a tap.
  const keepOpen = () => {
    if (WIDE.matches) $('rail-box').open = true;
  };
  WIDE.addEventListener('change', keepOpen);
  $('rail-box').addEventListener('toggle', keepOpen);
  await refreshStatus();
  renderChatState();
  renderRail();
  await loadProject();
  app.link.open();
}

start();
