import type { GossipMessage } from './agentTools/session.ts'
import type { Joined } from './mesh.ts'

export interface RoomPeerEvents {
  connecting(): void
  ready(): void
  failed(error: unknown): void
}

export interface RoomPeer {
  current(): Joined | undefined
  /** The messages that came since the last call. */
  fresh(): readonly GossipMessage[]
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
 * The peer of one room, across the hides and restores of its page. There is at
 * most one join in flight and one peer held, so a tab never has two members.
 */
export function roomPeer(join: () => Promise<Joined>, events: RoomPeerEvents): RoomPeer {
  let slot: Slot = { at: 'joining', hidden: false }
  // Each engine counts `seq` from 1, and the page adds lines of its own: `cursor`
  // is in the count of the current peer, and `shown` numbers the lines of the
  // page, which uses them as list keys.
  let cursor = 0
  let shown = 0

  function arrive(peer: Joined) {
    if (slot.at === 'closed') {
      free(peer)
    } else if (slot.at === 'joining' && slot.hidden) {
      peer.goodbye()
      slot = { at: 'gone', peer }
    } else {
      slot = { at: 'joined', peer }
      cursor = 0
      events.ready()
    }
  }

  function open() {
    slot = { at: 'joining', hidden: false }
    void join().then(arrive, (error: unknown) => {
      if (slot.at === 'closed') return
      slot = { at: 'failed' }
      events.failed(error)
    })
  }
  open()

  const current = () => (slot.at === 'joined' ? slot.peer : undefined)

  return {
    current,
    fresh() {
      const messages = current()?.messages(cursor) ?? []
      cursor = messages.at(-1)?.seq ?? cursor
      return messages.map((message) => ({ ...message, seq: ++shown }))
    },
    notice: (text) => ({ seq: ++shown, from: 'system', kind: 'system', text }),
    hide() {
      if (slot.at === 'joining') slot.hidden = true
      if (slot.at !== 'joined') return
      slot.peer.goodbye()
      slot = { at: 'gone', peer: slot.peer }
    },
    show() {
      if (slot.at === 'joining') slot.hidden = false
      if (slot.at !== 'gone' && slot.at !== 'failed') return
      if (slot.at === 'gone') free(slot.peer)
      events.connecting()
      open()
    },
    close() {
      if (slot.at === 'joined' || slot.at === 'gone') free(slot.peer)
      slot = { at: 'closed' }
    },
  }
}
