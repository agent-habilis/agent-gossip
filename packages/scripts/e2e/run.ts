/**
 * End-to-end tests: the built site on its own server, in a real headless Chrome.
 *
 * Separate from `bun test` on purpose: these need a build, a browser and the internet, since two
 * browsers find each other through a public relay. `--no-build` reuses `web/out/`.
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
 * The engine panics in a browser when a peer opens a unicast connection:
 * https://github.com/agent-habilis/habilis-network/issues/146
 */
const KNOWN_PANIC = /unicast_acceptor\.rs.*no reactor running/s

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

/**
 * Send until the other side shows it. Gossip gives no delivery guarantee, and a broadcast sent
 * while the link to a new peer still forms is lost. The attempt count is printed, so a change
 * from 1 to 3 stays visible.
 */
async function sayUntilSeen(from: Browser, to: Browser, text: string): Promise<void> {
  for (let attempt = 1; attempt <= 3; attempt += 1) {
    await from.enter('[data-field=composer]', text)
    const seen = await to.see(`[data-text="${text}"]`, 12_000).then(
      () => true,
      () => false,
    )
    if (seen) {
      if (attempt > 1) console.log(`        (took ${attempt} attempts)`)
      return
    }
  }
  throw new Error(`never arrived: ${text}`)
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

async function frontDoor(tab: Browser): Promise<void> {
  await test('the front door offers create and join, with no console error', async () => {
    await tab.goto(`${BASE}/app/`)
    await tab.see('[data-action=create]')
    await tab.see('[data-action=join]')
    await Bun.sleep(1_000)
    equal(tab.errors.join('\n'), '', 'console errors')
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

async function twoBrowsers(one: Browser, two: Browser): Promise<void> {
  await test('one browser creates a gossip, and another joins it by its URL', async () => {
    await one.goto(`${BASE}/app/`)
    await one.click('[data-action=create]')
    await one.see('[data-status=ready]', 60_000)
    const mesh = await one.evaluate<string>(`new URLSearchParams(location.search).get('mesh')`)
    assert(await isMeshId(mesh), `not a valid mesh id: ${mesh}`)
    await two.goto(`${BASE}/app/?mesh=${mesh}`)
    await Promise.all([one, two].map((tab) => tab.see('[data-peers="1"]', 90_000)))
  })

  await test('messages cross in both directions', async () => {
    await sayUntilSeen(one, two, 'hello from one')
    await sayUntilSeen(two, one, 'and hello back')
  })

  await test('the room logs no console error but the known panic', async () => {
    // The first error of each tab only: a panic aborts the wasm in the middle of a borrow, so it
    // causes the errors after it.
    const first = [one, two].flatMap((tab) => tab.errors.slice(0, 1))
    const unknown = first.find((error) => !KNOWN_PANIC.test(error))
    assert(unknown === undefined, `a new error: ${unknown?.slice(0, 300)}`)
    assert(first.length > 0, 'the known panic is gone: delete KNOWN_PANIC, and assert no error here')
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
  for (const name of ['one', 'two']) browsers.push(await Browser.launch(join(profiles, name)))
  const [one, two] = browsers
  assert(one && two, 'both browsers start')
  await frontDoor(one)
  await webmcp(one)
  await twoBrowsers(one, two)
} finally {
  await stop()
}

console.log(`\n${passed} passed, ${failed} failed`)
process.exit(failed === 0 ? 0 : 1)
