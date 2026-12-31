import type { Lobby } from './agentTools/session.ts'
import { createMesh, enterMesh, enterTopic, topicId } from './mesh.ts'
import { closeRoom, openMesh, openRoom } from './route.ts'

/**
 * The rooms of the page, for an agent. A peer is made first and the room is
 * opened after, so that a password goes to the client and never into the URL.
 */
export const pageLobby: Lobby = {
  mesh: () => openMesh.value,
  topicId,
  create: async (options) => {
    const joined = await createMesh(options)
    openRoom(joined.mesh)
    return joined.session
  },
  join: async (gossip, options) => {
    const joined = await enterMesh(gossip, options)
    openRoom(joined.mesh)
    return joined.session
  },
  topic: async (string, options) => {
    const joined = await enterTopic(string, options)
    openRoom(joined.mesh)
    return joined.session
  },
  close: closeRoom,
}
