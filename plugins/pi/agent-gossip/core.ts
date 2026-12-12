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
  isHiddenByEnv,
  selectVisibleTasks,
  shouldHideCompletedTasks,
  splitShimmerSegments,
  waveBand,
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

/** The server's own name of a gossip tool: pi's prefix taken off. */
export function shortToolName(name: string): string {
  return name.startsWith(GOSSIP_TOOL_PREFIX) ? name.slice(GOSSIP_TOOL_PREFIX.length) : name;
}

export interface Paint {
  accent: (text: string) => string;
  dim: (text: string) => string;
  success: (text: string) => string;
  warning: (text: string) => string;
  error: (text: string) => string;
}

const PLAIN: Paint = {
  accent: (text) => text,
  dim: (text) => text,
  success: (text) => text,
  warning: (text) => text,
  error: (text) => text,
};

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
  tick = 0,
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
    for (const row of layoutTaskRows(visible, columns, tick)) {
      // The wave runs over the bar or the state's word alone, so the peer and label read still.
      const band = paint[waveBand(row.task)];
      const shimmer = splitShimmerSegments(row.stateShimmer, row.tick)
        .map((segment) => (segment.lit ? band(segment.text) : segment.text))
        .join('');
      if (row.task.status !== 'open') {
        // Dim runs with no accent inside: an accented nick would reset the color and leave the rest bright. A closed
        // row stays gray but for its state, which reads at a glance: done green, dropped red.
        const state = (row.task.status === 'done' ? paint.success : paint.error)(row.stateRest);
        lines.push(`${paint.dim(`${row.icon}${row.nick}`)}${state}${paint.dim(row.label)}`);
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
  // A checkout with CRLF line ends (git's autocrlf on Windows) must still give every command.
  const match = /^---\r?\n([\s\S]*?)\r?\n---\r?\n([\s\S]*)$/.exec(markdown);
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

export { type Segment, codeSpans, formatToolSummary, noticeSegments, paintSegments } from './gossip-core';
