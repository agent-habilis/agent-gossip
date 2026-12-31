use std::collections::BTreeSet;

use super::{AgentGossipServer, MCP_INSTRUCTIONS};

fn declared_tools() -> BTreeSet<String> {
    let tools = AgentGossipServer::tool_router().list_all();
    tools
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect()
}

/// Identifiers in `MCP_INSTRUCTIONS` that look like a tool but name a JSON
/// field, an event kind, or a CLI flag instead. Anything tool-shaped that is
/// not here has to be a real tool.
const NOT_TOOLS: &[&str] = &[
    // event kinds
    "broadcast_dropped",
    "peer_return",
    "peer_timeout",
    "ping_report",
    "task_progress",
    // JSON fields
    "task_id",
    "peer_count",
    "state_file",
    "last_seen",
    "bell_command",
    "bell_instruction",
    // task states
    "input_required",
    "auth_required",
];

/// The instructions are the agent's map of this server. A tool named there
/// that does not exist sends every MCP agent down a dead end, and the agent
/// has no way to tell — the call just fails.
///
/// This is how `send_task` survived: it was never a tool, the tool
/// descriptions in this same file documented the real flow, and nothing
/// compared the two.
#[test]
fn the_instructions_name_only_tools_that_exist() {
    let tools = declared_tools();
    let mut unknown: Vec<&str> = Vec::new();
    let code_spans = MCP_INSTRUCTIONS.split('`').skip(1).step_by(2);
    for chunk in code_spans {
        let tool_shaped = chunk.contains('_')
            && chunk
                .chars()
                .all(|character| character.is_ascii_lowercase() || character == '_');
        if tool_shaped && !NOT_TOOLS.contains(&chunk) && !tools.contains(chunk) {
            unknown.push(chunk);
        }
    }
    unknown.sort_unstable();
    unknown.dedup();
    assert!(
        unknown.is_empty(),
        "the instructions name tools that do not exist: {unknown:?}\ndeclared: {tools:?}"
    );
}

/// The playbooks drive the agent through these tools too, and one that names a missing tool fails
/// the same silent way.
#[test]
fn the_playbooks_name_only_tools_that_exist() {
    let tools = declared_tools();
    let mut unknown: Vec<String> = Vec::new();
    let playbooks = [
        ("orchestrate", include_str!("prompts/orchestrate.md")),
        ("receive", include_str!("prompts/receive.md")),
        ("review", include_str!("prompts/review.md")),
        ("task", include_str!("prompts/task.md")),
    ];
    for (name, text) in playbooks {
        for chunk in text.split('`').skip(1).step_by(2) {
            let tool_shaped = chunk.contains('_')
                && chunk
                    .chars()
                    .all(|character| character.is_ascii_lowercase() || character == '_');
            if tool_shaped && !NOT_TOOLS.contains(&chunk) && !tools.contains(chunk) {
                unknown.push(format!("{name}: {chunk}"));
            }
        }
    }
    unknown.sort_unstable();
    unknown.dedup();
    assert!(
        unknown.is_empty(),
        "the playbooks name tools that do not exist: {unknown:?}\ndeclared: {tools:?}"
    );
}

/// The module doc is the list a reader trusts before running anything, and
/// it drifted twice over: a stale count and a tool it never gained an entry
/// for.
#[test]
fn the_module_doc_lists_every_tool() {
    let source = include_str!("mod.rs");
    let header: Vec<&str> = source
        .lines()
        .take_while(|line| line.starts_with("//!"))
        .collect();
    let doc = header.join("\n");
    let tools = declared_tools();
    for tool in &tools {
        assert!(
            doc.contains(&format!("`{tool}`")),
            "an undocumented tool is invisible to anyone reading the module header, so each declared tool needs an entry"
        );
    }
    let spelled = ["eighteen", "nineteen", "twenty-one", "twenty-two", "twenty"]
        .into_iter()
        .find(|word| doc.contains(*word))
        .expect("the module doc spells out how many tools there are");
    let expected = match tools.len() {
        18 => "eighteen",
        19 => "nineteen",
        20 => "twenty",
        21 => "twenty-one",
        22 => "twenty-two",
        other => panic!("no spelled-out numeral for {other} tools — update this test"),
    };
    assert_eq!(
        spelled,
        expected,
        "the module doc says {spelled} tools; there are {}",
        tools.len()
    );
}

// Weak models pick from a list far better than from prose: the method and the state are enums.
#[test]
fn the_call_method_and_the_task_state_are_schema_enums() {
    let tools = AgentGossipServer::tool_router().list_all();
    let schema_of = |name: &str| {
        let tool = tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("the server serves {name}"));
        serde_json::Value::Object((*tool.input_schema).clone())
    };
    let methods = &schema_of("a2a_call")["properties"]["method"]["enum"];
    assert!(
        methods
            .as_array()
            .is_some_and(|list| list.iter().any(|item| item == "GetTask")),
        "a2a_call lists its methods: {methods}"
    );
    let states = &schema_of("task_status")["properties"]["state"]["enum"];
    assert!(
        states
            .as_array()
            .is_some_and(|list| list.iter().any(|item| item == "input-required")),
        "task_status lists its states: {states}"
    );
    let merge = &schema_of("apply_state_merge")["properties"]["merge"]["type"];
    assert_eq!(
        merge, "object",
        "a typed merge keeps models from sending it as text"
    );
}

/// A session is in one gossip, so a tool never picks a room: only `join_gossip` names one, as the
/// gossip to join.
#[test]
fn only_the_join_tool_takes_a_gossip_argument() {
    let tools = AgentGossipServer::tool_router().list_all();
    let mut takes_gossip: Vec<String> = tools
        .into_iter()
        .filter(|tool| {
            let properties = tool.input_schema.get("properties");
            properties.is_some_and(|properties| properties.get("gossip").is_some())
        })
        .map(|tool| tool.name.to_string())
        .collect();
    takes_gossip.sort_unstable();
    assert_eq!(
        takes_gossip,
        ["join_gossip"],
        "a gossip argument on any other tool would ask the agent to choose a room"
    );
}

/// A page offers these tools with the words and the schemas of this server, which it reads from 1
/// file. A file that differs is written again beside the old one, to be moved over it.
#[test]
fn the_tool_file_of_the_web_page_matches_the_server() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/web/webapp/lib/agentTools/mcp_tools.json");
    let mut tools = AgentGossipServer::tool_router().list_all();
    tools.sort_by(|left, right| left.name.cmp(&right.name));
    let rows: Vec<serde_json::Value> = tools
        .iter()
        .map(|tool| {
            serde_json::json!({
                "name": tool.name,
                "description": tool.description,
                "inputSchema": tool.input_schema,
            })
        })
        .collect();
    let mut wanted = serde_json::to_string_pretty(&rows).expect("tool rows are plain JSON");
    wanted.push('\n');
    let written = std::fs::read_to_string(&path).unwrap_or_default();
    if written != wanted {
        let next = path.with_extension("json.new");
        std::fs::write(&next, wanted).expect("the webapp folder is in this repository");
        panic!(
            "the tools of the web page differ from the MCP server: move {} over {}",
            next.display(),
            path.display()
        );
    }
}
