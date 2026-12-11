// The text the pusher posts into the conversation: the lines every harness plugin pushes, then what
// agy needs on top, since the post arrives as a plain message.

import { formatNickRef, formatPushPrompt, formatRoomRef } from './gossip-core.ts';
import type { SurfacedEvent } from './gossip-core.ts';
import type { Room } from './host.ts';

/** The message the pusher posts into the conversation for one batch of waking events of a room. */
export function formatPush(room: Room, events: readonly SurfacedEvent[]): string {
  const as = room.nickname ? ` You are ${formatNickRef(room.nickname)} there.` : '';
  return [
    formatPushPrompt(room, events),
    `(agent-gossip: new in ${formatRoomRef(room)}.${as} Act on it if it asks something of you, and answer with the agent-gossip MCP tools; it is already read, so there is no need to fetch it.)`,
  ].join('\n');
}
