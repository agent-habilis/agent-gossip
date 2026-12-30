import { expect, test } from 'bun:test'

import type { GossipMessage } from './agentTools/session.ts'
import type { Joined } from './mesh.ts'
import { roomPeer, type RoomPeerEvents } from './roomPeer.ts'

/** A peer that counts `seq` from 1, as each new engine does. */
function fakePeer(texts: readonly string[] = []) {
  const calls: string[] = []
  const inbox: GossipMessage[] = texts.map((text, index) => ({
    seq: index + 1,
    from: 'peer',
    kind: 'broadcast',
    text,
  }))
  const peer: Joined = {
    mesh: 'mesh',
    name: 'name',
    nickname: 'me',
    path: 'webrtc',
    rosterJson: () => '[]',
    peers: () => [],
    messages: (after) => inbox.filter((message) => message.seq > after),
    broadcast: async () => {},
    leave: async () => {
      calls.push('leave')
    },
    goodbye: () => {
      calls.push('goodbye')
    },
  }
  return { peer, calls, inbox }
}

/** Joins that resolve when the test says so. */
function fakeJoins() {
  const pending: ((peer: Joined) => void)[] = []
  const join = () => new Promise<Joined>((resolve) => pending.push(resolve))
  const settle = async (index: number, peer: Joined) => {
    pending[index]?.(peer)
    await Promise.resolve()
  }
  return { join, pending, settle }
}

const quiet: RoomPeerEvents = { connecting() {}, ready() {}, failed() {} }

test('the peer of a restored page delivers its messages from the first one', async () => {
  const joins = fakeJoins()
  const room = roomPeer(joins.join, quiet)
  await joins.settle(0, fakePeer(['one', 'two', 'three']).peer)
  expect(room.fresh().map((message) => message.text)).toEqual(['one', 'two', 'three'])

  room.hide()
  room.show()
  await joins.settle(1, fakePeer(['four']).peer)

  expect(room.fresh().map((message) => message.text)).toEqual(['four'])
})

test('the messages of a restored page do not reuse a seq of the page', async () => {
  const joins = fakeJoins()
  const room = roomPeer(joins.join, quiet)
  await joins.settle(0, fakePeer(['one', 'two']).peer)
  const before = room.fresh()

  room.hide()
  room.show()
  await joins.settle(1, fakePeer(['three', 'four']).peer)

  const seqs = [...before, ...room.fresh()].map((message) => message.seq)
  expect(seqs).toEqual([1, 2, 3, 4])
})

test('a page hidden and shown while the join is pending keeps 1 peer', async () => {
  const joins = fakeJoins()
  const room = roomPeer(joins.join, quiet)

  room.hide()
  room.show()

  expect(joins.pending).toHaveLength(1)
  const only = fakePeer()
  await joins.settle(0, only.peer)
  expect(room.current()).toBe(only.peer)
  expect(only.calls).toEqual([])
})

test('a join that resolves in a hidden page says goodbye at once', async () => {
  const joins = fakeJoins()
  const room = roomPeer(joins.join, quiet)
  const late = fakePeer()

  room.hide()
  await joins.settle(0, late.peer)

  expect(late.calls).toEqual(['goodbye'])
  expect(room.current()).toBeUndefined()
})

test('a restored page frees the peer that said goodbye and joins again', async () => {
  const joins = fakeJoins()
  const events: string[] = []
  const room = roomPeer(joins.join, {
    ...quiet,
    connecting: () => events.push('connecting'),
    ready: () => events.push('ready'),
  })
  const first = fakePeer()
  await joins.settle(0, first.peer)

  room.hide()
  expect(first.calls).toEqual(['goodbye'])
  expect(room.current()).toBeUndefined()

  room.show()
  const second = fakePeer()
  await joins.settle(1, second.peer)

  expect(first.calls).toEqual(['goodbye', 'leave'])
  expect(room.current()).toBe(second.peer)
  expect(events).toEqual(['ready', 'connecting', 'ready'])
})

test('a closed room leaves the peer that a pending join brings', async () => {
  const joins = fakeJoins()
  const room = roomPeer(joins.join, quiet)
  const late = fakePeer()

  room.close()
  await joins.settle(0, late.peer)

  expect(late.calls).toEqual(['leave'])
  expect(room.current()).toBeUndefined()
})

test('a line of the page does not take a seq that a later message gets', async () => {
  const joins = fakeJoins()
  const room = roomPeer(joins.join, quiet)
  const only = fakePeer(['one'])
  await joins.settle(0, only.peer)
  const before = room.fresh()

  const line = room.notice('could not send')
  only.inbox.push({ seq: 2, from: 'peer', kind: 'broadcast', text: 'two' })

  const seqs = [...before, line, ...room.fresh()].map((message) => message.seq)
  expect(seqs).toEqual([1, 2, 3])
})
