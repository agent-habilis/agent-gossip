/**
 * End-to-end tests against a real Chrome, driven over the DevTools protocol
 * (`cdp.ts`).
 *
 * Separate from `bun test` on purpose: these need a built `dist/`, a running
 * server and a browser, and they take seconds rather than milliseconds. Run
 * with `bun run e2e`.
 *
 * The two-tab section is the acceptance test: it covers creating a gossip in
 * one browser and joining it from another over WebRTC.
 */

import { GOLDEN_MESH_ID, isMeshId } from '../web/webapp/lib/meshId.ts'
import { Tab } from './cdp.ts'

const BASE = Bun.env['E2E_BASE'] ?? 'https://agent-gossip.localhost'
const CA = `${Bun.env['HOME']}/.portless/ca.pem`
// A CI runner has no display, and a plain http base has no use for the local CA.
const CURL_CA = BASE.startsWith('https:') ? ['--cacert', CA] : []

const GOLDEN = GOLDEN_MESH_ID


type Result = { ok: boolean; pending?: string }
const results: Result[] = []

// Built here rather than assumed — and with no test-only define, so this is the
// bundle that ships. A suite that rebuilt with a seam switched on was green
// against a build no user ever gets.
console.log('building…')
const build = Bun.spawn(['bun', 'scripts/build.ts'], { stdout: 'inherit', stderr: 'inherit' })
if ((await build.exited) !== 0) process.exit(1)

// Headless only when asked: a person running this locally can watch it.
const HEADLESS = Boolean(Bun.env['E2E_HEADLESS'])

/**
 * Keeps every `RTCPeerConnection` the page makes, so a test can ask which kind
 * of path the page really uses. The page itself carries no such hook.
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
 * Drops the `pagehide` handlers of a page, so a run can show the test below fail
 * for the right reason: with no goodbye on unload, no reload delivers a `Left`.
 */
const DROP_PAGEHIDE = `(() => {
  const add = window.addEventListener
  window.addEventListener = function (type, ...rest) {
    if (type === 'pagehide') return
    return add.call(this, type, ...rest)
  }
})()`

const opened: Tab[] = []
/** Each tab is a Chrome of its own, as two people on two computers would have. */
async function openTab(url: string): Promise<Tab> {
  const tab = await Tab.open(url, {
    headless: HEADLESS,
    beforeLoad: Bun.env['E2E_DROP_PAGEHIDE'] ? `${KEEP_PEER_CONNECTIONS};${DROP_PAGEHIDE}` : KEEP_PEER_CONNECTIONS,
  })
  opened.push(tab)
  return tab
}

/** Evaluate in the page and return the value. */
const evaluate = (tab: Tab, expression: string): Promise<unknown> => tab.evaluate(expression)

let visit = 0

async function navigate(tab: Tab, path: string): Promise<void> {
  // Cache-busting via the URL rather than navigate-then-reload: the shell is
  // served with max-age=60, so a plain load can hand back the previous build's
  // chunk and make a green suite mean nothing — but reloading afterwards threw
  // away a complete load, and each one re-fetches 6.6 MB of wasm and pays the
  // 5s splash floor.
  visit += 1
  await tab.navigate(`${BASE}${path}${path.includes('?') ? '&' : '?'}v=${visit}`)
}

const waitFor = (tab: Tab, selector: string, timeoutMs = 20_000): Promise<boolean> =>
  tab.waitFor(selector, timeoutMs)

/** Waits until the roster of a tab no longer holds a name. */
async function waitGone(tab: Tab, name: string, timeoutMs: number): Promise<boolean> {
  for (const end = Date.now() + timeoutMs; Date.now() < end; await Bun.sleep(100)) {
    const roster = String(await evaluate(tab, `document.querySelector('[data-peers]').dataset.roster`))
    if (!roster.includes(name)) return true
  }
  return false
}

/** The console lines of the next `ms` milliseconds, from a clean slate. */
async function consoleFor(tab: Tab, ms: number): Promise<string[]> {
  tab.console.length = 0
  await Bun.sleep(ms)
  return [...tab.console]
}

async function status(path: string): Promise<number> {
  const proc = Bun.spawn(
    ['curl', '-s', ...CURL_CA, '-o', '/dev/null', '-w', '%{http_code}', `${BASE}${path}`],
    { stdout: 'pipe' },
  )
  const code = await new Response(proc.stdout).text()
  await proc.exited
  return Number(code)
}

async function test(name: string, fn: () => Promise<void>): Promise<void> {
  try {
    await fn()
    results.push({ ok: true })
    console.log(`  ok    ${name}`)
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error)
    results.push({ ok: false })
    console.log(`  FAIL  ${name}\n        ${detail}`)
  }
}

function assert(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message)
}

/**
 * Chrome serializes a tool's return value to a string, so a result read back
 * through `executeTool` arrives JSON-encoded — and, once it has also been
 * stringified for transport out of the page, doubly so. Unwrap until it is an
 * object rather than guessing a fixed depth.
 */
function toolResult(raw: unknown): Record<string, unknown> {
  let value: unknown = raw
  for (let i = 0; i < 4 && typeof value === 'string'; i += 1) {
    try {
      value = JSON.parse(value)
    } catch {
      break
    }
  }
  if (typeof value !== 'object' || value === null) {
    throw new Error(`not a tool result: ${String(raw)}`)
  }
  return value as Record<string, unknown>
}

function equal(actual: unknown, expected: unknown, what: string): void {
  assert(actual === expected, `${what}: expected ${String(expected)}, got ${String(actual)}`)
}

// ---------------------------------------------------------------- routing

console.log('\nrouting (no browser needed)')

await test('/ serves the marketing page', async () => {
  equal(await status('/'), 200, 'GET /')
})

await test('static assets still serve', async () => {
  equal(await status('/og-v2.png'), 200, 'GET /og-v2.png')
  equal(await status('/video/readme-adversarial-review.mp4'), 200, 'GET /video/readme-adversarial-review.mp4')
})

await test('the webapp is one exported page', async () => {
  equal(await status('/app/'), 200, 'GET /app/')
  // The mesh rides in the query string, which the server never sees — the same
  // file answers with or without it.
  equal(await status(`/app/?mesh=${GOLDEN}`), 200, 'GET /app/?mesh=<valid id>')
})

await test('the webapp bundle serves beside its page', async () => {
  equal(await status('/app/main.js'), 200, 'GET /app/main.js')
  equal(await status('/app/main.css'), 200, 'GET /app/main.css')
})

await test('unknown paths and server source are unreachable', async () => {
  // `/room` and a bare mesh id were routes the old server invented; nothing
  // serves them now that Nextra owns every path the export wrote.
  for (const path of ['/about', '/room', `/${GOLDEN}`, '/server.ts', '/package.json', '/app/main.tsx']) {
    equal(await status(path), 404, `GET ${path}`)
  }
})

// ---------------------------------------------------------------- browser

console.log('\nbrowser')

const TAB1 = await openTab(`${BASE}/app/`)

await test('the splash shows a spinner and holds for its floor', async () => {
  await navigate(TAB1, '/app/')
  await Bun.sleep(1200)

  const during = await evaluate(
    TAB1,
    `document.querySelector('[data-status=connecting]') ? 'connecting' : 'gone'`,
  )
  equal(during, 'connecting', 'splash at 1.2s')

  // Centred in both axes: the failure this catches is a full-width Stack
  // packing its children at the start edge.
  const centred = await evaluate(
    TAB1,
    `(() => {
      const wrap = document.querySelector('[data-status=connecting]')
      const row = wrap.firstElementChild
      const kids = [...row.children].filter(c => c.tagName !== 'STYLE')
      const box = kids[0].getBoundingClientRect()
      const dx = Math.abs((box.left + kids.at(-1).getBoundingClientRect().right) / 2 - innerWidth / 2)
      const dy = Math.abs((box.top + box.bottom) / 2 - innerHeight / 2)
      return JSON.stringify({ dx: Math.round(dx), dy: Math.round(dy) })
    })()`,
  )
  const { dx, dy } = JSON.parse(String(centred)) as { dx: number; dy: number }
  assert(dx < 30, `splash off-centre horizontally by ${dx}px`)
  assert(dy < 30, `splash off-centre vertically by ${dy}px`)

  await Bun.sleep(5000)
  const after = await evaluate(
    TAB1,
    `document.querySelector('[data-status=connecting]') ? 'connecting' : 'gone'`,
  )
  equal(after, 'gone', 'splash after the floor')
})

await test('the front door offers create and join', async () => {
  await navigate(TAB1, '/app/')
  assert(await waitFor(TAB1, '[data-action=create]'), 'create button never appeared')
  const labels = await evaluate(
    TAB1,
    `JSON.stringify([...document.querySelectorAll('[data-action]')].map(b => b.dataset.action))`,
  )
  const actions = JSON.parse(String(labels)) as string[]
  assert(actions.includes('create'), 'no create action')
  assert(actions.includes('join'), 'no join action')
})

await test('create never hangs — it reports a reason', async () => {
  // The regression this guards: `create` set a "creating…" state with no
  // failure path, so a click sat there forever with nothing to act on.
  await navigate(TAB1, '/app/')
  assert(await waitFor(TAB1, '[data-action=create]'), 'create button never appeared')
  await evaluate(TAB1, `document.querySelector('[data-action=create]').click()`)

  const settled = await evaluate(
    TAB1,
    `(async () => {
      for (let i = 0; i < 60; i += 1) {
        const el = document.querySelector('[data-status]')
        const state = el?.dataset.status
        if (state && state !== 'creating') return state
        await new Promise(r => setTimeout(r, 250))
      }
      return 'stuck:' + (document.querySelector('[data-status]')?.dataset.status ?? 'none')
    })()`,
  )
  // Either it created a gossip, or it said why not. Never neither.
  assert(
    settled === 'failed' || settled === 'ready',
    `create did not settle: ${String(settled)}`,
  )
})

await test('a bad id is refused locally, without navigating', async () => {
  await navigate(TAB1, '/app/')
  assert(await waitFor(TAB1, '[data-action=join]'), 'join button never appeared')

  const outcome = await evaluate(
    TAB1,
    `(async () => {
      document.querySelector('[data-action=join]').click()
      await new Promise(r => setTimeout(r, 100))
      const input = document.querySelector('[data-field=mesh]')
      input.value = 'not-a-real-hash'
      input.dispatchEvent(new Event('input', { bubbles: true }))
      document.querySelector('[data-action=join-submit]').click()
      await new Promise(r => setTimeout(r, 400))
      const err = document.querySelector('[data-error=join]')
      return JSON.stringify({ path: location.pathname, hasError: Boolean(err) })
    })()`,
  )
  const { path, hasError } = JSON.parse(String(outcome)) as { path: string; hasError: boolean }
  equal(path, '/app/', 'stayed on the front door')
  assert(hasError, 'no error shown for a bad id')
})

await test('a valid id navigates to the room URL', async () => {
  await navigate(TAB1, '/app/')
  assert(await waitFor(TAB1, '[data-action=join]'), 'join button never appeared')

  const path = await evaluate(
    TAB1,
    `(async () => {
      document.querySelector('[data-action=join]').click()
      await new Promise(r => setTimeout(r, 100))
      const input = document.querySelector('[data-field=mesh]')
      input.value = ${JSON.stringify(GOLDEN)}
      input.dispatchEvent(new Event('input', { bubbles: true }))
      document.querySelector('[data-action=join-submit]').click()
      await new Promise(r => setTimeout(r, 500))
      return location.pathname + location.search
    })()`,
  )
  equal(path, `/app/?mesh=${GOLDEN}`, 'room URL')
})

await test('a room never paints a composer before it has joined', async () => {
  await navigate(TAB1, `/app/?mesh=${GOLDEN}`)
  await Bun.sleep(2000)
  // The invariant is not "it stays connecting" — it is that the composer only
  // exists once the mesh is joined. A chat window that accepts typing before
  // the transport is up silently drops what you type.
  const state = await evaluate(
    TAB1,
    `(() => {
       const status = document.querySelector('[data-status]')?.dataset.status ?? 'none'
       const composer = Boolean(document.querySelector('[data-field=composer]'))
       return JSON.stringify({ status, composer })
     })()`,
  )
  const { status, composer } = JSON.parse(String(state)) as { status: string; composer: boolean }
  if (composer) equal(status, 'ready', 'composer present without a joined mesh')
})

await test('no console errors on the front door', async () => {
  await navigate(TAB1, '/app/')
  const errors = (await consoleFor(TAB1, 3000)).filter((line) => line.startsWith('error:'))
  assert(errors.length === 0, `${errors.length} console error(s)`)
})

// ------------------------------------------------------------------- webmcp

console.log('\nwebmcp bridge')

await test('registration never breaks the page, with or without WebMCP', async () => {
  await navigate(TAB1, '/app/')
  assert(await waitFor(TAB1, '[data-action=create]'), 'the page did not render')
  // Deliberately not asserting whether `document.modelContext` exists: Chrome
  // for Testing shipped it between 149 and 152, and pinning either answer makes
  // this case a tripwire for the browser's release schedule rather than for our
  // code. What must hold either way is that the page renders and registration
  // is silent.
  const errors = (await consoleFor(TAB1, 2000)).filter((line) => line.startsWith('error:'))
  assert(errors.length === 0, 'registration logged an error')
})

await test('the agent badge is absent until a tool is called', async () => {
  await navigate(TAB1, '/app/')
  assert(await waitFor(TAB1, '[data-action=create]'), 'the page did not render')
  const badge = await evaluate(TAB1, `Boolean(document.querySelector('[data-agent-badge]'))`)
  // Nothing tells a page an agent connected, so a badge before any call would
  // be claiming something unobservable.
  equal(badge, false, 'badge shown with no calls')
})

await test('the tools register and answer a real executeTool call', async () => {
  await navigate(TAB1, '/app/')
  assert(await waitFor(TAB1, '[data-action=create]'), 'the page did not render')

  // cdp.ts turns WebMCP on in Chrome, so this drives the real
  // API against the tools the shipped bundle published at load. An older
  // browser is a precondition failure, not something to shim around — a
  // parallel code path would mean the suite never exercised the real one.
  const available = await evaluate(
    TAB1,
    `document.modelContext
       ? document.modelContext.getTools().then((t) => (t.length > 0 ? 'ok' : 'native but empty'))
       : 'no WebMCP — needs Chrome with WebMCP'`,
  )
  equal(available, 'ok', 'webmcp available')

  const listed = await evaluate(
    TAB1,
    `document.modelContext.getTools().then(t => JSON.stringify({
       count: t.length, names: t.map(x => x.name).sort(),
     }))`,
  )
  const { count, names } = JSON.parse(String(listed)) as { count: number; names: string[] }
  // A partial list is the concurrent-registration bug; agent-share saw three of
  // eight from a sequential batch.
  equal(count, 19, 'published tool count')
  assert(names.includes('send_broadcast'), 'send_broadcast missing')
  assert(names.includes('gossip_version'), 'gossip_version missing')

  // A tool that needs no gossip: proves a call round-trips and returns data.
  const version = await evaluate(
    TAB1,
    `document.modelContext.getTools()
       .then(t => document.modelContext.executeTool(t.find(x => x.name === 'gossip_version'), {}))
       .then(r => JSON.stringify(r))`,
  )
  const parsedVersion = toolResult(version)
  equal(parsedVersion['ok'], true, 'gossip_version ok')
  equal(parsedVersion['runtime'], 'browser', 'gossip_version runtime')

  // A tool that needs one: proves failure arrives as data, not as a throw.
  const refused = await evaluate(
    TAB1,
    `document.modelContext.getTools()
       .then(t => document.modelContext.executeTool(
         t.find(x => x.name === 'send_broadcast'), { text: 'hi' }))
       .then(r => JSON.stringify(r), e => JSON.stringify({ threw: e.message }))`,
  )
  const parsedRefused = toolResult(refused)
  assert(
    !parsedRefused['threw'],
    `send_broadcast threw instead of returning: ${String(parsedRefused['threw'])}`,
  )
  equal(parsedRefused['ok'], false, 'send_broadcast without a gossip')
  equal(parsedRefused['code'], 'no_session', 'failure code')
})

await test('a tool call raises the agent badge', async () => {
  // The badge is the page's only honest evidence an agent is here, and it must
  // appear from an invocation rather than from anything claiming a connection.
  assert(await waitFor(TAB1, '[data-agent-badge]', 5_000), 'badge never appeared after calls')
  const label = await evaluate(TAB1, `document.querySelector('[data-agent-badge]').textContent`)
  assert(String(label).includes('AGENT'), `unexpected badge: ${String(label)}`)
})

/**
 * The longest a first send may take to reach the other tab. One try, no retry:
 * a retry hid a first broadcast that was lost while the link to a new peer was
 * still forming.
 */
const FIRST_SEND_MS = 12_000

async function sendOnce(from: Tab, to: Tab, text: string): Promise<void> {
  // A window behind another one has its timers throttled, which is a delay of
  // the harness and not of the product.
  await from.bringToFront()
  await say(from, text)
  assert(
    await waitFor(to, `[data-text="${text}"]`, FIRST_SEND_MS),
    `the first send did not arrive within ${FIRST_SEND_MS} ms`,
  )
}

/** Type into the composer and press Enter, exactly as a person would. */
async function say(tab: Tab, text: string): Promise<void> {
  await evaluate(
    tab,
    `(() => {
      const field = document.querySelector('[data-field=composer]')
      field.value = ${JSON.stringify(text)}
      field.dispatchEvent(new Event('input', { bubbles: true }))
      field.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
    })()`,
  )
}

// ------------------------------------------------------- the acceptance test

console.log('\ntwo tabs on one gossip')

let roomMesh = ''
let TAB2: Tab

await test('tab 1 creates a gossip and lands on its room URL', async () => {
  await navigate(TAB1, '/app/')
  assert(await waitFor(TAB1, '[data-action=create]'), 'create button never appeared')
  await evaluate(TAB1, `document.querySelector('[data-action=create]').click()`)
  assert(await waitFor(TAB1, '[data-status=ready]', 60_000), 'never reached a room')
  const path = String(await evaluate(TAB1, 'location.pathname'))
  equal(path, '/app/', 'stayed on the one exported page')
  roomMesh = String(await evaluate(TAB1, `new URLSearchParams(location.search).get('mesh')`))
  assert(await isMeshId(roomMesh), `not a valid mesh id: ${roomMesh}`)
})

await test('tab 2 opens that URL and both rosters show the other', async () => {
  TAB2 = await openTab(`${BASE}/app/?mesh=${roomMesh}&nickname=tabtwo`)
  assert(await waitFor(TAB2, '[data-status=ready]', 60_000), 'tab 2 never joined')
  // Both directions, and awaited together: they poll different tabs, so running
  // them in series doubled the worst case for no reason.
  //
  // 90s is ~3x the measured warm convergence (15-30s). Raising it further does
  // not help: a mesh created seconds earlier has been observed not to converge
  // browser-to-browser at all, even at 150s, while a CLI peer joins the same
  // mesh instantly. That is a discovery problem in the client, not impatience
  // here — do not tune this number hoping it goes away.
  //
  // The wait is for each roster to HOLD the other tab by its name, not to have
  // exactly one entry: an extra member would otherwise hide a real link, and a
  // missing one would be reported under the wrong name. Tab 1 has a random
  // name, which its status element shows.
  const tab1Name = String(await evaluate(TAB1, `document.querySelector('[data-peers]').dataset.nickname`))
  const [two, one] = await Promise.all([
    waitFor(TAB2, `[data-roster*="${tab1Name}"]`, 90_000),
    waitFor(TAB1, '[data-roster*="tabtwo"]', 90_000),
  ])
  assert(two, 'tab 2 never saw tab 1')
  assert(one, 'tab 1 never saw tab 2')
})

await test('each tab runs one engine, so each roster has one entry', async () => {
  for (const tab of [TAB1, TAB2]) {
    const roster = await evaluate(tab, `document.querySelector('[data-peers]').dataset.roster`)
    equal(JSON.parse(String(roster)).length, 1, `roster entries in ${tab === TAB1 ? 'tab 1' : 'tab 2'}`)
  }
})

/**
 * The kinds of the selected candidate pairs of the open peer connections of a
 * tab, such as `host/host`. A pair that goes through a relay says `relay`.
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

await test('the two tabs talk over a direct WebRTC path, not a relay', async () => {
  for (const [name, tab] of [['tab 1', TAB1], ['tab 2', TAB2]] as const) {
    let kinds: string[] = []
    for (const end = Date.now() + 20_000; Date.now() < end && kinds.length === 0; await Bun.sleep(500)) {
      kinds = JSON.parse(String(await evaluate(tab, PAIR_KINDS))) as string[]
    }
    assert(kinds.length > 0, `${name} has no connected WebRTC path`)
    assert(
      kinds.every((kind) => !kind.includes('relay')),
      `${name} goes through a relay: ${kinds.join(', ')}`,
    )
  }
})

// A pair can be selected while the traffic goes through the iroh relay, which
// is a WebSocket and not an ICE candidate. So the bytes must grow on the pair.
/** How long the counters of the pair have to show the bytes of a message that already arrived. */
const PAIR_COUNTER_SETTLE_MS = 5_000

await test('a message sent in each direction travels over the WebRTC path', async () => {
  const text = 'x'.repeat(1000)
  for (const [from, to] of [[TAB1, TAB2], [TAB2, TAB1]] as const) {
    const before = Number(await evaluate(to, PAIR_BYTES_RECEIVED))
    await sendOnce(from, to, text)
    // The counters of the pair update about 250 ms after the text shows in the page, so one read
    // right after the send read 0 in 7 of 10 runs. The poll ends as soon as the bytes show.
    let grown = 0
    for (const end = Date.now() + PAIR_COUNTER_SETTLE_MS; Date.now() < end && grown < text.length; await Bun.sleep(250)) {
      grown = Number(await evaluate(to, PAIR_BYTES_RECEIVED)) - before
    }
    assert(grown >= text.length, `the receiving tab got ${grown} bytes on its WebRTC pair, for a ${text.length}-byte message`)
  }
})

await test('a message typed in tab 1 arrives in tab 2', async () => {
  await sendOnce(TAB1, TAB2, 'hello from tab one')
})

await test('a message typed in tab 2 arrives in tab 1', async () => {
  await sendOnce(TAB2, TAB1, 'and hello back')
})

/**
 * How many times tab 2 reloads, and how long tab 1 has to see its old name leave. Without
 * the `Left` of a goodbye, tab 1 keeps the name for the 90 s of the alive timeout.
 */
const RELOADS = Number(Bun.env['E2E_RELOADS'] ?? 5)
const LEFT_WITHIN_MS = 6_000
/**
 * The `Left` is a race against the end of the page: about 8 in 100 idle reloads miss it, by
 * design (the README of habilis-network). So the run reports how many arrived and fails only on a
 * pattern a race does not make: at least 3 misses and at least 40% of the reloads. A page with no
 * goodbye handler misses all of them.
 */
const MIN_MISSES_TO_FAIL = 3
const MISS_SHARE_TO_FAIL = 0.4

await test('a reload of tab 2 says goodbye, so tab 1 drops its old name', async () => {
  let name = 'tabtwo'
  let delivered = 0
  for (let round = 1; round <= RELOADS; round += 1) {
    const next = `reload${String(round).padStart(2, '0')}`
    await navigate(TAB2, `/app/?mesh=${roomMesh}&nickname=${next}`)
    const gone = await waitGone(TAB1, name, LEFT_WITHIN_MS)
    if (gone) delivered += 1
    console.log(`        round ${round}/${RELOADS}: ${name} ${gone ? 'left' : 'stayed'}`)
    name = next
    assert(await waitFor(TAB2, '[data-status=ready]', 60_000), `tab 2 never rejoined as ${name}`)
    assert(await waitFor(TAB1, `[data-roster*="${name}"]`, 90_000), `tab 1 never saw ${name}`)
  }
  console.log(`        goodbye delivered ${delivered}/${RELOADS}`)
  const missed = RELOADS - delivered
  assert(
    missed < MIN_MISSES_TO_FAIL || missed / RELOADS < MISS_SHARE_TO_FAIL,
    `goodbye delivered ${delivered} of ${RELOADS}: ${missed} missed`,
  )
})

await test('no tab panicked', async () => {
  // The console of each tab since it opened, not a window of it: a panic shows 24-30 s in.
  const panics = [TAB1, TAB2].filter((tab) => tab.console.some((line) => line.includes('panicked at'))).length
  equal(panics, 0, 'tabs that logged a panic')
})

// ---------------------------------------------------------------- summary

await Promise.all(opened.map((tab) => tab.close()))

const failed = results.filter((r) => !r.ok)
const pend = results.filter((r) => r.pending)
const passed = results.filter((r) => r.ok && !r.pending)

console.log(
  `\n${passed.length} passed, ${failed.length} failed, ${pend.length} pending\n`,
)

if (failed.length > 0) process.exit(1)
