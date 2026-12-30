// Interactive ITF counterexample trace timeline + quick pipeline runner bar.
// Lets anyone visiting the web app run `slop check`, `slop gen`, or `slop replay host`,
// scrub through counterexample states, watch changed variables, and inspect live gauges.
import { h } from './dom.js';
import { summarizeTrace } from '../lib/itf.mjs';

export function createPipelineBar({ enabled, onRun, nodes = [], traces = [] }) {
  const statusEl = h('span', { class: 'note' }, enabled ? '' : 'Build slop (`cargo build -p slop`) to run steps.');
  const busyBtns = [];

  const mkBtn = (label, msg, primary = false) => {
    const btn = h('button', {
      type: 'button',
      class: primary ? '' : 'quiet',
      disabled: !enabled,
      onclick: async () => {
        for (const b of busyBtns) b.disabled = true;
        statusEl.textContent = `Running ${msg.step}…`;
        try {
          await onRun(msg);
          statusEl.textContent = `Started ${msg.step} — watching live updates…`;
        } catch (err) {
          statusEl.textContent = err.message;
          for (const b of busyBtns) b.disabled = false;
        }
      },
    }, label);
    busyBtns.push(btn);
    return btn;
  };

  const firstNode = nodes[0] ?? null;
  const firstTrace = traces[0]?.path ?? null;

  return h('div', { class: 'runner-bar', role: 'toolbar', 'aria-label': 'Run SLOP pipeline' },
    mkBtn('Run slop check', { step: 'check' }, true),
    mkBtn('Run slop gen', { step: 'generate' }),
    firstNode && firstTrace
      ? mkBtn(`Replay ${firstNode}`, { step: 'replay_host', node: firstNode, trace: firstTrace })
      : null,
    statusEl);
}

export function createTraceExplorer({ traces, loadTrace }) {
  const box = h('section', { class: 'trace-box', 'aria-label': 'Counterexample trace timeline' });
  if (!Array.isArray(traces) || traces.length === 0) {
    box.append(h('h3', {}, 'Counterexample traces'), h('p', { class: 'empty' }, 'No .itf.json trace in quint/traces/ yet. Run `slop trace` (or call `trace` via Remote MCP).'));
    return box;
  }

  let selectedPath = traces[0].path;
  let model = null;
  let stepIdx = 0;
  let playTimer = null;

  const stopPlay = () => {
    if (playTimer) {
      clearInterval(playTimer);
      playTimer = null;
    }
  };

  const body = h('div', { class: 'trace-body' });

  const select = h('select', {
    'aria-label': 'Choose trace',
    onchange: (e) => {
      stopPlay();
      selectedPath = e.target.value;
      fetchAndRender();
    },
  }, traces.map((t) => h('option', { value: t.path, selected: t.path === selectedPath ? true : null },
    `${t.path} (${t.steps} steps${t.status ? `, ${t.status}` : ''})`)));

  box.append(
    h('div', { class: 'trace-head' },
      h('h3', {}, 'Counterexample trace timeline'),
      select),
    body,
  );

  function renderStep() {
    if (!model || model.states.length === 0) {
      body.replaceChildren(h('p', { class: 'empty' }, 'Trace has no states.'));
      return;
    }
    const total = model.states.length;
    stepIdx = Math.max(0, Math.min(total - 1, stepIdx));
    const st = model.states[stepIdx];
    const isViolationEnd = model.status === 'violation' && stepIdx === total - 1;
    const changed = new Set(st.changedKeys);

    const slider = h('input', {
      type: 'range',
      min: '0',
      max: String(total - 1),
      value: String(stepIdx),
      'aria-label': 'Trace step',
      oninput: (e) => {
        stopPlay();
        stepIdx = Number(e.target.value);
        renderStep();
      },
    });

    const playBtn = h('button', {
      type: 'button',
      class: 'quiet',
      onclick: () => {
        if (playTimer) {
          stopPlay();
          renderStep();
          return;
        }
        if (stepIdx >= total - 1) stepIdx = 0;
        playTimer = setInterval(() => {
          if (!box.isConnected) return stopPlay();
          if (stepIdx >= total - 1) {
            stopPlay();
            renderStep();
            return;
          }
          stepIdx += 1;
          renderStep();
        }, 120);
        renderStep();
      },
    }, playTimer ? 'Pause' : 'Play');

    const controls = h('div', { class: 'trace-controls' },
      h('button', { type: 'button', class: 'quiet', disabled: stepIdx === 0, onclick: () => { stopPlay(); stepIdx -= 1; renderStep(); } }, 'Prev'),
      playBtn,
      h('button', { type: 'button', class: 'quiet', disabled: stepIdx >= total - 1, onclick: () => { stopPlay(); stepIdx += 1; renderStep(); } }, 'Next'),
      model.status === 'violation'
        ? h('button', { type: 'button', class: 'quiet', onclick: () => { stopPlay(); stepIdx = total - 1; renderStep(); } }, 'Jump to violation')
        : null,
      slider,
      h('span', { class: 'trace-counter' }, `Step ${stepIdx} / ${total - 1}`));

    const meta = h('div', { class: 'trace-meta' },
      h('span', {}, 'Action ', h('code', {}, st.action)),
      st.nowMs !== null ? h('span', {}, 'Time ', h('code', {}, `${st.nowMs} ms`)) : null,
      model.source ? h('span', {}, 'Spec ', h('code', {}, model.source)) : null,
      isViolationEnd ? h('span', { class: 'mcp-badge fail' }, 'INVARIANT VIOLATED') : null);

    let gauges = null;
    if (st.plant) {
      const pct = (v) => `${Math.max(0, Math.min(100, Math.round(v / 10)))}%`;
      const overflow = st.plant.tank >= 1000;
      const dry = st.plant.cistern <= 0;
      gauges = h('div', { class: 'trace-gauges' },
        h('div', { class: `gauge${overflow ? ' alert' : ''}` },
          h('div', { class: 'gauge-label' }, h('span', {}, 'Tank'), h('code', {}, `${st.plant.tank} / 1000`)),
          h('div', { class: 'gauge-track' }, h('div', { class: 'gauge-fill', style: `width: ${pct(st.plant.tank)}` }))),
        h('div', { class: `gauge${dry ? ' alert' : ''}` },
          h('div', { class: 'gauge-label' }, h('span', {}, 'Cistern'), h('code', {}, `${st.plant.cistern} / 1000`)),
          h('div', { class: 'gauge-track' }, h('div', { class: 'gauge-fill', style: `width: ${pct(st.plant.cistern)}` }))),
        h('div', { class: 'gauge-pills' },
          h('span', { class: `mcp-badge ${st.plant.pump ? 'pass' : 'running'}` }, st.plant.pump ? 'Pump ON' : 'Pump OFF'),
          st.plant.ctrlMode ? h('span', { class: 'mcp-badge running' }, `Controller: ${st.plant.ctrlMode}`) : null,
          ...st.plant.faults.map((f) => h('span', { class: 'mcp-badge fail' }, `Fault: ${f}`))));
    }

    const keys = Object.keys(st.formatted).sort();
    const table = h('div', { class: 'trace-vars' }, keys.map((k) => h('div', { class: `trace-var${changed.has(k) ? ' changed' : ''}` },
      h('code', { class: 'tv-k' }, k),
      h('code', { class: 'tv-v' }, st.formatted[k]))));

    body.replaceChildren(controls, meta, gauges, table);
  }

  async function fetchAndRender() {
    body.replaceChildren(h('p', { class: 'empty' }, `Loading ${selectedPath}…`));
    try {
      const raw = await loadTrace(selectedPath);
      model = summarizeTrace(raw);
      stepIdx = model.status === 'violation' ? Math.max(0, model.states.length - 1) : 0;
      renderStep();
    } catch (err) {
      body.replaceChildren(h('p', { class: 'empty' }, `Could not load trace: ${err.message}`));
    }
  }

  fetchAndRender();
  return box;
}
