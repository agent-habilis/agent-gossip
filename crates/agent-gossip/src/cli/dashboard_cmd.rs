use agent_gossip_topology::mock::Mock;
use agent_gossip_topology::screen;
use anyhow::Result;

use super::args::DashboardOpts;
use super::observe;

/// Open the full-screen view: on a real gossip, or with `--mock` on made-up data.
pub(super) async fn dashboard_cmd(options: DashboardOpts) -> Result<()> {
    if options.mock {
        let mock = Mock::default();
        return Ok(screen::show(mock.topology(), mock)?);
    }
    observe::observe(options.target.as_deref(), options.password_stdin).await
}
