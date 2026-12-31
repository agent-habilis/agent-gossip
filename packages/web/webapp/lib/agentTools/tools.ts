/**
 * The tools this page publishes: those of the CLI's stdio MCP server, name for
 * name, with its descriptions and schemas, which `mcp_tools.json` holds. A test
 * of the server fails when that file differs from it.
 *
 * That correspondence is the point: an agent that knows `agent-gossip mcp`
 * knows this tab, and instructions written for one drive the other. A tool that
 * acts on a room is run by the wasm client with the code of the server. Where a
 * tab cannot do what the server does, the tool says why.
 */

import {
  NO_DIRECTORY,
  createGossip,
  joinGossip,
  leaveGossip,
  topicGossip,
} from './lifecycle.ts'
import served from './mcp_tools.json'
import { fail, guard, ok, type ToolResult } from './result.ts'
import { activeSession } from './session.ts'

type Execute = (input: Record<string, unknown>) => Promise<ToolResult<object>>

/**
 * `Bun.build`'s `define` is a textual substitution, so the identifier exists
 * only in a built bundle — under `bun test` it is simply undeclared. The
 * `typeof` guard survives substitution (it becomes `typeof "0.8.0"`), which a
 * bare `??` would not.
 */
const VERSION = typeof __APP_VERSION__ === 'undefined' ? 'dev' : __APP_VERSION__

const MANUAL_PATH = typeof __MANUAL_PATH__ === 'undefined' ? '/app/manual.txt' : __MANUAL_PATH__

/** The manual is its own file, so that a page that nobody asks about it never loads it. */
async function readManual(): Promise<object> {
  const response = await fetch(MANUAL_PATH)
  if (!response.ok) throw new Error(`could not load the manual: ${response.status}`)
  return { manual: await response.text() }
}

const NO_ROOM = 'not in a gossip — open a room first'

const local = (run: (input: Record<string, unknown>) => Promise<object>): Execute => {
  return (input) => guard(async () => ok(await run(input ?? {})))
}

/** A tool of the room: the client checks the arguments and shapes the answer, as the server does. */
const inRoom = (name: string): Execute => {
  return (input) =>
    guard(async () => {
      const session = activeSession()
      if (!session) return fail('no_session', NO_ROOM)
      return (await session.tool(name, input ?? {})) as ToolResult<object>
    })
}

/** As `inRoom`, but with no room the answer is that there is none, as the server's is. */
const roomOrNone = (name: string): Execute => {
  return async (input) =>
    activeSession() ? inRoom(name)(input) : ok({ room: null })
}

export const EXECUTE: Readonly<Record<string, Execute>> = {
  list_gossips: roomOrNone('list_gossips'),
  open_inbox: roomOrNone('open_inbox'),
  create_gossip: local(createGossip),
  join_gossip: local(joinGossip),
  topic_gossip: local(topicGossip),
  leave_gossip: local(leaveGossip),
  discover_gossips: () => Promise.resolve(fail('unsupported', NO_DIRECTORY)),
  gossip_version: () => Promise.resolve(ok({ version: VERSION })),
  gossip_manual: local(readManual),
}

/** What differs in a tab, after the server's words. */
export const IN_A_TAB: Readonly<Record<string, string>> = {
  create_gossip:
    ' In a browser tab the gossip is reached through the relay, and the tab shows its room. A password stays in the memory of the page only, so a reload asks for it again.',
  join_gossip:
    ' In a browser tab pass `password` here: there is no terminal. The tab shows the room. A password stays in the memory of the page only, so a reload asks for it again.',
  topic_gossip: ' In a browser tab the tab shows the room.',
  discover_gossips: ' Not possible in a browser tab.',
}

export const READ_ONLY = new Set([
  'list_gossips',
  'open_inbox',
  'gossip_info',
  'gossip_topology',
  'ping',
  'gossip_version',
  'gossip_manual',
  'get_state',
  'get_meta',
])

/** The answer holds what a peer wrote: a message, a document, a nickname or a gossip name. */
export const UNTRUSTED = new Set([
  'fetch_messages',
  'get_state',
  'get_meta',
  'a2a_call',
  'gossip_info',
  'gossip_topology',
  'ping',
  'list_gossips',
  'open_inbox',
  'create_gossip',
  'join_gossip',
  'topic_gossip',
])

export const TOOLS: readonly ModelContextTool[] = served.map(
  ({ name, description, inputSchema }) => ({
    name,
    description: `${description}${IN_A_TAB[name] ?? ''}`,
    inputSchema,
    annotations: {
      ...(READ_ONLY.has(name) ? { readOnlyHint: true } : {}),
      ...(UNTRUSTED.has(name) ? { untrustedContentHint: true } : {}),
    },
    execute: EXECUTE[name] ?? inRoom(name),
  }),
)
