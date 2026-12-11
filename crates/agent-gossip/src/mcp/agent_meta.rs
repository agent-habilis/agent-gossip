use std::path::Path;

use habilis_network::protocol::Nickname;
use rmcp::model::Implementation;
use serde::Serialize;

/// What the agent says about itself in the meta channel of a room it joins, so peers and status
/// lines see what runs behind a nickname. The binary cannot know the model, so only an agent that
/// names it reports it. The harness is the MCP client that calls.
#[derive(Debug)]
pub(crate) struct AgentMeta {
    model: Option<String>,
    harness: Option<String>,
    arrival: Arrival,
}

/// The entry as it goes into the meta channel: the agent's own words, and the host and folder
/// this server runs in, which the harness started in the agent's project.
#[derive(Debug, Serialize)]
struct MetaEntry<'meta> {
    nickname: &'meta str,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<&'meta str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    harness: Option<&'meta str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<&'static str>,
}

/// Whether a join started the member or found it already in the room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arrival {
    /// A new member starts `idle`.
    New,
    /// A member already in the room keeps the status it set, such as `busy`.
    Again,
}

impl AgentMeta {
    pub(crate) fn of(model: Option<String>, client: Option<&Implementation>) -> Self {
        // A client that sends a blank title still names itself by its `name`.
        let harness = client.and_then(|info| {
            non_blank(info.title.clone()).or_else(|| non_blank(Some(info.name.clone())))
        });
        Self {
            model: non_blank(model),
            harness,
            arrival: Arrival::New,
        }
    }

    /// The same words, for a member that a join found already in the room.
    pub(crate) fn again(self) -> Self {
        Self {
            arrival: Arrival::Again,
            ..self
        }
    }

    /// The merge that writes the entry of the member `nickname`.
    pub(crate) fn merge_for(&self, nickname: &Nickname) -> serde_json::Value {
        let home = std::env::var_os("HOME");
        let cwd = std::env::current_dir()
            .ok()
            .map(|dir| crate::status::home_path_in(&dir, home.as_deref().map(Path::new)));
        let entry = MetaEntry {
            nickname: nickname.as_str(),
            model: self.model.as_deref(),
            harness: self.harness.as_deref(),
            host: short_hostname(),
            cwd,
            status: (self.arrival == Arrival::New).then_some("idle"),
        };
        serde_json::to_value(entry).expect("the entry holds only strings, which always serialize")
    }
}

/// The host as `hostname -s` prints it: the domain adds nothing a peer on a laptop needs.
fn short_hostname() -> Option<String> {
    let uname = rustix::system::uname();
    let full = uname.nodename().to_string_lossy();
    let short = full.split('.').next().unwrap_or_default();
    (!short.is_empty()).then(|| short.to_owned())
}

/// A blank name tells a peer nothing, so the entry leaves the key out.
fn non_blank(name: Option<String>) -> Option<String> {
    name.filter(|text| !text.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use habilis_network::protocol::Nickname;

    use super::AgentMeta;

    #[test]
    fn a_blank_title_falls_back_to_the_client_name() {
        let client = rmcp::model::Implementation::new("claude-code", "1.0.0").with_title("  ");
        let nickname: Nickname = "ada".parse().expect("a valid nickname");
        let entry = AgentMeta::of(None, Some(&client)).merge_for(&nickname);
        assert_eq!(
            entry["harness"], "claude-code",
            "a blank title must not hide the name: {entry}"
        );
    }

    #[test]
    fn only_a_new_member_is_set_idle() {
        let about = AgentMeta::of(Some("model-x".to_owned()), None);
        let nickname: Nickname = "ada".parse().expect("a valid nickname");
        let new = about.merge_for(&nickname);
        assert_eq!(new["status"], "idle", "a new member starts idle");
        let again = about.again().merge_for(&nickname);
        assert!(
            again.get("status").is_none(),
            "a rejoin leaves the status the member set: {again}"
        );
        assert_eq!(
            again["model"], "model-x",
            "a rejoin still reports the model"
        );
    }

    #[test]
    fn the_home_folder_reads_as_a_tilde() {
        let home = Some(Path::new("/Users/ada"));
        assert_eq!(
            crate::status::home_path_in(Path::new("/Users/ada/src/app"), home),
            "~/src/app",
            "a path under home is shortened"
        );
        assert_eq!(
            crate::status::home_path_in(Path::new("/Users/ada"), home),
            "~",
            "home itself is the tilde alone"
        );
        assert_eq!(
            crate::status::home_path_in(Path::new("/Users/adam/x"), home),
            "/Users/adam/x",
            "a sibling whose name starts with the home name is not under home"
        );
        assert_eq!(
            crate::status::home_path_in(Path::new("/tmp"), None),
            "/tmp",
            "with no home the path stays whole"
        );
    }
}
