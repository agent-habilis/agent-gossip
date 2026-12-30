// Runs the inbox page's script against a fake host and fake timers, so no browser is needed:
// `bun test crates/agent-gossip/src/mcp/apps/inbox.test.ts`.

import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import path from "node:path";

const HTML = readFileSync(path.join(import.meta.dir, "inbox.html"), "utf8");
const SCRIPT = HTML.slice(HTML.indexOf("<script>") + "<script>".length, HTML.indexOf("</script>")).replace(
  "{{VERSION}}",
  "0.0.0",
);

/** A cursor of the mock daemon: the event `seq` of it. */
const at = (seq: number) => `000000000000000a.${seq}`;

type Posted = { id?: number; method: string; params: any };
type Timer = { id: number; at: number; fn: () => void; every?: number };

function element() {
  return {
    innerHTML: "",
    textContent: "",
    className: "",
    hidden: true,
    style: { setProperty() {} },
    querySelectorAll: () => [],
  };
}

// The page with its host: `posted` is what it sent, `reply` answers one request, `tick` moves time.
function page() {
  const posted: Posted[] = [];
  let listener: (incoming: any) => void = () => {};
  let now = 0;
  let nextTimer = 1;
  let timers: Timer[] = [];
  const parent = { postMessage: (message: Posted) => posted.push(message) };
  const window = {
    parent,
    addEventListener: (_type: string, handler: (incoming: any) => void) => {
      listener = handler;
    },
  };
  const elements: Record<string, ReturnType<typeof element>> = {
    room: element(),
    list: element(),
    hint: element(),
  };
  const document = {
    getElementById: (id: string) => elements[id],
    documentElement: element(),
  };
  const setTimeout = (fn: () => void, ms: number) => {
    timers.push({ id: nextTimer, at: now + ms, fn });
    return nextTimer++;
  };
  const setInterval = (fn: () => void, ms: number) => {
    timers.push({ id: nextTimer, at: now + ms, fn, every: ms });
    return nextTimer++;
  };
  const clearTimeout = (id: number) => {
    timers = timers.filter((timer) => timer.id !== id);
  };
  const run = new Function(
    "window",
    "document",
    "setTimeout",
    "clearTimeout",
    "setInterval",
    `${SCRIPT}\nreturn { request, pending, room: () => room, render, handleInChat, decodePayload, MAX_PENDING, REQUEST_MS };`,
  );
  const inbox = run(window, document, setTimeout, clearTimeout, setInterval);
  const deliver = (data: any) => listener({ source: parent, data });
  const reply = (message: Posted, result: any) => deliver({ jsonrpc: "2.0", id: message.id, result });
  const tool = (result: any) => ({ structuredContent: result });
  const tick = (ms: number) => {
    const end = now + ms;
    for (;;) {
      const due = timers.filter((timer) => timer.at <= end).sort((left, right) => left.at - right.at)[0];
      if (!due) break;
      now = due.at;
      if (due.every) due.at += due.every;
      else timers = timers.filter((timer) => timer !== due);
      due.fn();
    }
    now = end;
  };
  const calls = (name: string) => posted.filter((message) => message.params?.name === name);
  return { inbox, posted, elements, deliver, reply, tool, tick, calls };
}

// A started inbox in one room, with the host able to take messages.
function started(pid = 7) {
  const host = page();
  host.reply(host.posted[0], { hostCapabilities: { message: {} } });
  host.reply(host.calls("list_gossips")[0], host.tool({ room: { gossip: "g1", name: "room", nickname: "me", peer_count: 1, pid } }));
  return host;
}

test("a dropped poll reply frees the room, so polling goes on", () => {
  const host = started();
  host.tick(4000);
  expect(host.calls("fetch_messages").length).toBe(1);
  host.tick(4000);
  expect(host.calls("fetch_messages").length).toBe(1);
  host.tick(host.inbox.REQUEST_MS);
  expect(host.calls("fetch_messages").length).toBe(2);
});

test("pending stays at its cap when the host answers nothing", () => {
  const host = page();
  const refused: any[] = [];
  for (let sent = 0; sent < host.inbox.MAX_PENDING * 10; sent++) {
    host.inbox.request("tools/call", {}, (message: any) => refused.push(message));
  }
  expect(host.inbox.pending.size).toBe(host.inbox.MAX_PENDING);
  expect(refused.length).toBe(host.inbox.MAX_PENDING * 10 - (host.inbox.MAX_PENDING - 1));
  host.tick(host.inbox.REQUEST_MS);
  expect(refused.length).toBe(host.inbox.MAX_PENDING * 10);
});

test("a slow room refresh is not sent again before it ends", () => {
  const host = page();
  host.reply(host.posted[0], {});
  host.tick(15000 * 3 - 1);
  expect(host.calls("list_gossips").length).toBe(2);
});

test("a new daemon of the room gets the cursor of the old one, which names that daemon", () => {
  const host = started(7);
  host.tick(4000);
  host.reply(host.calls("fetch_messages")[0], host.tool({ messages: [], current_cursor: at(50) }));
  expect(host.inbox.room().cursor).toBe(at(50));
  host.tick(11000);
  host.reply(host.calls("list_gossips").at(-1)!, host.tool({ room: { gossip: "g1", name: "room", nickname: "me", peer_count: 1, pid: 8 } }));
  expect(host.inbox.room().cursor).toBe(at(50));
});

test("the reply of the old daemon does not move the cursor", () => {
  const host = started(7);
  host.tick(4000);
  const stale = host.calls("fetch_messages")[0];
  host.deliver({ jsonrpc: "2.0", method: "ui/notifications/tool-result", params: host.tool({ room: { gossip: "g1", pid: 8 } }) });
  host.reply(stale, host.tool({ messages: [], current_cursor: at(50) }));
  expect(host.inbox.room().cursor).toBe("start");
  expect(host.inbox.room().inFlight).toBe(false);
});

test("an event of the new daemon is not fetched again when its pid comes later", () => {
  const host = started(7);
  host.tick(4000);
  // Daemon 8 took the place of daemon 7 and answers this poll, and the page does not know it yet.
  host.reply(host.calls("fetch_messages")[0], host.tool({ messages: [{ type: "msg", display: "hi" }], current_cursor: at(900) }));
  host.deliver({ jsonrpc: "2.0", method: "ui/notifications/tool-result", params: host.tool({ room: { gossip: "g1", pid: 8 } }) });
  host.tick(4000);
  expect(host.calls("fetch_messages").at(-1)!.params.arguments.after).toBe(at(900));
});

test("the first poll of a joined room counts when list_gossips names its pid meanwhile", () => {
  const host = page();
  host.reply(host.posted[0], {});
  const refresh = host.calls("list_gossips")[0];
  host.deliver({ jsonrpc: "2.0", method: "ui/notifications/tool-result", params: host.tool({ gossip: "g1", name: "room" }) });
  const first = host.calls("fetch_messages")[0];
  host.reply(refresh, host.tool({ room: { gossip: "g1", name: "room", pid: 7 } }));
  host.reply(first, host.tool({ messages: [{ type: "msg", display: "hi" }], current_cursor: at(1) }));
  expect(host.inbox.room().rows.length).toBe(1);
  expect(host.inbox.room().cursor).toBe(at(1));
});

test("handing a task leg to the chat names its task id", () => {
  const host = started();
  host.tick(4000);
  const task = { event: "task", display: "task message a -> b: hi", task_id: "t-42" };
  host.reply(host.calls("fetch_messages")[0], host.tool({ messages: [task], current_cursor: at(3) }));
  const row = host.inbox.room().rows[0];
  host.inbox.handleInChat(row.key);
  const handed = host.posted.filter((message) => message.method === "ui/message");
  expect(handed.length).toBe(1);
  expect(handed[0].params.content[0].text).toContain("task_id t-42");
});

test("a tool error is no payload", () => {
  const host = page();
  expect(host.inbox.decodePayload({ isError: true, structuredContent: { room: null } })).toBeNull();
});

test("the hint hides when the room on screen goes away", () => {
  const host = page();
  host.reply(host.posted[0], {});
  host.reply(host.calls("list_gossips")[0], host.tool({ room: { gossip: "g1", pid: 7 } }));
  host.tick(4000);
  host.reply(host.calls("fetch_messages")[0], host.tool({ messages: [{ type: "msg", display: "hi" }], current_cursor: at(1) }));
  expect(host.elements.hint.hidden).toBe(false);
  host.tick(11000);
  host.reply(host.calls("list_gossips").at(-1)!, host.tool({ room: null }));
  expect(host.elements.hint.hidden).toBe(true);
});

test("a room that a leave and a join replaced starts empty, and a late reply of the old one is dropped", () => {
  const host = started(7);
  host.tick(4000);
  host.reply(host.calls("fetch_messages")[0], host.tool({ messages: [{ type: "msg", display: "old" }], current_cursor: at(9) }));
  host.tick(4000);
  const late = host.calls("fetch_messages").at(-1)!;
  host.tick(7000);
  host.reply(host.calls("list_gossips").at(-1)!, host.tool({ room: { gossip: "g2", name: "next", pid: 11 } }));
  host.reply(late, host.tool({ messages: [{ type: "msg", display: "late" }], current_cursor: at(12) }));
  expect(host.inbox.room().gossip).toBe("g2");
  expect(host.inbox.room().rows.length).toBe(0);
  expect(host.inbox.room().cursor).toBe("start");
  expect(host.calls("fetch_messages").every((message) => !("gossip" in message.params.arguments))).toBe(true);
});
