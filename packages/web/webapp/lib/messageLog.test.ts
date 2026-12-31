import { expect, test } from 'bun:test'

import type { GossipMessage } from './agentTools/session.ts'
import { appendMessages, LOG_MAX_CHARS } from './messageLog.ts'

const message = (seq: number, text: string): GossipMessage => ({
  seq,
  from: 'peer',
  kind: 'broadcast',
  text,
})

test('the log of the page stays under its cap and drops the oldest first', () => {
  let log: GossipMessage[] = []
  for (let seq = 1; seq <= 20_000; seq += 1) {
    log = appendMessages(log, [message(seq, 'x'.repeat(4096))])
  }

  const chars = log.reduce((sum, kept) => sum + kept.text.length, 0)
  expect(chars).toBeLessThanOrEqual(LOG_MAX_CHARS)
  expect(log.at(-1)?.seq).toBe(20_000)
  expect(log[0]?.seq).toBe(20_000 - log.length + 1)
})

test('a message larger than the cap is still shown, alone', () => {
  const log = appendMessages([message(1, 'old')], [message(2, 'x'.repeat(LOG_MAX_CHARS + 1))])

  expect(log.map((kept) => kept.seq)).toEqual([2])
})
