/// The command that opens the full-screen view on the gossip `mesh`. It never holds a password: the
/// view asks for it at the terminal.
pub(crate) fn of(mesh: &str) -> String {
    format!("agent-gossip topology {mesh}")
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;
    use habilis_network::protocol::MeshId;

    use crate::cli::args::TopologyOpts;
    use crate::cli::live_command;

    #[test]
    fn the_command_opens_the_view_on_that_gossip() {
        let mesh = MeshId::from("steady").to_string();
        let command = live_command::of(&mesh);
        let words = command.split_whitespace().skip(1);
        let options = TopologyOpts::try_parse_from(words).expect("a user runs it as it is");
        assert_eq!(
            options.target.as_deref(),
            Some(mesh.as_str()),
            "it watches no other one"
        );
    }
}
