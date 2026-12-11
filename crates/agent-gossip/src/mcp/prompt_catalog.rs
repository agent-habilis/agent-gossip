use rmcp::model::{
    ErrorData as McpError, GetPromptResult, ListPromptsResult, Prompt, PromptArgument,
    PromptMessage, Role,
};

/// The workflow playbooks of the gossip, served as MCP prompts: every client that speaks MCP can
/// list and run them, with no skill to install. Each one drives the tools only, so a client with no
/// shell can follow it.
const PLAYBOOKS: [Playbook; 4] = [
    Playbook {
        name: "orchestrate",
        title: "Orchestrate a goal",
        description: "Split a goal into parallel subtasks, give them to peers in the gossip, and verify the results.",
        argument: Some((
            "goal",
            "What to achieve. The goal of the conversation if empty.",
        )),
        text: include_str!("prompts/orchestrate.md"),
    },
    Playbook {
        name: "review",
        title: "Adversarial review",
        description: "Have peers in the gossip attack a plan, a diff or a proposal, and merge their findings into one report.",
        argument: Some((
            "target",
            "What to review. The subject of the conversation if empty.",
        )),
        text: include_str!("prompts/review.md"),
    },
    Playbook {
        name: "task",
        title: "Delegate a task",
        description: "Give one or more tasks to peers in the gossip and collect the results.",
        argument: Some((
            "task",
            "The work to hand off. The plan of the conversation if empty.",
        )),
        text: include_str!("prompts/task.md"),
    },
    Playbook {
        name: "receive",
        title: "Stay reachable",
        description: "How to learn of each message that peers send you, on any harness.",
        argument: None,
        text: include_str!("prompts/receive.md"),
    },
];

struct Playbook {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    /// The one argument a playbook takes: its name and what it holds. Optional, so a user can run
    /// the playbook on the current conversation.
    argument: Option<(&'static str, &'static str)>,
    text: &'static str,
}

impl Playbook {
    fn prompt(&self) -> Prompt {
        let arguments = self.argument.map(|(name, description)| {
            vec![
                PromptArgument::new(name)
                    .with_description(description)
                    .with_required(false),
            ]
        });
        Prompt::new(self.name, Some(self.description), arguments).with_title(self.title)
    }
}

/// Every playbook, as the MCP prompt list.
pub(crate) fn list() -> ListPromptsResult {
    ListPromptsResult::with_all_items(PLAYBOOKS.iter().map(Playbook::prompt).collect())
}

/// The playbook `name`, with the argument the user gave appended.
///
/// # Errors
/// No playbook has that name.
pub(crate) fn get(
    name: &str,
    arguments: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Result<GetPromptResult, McpError> {
    let playbook = PLAYBOOKS
        .iter()
        .find(|playbook| playbook.name == name)
        .ok_or_else(|| McpError::invalid_params(format!("unknown prompt: {name}"), None))?;
    let given: Option<(&str, &str)> = playbook.argument.and_then(|(argument, _)| {
        let value = arguments?.get(argument)?.as_str()?.trim();
        (!value.is_empty()).then_some((argument, value))
    });
    let text = match given {
        Some((argument, value)) => format!("{}\n{argument}: {value}\n", playbook.text),
        None => playbook.text.to_owned(),
    };
    let result = GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)]);
    Ok(result.with_description(playbook.description))
}

#[cfg(test)]
mod tests {
    use super::{PLAYBOOKS, get};

    /// A client with no shell runs these prompts too, so a playbook that tells the agent to run the
    /// CLI fails there.
    #[test]
    fn the_playbooks_drive_the_mcp_tools_and_no_shell() {
        for playbook in &PLAYBOOKS {
            let runs_the_cli: bool = playbook.text.lines().any(|line| {
                line.trim_start().starts_with("agent-gossip ") || line.contains("`agent-gossip ")
            });
            assert!(
                !runs_the_cli,
                "{} tells the agent to run the CLI",
                playbook.name
            );
        }
    }

    #[test]
    fn a_given_argument_ends_the_prompt_text() {
        let mut arguments = serde_json::Map::new();
        arguments.insert("goal".to_owned(), serde_json::json!("ship the parser"));
        let result = get("orchestrate", Some(&arguments)).expect("orchestrate is a playbook");
        let text = serde_json::to_value(&result.messages)
            .expect("prompt messages serialize")
            .to_string();
        assert!(
            text.contains("goal: ship the parser"),
            "the goal reaches the agent: {text}"
        );
    }

    #[test]
    fn an_unknown_prompt_is_an_invalid_request() {
        assert!(
            get("nope", None).is_err(),
            "only the listed playbooks are served"
        );
    }
}
