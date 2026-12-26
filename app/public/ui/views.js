// Presentational views. Each one takes plain data and returns DOM. None keeps state or talks to the backend.
import { h } from './dom.js';
import { sanitizeSvgText, unsafeAttribute } from '../lib/diagram.mjs';
import { nodeInspectorData, parseDotGraph } from '../lib/mcp-ui.mjs';

const empty = (...text) => h('p', { class: 'empty' }, ...text);

/** One button per stage. `selected` is the stage of the rail, `shown` the stage in the panel. */
export function railButtons(views, selected, shown, onSelect) {
  return views.map((v) => h('button', {
    class: `stage ${v.status}${selected === v.id ? ' selected' : ''}${shown === v.id ? ' shown' : ''}`,
    type: 'button',
    'data-stage': v.id,
    'aria-current': selected === v.id ? 'step' : null,
    title: v.note ? `${v.label}: ${v.text}. ${v.note}` : `${v.label}: ${v.text}`,
    onclick: () => onSelect(v.id),
  },
  h('span', { class: 'n' }, v.n),
  h('span', { class: 'l' }, v.label, v.beta ? h('span', { class: 'beta' }, 'beta') : null),
  h('span', { class: 's' }, v.text)));
}

export function panelHead(v) {
  return [
    h('h2', {}, v.label, v.beta ? h('span', { class: 'beta' }, 'beta') : null),
    h('p', { class: `status ${v.status}` }, h('strong', {}, v.text), v.note ? `: ${v.note}` : ''),
  ];
}

const NOT_YET = {
  flash: 'This stage will flash the controller and the nodes from Chrome or Edge, and check the MD5 of what the board holds. A person picks the port.',
};

export function notYetPanel(v) {
  return h('div', { class: 'stub' },
    h('h3', {}, `${v.label}: not yet`),
    h('p', {}, `This stage is not built yet (#${v.notYet}).`),
    h('p', {}, NOT_YET[v.id] ?? ''));
}

// One figure per diagram. The SVG is cleaned twice: as text and as a tree (event handlers, links,
// script, foreignObject). Interactive: filter pills, per-diagram zoom, and clickable node inspector.
export function diagramFigures(diagrams, { nodeNames = [], onInspectLogic = null } = {}) {
  if (diagrams.length === 0) return [empty('No diagram yet. slop gen writes them to out/gen/.')];
  const out = [];
  if (diagrams[0].sample) {
    out.push(h('p', { class: 'caution' }, 'These are reference diagrams of the demo. They are not made from the spec of this project: slop gen does not write diagrams yet.'));
  }

  const figures = [];
  let activeFilter = 'all';

  function applyFilter(next) {
    activeFilter = next;
    for (const { name, fig } of figures) fig.hidden = activeFilter !== 'all' && name !== activeFilter;
    if (filterBar) {
      for (const btn of filterBar.querySelectorAll('button')) {
        const on = btn.dataset.filter === activeFilter;
        btn.classList.toggle('active', on);
        btn.setAttribute('aria-pressed', String(on));
      }
    }
  }

  let filterBar = null;
  if (diagrams.length > 1) {
    filterBar = h('div', { class: 'diagram-filters', role: 'toolbar', 'aria-label': 'Filter diagrams' },
      h('button', { type: 'button', class: 'quiet active', 'data-filter': 'all', 'aria-pressed': 'true', onclick: () => applyFilter('all') }, `All (${diagrams.length})`),
      ...diagrams.map((d) => h('button', { type: 'button', class: 'quiet', 'data-filter': d.name, 'aria-pressed': 'false', onclick: () => applyFilter(d.name) }, d.name)));
    out.push(filterBar);
  }

  const knownNodes = new Set(nodeNames);

  const grid = h('div', { class: 'diagrams' }, diagrams.map((d) => {
    const graph = parseDotGraph(d.dot);
    let zoom = 100;
    const zoomLabel = h('span', { class: 'zoom-val' }, '100%');
    const canvas = h('div', { class: 'diagram-canvas' });
    const inspector = h('div', { class: 'diagram-inspector', hidden: true });
    let svgEl = null;

    const setZoom = (next) => {
      zoom = Math.max(50, Math.min(250, next));
      zoomLabel.textContent = `${zoom}%`;
      if (svgEl) svgEl.style.transform = zoom === 100 ? '' : `scale(${zoom / 100})`;
    };

    const showNode = (nodeId, clickedGroup) => {
      if (svgEl) {
        for (const g of svgEl.querySelectorAll('g.node[data-selected]')) g.removeAttribute('data-selected');
      }
      clickedGroup?.setAttribute('data-selected', 'true');
      const info = nodeInspectorData(graph, nodeId);
      if (!info) return;
      const fmtEdge = (e, dir) => h('li', {},
        h('code', {}, dir === 'in' ? `${e.from} →` : `→ ${e.to}`),
        e.label ? ` ${e.label}` : '');
      const targetNode = knownNodes.has(info.id) ? info.id : knownNodes.has(d.name) ? d.name : null;
      inspector.hidden = false;
      inspector.replaceChildren(
        h('div', { class: 'inspector-head' },
          h('strong', {}, info.label.replace(/\n/g, ' · ')),
          targetNode && onInspectLogic
            ? h('button', { type: 'button', class: 'quiet inspector-jump', onclick: () => onInspectLogic(targetNode) }, `Inspect ${targetNode} logic →`)
            : null,
          h('button', { type: 'button', class: 'quiet inspector-close', onclick: () => { clickedGroup?.removeAttribute('data-selected'); inspector.hidden = true; } }, 'Clear')),
        h('div', { class: 'inspector-cols' },
          h('div', {},
            h('span', { class: 'inspector-k' }, `Incoming (${info.incoming.length})`),
            info.incoming.length ? h('ul', {}, info.incoming.map((e) => fmtEdge(e, 'in'))) : h('p', { class: 'empty' }, 'None')),
          h('div', {},
            h('span', { class: 'inspector-k' }, `Outgoing (${info.outgoing.length})`),
            info.outgoing.length ? h('ul', {}, info.outgoing.map((e) => fmtEdge(e, 'out'))) : h('p', { class: 'empty' }, 'None'))),
      );
    };

    const head = h('div', { class: 'diagram-head' },
      h('figcaption', {}, d.sample ? `${d.name}, reference` : d.name),
      h('div', { class: 'diagram-tools' },
        h('button', { type: 'button', class: 'quiet', title: 'Zoom out', onclick: () => setZoom(zoom - 25) }, '−'),
        zoomLabel,
        h('button', { type: 'button', class: 'quiet', title: 'Zoom in', onclick: () => setZoom(zoom + 25) }, '+'),
        h('button', { type: 'button', class: 'quiet', title: 'Reset zoom', onclick: () => setZoom(100) }, 'Reset')));

    const fig = h('figure', { class: 'diagram', 'data-name': d.name }, head, canvas, inspector);
    if (!d.svg) {
      canvas.append(empty(`Graphviz could not draw ${d.name}.dot: ${(d.errors ?? []).map((e) => e.message).join('; ')}`));
    } else {
      const svg = new DOMParser().parseFromString(sanitizeSvgText(d.svg), 'image/svg+xml').documentElement;
      for (const s of svg.querySelectorAll('script, foreignObject')) s.remove();
      for (const el of [svg, ...svg.querySelectorAll('*')]) {
        for (const a of [...el.attributes]) if (unsafeAttribute(a.name)) el.removeAttributeNode(a);
      }
      // Spec ids such as "plant" must not clash with ids of the page.
      for (const el of svg.querySelectorAll('[id]')) el.id = `dg-${d.name}-${el.id}`;
      svgEl = document.importNode(svg, true);
      for (const g of svgEl.querySelectorAll('g.node')) {
        const title = g.querySelector('title')?.textContent?.trim();
        if (!title) continue;
        g.setAttribute('tabindex', '0');
        g.setAttribute('role', 'button');
        g.setAttribute('aria-label', `Inspect state ${title}`);
        g.addEventListener('click', () => showNode(title, g));
        g.addEventListener('keydown', (ev) => {
          if (ev.key === 'Enter' || ev.key === ' ') {
            ev.preventDefault();
            showNode(title, g);
          }
        });
      }
      canvas.append(svgEl);
    }
    figures.push({ name: d.name, fig });
    return fig;
  }));

  out.push(grid);
  return out;
}

const fileBox = (f, missing) => h('article', { class: 'file' },
  h('header', {}, h('code', {}, f.path), f.role === 'logic' ? h('span', { class: 'gen' }, 'generated') : null),
  f.text === null ? empty(missing) : h('pre', { tabindex: 0 }, f.text));

export function specPanel(spec) {
  if (!spec.spec) return [empty('slop.toml names no spec yet. Describe the system in the chat first.')];
  return [
    h('p', { class: 'note' }, 'The system spec and every file it imports. ', h('code', {}, 'slop check'), ` checks the invariant ${spec.invariant ?? '(not set)'} against this model.`),
    ...spec.files.map((f) => fileBox(f, 'Not found.')),
  ];
}

export function logicPanel(nodes, selected, src, onNode) {
  const select = h('select', { id: 'logic-node', onchange: (e) => onNode(e.target.value) },
    nodes.map((n) => h('option', { value: n, selected: n === selected ? true : null }, n)));
  const col = (title, files, missing) => h('div', { class: 'col' }, h('h3', {}, title), files.length ? files.map((f) => fileBox(f, missing)) : empty(missing));
  return [
    h('div', { class: 'bar' },
      h('label', {}, 'Node ', select),
      h('p', {}, 'The spec module, and the code that slop gen made from it. Nobody edits a generated file by hand.')),
    src ? h('div', { class: 'code' },
      col(src.module ? `Spec module ${src.module}` : 'Spec module', src.files.filter((f) => f.role === 'spec'), 'The system spec imports no such module.'),
      col(`Generated ${src.lang === 'rust' ? 'Rust' : 'C'}`, src.files.filter((f) => f.role === 'logic'), 'Not generated yet. Run slop gen.')) : empty('Pick a node.'),
  ];
}

/** `image(board, file)` resolves to the address of one drawing, or rejects. */
export function hardwarePanel(boards, image) {
  const out = [h('p', { class: 'note' }, 'KiCad rule checks find rule errors. They do not find a wrong circuit idea.')];
  if (boards.length === 0) {
    out.push(empty('No node has a custom board. A node gets one with a hardware line in slop.toml. The demo nodes use dev boards.'));
    return out;
  }
  for (const b of boards) {
    const figs = b.svgs.map((file) => {
      const img = h('img', { alt: `${b.node}: ${file}`, loading: 'lazy' });
      image(b, file).then((src) => (img.src = src)).catch(() => img.replaceWith(empty(`Could not load ${file}.`)));
      return h('figure', { class: 'diagram' }, img, h('figcaption', {}, file));
    });
    out.push(h('article', { class: 'board' },
      h('h3', {}, b.node),
      h('p', {}, h('code', {}, b.hardware)),
      h('p', { class: 'hash' }, 'hardware_sha256 ', b.hardware_sha256 ? h('code', {}, b.hardware_sha256) : `not known yet. slop build ${b.node} writes it to out/${b.node}/manifest.json.`),
      figs.length ? h('div', { class: 'diagrams' }, figs) : empty(`No drawing yet. slop hw check ${b.node} writes them to out/hardware/${b.node}/.`)));
  }
  return out;
}

export function buildPanel(builds) {
  if (builds.length === 0) return [empty('slop.toml names no node yet.')];
  return [
    h('p', { class: 'note' }, 'What slop build wrote to out/<node>/. The page does not compare these hashes with the spec on disk. The bench is flashed with idf.py, never from this page.'),
    h('div', { class: 'cards' }, builds.map((b) => h('article', { class: `card ${b.built ? 'ok' : ''}` },
      h('h3', {}, b.node),
      h('p', {}, `${b.target ?? 'no target'}, ${b.lang === 'rust' ? 'Rust' : 'C'} logic`),
      b.built
        ? [
          h('p', {}, b.image ? `Image ${b.image.file}, ${b.image.size} bytes` : 'The manifest names no merged image.', b.idf_version ? `, ESP-IDF ${b.idf_version}` : ''),
          h('p', { class: 'hash' }, 'spec ', h('code', {}, b.spec_sha256 ?? 'unknown')),
          h('p', { class: 'hash' }, 'logic ', h('code', {}, b.logic_sha256 ?? 'unknown')),
        ]
        : empty(`Not built yet. Run slop build ${b.node}.`)))),
  ];
}

// The proof fields are shown as the file gives them. The page adds no claim of its own.
export function proofPanel(proof) {
  const limits = h('p', { class: 'caution' }, 'A proof is about the model, not the firmware. Every proof result is beta: the Veil backend of Quint is new.');
  if (!proof) return [limits, empty('No proof yet. slop prove writes out/proof.json.')];
  const row = (k, v) => [h('dt', {}, k), h('dd', {}, h('code', {}, String(v ?? 'not given')))];
  return [
    limits,
    h('dl', { class: 'facts' },
      row('result', proof.result), row('spec', proof.spec), row('invariant', proof.invariant),
      row('scope', proof.scope), row('backend', proof.backend), row('beta', proof.beta)),
    h('p', { class: 'note' }, 'From out/proof.json, shown as the file gives it. The page does not check that the spec is the same as when the proof ran.'),
  ];
}
