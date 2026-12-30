import {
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

/**
 * A style as the SGR codes of the terminal's own palette, so it follows the terminal's theme: pi's
 * `theme.fg` takes only theme keys. Each closes with the reset of its own kind, so a color that ends
 * inside a dim run leaves the dim on.
 */
const sgr = (open: number, close: number) => (text: string) => `\x1b[${open}m${text}\x1b[${close}m`;
export const red = sgr(31, 39);
export const green = sgr(32, 39);
export const yellow = sgr(33, 39);
export const blue = sgr(34, 39);
export const cyan = sgr(36, 39);
export const dim = sgr(2, 22);

export const TERMINAL: Paint = { accent: blue, dim, success: green, warning: yellow, error: red };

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
  room: RoomEntry | null,
  board: TaskBoard,
  hidden: Hidden,
  now: number,
  columns = 80,
  paint: Paint = PLAIN,
  tick = 0,
): string[] | undefined {
  const lines: string[] = [];
  if (room && !hidden.header) {
    const peers = room.peer_count ?? 1;
    const nick = room.nickname ? ` as ${paint.accent(formatNickRef(room.nickname))}` : '';
    const role = room.role ? ` · ${paint.accent(room.role)}` : '';
    lines.push(
      `💬 on ${paint.accent(formatRoomRef(room, 10))}${nick} with ${peers} ${peers === 1 ? 'peer' : 'peers'}${role}`,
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
        // A closed row stays dim, its nick too, but for its state, which reads at a glance: done green, ended red.
        const state = (row.task.status === 'done' ? paint.success : paint.error)(row.stateRest);
        lines.push(`${paint.dim(`${row.icon}${row.arrow}${row.nick}`)}${state}${paint.dim(row.label)}`);
        continue;
      }
      lines.push(
        `${row.icon}${row.arrow}${paint.accent(row.nick.trimEnd())}${row.nick.slice(row.nick.trimEnd().length)}${shimmer}${row.stateRest}${row.label}`,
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
 * A command from one of the server's playbooks (its MCP prompts), so pi runs the same brief as any MCP
 * client: `/gossip-<name>`, described by the playbook's first line. CRLF line ends read as LF.
 */
export function promptCommand(name: string, markdown: string): GossipCommand {
  const brief = markdown.replaceAll('\r\n', '\n').trim();
  const description = brief.split('\n', 1)[0]?.trim() ?? '';
  return { name: `gossip-${name}`, description, brief };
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
