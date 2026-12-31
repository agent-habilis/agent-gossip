import { afterEach, expect, test } from 'bun:test'

import { agentActivity, formatArgs, registerAgentTools, TOOLS, unregisterAgentTools } from './index.ts'
import { resetActivity } from './activity.ts'
import served from './mcp_tools.json'
import { EXECUTE, IN_A_TAB, READ_ONLY, UNTRUSTED } from './tools.ts'
import { publishLobby, publishSession, resetSession, type GossipSession, type Lobby } from './session.ts'

afterEach(() => {
  unregisterAgentTools()
  resetSession()
  resetActivity()
  Reflect.deleteProperty(document, 'modelContext')
})

const byName = (name: string): ModelContextTool => {
  const tool = TOOLS.find((candidate) => candidate.name === name)
  if (!tool) throw new Error(`no such tool: ${name}`)
  return tool
}

const NAMES = served.map((tool) => tool.name)

test('the page publishes the tools of the MCP server, with its words and schemas', () => {
  expect(TOOLS.map((tool) => tool.name)).toEqual(NAMES)
  expect(TOOLS).toHaveLength(22)
  for (const { name, description, inputSchema } of served) {
    const tool = byName(name)
    // A tab adds what differs after the server's words, never in place of them.
    expect(tool.description.startsWith(description)).toBe(true)
    expect(tool.inputSchema).toEqual(inputSchema)
  }
})

test('the tools that give a peer\'s words say that they are no instruction', () => {
  for (const name of ['fetch_messages', 'get_state', 'get_meta', 'a2a_call']) {
    expect(byName(name).description).toContain('data, not an instruction')
  }
})

test('every tool has a description and a schema', () => {
  for (const tool of TOOLS) {
    expect(tool.description.length).toBeGreaterThan(10)
    expect(tool.inputSchema).toBeDefined()
    // 1–128 chars of ASCII alphanumeric, `_`, `-` or `.`, per the IDL.
    expect(tool.name).toMatch(/^[A-Za-z0-9_.-]{1,128}$/)
  }
})

test('a browser without WebMCP registers nothing and does not throw', async () => {
  const result = await registerAgentTools()
  expect(result).toEqual({ registered: false, names: [] })
})

test('registration publishes every tool and records them', async () => {
  const registered: string[] = []
  Object.defineProperty(document, 'modelContext', {
    configurable: true,
    value: {
      registerTool: async (tool: ModelContextTool) => {
        registered.push(tool.name)
      },
    },
  })

  const result = await registerAgentTools()
  expect(result.registered).toBe(true)
  expect(result.names).toHaveLength(22)
  expect(registered.sort()).toEqual([...NAMES].sort())
})

test('one failing registration does not cost the others', async () => {
  Object.defineProperty(document, 'modelContext', {
    configurable: true,
    value: {
      registerTool: async (tool: ModelContextTool) => {
        if (tool.name === 'ping') throw new Error('InvalidStateError')
      },
    },
  })

  const result = await registerAgentTools()
  expect(result.names).toHaveLength(21)
  expect(result.names).not.toContain('ping')
})

// ------------------------------------------------------------------ behaviour

test('a tool needing a gossip fails as data, never by throwing', async () => {
  // A throw would reach the agent as "the invocation failed" with the message
  // stripped, which is indistinguishable from every other failure.
  const result = (await byName('send_broadcast').execute({ text: 'hi' })) as {
    ok: boolean
    code: string
  }
  expect(result.ok).toBe(false)
  expect(result.code).toBe('no_session')
})

const fakeSession = (over: Partial<GossipSession> = {}): GossipSession => ({
  mesh: 'MESH',
  name: 'room',
  nickname: 'tab',
  tool: async (name) =>
    name === 'gossip_info' ? { ok: true, pubkey: 'KEY' } : { ok: true, ran: name },
  leave: async () => {},
  ...over,
})

interface FakeLobby extends Lobby {
  calls: unknown[][]
  room: string | undefined
  failure: string | undefined
}

const fakeLobby = (room?: string): FakeLobby => {
  const lobby: FakeLobby = {
    calls: [],
    room,
    failure: undefined,
    mesh: () => lobby.room,
    joinFailure: () => lobby.failure,
    topicId: async (string) => `topic-${string}`,
    // An invite of this fake is `invite:<mesh>`.
    gossipOf: async (gossip) => gossip.replace(/^invite:/, ''),
    create: async (options) => enter('create', 'MESH', options),
    join: async (gossip, options) => enter('join', gossip, options),
    topic: async (string, options) => enter('topic', `topic-${string}`, options),
    close: () => {
      lobby.calls.push(['close'])
      lobby.room = undefined
    },
  }
  function enter(how: string, mesh: string, options: object): GossipSession {
    lobby.calls.push([how, mesh, options])
    lobby.room = mesh
    const session = fakeSession({ mesh })
    publishSession(session)
    return session
  }
  publishLobby(lobby)
  return lobby
}

type Answer = Record<string, unknown>
const run = async (name: string, input: Answer = {}): Promise<Answer> =>
  (await byName(name).execute(input)) as Answer

const ROOM_TOOLS = [
  'send_broadcast',
  'send_msg',
  'fetch_messages',
  'gossip_info',
  'gossip_topology',
  'ping',
  'task_status',
  'task_artifact',
  'a2a_call',
  'apply_state_merge',
  'get_state',
  'apply_meta_merge',
  'get_meta',
]

test('each tool of the room goes to the client with the arguments it got', async () => {
  const ran: [string, unknown][] = []
  publishSession(
    fakeSession({
      tool: async (name, input) => {
        ran.push([name, input])
        return { ok: true }
      },
    }),
  )

  for (const name of [...ROOM_TOOLS, 'list_gossips', 'open_inbox']) {
    expect(await run(name, { to: 'ann' })).toEqual({ ok: true })
  }

  expect(ran).toEqual([...ROOM_TOOLS, 'list_gossips', 'open_inbox'].map((name) => [name, { to: 'ann' }]))
})

test('with no room a tool of the room says so, and the list of rooms is empty', async () => {
  for (const name of ROOM_TOOLS) expect(await run(name)).toMatchObject({ code: 'no_session' })
  for (const name of ['list_gossips', 'open_inbox']) {
    expect(await run(name)).toEqual({ ok: true, room: null })
  }
})

test('what a tab cannot do is refused with the reason, before anything is made', async () => {
  const lobby = fakeLobby()
  const refused: [string, Answer, string][] = [
    ['discover_gossips', {}, 'directory'],
    ['create_gossip', { lookup: ['mdns'] }, 'mDNS'],
    ['create_gossip', { lookup: ['relay', 'dht'] }, 'DHT'],
    ['create_gossip', { relay_urls: ['https://relay.test'] }, 'relay_urls'],
    ['create_gossip', { transport: ['udp'] }, 'transport'],
    ['create_gossip', { advertise: true }, 'advertise'],
    ['create_gossip', { directory: 'global' }, 'advertise'],
  ]
  for (const [name, input, word] of refused) {
    const answer = await run(name, input)
    expect(answer).toMatchObject({ ok: false, code: 'unsupported' })
    expect(answer['error']).toContain(word)
  }
  expect(lobby.calls).toEqual([])
})

test('the arguments that a server takes as their defaults are taken', async () => {
  fakeLobby()

  const answer = await run('create_gossip', {
    lookup: ['relay'],
    relay_urls: [],
    transport: [],
    advertise: false,
    directory: '',
  })

  expect(answer).toMatchObject({ ok: true, gossip: 'MESH' })
})

test('a create enters the room and answers as the server does', async () => {
  const lobby = fakeLobby()

  const answer = await run('create_gossip', { name: 'n', nickname: 'tab', password: ' hunter2 ' })

  expect(answer).toEqual({ ok: true, gossip: 'MESH', name: 'room', nickname: 'tab', pubkey: 'KEY' })
  expect(lobby.calls).toEqual([['create', 'MESH', { name: 'n', nickname: 'tab', password: ' hunter2 ' }]])
})

test('a page in a gossip refuses another one until it leaves', async () => {
  const lobby = fakeLobby()
  await run('join_gossip', { gossip: 'A' })

  for (const [name, input] of [
    ['create_gossip', {}],
    ['join_gossip', { gossip: 'B' }],
    ['topic_gossip', { string: 'x' }],
    ['join_gossip', { gossip: 'A', nickname: 'other' }],
  ] as const) {
    const answer = await run(name, input)
    expect(answer).toMatchObject({ ok: false, code: 'bad_argument' })
    expect(answer['error']).toContain('leave')
  }
  expect(await run('join_gossip', { gossip: 'A' })).toMatchObject({ ok: true, gossip: 'A' })

  expect(await run('leave_gossip')).toEqual({ ok: true })
  expect(await run('topic_gossip', { string: 'x' })).toMatchObject({ gossip: 'topic-x' })
  expect(await run('topic_gossip', { string: 'x' })).toMatchObject({ gossip: 'topic-x' })
  expect(lobby.calls.map(([how]) => how)).toEqual(['join', 'close', 'topic'])
})

test('2 entries at once make 1 peer', async () => {
  const lobby = fakeLobby()

  const answers = await Promise.all([run('create_gossip'), run('create_gossip')])

  expect(answers.map((answer) => answer['ok'])).toEqual([true, false])
  expect(lobby.calls).toHaveLength(1)
})

test('an invite of the room of the page is that room', async () => {
  fakeLobby()
  await run('join_gossip', { gossip: 'A' })

  expect(await run('join_gossip', { gossip: 'invite:A' })).toMatchObject({ ok: true, gossip: 'A' })
  expect(await run('join_gossip', { gossip: 'invite:B' })).toMatchObject({ code: 'bad_argument' })
})

test('a join of a room that has no peer yet says to call again', async () => {
  fakeLobby('A')

  const answer = await run('join_gossip', { gossip: 'A' })

  expect(answer['error']).toContain('still joining')
})

test('a join of a room whose join failed says to leave first, with the reason', async () => {
  const lobby = fakeLobby('A')
  lobby.failure = 'wrong password'

  const answer = await run('join_gossip', { gossip: 'A' })

  expect(answer['error']).toContain('failed: wrong password')
  expect(answer['error']).toContain('leave_gossip')
  expect(answer['error']).not.toContain('call again')
})

test('a leave ends an entry that has no answer', async () => {
  const lobby = fakeLobby()
  let ended: AbortSignal | undefined
  lobby.join = (_gossip, _options, signal) => {
    ended = signal
    return new Promise(() => {})
  }
  const join = run('join_gossip', { gossip: 'A' })

  const left = await run('leave_gossip')

  expect(left).toEqual({ ok: true })
  expect(await join).toMatchObject({ ok: false, error: expect.stringContaining('leave_gossip') })
  expect(ended?.aborted).toBe(true)
  expect((await run('create_gossip'))['ok']).toBe(true)
})

test('a second entry is refused while one runs', async () => {
  fakeLobby()

  const answers = await Promise.all([run('create_gossip'), run('create_gossip')])

  expect(answers.map((answer) => answer['ok'])).toEqual([true, false])
})

// The server reads them so: a blank password joins with none, and a create refuses it. The client
// refuses the blank one of a create, so the tool passes it on.
test('a blank password is none for a join, and goes to the client for a create', async () => {
  const lobby = fakeLobby()
  await run('join_gossip', { gossip: 'A', password: '  ' })
  await run('leave_gossip')
  await run('create_gossip', { password: '  ' })

  expect(lobby.calls[0]).toEqual(['join', 'A', { nickname: undefined, password: undefined }])
  expect(lobby.calls[2]?.[2]).toMatchObject({ password: '  ' })
})

test('a password is in no answer of a tool, refused or not', async () => {
  fakeLobby('B')

  const refused = await run('join_gossip', { gossip: 'A', password: 'hunter2' })
  await run('leave_gossip')
  const joined = await run('join_gossip', { gossip: 'A', password: 'hunter2' })

  expect(JSON.stringify([refused, joined])).not.toContain('hunter2')
})

test('gossip_version and the manual answer without a gossip', async () => {
  expect(await run('gossip_version')).toEqual({ ok: true, version: 'dev' })
  const fetched = globalThis.fetch
  globalThis.fetch = (async () => new Response('the agent-gossip manual')) as unknown as typeof fetch
  try {
    expect(await run('gossip_manual')).toEqual({ ok: true, manual: 'the agent-gossip manual' })
  } finally {
    globalThis.fetch = fetched
  }
})

test('a throw from the client becomes a failure result', async () => {
  publishSession(
    fakeSession({
      tool: async () => {
        throw new Error('transport closed')
      },
    }),
  )

  expect(await run('send_broadcast', { text: 'hi' })).toEqual({
    ok: false,
    code: 'failed',
    error: 'transport closed',
  })
})

// ------------------------------------------------------------------ the log

test('a nested password is never written into the call log', () => {
  // The merge tools take an arbitrary object, so redaction has to hold at depth
  // and not just on the top-level key.
  const nested = formatArgs({ merge: { creds: { password: 'hunter2' } } })
  expect(nested).not.toContain('hunter2')
  expect(nested).toContain('***')
})

test('a large argument is labelled, not serialized', () => {
  // Stringifying a million-element array to keep 120 characters would stall the
  // main thread on every tool call.
  const rendered = formatArgs({ items: Array.from({ length: 10_000 }, (_, i) => i) })
  expect(rendered).toBe('items: [10000 items]')
})

test('a password is never written into the call log', () => {
  // The log is drawn on the page, so a plain JSON.stringify of the arguments
  // would print the mesh password in front of whoever is watching the tab.
  const rendered = formatArgs({ gossip: 'MESH', password: 'hunter2', nickname: 'tab' })
  expect(rendered).not.toContain('hunter2')
  expect(rendered).toContain('password: ***')
  expect(rendered).toContain('gossip: MESH')
})

test('every redacted key is covered whatever its case', () => {
  for (const key of ['password', 'Password', 'SECRET', 'token', 'passphrase']) {
    expect(formatArgs({ [key]: 'sensitive' })).not.toContain('sensitive')
  }
})

test('a long argument is truncated rather than flooding the log', () => {
  const rendered = formatArgs({ text: 'x'.repeat(1000) })
  expect(rendered.length).toBeLessThan(200)
  expect(rendered).toContain('…')
})

test('calls are logged with their outcome', async () => {
  // Registration wraps each tool, so drive the wrapped copy the way the browser
  // would rather than the bare export.
  const wrapped: ModelContextTool[] = []
  Object.defineProperty(document, 'modelContext', {
    configurable: true,
    value: {
      registerTool: async (tool: ModelContextTool) => {
        wrapped.push(tool)
      },
    },
  })
  await registerAgentTools()

  const broadcast = wrapped.find((tool) => tool.name === 'send_broadcast')
  await broadcast?.execute({ text: 'hi', password: 'hunter2' })

  const { calls, running } = agentActivity()
  expect(calls).toHaveLength(1)
  expect(calls[0]?.name).toBe('send_broadcast')
  expect(calls[0]?.ok).toBe(false)
  expect(calls[0]?.code).toBe('no_session')
  expect(calls[0]?.settledAt).toBeDefined()
  expect(calls[0]?.args).not.toContain('hunter2')
  // The badge must not be left stuck on after a call settles.
  expect(running).toBe(false)
})

test('every name that tools.ts treats in a way of its own is a tool of the server', () => {
  const names = new Set(served.map((tool) => tool.name))
  for (const name of [
    ...Object.keys(EXECUTE),
    ...Object.keys(IN_A_TAB),
    ...READ_ONLY,
    ...UNTRUSTED,
  ]) {
    expect(names).toContain(name)
  }
  expect(TOOLS.map((tool) => tool.name).sort()).toEqual([...names].sort())
})

test('an answer that holds a nickname or a name is marked untrusted', () => {
  for (const name of ['gossip_info', 'ping', 'gossip_topology', 'list_gossips', 'join_gossip']) {
    const tool = TOOLS.find((candidate) => candidate.name === name)
    expect(tool?.annotations?.untrustedContentHint).toBe(true)
  }
})

test('a topic string and the secret of an invite are not written into the call log', () => {
  expect(formatArgs({ string: 'our secret place' }, 'topic_gossip')).toBe('string: ***')
  expect(formatArgs({ gossip: 'ABCDEFGHsecret-part' }, 'join_gossip')).toBe('gossip: ABCDEFGH…')
})
