use std::collections::BTreeSet;

use super::{AgentGossipServer, MCP_INSTRUCTIONS};
use crate::cli::agent::CLAUDE_CODE_PLUGIN;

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

/// The plugin skills drive the agent through these tools too, and a skill
/// that names a missing tool fails the same silent way.
#[test]
fn the_plugin_skills_name_only_tools_that_exist() {
    let tools = declared_tools();
    let mut unknown: Vec<String> = Vec::new();
    let skills = CLAUDE_CODE_PLUGIN
        .get_dir("skills")
        .expect("the plugin carries its skills");
    for skill in skills.dirs() {
        let skill_file = skill.path().join("SKILL.md");
        let Some(text) = skill
            .get_file(skill_file)
            .and_then(|file| file.contents_utf8())
        else {
            continue;
        };
        for chunk in text.split('`').skip(1).step_by(2) {
            let tool_shaped = chunk.contains('_')
                && chunk
                    .chars()
                    .all(|character| character.is_ascii_lowercase() || character == '_');
            if tool_shaped && !NOT_TOOLS.contains(&chunk) && !tools.contains(chunk) {
                unknown.push(format!("{}: {chunk}", skill.path().display()));
            }
        }
    }
    unknown.sort_unstable();
    unknown.dedup();
    assert!(
        unknown.is_empty(),
        "the plugin skills name tools that do not exist: {unknown:?}\ndeclared: {tools:?}"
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
