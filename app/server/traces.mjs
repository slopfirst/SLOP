// Read-only ITF trace API for the web app: lists `.itf.json` files under `quint/traces/` and serves
// one trace JSON safely (no path traversal, no symlinks, bounded file size).
import { lstat, readdir, readFile, realpath } from 'node:fs/promises';
import { join, relative, resolve, sep } from 'node:path';
import { safePath } from './project.mjs';

export const MAX_TRACE_BYTES = 4 * 1024 * 1024;
const TRACE_EXT = '.itf.json';

const notFound = (what) => Object.assign(new Error(`not found: ${what}`), { status: 404 });
const badReq = (msg) => Object.assign(new Error(msg), { status: 400 });

async function collectTraces(root, relDir, depth, out) {
  let dirPath;
  try {
    dirPath = await safePath(root, relDir);
  } catch {
    return;
  }
  let entries;
  try {
    entries = await readdir(dirPath, { withFileTypes: true });
  } catch {
    return;
  }
  for (const e of entries) {
    if (e.isSymbolicLink() || e.name.startsWith('.')) continue;
    const rel = `${relDir}/${e.name}`;
    if (e.isDirectory() && depth < 2) {
      await collectTraces(root, rel, depth + 1, out);
    } else if (e.isFile() && e.name.endsWith(TRACE_EXT)) {
      out.push(rel);
    }
  }
}

async function readTraceMeta(root, rel) {
  try {
    const file = await safePath(root, rel);
    const st = await lstat(file);
    if (!st.isFile() || st.size > MAX_TRACE_BYTES) return null;
    const raw = JSON.parse(await readFile(file, 'utf8'));
    const meta = raw?.['#meta'] ?? {};
    const states = Array.isArray(raw?.states) ? raw.states.length : 0;
    return {
      path: rel,
      source: typeof meta.source === 'string' ? meta.source : null,
      status: typeof meta.status === 'string' ? meta.status : null,
      steps: states,
    };
  } catch {
    return null;
  }
}

export function createTraceApi({ projects }) {
  const byId = new Map(projects.map((p) => [p.id, p]));
  const pickProject = async (url) => {
    const id = url.searchParams.get('project') || projects[0]?.id;
    const p = byId.get(id);
    if (!p) throw notFound(`project ${id}`);
    return realpath(p.dir);
  };

  return {
    async '/api/traces'(url) {
      const root = await pickProject(url);
      const found = [];
      await collectTraces(root, 'quint/traces', 0, found);
      found.sort();
      const items = [];
      for (const rel of found) {
        const meta = await readTraceMeta(root, rel);
        if (meta) items.push(meta);
      }
      return items;
    },

    async '/api/trace'(url) {
      const root = await pickProject(url);
      const rel = url.searchParams.get('path');
      if (!rel || !rel.endsWith(TRACE_EXT)) throw badReq('path must name a .itf.json file under quint/traces/');
      const norm = rel.replace(/\\/g, '/').replace(/^\/+/, '');
      if (!norm.startsWith('quint/traces/')) throw badReq('trace path must live under quint/traces/');
      const file = await safePath(root, norm);
      // Double-check resolved path stays under quint/traces/.
      const tracesRoot = resolve(root, 'quint/traces');
      if (!relative(tracesRoot, file) || relative(tracesRoot, file).startsWith('..') || !file.startsWith(tracesRoot + sep)) {
        throw badReq('trace path must live under quint/traces/');
      }
      const st = await lstat(file);
      if (!st.isFile() || st.size > MAX_TRACE_BYTES) throw notFound(norm);
      return JSON.parse(await readFile(file, 'utf8'));
    },
  };
}
