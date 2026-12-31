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
  /** The peers that gained nothing of the message before they had it all: it may have missed them. */
  readonly not_reached?: readonly string[]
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
  /** A chat line holds its body beside the events, at this place of the list. */
  body_at?: number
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
      // A peek marks nothing read. The bodies come beside the events: a large one in their JSON
      // holds the page for long.
      const [answer, members] = await Promise.all([peer.peek(after), peer.peers()]).catch(
        (reason: unknown) => {
          throw new Error(String(reason))
        },
      )
      const { events: json, bodies } = answer as { events: string; bodies: string[] }
      const events = (JSON.parse(json) as GossipEvent[]).map((event) =>
        event.body_at === undefined ? event : { ...event, body: bodies[event.body_at] ?? '' },
      )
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

  // A long read is the only one that a confirm commits: the next one reads once the node knows what
  // the last one took, so 2 at once do not give the same events. Each other read goes at once, as it
  // does over MCP. No timer, which a hidden tab would delay.
  let fetching: Promise<unknown> = Promise.resolve()
  const run = async (name: string, input: Record<string, unknown>) => {
    const reply = (await peer.tool(name, JSON.stringify(input))) as ToolReply
    const answer = JSON.parse(reply.answer) as Record<string, unknown>
    // Only an answer that the page could read commits its read. A room that was left has no cursor.
    if (reply.confirm !== undefined && !left) {
      await peer
        .command(reply.confirm)
        .catch((error: unknown) => console.warn('the read was not confirmed', error))
    }
    return answer
  }
  const fetch = (input: Record<string, unknown>) => {
    const next = fetching.then(() => run('fetch_messages', input))
    fetching = next.catch(() => {})
    return next
  }

  const session: GossipSession = {
    mesh: joined.mesh,
    name: joined.name,
    nickname: joined.nickname,
    tool: (name, input) =>
      name === 'fetch_messages' && commits(input) ? fetch(input) : run(name, input),
    leave: () => joined.leave(),
  }
  return joined
}

/** The rule of the server: a long read from the cursor of the node is committed once answered. */
export function commits(input: Record<string, unknown>): boolean {
  return input['long'] === true && input['peek'] !== true && (input['after'] ?? null) === null
}

/**
 * The peer of the room that is about to mount. The room adopts it, so a tab runs one engine for its
 * mesh; a second engine of the same mesh in one tab is a second member that nobody asked for. Only
 * the peer whose room is opened is kept, and one that was left is not kept any more.
 */
let held: Joined | undefined

/** The password of each peer that was made with one, until the peer goes. */
const passwords = new WeakMap<Joined, string>()

/**
 * The password of the last protected room that the page opened. It stays in memory, for the life of
 * the page, so that a room that comes back from the back/forward cache joins again: a password goes
 * into no URL and no storage.
 */
let remembered: { readonly mesh: string; readonly password: string } | undefined

/** For a room that is closed, by a leave or by a person: a return to it asks for the password. */
export function forgetPassword(mesh: string): void {
  if (remembered?.mesh === mesh) remembered = undefined
}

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
  const password = passwords.get(joined)
  if (password !== undefined) remembered = { mesh: joined.mesh, password }
}

function protectedBy(joined: Joined, password: string | undefined): Joined {
  if (password !== undefined) passwords.set(joined, password)
  return joined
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
  const password = remembered?.mesh === mesh ? remembered.password : undefined
  return published(wrap(await Peer.join(mesh, options.nickname, password)))
}

/**
 * Create a gossip and join it. The returned `mesh` is what goes in the URL —
 * the same URL anyone else uses to join.
 */
export async function createMesh(
  options: Member & { name?: string | undefined } = {},
): Promise<Joined> {
  const Peer = await loadWasm()
  const peer = await Peer.create(options.name, options.nickname, options.password)
  return protectedBy(wrap(peer), options.password)
}

/** Join by id or invite, ahead of the room, so that a password needs no URL. */
export async function enterMesh(gossip: string, options: Member): Promise<Joined> {
  const Peer = await loadWasm()
  const peer = await Peer.join(gossip, options.nickname, options.password)
  return protectedBy(wrap(peer), options.password)
}

export async function enterTopic(string: string, options: Member): Promise<Joined> {
  const Peer = await loadWasm()
  return wrap(await Peer.topic(string, options.nickname))
}

/** The gossip that an id or an invite names. */
export async function gossipOf(gossip: string, password: string | undefined): Promise<string> {
  const Peer = await loadWasm()
  return Peer.gossipOf(gossip, password)
}

export async function topicId(string: string): Promise<string> {
  const Peer = await loadWasm()
  return Peer.topicId(string)
}
