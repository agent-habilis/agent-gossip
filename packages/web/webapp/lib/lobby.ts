import { endedByLeave, ToolInputError } from './agentTools/result.ts'
import type { GossipSession, Lobby } from './agentTools/session.ts'
import {
  createMesh,
  enterMesh,
  enterTopic,
  gossipOf,
  keep,
  topicId,
  type Joined,
} from './mesh.ts'
import { closeRoom, joinFailure, openMesh, openRoom } from './route.ts'

/**
 * The page takes the peer that a tool made. A person can have entered a room while it was made: then
 * the peer is left and the tool is refused, so that the page stays 1 member of 1 gossip.
 */
async function show(joined: Joined, ended: AbortSignal | undefined): Promise<GossipSession> {
  if (ended?.aborted === true) {
    await joined.leave()
    throw endedByLeave()
  }
  const taken = openMesh.value
  if (taken !== undefined) {
    await joined.leave()
    throw new ToolInputError(
      'bad_argument',
      `already in gossip ${taken} — a page is in one gossip at a time: leave first`,
    )
  }
  keep(joined)
  joined.publish()
  openRoom(joined.mesh)
  return joined.session
}

/**
 * The rooms of the page, for an agent. A peer is made first and the room is
 * opened after, so that a password goes to the client and never into the URL.
 */
export const pageLobby: Lobby = {
  mesh: () => openMesh.value,
  joinFailure,
  topicId,
  gossipOf,
  create: async (options, ended) => show(await createMesh(options), ended),
  join: async (gossip, options, ended) => show(await enterMesh(gossip, options), ended),
  topic: async (string, options, ended) => show(await enterTopic(string, options), ended),
  close: closeRoom,
}
