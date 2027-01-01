/**
 * End-to-end tests: the built site on its own server, in a real headless Chrome.
 *
 * Separate from `bun test` on purpose: these need a build, a browser and the internet, since two
 * browsers find each other through a public relay. `--no-build` reuses `web/out/`,
 * which must come from a build with `WITH_UNPUBLISHED=1`.
 */
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

import { GOLDEN_MESH_ID, isMeshId } from '../../web/webapp/lib/meshId.ts'
import { Browser, until } from './chrome.ts'

const PACKAGES = fileURLToPath(new URL('../../', import.meta.url))

if (!Bun.argv.includes('--no-build')) {
  const build = Bun.spawn(['bun', 'scripts/build.ts'], {
    cwd: PACKAGES,
    // The web app is not public yet, so a plain build leaves it out.
    env: { ...process.env, WITH_UNPUBLISHED: '1' },
    stdout: 'inherit',
    stderr: 'inherit',
  })
  if ((await build.exited) !== 0) process.exit(1)
}

function freePort(): number {
  const listener = Bun.listen({ hostname: '127.0.0.1', port: 0, socket: { data() {} } })
  const { port } = listener
  listener.stop(true)
  return port
}

const PORT = freePort()
// `localhost` is a secure context without a certificate, which `crypto.subtle` and WebRTC need.
const BASE = `http://localhost:${PORT}`

let passed = 0
let failed = 0

async function test(name: string, body: () => Promise<void>): Promise<void> {
  const started = Date.now()
  try {
    await body()
    passed += 1
    console.log(`  ok    ${name} (${Date.now() - started} ms)`)
  } catch (error) {
    failed += 1
    console.log(`  FAIL  ${name}\n        ${error instanceof Error ? error.message : String(error)}`)
  }
}

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message)
}

function equal(actual: unknown, expected: unknown, what: string): void {
  assert(actual === expected, `${what}: expected ${String(expected)}, got ${String(actual)}`)
}

/**
 * Keeps every `RTCPeerConnection` the page makes, so a test can ask which kind of path the page
 * really uses. The page itself carries no such hook.
 */
const KEEP_PEER_CONNECTIONS = `(() => {
  const Native = window.RTCPeerConnection
  window.__peerConnections = []
  window.RTCPeerConnection = class extends Native {
    constructor(...args) {
      super(...args)
      window.__peerConnections.push(this)
    }
  }
})()`

/**
 * Drops the `pagehide` handlers of a page, so a run can show the goodbye test fail for the right
 * reason: with no goodbye on unload, no reload delivers a `Left`.
 */
const DROP_PAGEHIDE = `(() => {
  const add = window.addEventListener
  window.addEventListener = function (type, ...rest) {
    if (type === 'pagehide') return
    return add.call(this, type, ...rest)
  }
})()`

const BEFORE_LOAD = Bun.env['E2E_DROP_PAGEHIDE'] ? `${KEEP_PEER_CONNECTIONS};${DROP_PAGEHIDE}` : KEEP_PEER_CONNECTIONS

const status = async (path: string): Promise<number> => (await fetch(`${BASE}${path}`)).status

/** Call a WebMCP tool of the page, as an agent does. */
async function callTool(tab: Browser, name: string, args: object): Promise<Record<string, unknown>> {
  const raw = await tab.evaluate<unknown>(`(async () => {
    const tool = (await document.modelContext.getTools()).find((each) => each.name === '${name}')
    return document.modelContext.executeTool(tool, ${JSON.stringify(args)})
  })()`)
  // Chrome serializes the return value of a tool to a string.
  return (typeof raw === 'string' ? JSON.parse(raw) : raw) as Record<string, unknown>
}

/** The longest a first send may take to reach the other tab. */
const FIRST_SEND_MS = 12_000

/**
 * Send once. A retry would hide a first broadcast that was lost while the link to a new peer
 * still forms, and that loss is what this gate is for.
 */
async function sendOnce(from: Browser, to: Browser, text: string): Promise<void> {
  await from.enter('[data-field=composer]', text)
  const seen = await to.see(`[data-text="${text}"]`, FIRST_SEND_MS).then(
    () => true,
    () => false,
  )
  assert(seen, `the first send did not arrive within ${FIRST_SEND_MS} ms: ${text}`)
}

async function routing(): Promise<void> {
  await test('the site, the docs and the web app serve', async () => {
    for (const path of ['/', '/docs/', '/app/', `/app/?mesh=${GOLDEN_MESH_ID}`, '/app/main.js', '/app/main.css']) {
      equal(await status(path), 200, `GET ${path}`)
    }
  })

  await test('the link preview image of the landing page serves', async () => {
    const html = await (await fetch(`${BASE}/`)).text()
    const image = /property="og:image" content="([^"]+)"/.exec(html)?.[1]
    assert(image, 'the page names no og:image')
    equal(await status(new URL(image).pathname), 200, `GET ${image}`)
  })

  await test('unknown paths and server source are unreachable', async () => {
    for (const path of ['/about', `/${GOLDEN_MESH_ID}`, '/server.ts', '/package.json', '/app/main.tsx']) {
      equal(await status(path), 404, `GET ${path}`)
    }
  })
}

async function docsSearch(tab: Browser): Promise<void> {
  /** Opens the docs, and waits until React has the field: it does not see what is typed before. */
  const open = async (): Promise<void> => {
    await tab.resize(1280, 800)
    await tab.goto(`${BASE}/docs/`)
    const ready = `Object.keys(document.querySelector('.docs-side input') ?? {}).some((key) => key.startsWith('__react'))`
    await until('the search field of React', () => tab.evaluate<boolean>(ready))
  }

  await test('a search stays when the width crosses the breakpoint of the docs', async () => {
    const shown = `[...document.querySelectorAll('.docs-search input')].filter((field) => field.checkVisibility()).map((field) => field.value).join()`
    await open()
    await tab.type('.docs-side input', 'password')
    await tab.see('.search-results a')
    for (const width of [720, 721]) {
      await tab.resize(width, 800)
      equal(await tab.evaluate(shown), 'password', `the search field at ${width} px`)
    }
  })

  await test('a search says its count once it has run, and no count before', async () => {
    await open()
    await tab.evaluate(`(() => {
      const status = document.querySelector('.docs-side [role=status]')
      window.__said = []
      new MutationObserver(() => window.__said.push(status.textContent)).observe(status, { childList: true, characterData: true, subtree: true })
    })()`)
    const said = (): Promise<string> => tab.evaluate<string>(`window.__said.join('|')`)
    await tab.type('.docs-side input', 'password')
    await until('the first count', async () => /[1-9] results$/.test(await said()))
    await tab.type('.docs-side input', 'zzqxv')
    await until('the second count', async () => (await said()).endsWith('|0 results'))
    assert(/^[1-9] results\|\|0 results$/.test(await said()), `the status said: ${await said()}`)
  })
}

async function frontDoor(tab: Browser): Promise<void> {
  await test('the front door offers create and join, with no console error', async () => {
    await tab.goto(`${BASE}/app/`)
    await tab.see('[data-action=create]')
    await tab.see('[data-action=join]')
    await Bun.sleep(1_000)
    equal(tab.errors.join('\n'), '', 'console errors')
  })

  await test('the front door can be scrolled on a short screen', async () => {
    await tab.resize(568, 320)
    // A script can scroll the clipped surface around the form, and a person cannot: so that one has to stay at 0.
    const reached = (selector: string): string => `(() => {
      const element = document.querySelector('${selector}')
      element.scrollIntoView({ block: 'center' })
      const { left, top, width, height } = element.getBoundingClientRect()
      return document.querySelector('.app-surface').scrollTop === 0 && element.contains(document.elementFromPoint(left + width / 2, top + height / 2))
    })()`
    for (const selector of ['[data-action=join]', '.app-title', '[data-action=create]']) {
      assert(await tab.evaluate(reached(selector)), `${selector} is out of reach`)
    }
    await tab.resize(1280, 800)
  })

  await test('a bad id is refused without navigating', async () => {
    await tab.click('[data-action=join]')
    await tab.enter('[data-field=mesh]', 'not-a-real-id')
    await tab.see('[data-error=join]')
    equal(await tab.evaluate('location.search'), '', 'query string')
  })

  await test('a valid id opens the room URL, with no composer before the join', async () => {
    await tab.enter('[data-field=mesh]', GOLDEN_MESH_ID)
    const search = `?mesh=${GOLDEN_MESH_ID}`
    await until('the room URL', () => tab.evaluate<boolean>(`location.search === '${search}'`))
    // A composer that takes text before the transport is up drops that text.
    const early = `Boolean(document.querySelector('[data-field=composer]')) && !document.querySelector('[data-status=ready]')`
    equal(await tab.evaluate(early), false, 'composer before the join')
  })
}

async function webmcp(tab: Browser): Promise<void> {
  await test('the page publishes its tools, and shows no agent badge before a call', async () => {
    await tab.goto(`${BASE}/app/`)
    await tab.see('[data-action=create]')
    assert(await tab.evaluate(`'modelContext' in document`), 'no WebMCP in this Chrome; it needs 150 or newer')
    // The tools register one by one, so an early read sees a partial list.
    // `agentTools/index.test.ts` pins the names.
    const all = `document.modelContext.getTools().then((tools) => tools.length === 19)`
    await until('19 tools', () => tab.evaluate<boolean>(all))
    equal(await tab.evaluate(`document.querySelector('[data-agent-badge]')`), null, 'agent badge')
  })

  await test('a tool call answers, fails as data, and raises the agent badge', async () => {
    const version = await callTool(tab, 'gossip_version', {})
    equal(version['ok'], true, 'gossip_version ok')
    equal(version['runtime'], 'browser', 'gossip_version runtime')
    const refused = await callTool(tab, 'send_broadcast', { text: 'hi' })
    equal(refused['ok'], false, 'send_broadcast without a gossip')
    equal(refused['code'], 'no_session', 'failure code')
    await tab.see('[data-agent-badge]')
  })
}

/** The expression that is true when the roster of a tab has `name` as a whole entry, not as a part of another name. */
const holds = (name: string): string =>
  `JSON.parse(document.querySelector('[data-peers]').dataset.roster).includes(${JSON.stringify(name)})`

/**
 * The kinds of the selected candidate pairs of the open peer connections of a tab, such as
 * `host/host`. A pair that goes through a relay says `relay`.
 */
const PAIR_KINDS = `(async () => {
  const kinds = []
  for (const connection of window.__peerConnections ?? []) {
    if (connection.connectionState !== 'connected') continue
    const stats = await connection.getStats()
    stats.forEach((entry) => {
      if (entry.type !== 'transport' || !entry.selectedCandidatePairId) return
      const pair = stats.get(entry.selectedCandidatePairId)
      kinds.push(stats.get(pair.localCandidateId).candidateType + '/' + stats.get(pair.remoteCandidateId).candidateType)
    })
  }
  return JSON.stringify(kinds)
})()`

/** The bytes that the selected candidate pairs of a tab have received so far. */
const PAIR_BYTES_RECEIVED = `(async () => {
  let total = 0
  for (const connection of window.__peerConnections ?? []) {
    if (connection.connectionState !== 'connected') continue
    const stats = await connection.getStats()
    stats.forEach((entry) => {
      if (entry.type === 'transport' && entry.selectedCandidatePairId) total += stats.get(entry.selectedCandidatePairId).bytesReceived
    })
  }
  return total
})()`

/** How long the counters of the pair have to show the bytes of a message that already arrived. */
const PAIR_COUNTER_SETTLE_MS = 5_000

/**
 * Beats and gossip traffic cross the pair with nothing sent: up to 9.3 KB in 17 s (4 windows, both
 * tabs, in steps of up to 4 KB), which is as long as the sends and the wait for their counters may
 * take. So a small message proves nothing, since it may go through the relay while the idle traffic
 * adds its size to the pair. The browser client sends a message in one frame (3840 bytes) and drops
 * a longer text, so the size comes from a burst: 30 messages of 3000 bytes, about 10 times the idle
 * growth, and the pair has to grow by both.
 */
const PAIR_IDLE_BYTES = 10_000
const PAIR_MESSAGES = 30
const PAIR_MESSAGE_BYTES = 3_000

/**
 * The most times tab 2 reloads, and how long tab 1 has to see its old name leave. Without the
 * `Left` of a goodbye, tab 1 keeps the name for the 90 s of the alive timeout, so a name that
 * leaves in time proves the goodbye.
 *
 * The `Left` is a race against the end of the page, and misses come in bursts. So the row stops at
 * the first delivery and fails only if no reload delivers. It proves that the goodbye works and
 * does not measure its rate: set `E2E_RELOADS` to run that many rounds and read the rate.
 */
const RELOADS = Number(Bun.env['E2E_RELOADS'] || 5)
const EVERY_ROUND = Boolean(Bun.env['E2E_RELOADS'])
const LEFT_WITHIN_MS = 6_000

async function twoBrowsers(one: Browser, two: Browser): Promise<void> {
  let mesh = ''
  await test('one browser creates a gossip, and another joins it by its URL', async () => {
    await one.goto(`${BASE}/app/`)
    await one.click('[data-action=create]')
    await one.see('[data-status=ready]', 60_000)
    mesh = await one.evaluate<string>(`new URLSearchParams(location.search).get('mesh')`)
    assert(await isMeshId(mesh), `not a valid mesh id: ${mesh}`)
    // A fixed name, so that the rows below can ask whether tab 1 still holds it.
    await two.goto(`${BASE}/app/?mesh=${mesh}&nickname=tabtwo`)
    await Promise.all([one, two].map((tab) => tab.see('[data-peers="1"]', 90_000)))
  })

  await test('each tab holds the other by its whole name, as its only peer', async () => {
    const one_name = await one.evaluate<string>(`document.querySelector('[data-peers]').dataset.nickname`)
    await until('tab 1 holds tabtwo', () => one.evaluate<boolean>(holds('tabtwo')))
    await until('tab 2 holds tab 1', () => two.evaluate<boolean>(holds(one_name)))
    for (const [name, tab] of [['tab 1', one], ['tab 2', two]] as const) {
      const roster = await tab.evaluate<string>(`document.querySelector('[data-peers]').dataset.roster`)
      equal(JSON.parse(roster).length, 1, `roster entries in ${name}`)
    }
  })

  await test('the two tabs talk over a direct WebRTC path, not a relay', async () => {
    for (const [name, tab] of [['tab 1', one], ['tab 2', two]] as const) {
      const kinds = JSON.parse(await until(`${name} connected WebRTC path`, async () => {
        const text = await tab.evaluate<string>(PAIR_KINDS)
        return JSON.parse(text).length > 0 && text
      })) as string[]
      assert(
        kinds.every((kind) => !kind.includes('relay')),
        `${name} goes through a relay: ${kinds.join(', ')}`,
      )
    }
  })

  // A pair can be selected while the traffic goes through the iroh relay, which is a WebSocket and
  // not an ICE candidate. So the bytes must grow on the pair.
  await test('a message sent in each direction travels over the WebRTC path', async () => {
    const sent = PAIR_MESSAGES * PAIR_MESSAGE_BYTES
    const bar = sent + PAIR_IDLE_BYTES
    // Texts per direction and per message: a receiver already shows its own texts as they are.
    for (const [from, to, way] of [[one, two, 'x'], [two, one, 'y']] as const) {
      const texts = Array.from({ length: PAIR_MESSAGES }, (_, n) => `${way}${n}.`.padEnd(PAIR_MESSAGE_BYTES, way))
      const before = Number(await to.evaluate(PAIR_BYTES_RECEIVED))
      for (const text of texts) await from.enter('[data-field=composer]', text)
      const all = `${JSON.stringify(texts)}.every((text) => document.querySelector('[data-text="' + text + '"]') !== null)`
      await until(`all ${PAIR_MESSAGES} messages of the first send`, () => to.evaluate<boolean>(all), FIRST_SEND_MS)
      // The counters of the pair update about 250 ms after the text shows in the page, so one read
      // right after the send read 0 in 7 of 10 runs. The poll ends as soon as the bytes show.
      let grown = 0
      for (const end = Date.now() + PAIR_COUNTER_SETTLE_MS; Date.now() < end && grown < bar; await Bun.sleep(250)) {
        grown = Number(await to.evaluate(PAIR_BYTES_RECEIVED)) - before
      }
      console.log(`        the receiving pair grew by ${grown} bytes, for ${sent} bytes of text`)
      assert(grown >= bar, `the receiving tab got ${grown} bytes on its WebRTC pair, below ${bar}`)
    }
  })

  await test('messages cross in both directions', async () => {
    await sendOnce(one, two, 'hello from one')
    await sendOnce(two, one, 'and hello back')
  })

  await test('a reload of tab 2 says goodbye, so tab 1 drops its old name', async () => {
    let name = 'tabtwo'
    let delivered = 0
    let rounds = 0
    for (let round = 1; round <= RELOADS && (EVERY_ROUND || delivered === 0); round += 1) {
      rounds = round
      const next = `reload${String(round).padStart(2, '0')}`
      // A name that tab 1 does not hold is always gone, so a round without it proves nothing.
      const held = await one.evaluate<boolean>(holds(name))
      assert(held, `round ${round}: tab 1 does not hold ${name} before the reload`)
      await two.goto(`${BASE}/app/?mesh=${mesh}&nickname=${next}`)
      const gone = await until(`${name} to leave`, () => one.evaluate<boolean>(`!${holds(name)}`), LEFT_WITHIN_MS).then(
        () => true,
        () => false,
      )
      if (gone) delivered += 1
      console.log(`        round ${round}/${RELOADS}: ${name} ${gone ? 'left' : 'stayed'}`)
      name = next
      await two.see('[data-status=ready]', 60_000)
      await until(`tab 1 holds ${name}`, () => one.evaluate<boolean>(holds(name)), 90_000)
    }
    console.log(`        goodbye delivered ${delivered}/${rounds}`)
    assert(delivered > 0, `no reload delivered a goodbye in ${rounds} rounds`)
  })

  await test('no tab panicked, and the room logs no console error', async () => {
    equal([...one.panics, ...two.panics].join('\n'), '', 'panics')
    // The errors since the last `goto` of each tab: tab 2 went through several reloads, and a
    // reload clears its list, so an error of an earlier page of tab 2 is not seen here.
    equal(one.errors.join('\n'), '', 'console errors of tab 1')
    equal(two.errors.join('\n'), '', 'console errors of tab 2')
  })
}

const profiles = mkdtempSync(join(tmpdir(), 'agent-gossip-web-e2e-'))
const server = Bun.spawn(['bun', 'web/server.ts'], {
  cwd: PACKAGES,
  env: { ...Bun.env, PORT: String(PORT) },
  stdout: 'ignore',
  stderr: 'inherit',
})
const browsers: Browser[] = []

async function stop(): Promise<void> {
  await Promise.all(browsers.map((browser) => browser.close()))
  server.kill()
  await server.exited
  rmSync(profiles, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 })
}

process.on('SIGINT', () => void stop().finally(() => process.exit(130)))

try {
  await until('the web server', () => status('/').catch(() => 0))
  await routing()
  for (const name of ['one', 'two']) browsers.push(await Browser.launch(join(profiles, name), BEFORE_LOAD))
  const [one, two] = browsers
  assert(one && two, 'both browsers start')
  await docsSearch(one)
  await frontDoor(one)
  await webmcp(one)
  await twoBrowsers(one, two)
} finally {
  await stop()
}

console.log(`\n${passed} passed, ${failed} failed`)
process.exit(failed === 0 ? 0 : 1)
