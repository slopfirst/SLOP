// Pure Apalache/Quint ITF trace unwrapper and step-diff summarizer.
// Works generically for any Quint system while also detecting optional plant tank/cistern gauges.

/** Unwraps Apalache/Quint ITF JSON values into crisp JS values/strings for display. */
export function unwrapItfValue(v) {
  if (v === null || v === undefined || typeof v !== 'object') return v;
  if (Array.isArray(v)) return v.map(unwrapItfValue);
  if (Object.hasOwn(v, '#bigint')) {
    const n = Number(v['#bigint']);
    return Number.isSafeInteger(n) ? n : String(v['#bigint']);
  }
  if (Object.hasOwn(v, '#set')) {
    return Array.isArray(v['#set']) ? v['#set'].map(unwrapItfValue) : [];
  }
  if (Object.hasOwn(v, '#tup')) {
    return Array.isArray(v['#tup']) ? v['#tup'].map(unwrapItfValue) : [];
  }
  if (Object.hasOwn(v, '#map')) {
    return Array.isArray(v['#map'])
      ? Object.fromEntries(v['#map'].map(([k, val]) => [formatCompact(unwrapItfValue(k)), unwrapItfValue(val)]))
      : {};
  }
  // Quint sum-type variant: { tag: "On", value: { "#tup": [] } } or { tag: "NodeDown", value: { tag: "Controller", ... } }
  if (typeof v.tag === 'string' && Object.hasOwn(v, 'value') && Object.keys(v).length === 2) {
    const inner = unwrapItfValue(v.value);
    if (Array.isArray(inner) && inner.length === 0) return v.tag;
    return `${v.tag}(${formatCompact(inner)})`;
  }
  const out = {};
  for (const [k, val] of Object.entries(v)) out[k] = unwrapItfValue(val);
  return out;
}

/** Compact one-line display format for any unwrapped ITF value. */
export function formatCompact(val) {
  if (val === null || val === undefined) return String(val);
  if (typeof val === 'string' || typeof val === 'number' || typeof val === 'boolean') return String(val);
  if (Array.isArray(val)) return `[${val.map(formatCompact).join(', ')}]`;
  if (typeof val === 'object') {
    const entries = Object.entries(val).map(([k, v]) => `${k}: ${formatCompact(v)}`);
    return `{ ${entries.join(', ')} }`;
  }
  return String(val);
}

/**
 * Turns a raw ITF JSON document into a step-by-step model with changed-variable detection
 * and optional plant telemetry for visual water-level gauges.
 */
export function summarizeTrace(raw) {
  const meta = raw?.['#meta'] ?? {};
  const rawStates = Array.isArray(raw?.states) ? raw.states : [];
  const states = [];
  let prevFormatted = null;

  for (let i = 0; i < rawStates.length; i++) {
    const st = rawStates[i] ?? {};
    const action = typeof st['mbt::actionTaken'] === 'string' ? st['mbt::actionTaken'] : (i === 0 ? 'init' : 'step');
    const vars = {};
    const formatted = {};
    for (const [k, v] of Object.entries(st)) {
      if (k.startsWith('#') || k.startsWith('mbt::')) continue;
      const unwrapped = unwrapItfValue(v);
      vars[k] = unwrapped;
      formatted[k] = formatCompact(unwrapped);
    }

    const changedKeys = [];
    if (prevFormatted) {
      for (const k of Object.keys(formatted)) {
        if (formatted[k] !== prevFormatted[k]) changedKeys.push(k);
      }
    }
    prevFormatted = formatted;

    const nowMs = typeof vars.now_ms === 'number' ? vars.now_ms : null;
    const plant = vars.plant && typeof vars.plant === 'object'
      && typeof vars.plant.tank === 'number' && typeof vars.plant.cistern === 'number'
      ? {
        tank: vars.plant.tank,
        cistern: vars.plant.cistern,
        pump: Boolean(vars.relay ?? vars.plant.cmd_on ?? vars.ctrl_pump),
        mode: vars.plant.mode ?? null,
        ctrlMode: vars.ctrl?.mode ?? null,
        faults: Array.isArray(vars.faults) ? vars.faults : [],
      }
      : null;

    states.push({ index: i, action, nowMs, vars, formatted, changedKeys, plant });
  }

  return {
    source: typeof meta.source === 'string' ? meta.source : null,
    status: typeof meta.status === 'string' ? meta.status : null,
    states,
  };
}
