/**
 * The tools that enter and leave a room. They follow the rule of the MCP
 * server: a page is in one gossip at a time, so entering another is refused
 * until it leaves.
 */

import { endedByLeave, optionalString, requiredString, ToolInputError } from './result.ts'
import { activeLobby, activeSession, type GossipSession, type Lobby } from './session.ts'

/** What an argument of the MCP server cannot mean in a tab, with the reason the agent reads. */
const NOT_IN_A_TAB: Readonly<Record<string, string>> = {
  lookup: 'a browser tab has no mDNS, no DHT and no loopback: leave `lookup` out, or pass ["relay"]',
  relay_urls: 'a browser tab uses the default relays: leave `relay_urls` out',
  transport: 'a browser tab picks its own transports, WebRTC and the relay: leave `transport` out',
  advertise: 'a browser tab cannot advertise a gossip: it has no directory',
  directory: 'a browser tab cannot advertise a gossip: it has no directory',
}

export const NO_DIRECTORY = 'a browser tab cannot browse a directory: it has no mDNS and no DHT'

function refuseWhatATabLacks(input: Record<string, unknown>): void {
  for (const [key, reason] of Object.entries(NOT_IN_A_TAB)) {
    const value = input[key]
    if (value === undefined || value === null || value === false || value === '') continue
    if (Array.isArray(value)) {
      if (value.length === 0) continue
      if (key === 'lookup' && value.every((lookup) => lookup === 'relay')) continue
    }
    throw new ToolInputError('unsupported', reason)
  }
}

/** A password keeps its spaces: they are part of it. */
function password(input: Record<string, unknown>): string | undefined {
  const value = input['password']
  if (value === undefined || value === null) return undefined
  if (typeof value !== 'string') throw new ToolInputError('bad_argument', '"password" must be a string')
  return value
}

function lobby(): Lobby {
  const found = activeLobby()
  if (!found) throw new ToolInputError('failed', 'the page is not ready')
  return found
}

function inAnother(mesh: string): never {
  throw new ToolInputError(
    'bad_argument',
    `already in gossip ${mesh} — a page is in one gossip at a time: leave first`,
  )
}

/**
 * 1 entry or leave at a time: 2 entries at once would pass the check of an empty page together. A
 * join has no deadline, so a leave ends the entry that runs, and only another leave waits.
 */
let running: AbortController | 'leave' | undefined

function busy(): never {
  throw new ToolInputError('failed', 'a join or a leave is running: wait for that call to answer')
}

async function enter(run: (rooms: Lobby, ended: AbortSignal) => Promise<object>): Promise<object> {
  if (running !== undefined) busy()
  const entry = new AbortController()
  running = entry
  const ended = new Promise<never>((_, reject) => {
    entry.signal.addEventListener('abort', () => reject(endedByLeave()))
  })
  try {
    return await Promise.race([run(lobby(), entry.signal), ended])
  } finally {
    if (running === entry) running = undefined
  }
}

/**
 * The answer of the MCP server to a create or a join, after the member wrote what it says about
 * itself into the meta channel. A failed write is reported, not raised: the room serves without it.
 */
async function joined(session: GossipSession, model: string | undefined, status?: 'idle') {
  const entry = {
    nickname: session.nickname,
    ...(model === undefined ? {} : { model }),
    ...(status === undefined ? {} : { status }),
  }
  const merged = await session.tool('apply_meta_merge', { merge: entry })
  const info = await session.tool('gossip_info', {})
  return {
    gossip: session.mesh,
    name: session.name,
    nickname: session.nickname,
    pubkey: info['pubkey'],
    ...(merged['ok'] === true ? {} : { meta_error: merged['error'] }),
  }
}

/** The answer of a join of the room the page is already in. */
function again(
  rooms: Lobby,
  mesh: string,
  nickname: string | undefined,
  model: string | undefined,
) {
  const session = activeSession()
  // The page shows the room before its peer is up, such as after a person opened its link.
  if (session?.mesh !== mesh) {
    const reason = rooms.joinFailure(mesh)
    if (reason !== undefined) {
      throw new ToolInputError(
        'failed',
        `the join of gossip ${mesh} failed: ${reason}. Leave it with leave_gossip, then join again`,
      )
    }
    throw new ToolInputError('failed', `gossip ${mesh} is still joining: call again`)
  }
  if (nickname !== undefined && nickname !== session.nickname) {
    throw new ToolInputError(
      'bad_argument',
      `already in gossip ${mesh} as \`${session.nickname}\` — leave first to rejoin under a different nickname`,
    )
  }
  return joined(session, model)
}

export function createGossip(input: Record<string, unknown>): Promise<object> {
  refuseWhatATabLacks(input)
  const name = optionalString(input, 'name')
  const nickname = optionalString(input, 'nickname')
  const model = optionalString(input, 'model')
  const secret = password(input)
  return enter(async (rooms, ended) => {
    const mesh = rooms.mesh()
    if (mesh !== undefined) inAnother(mesh)
    const session = await rooms.create({ name, nickname, password: secret }, ended)
    return joined(session, model, 'idle')
  })
}

export function joinGossip(input: Record<string, unknown>): Promise<object> {
  const gossip = requiredString(input, 'gossip')
  const nickname = optionalString(input, 'nickname')
  const model = optionalString(input, 'model')
  const secret = password(input)
  return enter(async (rooms, ended) => {
    // A blank value counts as none, as the server reads it.
    const given = secret?.trim() ? secret : undefined
    const mesh = rooms.mesh()
    if (mesh !== undefined) {
      // An invite of the room of the page is that room.
      if (gossip !== mesh && (await rooms.gossipOf(gossip, given)) !== mesh) inAnother(mesh)
      return again(rooms, mesh, nickname, model)
    }
    const session = await rooms.join(gossip, { nickname, password: given }, ended)
    return joined(session, model, 'idle')
  })
}

export function topicGossip(input: Record<string, unknown>): Promise<object> {
  const string = requiredString(input, 'string')
  const nickname = optionalString(input, 'nickname')
  const model = optionalString(input, 'model')
  return enter(async (rooms, ended) => {
    const mesh = rooms.mesh()
    if (mesh !== undefined) {
      if (mesh !== (await rooms.topicId(string))) inAnother(mesh)
      return again(rooms, mesh, nickname, model)
    }
    const session = await rooms.topic(string, { nickname }, ended)
    return joined(session, model, 'idle')
  })
}

export async function leaveGossip(): Promise<object> {
  if (running === 'leave') busy()
  running?.abort()
  running = 'leave'
  try {
    await activeSession()?.leave()
  } finally {
    lobby().close()
    running = undefined
  }
  return {}
}
