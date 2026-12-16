import type { GossipMessage } from './agentTools/session.ts'

export const LOG_MAX_CHARS = 8 * 1024 * 1024

// The oldest messages go first. The newest one stays even when it alone is larger.
export function appendMessages(
  kept: readonly GossipMessage[],
  fresh: readonly GossipMessage[],
): GossipMessage[] {
  const all = [...kept, ...fresh]
  let first = all.length - 1
  let chars = 0
  for (let index = all.length - 1; index >= 0; index -= 1) {
    const { from, text } = all[index]!
    chars += from.length + text.length
    if (chars > LOG_MAX_CHARS) break
    first = index
  }
  return all.slice(Math.max(first, 0))
}
