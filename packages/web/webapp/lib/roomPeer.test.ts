import { expect, test } from 'bun:test'

import type { GossipMessage } from './agentTools/session.ts'
import type { Joined } from './mesh.ts'
import { roomPeer, type RoomPeerEvents } from './roomPeer.ts'

/** A peer that counts `seq` from 1, as each new engine does. */
function fakePeer(texts: readonly string[] = [], nickname = 'me') {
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
    nickname,
    path: 'webrtc',
    rosterJson: () => '[]',
    peers: () => [],
    read: async (after) => {
      const messages = inbox.filter((message) => message.seq > after)
      return { messages, cursor: messages.at(-1)?.seq ?? after }
    },
    broadcast: async () => 'id',
    leave: async () => {
      calls.push('leave')
    },
    goodbye: () => {
      calls.push('goodbye')
    },
    publish: () => {
      calls.push('publish')
    },
  }
  return { peer, calls, inbox }
}

/** Joins that resolve when the test says so. */
function fakeJoins() {
  const pending: PromiseWithResolvers<Joined>[] = []
  const asked: (string | undefined)[] = []
  const join = (nickname?: string) => {
    asked.push(nickname)
    const next = Promise.withResolvers<Joined>()
    pending.push(next)
    return next.promise
  }
  const settle = async (index: number, peer: Joined) => {
    pending[index]?.resolve(peer)
    await Promise.resolve()
  }
  const refuse = async (index: number) => {
    pending[index]?.reject(new Error('relay closed'))
    await Promise.resolve()
    await Promise.resolve()
  }
  return { join, pending, asked, settle, refuse }
}

const quiet: RoomPeerEvents = { connecting() {}, ready() {}, failed() {} }

test('the peer of a restored page delivers its messages from the first one', async () => {
  const joins = fakeJoins()
  const room = roomPeer(joins.join, quiet)
  await joins.settle(0, fakePeer(['one', 'two', 'three']).peer)
  expect((await room.fresh()).map((message) => message.text)).toEqual(['one', 'two', 'three'])

  room.hide()
  room.show()
  await joins.settle(1, fakePeer(['four']).peer)

  expect((await room.fresh()).map((message) => message.text)).toEqual(['four'])
})

test('the messages of a restored page do not reuse a seq of the page', async () => {
  const joins = fakeJoins()
  const room = roomPeer(joins.join, quiet)
  await joins.settle(0, fakePeer(['one', 'two']).peer)
  const before = await room.fresh()

  room.hide()
  room.show()
  await joins.settle(1, fakePeer(['three', 'four']).peer)

  const seqs = [...before, ...(await room.fresh())].map((message) => message.seq)
  expect(seqs).toEqual([1, 2, 3, 4])
})

test('a join that was pending in the cache is replaced, and its peer is freed', async () => {
  const joins = fakeJoins()
  const room = roomPeer(joins.join, quiet)

  room.hide()
  room.show()
  expect(joins.pending).toHaveLength(2)
  const stale = fakePeer()
  const fresh = fakePeer()
  await joins.settle(0, stale.peer)
  expect(room.current()).toBeUndefined()
  await joins.settle(1, fresh.peer)

  expect(room.current()).toBe(fresh.peer)
  expect(stale.calls).toEqual(['leave'])
  expect(fresh.calls).toEqual([])
})

test('a stale join that settles last leaves the new peer in the room and published', async () => {
  const joins = fakeJoins()
  const room = roomPeer(joins.join, quiet)

  room.hide()
  room.show()
  const stale = fakePeer()
  const fresh = fakePeer()
  await joins.settle(1, fresh.peer)
  await joins.settle(0, stale.peer)

  expect(room.current()).toBe(fresh.peer)
  expect(stale.calls).toEqual(['leave'])
  // The stale join took the session when it arrived, and its leave withdrew it.
  expect(fresh.calls).toEqual(['publish'])
})

test('a stale join that fails is not reported', async () => {
  const joins = fakeJoins()
  const failures: unknown[] = []
  const room = roomPeer(joins.join, { ...quiet, failed: (error) => failures.push(error) })

  room.hide()
  room.show()
  await joins.refuse(0)
  const fresh = fakePeer()
  await joins.settle(1, fresh.peer)

  expect(failures).toEqual([])
  expect(room.current()).toBe(fresh.peer)
})

test('a restored page joins under the nickname it had', async () => {
  const joins = fakeJoins()
  const room = roomPeer(joins.join, quiet)
  await joins.settle(0, fakePeer([], 'quiet-otter').peer)

  room.hide()
  room.show()

  expect(joins.asked).toEqual([undefined, 'quiet-otter'])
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
  const before = await room.fresh()

  const line = room.notice('could not send')
  only.inbox.push({ seq: 2, from: 'peer', kind: 'broadcast', text: 'two' })

  const seqs = [...before, line, ...(await room.fresh())].map((message) => message.seq)
  expect(seqs).toEqual([1, 2, 3])
})

test('a read that is still in flight is not started again', async () => {
  const joins = fakeJoins()
  const room = roomPeer(joins.join, quiet)
  await joins.settle(0, fakePeer(['one']).peer)

  const [first, second] = await Promise.all([room.fresh(), room.fresh()])

  expect(first.map((message) => message.text)).toEqual(['one'])
  expect(second).toEqual([])
})

test('the read of a peer that said goodbye does not move the cursor', async () => {
  const joins = fakeJoins()
  const room = roomPeer(joins.join, quiet)
  await joins.settle(0, fakePeer(['one', 'two']).peer)
  const stale = room.fresh()

  room.hide()
  room.show()
  await joins.settle(1, fakePeer(['three']).peer)

  expect(await stale).toEqual([])
  expect((await room.fresh()).map((message) => message.text)).toEqual(['three'])
})

test('a room says that it closed when the page leaves it, and not when the page hides', async () => {
  const joins = fakeJoins()
  let closed = 0
  const room = roomPeer(joins.join, { ...quiet, closed: () => closed++ })
  await joins.settle(0, fakePeer().peer)
  room.hide()
  room.show()
  await joins.settle(1, fakePeer().peer)
  expect(closed).toBe(0)

  room.close()

  expect(closed).toBe(1)
})
