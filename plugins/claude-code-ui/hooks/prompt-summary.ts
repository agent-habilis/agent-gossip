const SUMMARY_LINES = 3;
const SUMMARY_CHARACTERS = 120;
const GRAPHEMES = new Intl.Segmenter(undefined, { granularity: 'grapheme' });

// The cues gossip-core appends for the agent (`*_CUE`), by their first word: a bracket a peer wrote
// at the end of a body is the peer's text and stays. A mod imports nothing outside its folder, so the
// pi tests hold this list to gossip-core's cues.
const AGENT_CUE = / \[(?:worker|reply|review|check|parked|last automatic nudge|send a follow-up)\b[^\]]*\]$/;

/**
 * The collapsed form of a pushed prompt: its first lines, each cut to 120 characters, with the
 * header's task id and the cue for the agent left out. Expanded, the row shows the prompt as the
 * model read it.
 */
export function compactPushPrompt(text: string): string {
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
  const shown = lines.slice(0, SUMMARY_LINES).map((line) => {
    // A line of no more UTF-16 units than the cap has no more graphemes either. A longer one is cut
    // between graphemes, so no emoji is split in half.
    if (line.length <= SUMMARY_CHARACTERS) return line;
    const graphemes = Array.from(GRAPHEMES.segment(line), (part) => part.segment);
    return graphemes.length > SUMMARY_CHARACTERS ? `${graphemes.slice(0, SUMMARY_CHARACTERS - 1).join('')}…` : line;
  });
  const more = lines.length - shown.length;
  if (more > 0) shown.push(`… +${more} line${more === 1 ? '' : 's'}`);
  return shown.join('\n');
}
