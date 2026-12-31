/**
 * The one gossip this tab is in, as the tools see it, and the way into and out of one.
 *
 * The room publishes itself here when it joins and withdraws on unmount, so a
 * tool never holds a client that outlived its component. Everything is reached
 * through this seam rather than through imports, which lets the tools be tested
 * without the wasm client.
 */

export interface RosterPeer {
  nickname: string
}

export interface GossipMessage {
  seq: number
  from: string
  text: string
  /**
   * A broadcast reaches the whole mesh. `system` is the client reporting about
   * itself — a send that failed — and is never mesh traffic.
   *
   * No `msg`: the page does not show directed messages yet. Declaring a variant
   * no producer can emit only invites handling for a case that cannot arrive.
   */
  kind: 'broadcast' | 'system'
}

/** What a joined room offers an agent. Implemented by the wasm client. */
export interface GossipSession {
  readonly mesh: string
  readonly name: string
  readonly nickname: string
  /** Runs 1 tool of the MCP server on this member, and gives its answer. */
  tool(name: string, input: Record<string, unknown>): Promise<Record<string, unknown>>
  leave(): Promise<void>
}

export interface Member {
  nickname?: string | undefined
  password?: string | undefined
}

/** How the page enters and leaves a room. Implemented by the app. */
export interface Lobby {
  /** The room of the page, joined or still joining. */
  mesh(): string | undefined
  /** Why the room of the page has no peer, when its join failed. */
  joinFailure(mesh: string): string | undefined
  topicId(string: string): Promise<string>
  gossipOf(gossip: string, password: string | undefined): Promise<string>
  /** An entry that `ended` aborts takes no room: the peer that it makes is left. */
  create(
    options: Member & { name?: string | undefined },
    ended?: AbortSignal,
  ): Promise<GossipSession>
  join(gossip: string, options: Member, ended?: AbortSignal): Promise<GossipSession>
  topic(string: string, options: Member, ended?: AbortSignal): Promise<GossipSession>
  /** Shows the front door. */
  close(): void
}

let current: GossipSession | undefined
let lobby: Lobby | undefined

export function publishSession(session: GossipSession): () => void {
  current = session
  return () => {
    // Only withdraw if it is still ours: a keyed remount mounts the next room
    // before unmounting the last, so an unconditional clear would erase the
    // session that just arrived.
    if (current === session) current = undefined
  }
}

export function activeSession(): GossipSession | undefined {
  return current
}

export function publishLobby(next: Lobby): void {
  lobby = next
}

export function activeLobby(): Lobby | undefined {
  return lobby
}

/** Test seam. Never called by the app. */
export function resetSession(): void {
  current = undefined
  lobby = undefined
}
