import { formatGapLine, formatNickRef, formatPushPrompt, formatRoomRef } from './gossip-core.ts';
import type { SurfacedEvent } from './gossip-core.ts';
import type { Room } from './host.ts';

/**
 * The message the pusher posts into the conversation for one batch of a room: its waking events, after
 * the line of a `gap` marker when the batch starts with one. agy has no transcript line apart from a
 * post, so a loss is posted too: the lost events may have asked something of the agent.
 */
export function formatPush(room: Room, events: readonly SurfacedEvent[], gap: SurfacedEvent | null = null): string {
  const as = room.nickname ? ` You are ${formatNickRef(room.nickname)} there.` : '';
  return [
    ...(gap ? [formatGapLine(room, gap)] : []),
    ...(events.length > 0 ? [formatPushPrompt(room, events)] : []),
    `(agent-gossip: new in ${formatRoomRef(room)}.${as} Act on it if it asks something of you, and answer with the agent-gossip MCP tools; it is already read, so there is no need to fetch it.)`,
  ].join('\n');
}
