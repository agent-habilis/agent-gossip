import { beforeEach, expect, mock, test } from 'bun:test'

const started: string[] = []
const left: string[] = []
const said: string[] = []
const freed: string[] = []

class FakePeer {
  readonly meshId: string
  readonly name = 'name'
  readonly nickname: string
  readonly peers = '[]'
  constructor(meshId: string, nickname: string) {
    this.meshId = meshId
    this.nickname = nickname
  }
  messages = () => '[]'
  broadcast = async () => {}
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

  static create = async (nickname?: string) => {
    started.push('create')
    return new FakePeer('mesh-a', nickname ?? 'created')
  }
  static join = async (mesh: string, nickname?: string) => {
    started.push('join')
    return new FakePeer(mesh, nickname ?? 'joined')
  }
}

mock.module('../wasm/index.ts', () => ({ loadWasm: async () => FakePeer }))

const { createMesh, joinMesh } = await import('./mesh.ts')
const { activeSession } = await import('./agentTools/session.ts')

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
  const created = await createMesh()
  const room = await joinMesh(created.mesh)

  expect(started).toEqual(['create'])
  expect(room).toBe(created)
})

test('opening another mesh leaves the created peer it does not need', async () => {
  await createMesh()
  await joinMesh('mesh-b')

  expect(started).toEqual(['create', 'join'])
  expect(left).toEqual(['created'])
})

test('a room that is closed and opened again joins again, with one peer alive', async () => {
  const created = await createMesh()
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
    await createMesh()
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
  const created = await createMesh()
  const room = await joinMesh(created.mesh)
  await room.leave()

  expect(left).toEqual(['created'])
})

test('a second create leaves the peer of the first', async () => {
  await createMesh({ nickname: 'first' })
  await createMesh({ nickname: 'second' })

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
