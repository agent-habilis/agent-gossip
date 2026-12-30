/// What this daemon is in its gossip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Role {
    /// An agent's daemon, which speaks for it.
    #[default]
    Member,
    /// The daemon of a screen that only watches: it starts nothing, takes no task, and no receipt of
    /// it says that an agent read a message.
    Observer,
}
