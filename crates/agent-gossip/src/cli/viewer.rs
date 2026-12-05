use crate::cli::daemon_ownership::DaemonOwnership;
use crate::process_ref::ProcessRef;

/// The caller that asks which daemons are its own.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Viewer {
    /// A command for a whole agent session (`session`, `leave`, `bell-check`, the plugin): every daemon
    /// of the session, whichever server holds it.
    Session(ProcessRef),
    /// An MCP server of the session: the daemons it holds, the ones the CLI started for the session,
    /// and the ones whose server has ended, which it takes over. A live sibling server keeps its own.
    Server {
        session: ProcessRef,
        server: ProcessRef,
    },
}

impl Viewer {
    pub(crate) fn owns(self, ownership: DaemonOwnership) -> bool {
        let (session, server) = match self {
            Self::Session(session) => (session, None),
            Self::Server { session, server } => (session, Some(server)),
        };
        if ownership.owner != Some(session) {
            return false;
        }
        match (server, ownership.holder) {
            (None, _) | (Some(_), None) => true,
            (Some(server), Some(holder)) => holder == server || !holder.runs(),
        }
    }
}

#[cfg(test)]
mod tests {
    use habilis_network::util::process;

    use super::Viewer;
    use crate::cli::daemon_ownership::DaemonOwnership;
    use crate::process_ref::ProcessRef;

    fn own() -> ProcessRef {
        ProcessRef::live(std::process::id())
            .expect("the test process runs, so its start time is readable")
    }

    fn ended() -> ProcessRef {
        ProcessRef {
            start: own().start + 1,
            ..own()
        }
    }

    fn other() -> ProcessRef {
        let parent = process::parent_of(std::process::id())
            .expect("the test runner that started this test still runs");
        ProcessRef::live(parent).expect("the test runner that started this test still runs")
    }

    #[test]
    fn a_session_owns_every_daemon_it_owns_whoever_holds_it() {
        let held = DaemonOwnership {
            owner: Some(own()),
            holder: Some(other()),
        };
        assert!(
            Viewer::Session(own()).owns(held),
            "the plugin lists the rooms of every MCP server of the session"
        );
        assert!(
            !Viewer::Session(other()).owns(held),
            "another session never sees this one's rooms"
        );
        assert!(
            !Viewer::Session(own()).owns(DaemonOwnership::default()),
            "a daemon that records no owner belongs to no session"
        );
    }

    #[test]
    fn a_server_keeps_a_live_sibling_apart_and_takes_over_an_ended_one() {
        let session = own();
        let server = Viewer::Server {
            session,
            server: session,
        };
        let sibling = DaemonOwnership {
            owner: Some(session),
            holder: Some(other()),
        };
        let orphan = DaemonOwnership {
            owner: Some(session),
            holder: Some(ended()),
        };
        let cli = DaemonOwnership {
            owner: Some(session),
            holder: None,
        };
        assert!(
            !server.owns(sibling),
            "a live sibling server keeps its rooms"
        );
        assert!(
            server.owns(orphan),
            "a restarted server takes over the rooms of the one that ended"
        );
        assert!(
            server.owns(cli),
            "the CLI's rooms of the session serve every server"
        );
    }
}
