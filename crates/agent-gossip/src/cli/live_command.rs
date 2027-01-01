use crate::mcp::shell_word::{shell_word, this_invocation};

/// The command that opens the full-screen view on the gossip `mesh`. It runs this build: another
/// `agent-gossip` on the `PATH` of a new terminal may have no such view. It never holds a password:
/// the view asks for it at the terminal.
pub(crate) fn of(mesh: &str) -> String {
    command(this_invocation(), mesh)
}

fn command(mut words: Vec<String>, mesh: &str) -> String {
    words.push("dashboard".to_owned());
    words.push(mesh.to_owned());
    let quoted: Vec<String> = words.iter().map(|word| shell_word(word)).collect();
    quoted.join(" ")
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;
    use habilis_network::protocol::MeshId;

    use crate::cli::args::DashboardOpts;
    use crate::cli::live_command;

    /// The words that a POSIX shell makes of `command`.
    fn shell_words(command: &str) -> Vec<String> {
        let script = format!("set -- {command}; printf '%s\\n' \"$@\"");
        let output = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .output()
            .expect("sh is on every unix host");
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn the_command_opens_the_view_on_that_gossip() {
        let mesh = MeshId::from("steady").to_string();
        let words = shell_words(&live_command::of(&mesh));
        let view = words.iter().position(|word| word == "dashboard");
        let view = view.expect("the user asked to watch the gossip");
        let options =
            DashboardOpts::try_parse_from(&words[view..]).expect("a user runs it as it is");
        assert_eq!(
            options.target.as_deref(),
            Some(mesh.as_str()),
            "it watches no other one"
        );
    }

    #[test]
    fn a_path_with_a_space_and_a_quote_stays_the_program() {
        let program = "/Users/a b/it's here/agent-gossip";
        let command = live_command::command(vec![program.to_owned()], "steady");
        assert_eq!(
            shell_words(&command),
            [program, "dashboard", "steady"],
            "a shell must run that file: {command}"
        );
    }
}
