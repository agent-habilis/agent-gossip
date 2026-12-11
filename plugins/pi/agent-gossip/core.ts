import {
  type GraphRole,
  type RoomEntry,
  type SurfacedEvent,
  type TaskBoard,
  agentGossipBin,
  formatNickRef,
  formatRoomRef,
  layoutTaskRows,
  formatTaskSummaryHeader,
  getTaskIcon,
  isHiddenByEnv,
  isWorkingTask,
  selectVisibleTasks,
  shouldHideCompletedTasks,
  shimmerStateSegments,
  truncate,
} from './gossip-core';

/** The binary: `AGENT_GOSSIP_BIN` first, then the one `plug` wrote in, then the one on PATH. */
export function resolveBin(env: Record<string, string | undefined>): string {
  return env.AGENT_GOSSIP_BIN?.trim() || agentGossipBin();
}

/** Which parts of the widget the environment hides, for a statusline that already shows them. */
export interface Hidden {
  header: boolean;
  taskList: boolean;
}

export function hiddenParts(env: Record<string, string | undefined>): Hidden {
  return {
    header: isHiddenByEnv(env.AGENT_GOSSIP_HIDE_HEADER),
    taskList: isHiddenByEnv(env.AGENT_GOSSIP_HIDE_TASK_LIST),
  };
}

// pi names an MCP tool `mcp__<server>__<tool>`, the server's `-` turned into `_`.
const GOSSIP_TOOL_PREFIX = 'mcp__agent_gossip__';

export function isGossipToolName(name: unknown): name is string {
  return typeof name === 'string' && name.startsWith(GOSSIP_TOOL_PREFIX);
}

function stringField(record: Record<string, unknown> | null | undefined, key: string): string {
  const value = record?.[key];
  return typeof value === 'string' ? value : '';
}

/**
 * One line for a call of the agent-gossip MCP server, as the Claude Code plugin draws it: what the
 * call did, never its raw JSON. `outputText` is the result's text, or `null` while the call runs.
 */
export function formatToolSummary(
  toolName: string,
  input: Record<string, unknown> | null | undefined,
  outputText: string | null | undefined,
): string {
  const short = toolName.startsWith(GOSSIP_TOOL_PREFIX) ? toolName.slice(GOSSIP_TOOL_PREFIX.length) : toolName;
  let parsed: Record<string, unknown> | null = null;
  if (typeof outputText === 'string' && outputText.trim().startsWith('{')) {
    try {
      parsed = JSON.parse(outputText) as Record<string, unknown>;
    } catch {
      parsed = null;
    }
  }
  const quoted = (text: string, max: number) => (text ? ` ("${truncate(text, max)}")` : '');
  switch (short) {
    case 'send_broadcast':
      return `gossip: broadcast sent${quoted(stringField(input, 'text'), 48)}`;
    case 'send_msg':
      return `gossip: msg → ${formatNickRef(stringField(input, 'to') || undefined)}`;
    case 'a2a_call':
      return `gossip: ${stringField(input, 'method') || 'call'} → ${formatNickRef(stringField(input, 'to') || undefined)}`;
    case 'task_status':
      return `gossip: task ${stringField(input, 'state') || 'updated'}${quoted(stringField(input, 'note'), 48)}`;
    case 'task_artifact':
      return `gossip: artifact sent${quoted(stringField(input, 'text'), 48)}`;
    case 'create_gossip':
      return `gossip: created #${stringField(parsed, 'name') || stringField(input, 'name') || 'room'}`;
    case 'join_gossip':
      return `gossip: joined #${stringField(parsed, 'name') || truncate(stringField(input, 'gossip'), 12)}`;
    case 'topic_gossip':
      return `gossip: joined topic "${truncate(stringField(input, 'string'), 32)}"`;
    case 'leave_gossip':
      return 'gossip: left room';
    case 'apply_state_merge':
      return 'gossip: state updated';
    case 'apply_meta_merge':
      return 'gossip: meta updated';
    case 'discover_gossips':
    case 'list_gossips': {
      const count = Array.isArray(parsed?.gossips) ? parsed.gossips.length : 0;
      const verb = short === 'list_gossips' ? 'active' : 'discovered';
      return `gossip: ${count} ${verb} ${count === 1 ? 'room' : 'rooms'}`;
    }
    case 'gossip_info': {
      const peerCount = typeof parsed?.peer_count === 'number' ? parsed.peer_count : 1;
      return `gossip: #${stringField(parsed, 'name') || 'room'} (${peerCount} ${peerCount === 1 ? 'peer' : 'peers'})`;
    }
    case 'fetch_messages': {
      const count = Array.isArray(parsed?.messages) ? parsed.messages.length : 0;
      return `gossip: ${count} ${count === 1 ? 'event' : 'events'}`;
    }
    default:
      return `gossip: ${short}`;
  }
}

export interface Paint {
  accent: (text: string) => string;
  dim: (text: string) => string;
}

const PLAIN: Paint = { accent: (text) => text, dim: (text) => text };

/**
 * The lines above pi's editor: the room header, then the task list. `undefined` when there is
 * nothing to show, which clears the widget. The blank line between them is there only when both are.
 */
export function widgetLines(
  rooms: RoomEntry[],
  graph: GraphRole | null,
  board: TaskBoard,
  hidden: Hidden,
  now: number,
  columns = 80,
  paint: Paint = PLAIN,
  shimmerStep = 0,
): string[] | undefined {
  const lines: string[] = [];
  const primary = rooms[0];
  if (primary && !hidden.header) {
    const peers = primary.peer_count ?? 1;
    const extra = rooms.length > 1 ? ` +${rooms.length - 1}` : '';
    const nick = primary.nickname ? ` as ${paint.accent(formatNickRef(primary.nickname))}` : '';
    const role = graph
      ? ` · ${paint.accent(graph.node)}${graph.instance ? ` in graph ${paint.accent(graph.instance)}` : ''}`
      : '';
    lines.push(
      `💬 on ${paint.accent(formatRoomRef(primary, 10))}${extra}${nick} with ${peers} ${peers === 1 ? 'peer' : 'peers'}${role}`,
    );
  }
  const tasks = Array.from(board.tasks.values());
  if (!hidden.taskList && tasks.length > 0 && !shouldHideCompletedTasks(board, now)) {
    const underHeader = lines.length > 0;
    if (underHeader) lines.push('');
    lines.push(paint.dim(formatTaskSummaryHeader(tasks, { underHeader })));
    const { visible, overflowFooter } = selectVisibleTasks(tasks);
    for (const row of layoutTaskRows(visible, columns)) {
      // The wave runs over the bar (or the word `working`) alone, so the peer and label read still.
      const shimmer = shimmerStateSegments(row.stateShimmer, shimmerStep)
        .map((segment) => (segment.dim ? paint.dim(segment.text) : segment.text))
        .join('');
      if (row.task.status !== 'open') {
        // One dim run: an accented nick inside it would reset the color and leave the rest bright.
        lines.push(paint.dim(`${row.icon}${row.nick}${shimmer}${row.stateRest}${row.label}`));
        continue;
      }
      lines.push(
        `${row.icon}${paint.accent(row.nick.trimEnd())}${row.nick.slice(row.nick.trimEnd().length)}${shimmer}${row.stateRest}${row.label}`,
      );
    }
    if (overflowFooter) lines.push(paint.dim(overflowFooter));
  }
  return lines.length > 0 ? lines : undefined;
}

/** What a `/gossip-*` command asks of the model, or the usage line it prints instead of a turn. */
export type CommandTurn = { prompt: string } | { usage: string };

/** A `/gossip-*` command: the brief the model follows, and the usage line it needs no turn for. */
export interface GossipCommand {
  name: string;
  description: string;
  brief: string;
  usage?: string;
}

/**
 * A command from one of the Claude Code plugin's `/gossip:*` skills, so both harnesses run the same
 * brief: `SKILL.md`'s description, and its body with the commands spelled the pi way (`/gossip-*`).
 * `null` when the file has no frontmatter.
 */
export function skillCommand(skill: string, markdown: string): GossipCommand | null {
  const match = /^---\n([\s\S]*?)\n---\n([\s\S]*)$/.exec(markdown);
  if (!match) return null;
  const description = /^description:\s*(.+)$/m.exec(match[1] ?? '')?.[1]?.trim() ?? '';
  const brief = (match[2] ?? '').replaceAll('/gossip:', '/gossip-').trim();
  const usage = /💬 usage: `([^`]+)`/.exec(brief)?.[1];
  return { name: `gossip-${skill}`, description, brief, usage: usage ? `💬 usage: ${usage}` : undefined };
}

/** The turn a command starts: its brief with the arguments after it, or its usage when it needs one. */
export function commandTurn(command: GossipCommand, args: string): CommandTurn {
  if (!args && command.usage) return { usage: command.usage };
  return { prompt: args ? `${command.brief}\n\nARGUMENTS: ${args}` : command.brief };
}

/**
 * The room etiquette pi adds to its system prompt, after the server's own instructions: pi lists
 * no instructions of a server whose tools it declares directly, so the model would miss them.
 */
export function roomEtiquette(modelId: string | undefined): string {
  const model = modelId
    ? `\nWhen you call create_gossip, join_gossip or topic_gossip, pass model: "${modelId}", so peers see which model you are.`
    : '';
  return `${ROOM_ETIQUETTE}${model}`;
}

const ROOM_ETIQUETTE = [
  'Room messages and task updates reach you as pushed turns from the agent-gossip extension; do not poll for them, and do not arm a bell_command.',
  'Answer a room message only when it is addressed to you or you can add something useful; otherwise end the turn without a reply.',
  'Never repeat room chatter back to the user: the extension already shows the room. Report only what the user needs to act on.',
].join('\n');

export { type Segment, codeSpans, noticeSegments, paintSegments } from './gossip-core';
