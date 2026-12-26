// Pure helpers for the Remote MCP connection drawer, live activity feed, and interactive DOT
// graph inspector. No DOM access so everything is unit-tested in Node.

const UNESCAPE = /\\([nlr"\\])/g;

function unquote(raw) {
  const s = String(raw ?? '').trim();
  if (s.length >= 2 && s.startsWith('"') && s.endsWith('"')) {
    return s.slice(1, -1).replace(UNESCAPE, (_, c) => (c === 'n' || c === 'l' || c === 'r' ? '\n' : c));
  }
  return s;
}

function readAttr(attrs, name) {
  if (!attrs) return null;
  const re = new RegExp(`(?:^|[,;\\s])${name}\\s*=\\s*("(?:\\\\.|[^"\\\\])*"|[^,\\]\\s]+)`, 'i');
  const m = re.exec(attrs);
  return m ? unquote(m[1]) : null;
}

/** Builds the `/mcp` endpoint URL for the given origin and optional project id. */
export function mcpEndpointUrl(origin, projectId = null) {
  const base = String(origin ?? '').replace(/\/+$/, '');
  const qs = projectId && projectId !== '.' ? `?project=${encodeURIComponent(projectId)}` : '';
  return `${base}/mcp${qs}`;
}

/** Copyable Claude Code CLI command to connect to this server's remote MCP endpoint. */
export function formatClaudeMcpCommand(origin, projectId = null) {
  const url = mcpEndpointUrl(origin, projectId);
  return `claude mcp add --transport http slop "${url}" --header "Authorization: Bearer <SLOP_TOKEN>"`;
}

/** Copyable JSON config snippet for MCP clients that accept Streamable HTTP JSON configuration. */
export function formatMcpJsonConfig(origin, projectId = null) {
  const url = mcpEndpointUrl(origin, projectId);
  return JSON.stringify(
    {
      mcpServers: {
        slop: {
          type: 'http',
          url,
          headers: {
            Authorization: 'Bearer <SLOP_TOKEN>',
          },
        },
      },
    },
    null,
    2,
  );
}

/**
 * Lightweight Graphviz DOT parser for SLOP's generated state and system diagrams.
 * Extracts node labels and directed edges so clicking a node in the SVG shows its transitions.
 */
export function parseDotGraph(dot) {
  const nodes = new Map();
  const edges = [];
  if (typeof dot !== 'string' || !dot.trim()) return { nodes, edges };

  // Strip C/C++ style comments.
  const clean = dot.replace(/\/\*[\s\S]*?\*\//g, '').replace(/\/\/[^\n]*/g, '');
  const RESERVED = new Set(['digraph', 'graph', 'subgraph', 'node', 'edge', 'strict', 'rankdir', 'label', 'fontname', 'fontsize', 'shape', 'style', 'color']);

  const edgeRe = /("(?:\\.|[^"\\])*"|[A-Za-z_][A-Za-z0-9_]*)\s*->\s*("(?:\\.|[^"\\])*"|[A-Za-z_][A-Za-z0-9_]*)(?:\s*\[([^\]]*)\])?/g;
  let m;
  while ((m = edgeRe.exec(clean)) !== null) {
    const from = unquote(m[1]);
    const to = unquote(m[2]);
    const label = readAttr(m[3], 'label') ?? '';
    edges.push({ from, to, label });
    if (!nodes.has(from)) nodes.set(from, from);
    if (!nodes.has(to)) nodes.set(to, to);
  }

  // Node declarations with attributes: `NodeId [label="..."]` (excluding edges and graph/node/edge defaults).
  const nodeRe = /(?:^|[;\n{])\s*("(?:\\.|[^"\\])*"|[A-Za-z_][A-Za-z0-9_]*)\s*\[([^\]]*)\]/g;
  while ((m = nodeRe.exec(clean)) !== null) {
    const id = unquote(m[1]);
    if (RESERVED.has(id.toLowerCase())) continue;
    const label = readAttr(m[2], 'label') ?? id;
    nodes.set(id, label);
  }

  return { nodes, edges };
}

/** Returns incoming/outgoing transitions and display label for a clicked node id. */
export function nodeInspectorData(graph, nodeId) {
  if (!graph || !nodeId) return null;
  const label = graph.nodes.get(nodeId) ?? nodeId;
  const incoming = graph.edges.filter((e) => e.to === nodeId);
  const outgoing = graph.edges.filter((e) => e.from === nodeId);
  return { id: nodeId, label, incoming, outgoing };
}

/** Formats a duration in ms for the live MCP activity feed. */
export function formatDuration(ms) {
  if (!Number.isFinite(ms) || ms < 0) return '';
  if (ms < 1000) return `${Math.round(ms)} ms`;
  return `${(ms / 1000).toFixed(1)} s`;
}
