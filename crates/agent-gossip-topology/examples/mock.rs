//! The screen with made-up data, in a build that takes seconds.

use std::io;

fn main() -> io::Result<()> {
    agent_gossip_topology::screen::show_mock()
}
