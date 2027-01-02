import { expect, test } from 'bun:test'

import { GOLDEN_MESH_ID, decodeBase64Url, isMeshId, parseMeshInput } from './meshId.ts'

// The id that habilis-network pins in its own suite (mesh id version 2; seed
// `[7u8; 32]`, name "test", public preset: udp, webrtc, multihop, relay). If
// this stops validating, this decoder and the engine have diverged and every
// link the site produces is suspect.
const ENGINE_V2_ID = 'AgcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBHRlc3QCAAcPIKFyiw'

const GOLDEN = GOLDEN_MESH_ID

async function sha256(input: Uint8Array<ArrayBuffer>): Promise<Uint8Array<ArrayBuffer>> {
  return new Uint8Array(await crypto.subtle.digest('SHA-256', input))
}

/** Base64Check of `payload`, with the double-SHA-256 tail the engine writes. */
async function seal(payload: Uint8Array<ArrayBuffer>): Promise<string> {
  const tail = (await sha256(await sha256(payload))).subarray(0, 4)
  const bytes = new Uint8Array(payload.length + 4)
  bytes.set(payload)
  bytes.set(tail, payload.length)
  return Buffer.from(bytes).toString('base64url')
}

/** The engine's version 2 id with `config` as its config region. */
async function withConfig(config: number[]): Promise<string> {
  const raw = decodeBase64Url(ENGINE_V2_ID)
  if (!raw) throw new Error('the engine id does not decode')
  // version, seed, name length, name "test"
  const header = raw.subarray(0, 1 + 32 + 1 + 4)
  const payload = new Uint8Array(header.length + 2 + config.length)
  payload.set(header)
  payload.set([config.length & 0xff, config.length >> 8], header.length)
  payload.set(config, header.length + 2)
  return seal(payload)
}

test('the golden vector is the one the engine pins', () => {
  expect(GOLDEN).toBe(ENGINE_V2_ID)
})

test('the engine golden vector validates', async () => {
  expect(await isMeshId(GOLDEN)).toBe(true)
})

test('an id of another version is refused', async () => {
  const raw = decodeBase64Url(ENGINE_V2_ID)
  if (!raw) throw new Error('the engine id does not decode')
  const payload = raw.slice(0, raw.length - 4)
  payload[0] = 3
  expect(await isMeshId(await seal(payload))).toBe(false)
})

test('every transport bit the engine knows is accepted', async () => {
  // udp 0x01, webrtc 0x02, multihop 0x04, relay 0x08
  for (const transport of [0x01, 0x02, 0x03, 0x07, 0x0b, 0x0f]) {
    expect(await isMeshId(await withConfig([0x07, transport]))).toBe(true)
  }
})

test('a transport bit above 0x0f is refused', async () => {
  for (const transport of [0x10, 0x17, 0x1f, 0x20, 0x40, 0x80, 0x37, 0xff]) {
    expect(await isMeshId(await withConfig([0x07, transport]))).toBe(false)
  }
})

test('the transport byte is found after a custom relay list', async () => {
  // flags: mdns, dht, relay, custom list; one rung of 17 bytes
  const rung = [...new TextEncoder().encode('https://a.example')]
  const list = [0x0f, 0x01, rung.length, 0x00, ...rung]
  expect(await isMeshId(await withConfig([...list, 0x07]))).toBe(true)
  expect(await isMeshId(await withConfig([...list, 0x20]))).toBe(false)
})

test('a config with no transport byte is refused', async () => {
  expect(await isMeshId(await withConfig([0x07]))).toBe(false)
})

test('a one-character change fails the checksum', async () => {
  // The whole reason this is a checksum and not a regex: a typo has to 404
  // rather than open a room that can never connect.
  const swapped = `${GOLDEN.slice(0, -1)}${GOLDEN.endsWith('1') ? '2' : '1'}`
  expect(await isMeshId(swapped)).toBe(false)
})

test('reserved-looking paths cannot collide with an id', async () => {
  for (const path of ['about', 'docs', 'mesh', 'new', 'index.html', 'style.css']) {
    expect(await isMeshId(path)).toBe(false)
  }
})

test('characters outside the URL-safe alphabet are rejected', async () => {
  for (const bad of ['a+b', `${GOLDEN}=`, `${GOLDEN.slice(0, -1)}/`, 'not a hash', '']) {
    expect(await isMeshId(bad)).toBe(false)
  }
})

test('a pasted URL yields the id', async () => {
  for (const input of [
    // The shape the app hands out. The id is in the query, so a parser that
    // reads the last path segment sees `app` and refuses the very link the
    // copy button produced.
    `https://agent-gossip.com/app/?mesh=${GOLDEN}`,
    `https://agent-gossip.localhost/app/?mesh=${GOLDEN}&nickname=tab`,
    `  ${GOLDEN}  `,
  ]) {
    expect(await parseMeshInput(input)).toBe(GOLDEN)
  }
})

test('a URL with no mesh parameter yields null', async () => {
  expect(await parseMeshInput('https://agent-gossip.com/about')).toBe(null)
  expect(await parseMeshInput('')).toBe(null)
  // A `/<id>` path is refused on purpose: it is not a route, so a link like
  // this cannot be shared onward even if it parsed.
  expect(await parseMeshInput(`https://agent-gossip.com/${GOLDEN}`)).toBe(null)
})

test('only 1 spelling of a value decodes', () => {
  expect([...(decodeBase64Url('AA') ?? [])]).toEqual([0])
  // A set unused bit, a length that no bytes have.
  expect(decodeBase64Url('AB')).toBe(null)
  expect(decodeBase64Url('AAAAA')).toBe(null)
})
