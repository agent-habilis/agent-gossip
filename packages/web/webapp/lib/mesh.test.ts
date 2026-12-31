import { beforeEach, expect, mock, test } from 'bun:test'

const started: string[] = []
const left: string[] = []
const said: string[] = []
const freed: string[] = []

class FakePeer {
  readonly meshId: string
  readonly name = 'name'
  readonly nickname: string
  constructor(meshId: string, nickname: string) {
    this.meshId = meshId
    this.nickname = nickname
  }
  static events: unknown = []
  static commands: string[] = []
  peers = async () => [{ nickname: 'other' }]
  command = async (line: string) => {
    FakePeer.commands.push(line)
    return JSON.stringify(FakePeer.events)
  }
  static bodies: string[] = []
  static peeked: (number | undefined)[] = []
  /** The read of the page: the events as JSON, the chat bodies beside them. */
  peek = async (after?: number) => {
    FakePeer.peeked.push(after)
    const events = FakePeer.events
    if (!Array.isArray(events)) throw (events as { error: string }).error
    return { events: JSON.stringify(events), bodies: FakePeer.bodies }
  }
  static tools: string[][] = []
  static reply: { answer: string; confirm?: string } = { answer: '{"ok":true,"id":"sent-id"}' }
  /** What a long read waits for. */
  static parked: Promise<void> | undefined
  tool = async (name: string, args: string) => {
    FakePeer.tools.push([name, args])
    if (args.includes('"long":true')) await FakePeer.parked
    return FakePeer.reply
  }
  static passwords: (string | undefined)[] = []
  static refuseLeave = false
  leave = async () => {
    if (FakePeer.refuseLeave) throw new Error('relay closed')
    left.push(this.nickname)
  }
  goodbye = () => {
    said.push(this.nickname)
  }
  free = () => {
    freed.push(this.nickname)
  }

  static create = async (_name?: string, nickname?: string) => {
    started.push('create')
    return new FakePeer('mesh-a', nickname ?? 'created')
  }
  static gossipOf = (gossip: string) => gossip
  static join = async (mesh: string, nickname?: string, password?: string) => {
    started.push('join')
    FakePeer.passwords.push(password)
    return new FakePeer(mesh, nickname ?? 'joined')
  }
}

mock.module('../wasm/index.ts', () => ({ loadWasm: async () => FakePeer }))

const { createMesh, enterMesh, forgetPassword, joinMesh, keep } = await import('./mesh.ts')
const { closeRoom, meshUrl, openRoom } = await import('./route.ts')
const { pageLobby } = await import('./lobby.ts')
const { activeSession } = await import('./agentTools/session.ts')

/** A create whose room is opened, as the front door makes one. */
async function createKept(options: { nickname?: string } = {}) {
  const joined = await createMesh(options)
  keep(joined)
  return joined
}

beforeEach(async () => {
  // The kept peer is module state: a join to a throwaway id drains it, so no
  // test depends on the one that ran before it.
  await joinMesh('drain')
  started.length = 0
  left.length = 0
  said.length = 0
  freed.length = 0
})

test('the room of a created mesh adopts the peer that create made', async () => {
  const created = await createKept()
  const room = await joinMesh(created.mesh)

  expect(started).toEqual(['create'])
  expect(room).toBe(created)
})

test('opening another mesh leaves the created peer it does not need', async () => {
  await createKept()
  await joinMesh('mesh-b')

  expect(started).toEqual(['create', 'join'])
  expect(left).toEqual(['created'])
})

test('a room that is closed and opened again joins again, with one peer alive', async () => {
  const created = await createKept()
  const first = await joinMesh(created.mesh)
  // The room leaves its peer when it unmounts (pages/room/index.tsx, `_leave`).
  await first.leave()
  await joinMesh(created.mesh)

  expect(started).toEqual(['create', 'join'])
  expect(left).toEqual(['created'])
})

test('a refused leave of the kept peer is reported, not thrown', async () => {
  const warn = mock(() => {})
  const original = console.warn
  console.warn = warn
  try {
    await createKept()
    FakePeer.refuseLeave = true
    await joinMesh('mesh-d')
    await Promise.resolve()
  } finally {
    FakePeer.refuseLeave = false
    console.warn = original
  }

  expect(warn).toHaveBeenCalledTimes(1)
})

test('a room opened by its url with no created peer joins once', async () => {
  const room = await joinMesh('mesh-c', { nickname: 'reader' })

  expect(started).toEqual(['join'])
  expect(room.nickname).toBe('reader')
})

test('leaving the room leaves the adopted peer', async () => {
  const created = await createKept()
  const room = await joinMesh(created.mesh)
  await room.leave()

  expect(left).toEqual(['created'])
})

test('a second create leaves the peer of the first', async () => {
  await createKept({ nickname: 'first' })
  await createKept({ nickname: 'second' })

  expect(left).toEqual(['first'])
})

test('a goodbye reaches the peer in the same stack, with no await', async () => {
  const room = await joinMesh('mesh-g', { nickname: 'leaver' })
  room.goodbye()

  // `pagehide` gives a handler no time for a promise: the call must have run
  // by the time it returns.
  expect(said).toEqual(['leaver'])
})

test('a refused leave still frees the peer, and the caller gets the error', async () => {
  const room = await joinMesh('mesh-f', { nickname: 'stuck' })
  FakePeer.refuseLeave = true
  try {
    await expect(room.leave()).rejects.toThrow('relay closed')
  } finally {
    FakePeer.refuseLeave = false
  }

  expect(freed).toEqual(['stuck'])
})

test('a peer that said goodbye is still freed by leave', async () => {
  const room = await joinMesh('mesh-h', { nickname: 'gone' })
  room.goodbye()
  await room.leave()

  expect(freed).toEqual(['gone'])
})

test('a goodbye withdraws the session of the agent tools', async () => {
  const room = await joinMesh('mesh-i')
  expect(activeSession()?.mesh).toBe('mesh-i')

  room.goodbye()

  expect(activeSession()).toBeUndefined()
})

test('a peer can take the session of the agent tools back', async () => {
  const first = await joinMesh('mesh-j')
  const second = await joinMesh('mesh-k')
  await second.leave()
  first.publish()

  expect(activeSession()?.mesh).toBe('mesh-j')
})

test('a read peeks, and counts the events that are no message of the room', async () => {
  FakePeer.events = [
    { event: 'gap', missed_before: 3 },
    { seq: 4, event: 'message', type: 'broadcast', author: 'ann', body_at: 0 },
    { seq: 5, event: 'message', type: 'msg', author: 'ann', body: 'psst' },
    { seq: 6, event: 'message', type: 'presence', author: 'bob' },
  ]
  FakePeer.bodies = ['hi']
  const room = await joinMesh('mesh-l')
  FakePeer.peeked.length = 0

  const read = await room.read(2)

  expect(FakePeer.peeked).toEqual([2])
  expect(read).toEqual({
    messages: [{ seq: 4, from: 'ann', kind: 'broadcast', text: 'hi' }],
    cursor: 6,
  })
  expect(room.peers()).toEqual([{ nickname: 'other' }])
})

test('a read that the client refuses is an error with its reason', async () => {
  FakePeer.events = { ok: false, error: 'this client has left the gossip' }
  const room = await joinMesh('mesh-m')

  await expect(room.read(0)).rejects.toThrow('left the gossip')
  FakePeer.events = []
})

test('a tool of the agent goes to the client as its name and its arguments', async () => {
  await joinMesh('mesh-n')
  FakePeer.tools.length = 0

  const answer = await activeSession()?.tool('send_msg', { to: 'ann', text: 'hi' })

  expect(FakePeer.tools).toEqual([['send_msg', '{"to":"ann","text":"hi"}']])
  expect(answer).toEqual({ ok: true, id: 'sent-id' })
})

test('a second leave of a room leaves its peer once', async () => {
  const room = await joinMesh('mesh-o', { nickname: 'twice' })

  await Promise.all([room.leave(), room.leave()])

  expect(left).toEqual(['twice'])
  expect(freed).toEqual(['twice'])
})

test('the room adopts a peer that joined with a password, which its url does not hold', async () => {
  const entered = await enterMesh('mesh-p', { nickname: 'pw', password: ' hunter2 ' })
  keep(entered)
  const room = await joinMesh(entered.mesh)

  expect(room).toBe(entered)
  expect(FakePeer.passwords.at(-1)).toBe(' hunter2 ')
  expect(started).toEqual(['join'])
  expect(meshUrl(room.mesh)).not.toContain('hunter2')
})

test('a read is committed before its answer goes out, with no timer', async () => {
  const room = await joinMesh('mesh-q')
  FakePeer.commands.length = 0
  FakePeer.reply = { answer: '{"ok":true}', confirm: 'ack-line' }
  const timer = globalThis.setTimeout
  globalThis.setTimeout = (() => 0) as unknown as typeof setTimeout
  try {
    await room.session.tool('fetch_messages', { long: true })

    expect(FakePeer.commands).toEqual(['ack-line'])
  } finally {
    globalThis.setTimeout = timer
    FakePeer.reply = { answer: '{"ok":true,"id":"sent-id"}' }
  }
})

test('2 fetches at once do not read the same events', async () => {
  const room = await joinMesh('mesh-u')
  FakePeer.commands.length = 0
  FakePeer.tools.length = 0
  FakePeer.reply = { answer: '{"ok":true}', confirm: 'ack-line' }
  try {
    const first = room.session.tool('fetch_messages', { long: true })
    const second = room.session.tool('fetch_messages', { long: true })
    await Promise.resolve()

    expect(FakePeer.tools).toHaveLength(1)
    await Promise.all([first, second])
    expect(FakePeer.commands).toEqual(['ack-line', 'ack-line'])
  } finally {
    FakePeer.reply = { answer: '{"ok":true,"id":"sent-id"}' }
  }
})

test('an answer that no agent can get commits nothing', async () => {
  const room = await joinMesh('mesh-r')
  FakePeer.commands.length = 0
  FakePeer.reply = { answer: 'not JSON', confirm: 'ack-line' }
  try {
    await expect(room.session.tool('fetch_messages', {})).rejects.toThrow()
    await new Promise((resolve) => setTimeout(resolve, 5))

    expect(FakePeer.commands).toEqual([])
  } finally {
    FakePeer.reply = { answer: '{"ok":true,"id":"sent-id"}' }
  }
})

test('a peer that the page refused is not the one its room adopts later', async () => {
  // A person opens the mesh while the peer of the agent is made.
  openRoom('mesh-x')
  await expect(pageLobby.join('mesh-x', {})).rejects.toThrow('already in gossip')
  closeRoom()
  started.length = 0

  await joinMesh('mesh-x')

  expect(started).toEqual(['join'])
})

test('the peer of an entry that a leave ended takes no room', async () => {
  const end = new AbortController()
  end.abort()
  left.length = 0

  await expect(pageLobby.join('mesh-w', {}, end.signal)).rejects.toThrow('leave_gossip')

  expect(left).toHaveLength(1)
})

test('a peer that was left is not adopted', async () => {
  const session = await pageLobby.join('mesh-y', {})
  await session.leave()
  started.length = 0

  await joinMesh('mesh-y')
  closeRoom()

  expect(started).toEqual(['join'])
})

test('a later entry does not leave the peer that a tool just answered for', async () => {
  await pageLobby.join('mesh-z', { nickname: 'agent' })
  // The "create" of a person finishes before the room of the agent mounted, and is refused.
  await createMesh({ nickname: 'person' })
  started.length = 0

  const room = await joinMesh('mesh-z')
  closeRoom()

  expect(left).toEqual([])
  expect(started).toEqual([])
  expect(room.nickname).toBe('agent')
})

test('a room with a password joins again with it, and no other room gets it', async () => {
  await pageLobby.join('mesh-s', { password: 'hunter2' })
  const first = await joinMesh('mesh-s')
  closeRoom()
  // As the page does when it comes back from the back/forward cache.
  await first.leave()
  FakePeer.passwords.length = 0

  await joinMesh('mesh-s')
  await joinMesh('mesh-t')

  expect(FakePeer.passwords).toEqual(['hunter2', undefined])
})

test('a read that no confirm commits does not wait for a parked long one', async () => {
  const room = await joinMesh('mesh-v')
  const parked = Promise.withResolvers<void>()
  FakePeer.parked = parked.promise
  FakePeer.tools.length = 0
  const long = room.session.tool('fetch_messages', { long: true })
  try {
    await room.session.tool('fetch_messages', {})
    await room.session.tool('fetch_messages', { after: 1 })
  } finally {
    parked.resolve()
    FakePeer.parked = undefined
    await long
  }

  expect(FakePeer.tools).toHaveLength(3)
})

test('the password of a room that is closed is forgotten', async () => {
  await pageLobby.join('mesh-w', { password: 'hunter2' })
  await (await joinMesh('mesh-w')).leave()
  closeRoom()
  forgetPassword('mesh-w')
  FakePeer.passwords.length = 0

  await joinMesh('mesh-w')

  expect(FakePeer.passwords).toEqual([undefined])
})

test('the page commits the reads that the server commits', async () => {
  const { commits } = await import('./mesh.ts')
  const { default: cases } = await import('./committing_reads.json')
  expect(cases.map(({ input }) => commits(input))).toEqual(cases.map((one) => one.commits))
})
