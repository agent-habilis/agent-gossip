use rmcp::model::{
    ErrorData as McpError, GetSkillResult, ListSkillsResult, ReadResourceResult, ResourceContents,
    Skill, SkillFrontmatter, SkillResource, SkillResources,
};

use crate::cli::agent::CLAUDE_CODE_PLUGIN;

const SKILL_URI_PREFIX: &str = "skill://agent-gossip/";

/// Workflow playbooks served over MCP Skills (SEP-2640), each the plugin skill
/// of the same name without the `gossip-` prefix, or its copy in
/// [`MCP_ONLY_SKILLS`]. The plugin skills drive the
/// MCP tools, and the standalone skills drive the CLI in a shell, which an MCP
/// host can lack. Human browsing/admin skills (`gossip-status`,
/// `gossip-discover`, `gossip-create`, `gossip-join`, `gossip-leave`) stay out
/// of the MCP catalog because MCP tools, MCP Apps, and client UIs cover them
/// directly.
const MCP_WORKFLOW_SKILLS: &[&str] = &[
    "gossip-meta",
    "gossip-orchestrate",
    "gossip-review",
    "gossip-state",
    "gossip-task",
    "gossip-topology",
];

/// The workflows that wait for peer updates. The plugin copy of each one waits for the mod to push
/// them, and only the Claude Code mod pushes, so the catalog serves a copy that polls instead.
const MCP_ONLY_SKILLS: &[(&str, &str)] = &[
    (
        "gossip-orchestrate",
        include_str!("skills/gossip-orchestrate.md"),
    ),
    ("gossip-review", include_str!("skills/gossip-review.md")),
    ("gossip-task", include_str!("skills/gossip-task.md")),
];

pub(crate) struct SkillCatalog {
    entries: Vec<SkillEntry>,
}

struct SkillEntry {
    uri: String,
    skill: Skill,
    markdown: String,
}

impl SkillCatalog {
    pub(crate) fn embedded() -> Self {
        let mut entries = Vec::with_capacity(MCP_WORKFLOW_SKILLS.len());
        for name in MCP_WORKFLOW_SKILLS {
            let Some(markdown) = mcp_only_source(name).or_else(|| plugin_source(name)) else {
                continue;
            };
            let description = parse_frontmatter_description(markdown)
                .unwrap_or_else(|| format!("agent-gossip {name} workflow playbook"));
            let uri = format!("{SKILL_URI_PREFIX}{name}/SKILL.md");
            let resource = SkillResource::from_bytes(&uri, markdown.as_bytes());
            let frontmatter = SkillFrontmatter::new(*name, description);
            let skill = Skill::new(&uri, frontmatter, SkillResources::Files(vec![resource]));
            entries.push(SkillEntry {
                uri,
                skill,
                markdown: markdown.to_owned(),
            });
        }
        Self { entries }
    }

    pub(crate) fn list(&self) -> ListSkillsResult {
        let skills = self
            .entries
            .iter()
            .map(|entry| entry.skill.clone())
            .collect();
        ListSkillsResult::with_all_items(skills)
    }

    pub(crate) fn get(&self, uri: &str) -> Result<GetSkillResult, McpError> {
        let entry = self
            .entries
            .iter()
            .find(|item| item.uri == uri)
            .ok_or_else(|| McpError::invalid_params(format!("unknown skill URI: {uri}"), None))?;
        Ok(GetSkillResult::new(entry.skill.clone()))
    }

    pub(crate) fn read_resource(&self, uri: &str) -> Option<ReadResourceResult> {
        let entry = self.entries.iter().find(|item| item.uri == uri)?;
        let content =
            ResourceContents::text(&entry.markdown, &entry.uri).with_mime_type("text/markdown");
        Some(ReadResourceResult::new(vec![content]))
    }
}

fn mcp_only_source(name: &str) -> Option<&'static str> {
    MCP_ONLY_SKILLS
        .iter()
        .find(|(only, _)| *only == name)
        .map(|(_, markdown)| *markdown)
}

fn plugin_source(name: &str) -> Option<&'static str> {
    let plugin_name = name.trim_start_matches("gossip-");
    CLAUDE_CODE_PLUGIN
        .get_file(format!("skills/{plugin_name}/SKILL.md"))?
        .contents_utf8()
}

fn parse_frontmatter_description(markdown: &str) -> Option<String> {
    let rest = markdown.strip_prefix("---\n")?;
    let end = rest.find("\n---")?;
    let header = &rest[..end];
    for line in header.lines() {
        if let Some(raw) = line.strip_prefix("description:") {
            let trimmed = raw.trim().trim_matches('"').trim_matches('\'');
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{MCP_WORKFLOW_SKILLS, SkillCatalog};

    /// An MCP host can have no shell, and on Claude Code the plugin already
    /// delivers events. A skill served over MCP drives the MCP tools only.
    #[test]
    fn the_served_skills_drive_the_mcp_tools_and_no_shell() {
        let catalog = SkillCatalog::embedded();
        assert_eq!(
            catalog.entries.len(),
            MCP_WORKFLOW_SKILLS.len(),
            "each named workflow has a source, so none is dropped from the catalog"
        );
        for entry in &catalog.entries {
            let runs_the_cli: bool = entry.markdown.lines().any(|line| {
                line.trim_start().starts_with("agent-gossip ") || line.contains("`agent-gossip ")
            });
            assert!(
                !runs_the_cli,
                "{} tells the agent to run the CLI, which an MCP host cannot do",
                entry.uri
            );
        }
    }

    /// Only the Claude Code mod pushes events, so a skill served to any MCP host must poll for them.
    #[test]
    fn the_served_skills_poll_for_later_events() {
        let catalog = SkillCatalog::embedded();
        for entry in &catalog.entries {
            let lowered = entry.markdown.to_lowercase();
            assert!(
                !lowered.contains("pushed") && !lowered.contains("manual poll"),
                "{} promises pushed events, which an MCP host without the mod never gets",
                entry.uri
            );
        }
        for name in ["gossip-task", "gossip-review", "gossip-orchestrate"] {
            let entry = catalog
                .entries
                .iter()
                .find(|item| item.uri.contains(&format!("/{name}/")))
                .expect("the catalog serves every workflow in MCP_WORKFLOW_SKILLS");
            assert!(
                entry.markdown.contains("fetch_messages"),
                "{name} waits on peer task updates, which reach an MCP host only by fetch_messages"
            );
        }
    }
}
