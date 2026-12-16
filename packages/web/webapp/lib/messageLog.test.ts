import { expect, test } from 'bun:test'
import type { GossipMessage } from './agentTools/session.ts'
import { appendMessages, LOG_MAX_CHARS } from './messageLog'

const message = (seq: number, text: string): GossipMessage => ({
  seq,
  from: 'peer',
  kind: 'broadcast',
  text,
})

test('the list of the page stays under its cap', () => {
  let log: GossipMessage[] = []
  for (let seq = 1; seq <= 20_000; seq += 1) {
    log = appendMessages(log, [message(seq, 'x'.repeat(4096))])
  }

  const chars = log.reduce((sum, kept) => sum + kept.text.length, 0)
  expect(chars).toBeLessThanOrEqual(LOG_MAX_CHARS)
  expect(log.at(-1)?.seq).toBe(20_000)
})

test('a message larger than the cap is still shown', () => {
  expect(appendMessages([], [message(1, 'x'.repeat(LOG_MAX_CHARS + 1))])).toHaveLength(1)
})
