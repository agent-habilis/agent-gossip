use std::sync::LazyLock;

use rmcp::model::{
    ListResourcesResult, MetaObject, ReadResourceResult, Resource, ResourceContents, Tool,
};

pub(crate) const DISCOVER_APP_URI: &str = "ui://agent-gossip/discover.html";
pub(crate) const STATUS_APP_URI: &str = "ui://agent-gossip/status.html";
pub(crate) const INBOX_APP_URI: &str = "ui://agent-gossip/inbox.html";
const MCP_APP_MIME: &str = "text/html;profile=mcp-app";

// The version is filled in once, on first use, so the page stays one plain HTML file.
static INBOX_HTML: LazyLock<String> = LazyLock::new(|| {
    let (head, tail) = include_str!("apps/inbox.html")
        .split_once("{{VERSION}}")
        .expect("inbox.html holds one version placeholder, in its ui/initialize call");
    format!("{head}{}{tail}", env!("CARGO_PKG_VERSION"))
});

const DISCOVER_HTML: &str = concat!(
    r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>agent-gossip · Discover</title>
<style>
  :root { color-scheme: light dark; font-family: system-ui, -apple-system, sans-serif; }
  body { margin: 0; padding: 12px; font-size: 13px; }
  header { display: flex; gap: 8px; align-items: center; margin-bottom: 10px; }
  input { flex: 1; padding: 6px 8px; border: 1px solid currentColor; border-radius: 6px; background: transparent; color: inherit; }
  button { padding: 5px 10px; border-radius: 6px; border: 1px solid currentColor; background: transparent; color: inherit; cursor: pointer; }
  .row { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 8px 0; border-bottom: 1px solid rgba(128,128,128,.25); }
  .meta { opacity: .75; font-size: 12px; }
  .empty { opacity: .7; padding: 16px 0; text-align: center; }
</style></head><body>
<header>
  <input id="filter" placeholder="Filter gossips by name or id..." />
  <button id="refresh">Refresh</button>
</header>
<div id="status" class="meta" role="status"></div>
<div id="list" class="empty">Waiting for discovery results...</div>
<script>
  let rooms = [];
  const listEl = document.getElementById('list');
  const statusEl = document.getElementById('status');
  const joinIds = new Set();
  const filterEl = document.getElementById('filter');
  let initId = null;
  function post(method, params) {
    const id = Date.now() + Math.floor(Math.random() * 1000);
    window.parent.postMessage({ jsonrpc: '2.0', id, method, params }, '*');
    return id;
  }
  function notify(method, params) {
    window.parent.postMessage({ jsonrpc: '2.0', method, params }, '*');
  }
  // Room names and nicknames come from other peers, so each value is escaped before it enters the HTML.
  function esc(value) {
    return String(value ?? '').replace(/[&<>"']/g, ch => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[ch]);
  }
  function decodePayload(raw) {
    if (!raw || typeof raw !== 'object') return null;
    if (raw.structuredContent && typeof raw.structuredContent === 'object') return raw.structuredContent;
    if (Array.isArray(raw.content)) {
      const textItem = raw.content.find(c => c && c.type === 'text' && typeof c.text === 'string');
      if (textItem) {
        try { return JSON.parse(textItem.text); } catch { return null; }
      }
    }
    return raw;
  }
  function render() {
    const q = filterEl.value.trim().toLowerCase();
    const visible = rooms.filter(r => !q || (r.name || '').toLowerCase().includes(q) || (r.gossip || '').toLowerCase().includes(q));
    if (!visible.length) { listEl.className = 'empty'; listEl.textContent = 'No matching gossips.'; return; }
    listEl.className = '';
    listEl.innerHTML = visible.map(r => `
      <div class="row">
        <div>
          <strong>${esc(r.name || r.gossip)}</strong> ${r.password ? '🔒' : ''}
          <div class="meta">${esc(r.peers ?? 0)} peers · ${esc((r.gossip || '').slice(0, 12))}…</div>
        </div>
        <button data-join="${esc(r.gossip)}">Join</button>
      </div>`).join('');
    listEl.querySelectorAll('button[data-join]').forEach(btn => {
      btn.onclick = () => {
        statusEl.textContent = 'Joining...';
        joinIds.add(post('tools/call', { name: 'join_gossip', arguments: { gossip: btn.dataset.join } }));
      };
    });
  }
  filterEl.oninput = render;
  document.getElementById('refresh').onclick = () => post('tools/call', { name: 'discover_gossips', arguments: {} });
  window.addEventListener('message', (ev) => {
    if (ev.source !== window.parent) return;
    const msg = ev.data || {};
    if (initId !== null && msg.id === initId && msg.result) {
      initId = null;
      notify('ui/notifications/initialized', {});
      return;
    }
    // A join that failed says why, and for a protected room the error gives the command to run in a
    // terminal. The text goes in as text, so nothing in it runs.
    if (joinIds.delete(msg.id)) {
      const failed = msg.error || (msg.result && msg.result.isError);
      if (failed) {
        const textItem = msg.result && Array.isArray(msg.result.content)
          ? msg.result.content.find(c => c && c.type === 'text' && typeof c.text === 'string')
          : null;
        const reason = msg.error ? msg.error.message : (textItem ? textItem.text : 'unknown error');
        statusEl.textContent = 'Join failed: ' + reason;
      } else {
        const joined = decodePayload(msg.result) || {};
        statusEl.textContent = 'Joined ' + (joined.name || joined.gossip || 'the gossip') + '.';
      }
      return;
    }
    // A notification carries the `CallToolResult` as its params; a reply to our own call, as its result.
    const raw = msg.method === 'ui/notifications/tool-result' ? msg.params : msg.result;
    const payload = decodePayload(raw);
    if (payload && Array.isArray(payload.gossips)) { rooms = payload.gossips; render(); }
  });
  initId = post('ui/initialize', { protocolVersion: '2026-01-26', appInfo: { name: 'agent-gossip', version: '"#,
    env!("CARGO_PKG_VERSION"),
    r#"' }, appCapabilities: {} });
</script></body></html>"#
);

const STATUS_HTML: &str = concat!(
    r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>agent-gossip · Active Gossips</title>
<style>
  :root { color-scheme: light dark; font-family: system-ui, -apple-system, sans-serif; }
  body { margin: 0; padding: 12px; font-size: 13px; }
  .row { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 8px 0; border-bottom: 1px solid rgba(128,128,128,.25); }
  .meta { opacity: .75; font-size: 12px; }
  button { padding: 4px 8px; border-radius: 6px; border: 1px solid currentColor; background: transparent; color: inherit; cursor: pointer; }
  .empty { opacity: .7; padding: 16px 0; text-align: center; }
</style></head><body>
<div id="root" class="empty">Waiting for gossip status...</div>
<script>
  const root = document.getElementById('root');
  let initId = null;
  const leaveIds = new Set();
  function post(method, params) {
    const id = Date.now() + Math.floor(Math.random() * 1000);
    window.parent.postMessage({ jsonrpc: '2.0', id, method, params }, '*');
    return id;
  }
  function notify(method, params) {
    window.parent.postMessage({ jsonrpc: '2.0', method, params }, '*');
  }
  // Room names and nicknames come from other peers, so each value is escaped before it enters the HTML.
  function esc(value) {
    return String(value ?? '').replace(/[&<>"']/g, ch => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[ch]);
  }
  function decodePayload(raw) {
    if (!raw || typeof raw !== 'object') return null;
    if (raw.structuredContent && typeof raw.structuredContent === 'object') return raw.structuredContent;
    if (Array.isArray(raw.content)) {
      const textItem = raw.content.find(c => c && c.type === 'text' && typeof c.text === 'string');
      if (textItem) {
        try { return JSON.parse(textItem.text); } catch { return null; }
      }
    }
    return raw;
  }
  function render(data) {
    const items = Array.isArray(data.gossips) ? data.gossips : (data.gossip ? [data] : []);
    if (!items.length) { root.className = 'empty'; root.textContent = 'No active gossips.'; return; }
    root.className = '';
    root.innerHTML = items.map(g => `
      <div class="row">
        <div>
          <strong>${esc(g.name || g.gossip)}</strong> <span class="meta">as ${esc(g.nickname || 'peer')}</span>
          <div class="meta">${esc(g.peer_count ?? 1)} peers · ${esc((g.gossip || '').slice(0, 12))}…</div>
        </div>
        <button data-leave="${esc(g.gossip)}">Leave</button>
      </div>`).join('');
    root.querySelectorAll('button[data-leave]').forEach(btn => {
      btn.onclick = () => leaveIds.add(post('tools/call', { name: 'leave_gossip', arguments: { gossip: btn.dataset.leave } }));
    });
  }
  window.addEventListener('message', (ev) => {
    if (ev.source !== window.parent) return;
    const msg = ev.data || {};
    if (initId !== null && msg.id === initId && msg.result) {
      initId = null;
      notify('ui/notifications/initialized', {});
      return;
    }
    // A notification carries the `CallToolResult` as its params; a reply to our own call, as its result.
    const raw = msg.method === 'ui/notifications/tool-result' ? msg.params : msg.result;
    if (leaveIds.delete(msg.id)) {
      post('tools/call', { name: 'list_gossips', arguments: {} });
      return;
    }
    const payload = decodePayload(raw);
    if (payload && (Array.isArray(payload.gossips) || payload.gossip)) render(payload);
  });
  initId = post('ui/initialize', { protocolVersion: '2026-01-26', appInfo: { name: 'agent-gossip', version: '"#,
    env!("CARGO_PKG_VERSION"),
    r#"' }, appCapabilities: {} });
</script></body></html>"#
);

pub(crate) fn list_resources() -> ListResourcesResult {
    let discover_base = Resource::new(DISCOVER_APP_URI, "discover-gossips-ui")
        .with_title("Discover Gossips")
        .with_description("Interactive filterable directory of advertised gossips (MCP App).");
    let discover = discover_base
        .with_mime_type(MCP_APP_MIME)
        .with_size(DISCOVER_HTML.len() as u64);

    let status_base = Resource::new(STATUS_APP_URI, "gossip-status-ui")
        .with_title("Active Gossips & Peers")
        .with_description(
            "Interactive list of active gossips, peers, and quick actions (MCP App).",
        );
    let status = status_base
        .with_mime_type(MCP_APP_MIME)
        .with_size(STATUS_HTML.len() as u64);

    let inbox_base = Resource::new(INBOX_APP_URI, "gossip-inbox-ui")
        .with_title("Gossip Inbox")
        .with_description(
            "Live inbox of this session's rooms, with a button that hands a message to the chat (MCP App).",
        );
    let inbox = inbox_base
        .with_mime_type(MCP_APP_MIME)
        .with_size(INBOX_HTML.len() as u64);

    ListResourcesResult::with_all_items(vec![discover, status, inbox])
}

pub(crate) fn read_resource(uri: &str) -> Option<ReadResourceResult> {
    let html = match uri {
        DISCOVER_APP_URI => DISCOVER_HTML.to_owned(),
        STATUS_APP_URI => STATUS_HTML.to_owned(),
        INBOX_APP_URI => INBOX_HTML.clone(),
        _ => return None,
    };
    let content = ResourceContents::text(html, uri).with_mime_type(MCP_APP_MIME);
    Some(ReadResourceResult::new(vec![content]))
}

pub(crate) fn attach_tool_ui_meta(tools: &mut [Tool]) {
    for tool in tools {
        let uri = match tool.name.as_ref() {
            "discover_gossips" => Some(DISCOVER_APP_URI),
            "list_gossips" | "gossip_info" => Some(STATUS_APP_URI),
            "open_inbox" | "create_gossip" | "join_gossip" | "topic_gossip" => Some(INBOX_APP_URI),
            _ => None,
        };
        if let Some(resource_uri) = uri {
            let meta = tool.meta.get_or_insert_with(MetaObject::new);
            meta.insert(
                "ui".to_owned(),
                serde_json::json!({ "resourceUri": resource_uri }),
            );
            // Antigravity also offers the inbox from its side pane and sidebar; other hosts ignore the key.
            if tool.name == "open_inbox" {
                meta.insert(
                    "com.google.antigravity/ui".to_owned(),
                    serde_json::json!({ "entrypoints": [
                        { "type": "aux_pane", "title": "Gossip inbox" },
                        { "type": "global", "title": "Gossip inbox" },
                    ] }),
                );
            }
        }
    }
}
