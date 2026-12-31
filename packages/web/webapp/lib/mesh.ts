/**
 * The seam between the UI and the gossip client.
 *
 * Everything above this file is written against `Joined`, so the room does not
 * change shape as the client grows.
 */
import {
  publishSession,
  type GossipMessage,
  type GossipSession,
  type Member,
  type RosterPeer,
} from './agentTools/session.ts'
import { loadWasm, type GossipPeer } from '../wasm/index.ts'

/** What `GossipPeer.tool` gives. */
interface ToolReply {
  readonly answer: string
  readonly confirm?: string
}

export interface Joined extends Pick<GossipSession, 'mesh' | 'name' | 'nickname'> {
  /** What the agent tools act on. */
  readonly session: GossipSession
  /** The raw JSON the client hands back, so a caller can skip an unchanged parse. */
  rosterJson(): string
  peers(): readonly RosterPeer[]
  /** Reads past `after` and consumes nothing. It also brings the roster up to date. */
  read(after: number): Promise<Read>
  /** Resolves when the message is accepted, and rejects with the reason it was not. */
  broadcast(text: string): Promise<Sent>
  /** Withdraws the WebMCP session and frees the wasm peer. */
  leave(): Promise<void>
  /**
   * Says goodbye in the stack of a `pagehide` handler, which cannot await.
   * It ends this peer: open a new one when the page comes back from the cache.
   */
  goodbye(): void
  /** Gives the WebMCP session to this peer again, after another peer took it. */
  publish(): void
}

export interface Sent {
  readonly id: string
  /** The gossip has no peer yet: the message goes out when one joins. */
  readonly waits_for_peer?: boolean
}

export interface Read {
  readonly messages: readonly GossipMessage[]
  /** The `after` of the next read. It counts the events that are no message of the room too. */
  readonly cursor: number
}

/** A line of the daemon's event stream, as far as the room reads it. */
interface GossipEvent {
  /** Absent on the marker of lost events. */
  seq?: number
  event: string
  type?: string
  author?: string
  body?: string
}

/** The room shows broadcasts only. */
function toRead(events: readonly GossipEvent[], after: number): Read {
  const messages: GossipMessage[] = []
  let cursor = after
  for (const { seq, event, type, author, body } of events) {
    if (seq === undefined) continue
    cursor = Math.max(cursor, seq)
    if (event !== 'message' || type !== 'broadcast') continue
    messages.push({ seq, from: author ?? '', kind: 'broadcast', text: body ?? '' })
  }
  return { messages, cursor }
}

export interface JoinOptions {
  nickname?: string | undefined
}

/**
 * Publishes to the WebMCP tools, so an agent driving this tab acts on the same membership the person
 * is looking at. A peer that no room took yet is not that membership.
 */
function published(joined: Joined): Joined {
  joined.publish()
  return joined
}

function wrap(peer: GossipPeer): Joined {
  // Held so `leave` can withdraw the session and free the wasm peer. Without
  // this the module-level `current` in session.ts pins the peer in linear memory
  // for the tab's whole life, with the agent tools still aimed at a mesh the tab
  // already left.
  let withdraw: (() => void) | undefined
  let roster = '[]'
  let left: Promise<void> | undefined

  const joined: Joined = {
    mesh: peer.meshId,
    name: peer.name,
    nickname: peer.nickname,
    get session() {
      return session
    },
    rosterJson: () => roster,
    peers: () => JSON.parse(roster) as RosterPeer[],
    read: async (after) => {
      const poll = { command: 'poll', mesh: peer.meshId, after, peek: true }
      const [answer, members] = await Promise.all([
        peer.command(JSON.stringify(poll)),
        peer.peers(),
      ])
      const events = JSON.parse(answer as string) as GossipEvent[] | { error?: string }
      if (!Array.isArray(events)) throw new Error(events.error ?? 'could not read messages')
      roster = JSON.stringify(members)
      return toRead(events, after)
    },
    broadcast: async (text) => (await peer.broadcast(text)) as Sent,
    // Once: an agent leaves, and the room that closes after it leaves again.
    leave: () => {
      if (held === joined) held = undefined
      withdraw?.()
      left ??= peer.leave().finally(() => peer.free())
      return left
    },
    goodbye: () => {
      withdraw?.()
      peer.goodbye()
    },
    publish: () => {
      withdraw = publishSession(session)
    },
  }

  // The read before is committed before the next one, as the server waits for its pulls.
  let confirming = Promise.resolve()
  const commit = (line: string) => {
    confirming = new Promise((resolve) => setTimeout(resolve))
      // A room that was left has no cursor to move.
      .then(async () => void (left ?? (await peer.command(line))))
      .catch((error: unknown) => console.warn('the read was not confirmed', error))
  }

  const session: GossipSession = {
    mesh: joined.mesh,
    name: joined.name,
    nickname: joined.nickname,
    tool: async (name, input) => {
      if (name === 'fetch_messages') await confirming
      const reply = (await peer.tool(name, JSON.stringify(input))) as ToolReply
      const answer = JSON.parse(reply.answer) as Record<string, unknown>
      // Only an answer that the agent can get commits its read.
      if (reply.confirm !== undefined) commit(reply.confirm)
      return answer
    },
    leave: () => joined.leave(),
  }
  return joined
}

/**
 * The peer of the room that is about to mount. The room adopts it, so a tab runs one engine for its
 * mesh; a second engine of the same mesh in one tab is a second member that nobody asked for. Only
 * the peer whose room is opened is kept, and one that was left is not kept any more.
 */
let held: Joined | undefined

/** A kept peer that nobody adopted. A refused leave is worth a line, not a crash. */
function leaveKept(peer: Joined | undefined): void {
  void peer?.leave().catch((error: unknown) => {
    console.warn('could not leave the kept peer', error)
  })
}

/**
 * Keeps the peer for its room: call it when that room is opened, not before. A peer that was made
 * for a room that the page then refused is left, and never adopted.
 */
export function keep(joined: Joined): void {
  if (held !== joined) leaveKept(held)
  held = joined
}

/**
 * Resolves once this peer is actually on the mesh — not once the assets
 * finished loading. The room holds its splash on this promise, so resolving
 * early would paint a composer that silently drops what is typed into it.
 */
export async function joinMesh(mesh: string, options: JoinOptions = {}): Promise<Joined> {
  if (!mesh) throw new Error('no gossip id in the url')
  const adopted = held
  held = undefined
  if (adopted?.mesh === mesh) return published(adopted)
  leaveKept(adopted)
  const Peer = await loadWasm()
  return published(wrap(await Peer.join(mesh, options.nickname, undefined)))
}

/**
 * Create a gossip and join it. The returned `mesh` is what goes in the URL —
 * the same URL anyone else uses to join.
 */
export async function createMesh(
  options: Member & { name?: string | undefined } = {},
): Promise<Joined> {
  const Peer = await loadWasm()
  return wrap(await Peer.create(options.name, options.nickname, options.password))
}

/** Join by id or invite, ahead of the room, so that a password needs no URL. */
export async function enterMesh(gossip: string, options: Member): Promise<Joined> {
  const Peer = await loadWasm()
  return wrap(await Peer.join(gossip, options.nickname, options.password))
}

export async function enterTopic(string: string, options: Member): Promise<Joined> {
  const Peer = await loadWasm()
  return wrap(await Peer.topic(string, options.nickname))
}

export async function topicId(string: string): Promise<string> {
  const Peer = await loadWasm()
  return Peer.topicId(string)
}
