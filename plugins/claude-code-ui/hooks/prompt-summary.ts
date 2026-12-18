// The cues gossip-core appends for the agent (`*_CUE`), by their first word: a bracket a peer wrote
// at the end of a body is the peer's text and stays. A mod imports nothing outside its folder, so the
// pi tests hold this list to gossip-core's cues.
const AGENT_CUE = / \[(?:worker|reply|review|check|parked|last automatic nudge|send a follow-up)\b[^\]]*\]$/;

/** The collapsed form of a pushed prompt: the row it opens with, and how many rows it hides. */
export interface PushSummary {
  /** The first line, cut by the harness at the edge of its row. */
  first: string;
  hidden: number;
}

/**
 * The collapsed form of a pushed prompt, with the header's task id and the cue for the agent left
 * out. Expanded, the row shows the prompt as the model read it.
 */
export function compactPushPrompt(text: string): PushSummary {
  const lines = text
    .split('\n')
    .map((line) =>
      line
        .replace(/ \(task_id=[^)]*\)/, '')
        .replace(AGENT_CUE, '')
        .replace(/\s+/g, ' ')
        .trim(),
    )
    .filter(Boolean);
  return { first: lines[0] ?? '', hidden: Math.max(0, lines.length - 1) };
}

/** The second row of a collapsed prompt: what it hides, then `expand`, the harness's key hint. */
export function expandHint({ hidden }: PushSummary, expand: string): string {
  return hidden > 0 ? `… +${hidden} line${hidden === 1 ? '' : 's'} ${expand}` : expand;
}
