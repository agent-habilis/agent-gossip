//! The screen with made-up data, in a build that takes seconds.

use std::io;

use agent_gossip_topology::mock::Mock;
use agent_gossip_topology::screen;

fn main() -> io::Result<()> {
    let mock = Mock::default();
    screen::show(mock.topology(), mock)
}
