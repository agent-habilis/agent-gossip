use rmcp::model::{
    ErrorData as McpError, GetSkillResult, ListSkillsResult, ReadResourceResult, ResourceContents,
    Skill, SkillFrontmatter, SkillResource, SkillResources,
};

use crate::cli::agent::SKILLS;

const SKILL_URI_PREFIX: &str = "skill://agent-gossip/";

/// Workflow playbooks served over MCP Skills (SEP-2640). Human browsing/admin
/// skills (`gossip-status`, `gossip-discover`, `gossip-create`, `gossip-join`,
/// `gossip-leave`) stay out of the MCP catalog because MCP tools, MCP Apps,
/// and client UIs cover them directly.
const MCP_WORKFLOW_SKILLS: &[&str] = &[
    "gossip-meta",
    "gossip-orchestrate",
    "gossip-review",
    "gossip-state",
    "gossip-task",
    "gossip-topology",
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
            let rel_path = format!("{name}/SKILL.md");
            let Some(file) = SKILLS.get_file(&rel_path) else {
                continue;
            };
            let Some(markdown) = file.contents_utf8() else {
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
