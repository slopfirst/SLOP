// Pure helpers for formatting Plannotator-style SLOP reviews into clean Markdown for any agent.

/**
 * Formats a review decision and its annotations into a concise Markdown block that can be sent
 * directly to the chat agent or copied into any external coding agent.
 */
export function formatReviewMarkdown(decision) {
  if (!decision || typeof decision !== 'object') return '';
  const verdict = decision.verdict === 'approve' ? 'APPROVED' : 'CHANGES REQUESTED';
  const lines = [`## SLOP Review: ${verdict}`];
  if (decision.title) lines.push(`- **Target:** ${decision.title}`);
  if (decision.comment) lines.push(`\n${decision.comment.trim()}`);
  const annotations = Array.isArray(decision.annotations) ? decision.annotations.filter((a) => a && a.note) : [];
  if (annotations.length > 0) {
    lines.push('\n### Annotations');
    for (const a of annotations) {
      const target = (a.target || 'general').trim();
      lines.push(`- **\`${target}\`**: ${a.note.trim()}`);
    }
  }
  return lines.join('\n');
}
