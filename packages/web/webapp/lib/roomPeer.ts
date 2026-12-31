import type { GossipMessage } from './agentTools/session.ts'
import type { Joined } from './mesh.ts'

export interface RoomPeerEvents {
  connecting(): void
  ready(): void
  failed(error: unknown): void
  /** The page shows the room no more. A hide is not this: the room of a hidden page comes back. */
  closed?(): void
}

export interface RoomPeer {
  current(): Joined | undefined
  /** The messages that came since the last call. Empty while a call still reads. */
  fresh(): Promise<readonly GossipMessage[]>
  /** A line of the page itself, such as a send that failed. */
  notice(text: string): GossipMessage
  /** For `pagehide`. */
  hide(): void
  /** For a `pageshow` out of the back/forward cache. */
  show(): void
  close(): void
}

type Slot =
  | { at: 'joining'; hidden: boolean }
  | { at: 'joined'; peer: Joined }
  /** It said goodbye, so it is of no more use than to be freed. */
  | { at: 'gone'; peer: Joined }
  | { at: 'failed' }
  | { at: 'closed' }

function free(peer: Joined): void {
  void peer.leave().catch((error: unknown) => {
    console.warn('could not leave the room peer', error)
  })
}

/**
 * The peer of one room, across the hides and restores of its page. The room
 * holds one peer at most, and the peer of a stale join is freed when it arrives.
 */
export function roomPeer(
  /** `nickname` is the one that the room had before, undefined for the first peer. */
  join: (nickname: string | undefined) => Promise<Joined>,
  events: RoomPeerEvents,
): RoomPeer {
  let slot: Slot = { at: 'joining', hidden: false }
  let nickname: string | undefined
  // Each engine counts `seq` from 1, and the page adds lines of its own: `cursor`
  // is in the count of the current peer, and `shown` numbers the lines of the
  // page, which uses them as list keys.
  let cursor = 0
  let shown = 0
  let reading: Joined | undefined

  function arrive(peer: Joined, hidden: boolean) {
    nickname = peer.nickname
    if (hidden) {
      peer.goodbye()
      slot = { at: 'gone', peer }
    } else {
      slot = { at: 'joined', peer }
      cursor = 0
      events.ready()
    }
  }

  // Each join has a slot of its own. A join whose slot is no longer the current
  // one is stale: its peer is freed and its error is nobody's business.
  function open() {
    const mine: Slot = { at: 'joining', hidden: false }
    slot = mine
    void join(nickname).then(
      (peer) => {
        if (slot === mine) {
          arrive(peer, mine.hidden)
          return
        }
        free(peer)
        // The stale peer took the session of the agent tools when it arrived,
        // and freeing it withdrew that session.
        current()?.publish()
      },
      (error: unknown) => {
        if (slot !== mine) return
        slot = { at: 'failed' }
        events.failed(error)
      },
    )
  }

  function current(): Joined | undefined {
    return slot.at === 'joined' ? slot.peer : undefined
  }
  open()

  return {
    current,
    async fresh() {
      const peer = current()
      // 2 reads of 1 cursor would show each message twice.
      if (!peer || reading === peer) return []
      reading = peer
      try {
        const read = await peer.read(cursor)
        // A new peer counts from 1 again, so this cursor is not its cursor.
        if (current() !== peer) return []
        cursor = read.cursor
        return read.messages.map((message) => ({ ...message, seq: ++shown }))
      } finally {
        if (reading === peer) reading = undefined
      }
    },
    notice: (text) => ({ seq: ++shown, from: 'system', kind: 'system', text }),
    hide() {
      if (slot.at === 'joining') slot.hidden = true
      if (slot.at !== 'joined') return
      slot.peer.goodbye()
      slot = { at: 'gone', peer: slot.peer }
    },
    show() {
      // The browser can close the connections of a join that was pending in the
      // cache: it can then fail late, or bring a peer with dead links.
      const stale = slot.at === 'joining' && slot.hidden
      if (!stale && slot.at !== 'gone' && slot.at !== 'failed') return
      if (slot.at === 'gone') free(slot.peer)
      events.connecting()
      open()
    },
    close() {
      if (slot.at === 'joined' || slot.at === 'gone') free(slot.peer)
      slot = { at: 'closed' }
      events.closed?.()
    },
  }
}
