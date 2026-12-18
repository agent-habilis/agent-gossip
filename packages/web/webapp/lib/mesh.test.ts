import { beforeEach, expect, mock, test } from 'bun:test'

const started: string[] = []
const left: string[] = []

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
  leave = async () => {
    left.push(this.nickname)
  }
  free = () => {}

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

beforeEach(() => {
  started.length = 0
  left.length = 0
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

test('a second open of the same mesh joins again', async () => {
  const created = await createMesh()
  await joinMesh(created.mesh)
  await joinMesh(created.mesh)

  expect(started).toEqual(['create', 'join'])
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
