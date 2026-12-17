use std::env::consts;
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use anstyle::{AnsiColor, Style};
use anyhow::Result;
use habilis_network::net::{self, NetworkCapability};
use habilis_network::protocol::{LockedMesh, Mesh, MeshId, RelayChoice};
use habilis_network::util::logs;
use serde::Serialize;

use super::agent::{self, AgentState};
use super::args::{DoctorOpts, OutputFormat};
use super::{base_check, info_response};
use crate::status as output;
use crate::update_check::disabling_variable;

/// Budget for the machine net-report (build endpoint + first completed report).
const CAPABILITY_TIMEOUT: Duration = Duration::from_secs(6);
/// Per-rung relay reachability budget for `--mesh` ladder probing.
const RUNG_TIMEOUT: Duration = Duration::from_secs(2);
/// Budget for the `--mesh` rendezvous connect-probe.
const RENDEZVOUS_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum Verdict {
    Ok,
    Warn,
    Fail,
}

impl Verdict {
    fn symbol(self) -> (&'static str, AnsiColor) {
        match self {
            Verdict::Ok => ("✓", AnsiColor::Green),
            Verdict::Warn => ("!", AnsiColor::Yellow),
            Verdict::Fail => ("✗", AnsiColor::Red),
        }
    }
}

#[derive(Debug, Serialize)]
struct Check {
    name: String,
    verdict: Verdict,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

impl Check {
    fn new(name: &str, verdict: Verdict, detail: &str) -> Self {
        Self {
            name: name.to_owned(),
            verdict,
            detail: Some(detail.to_owned()),
        }
    }

    fn bare(name: &str, verdict: Verdict) -> Self {
        Self {
            name: name.to_owned(),
            verdict,
            detail: None,
        }
    }
}

#[derive(Debug, Serialize)]
struct Section {
    title: String,
    checks: Vec<Check>,
}

#[derive(Debug, Serialize)]
struct Summary {
    ok: usize,
    warn: usize,
    fail: usize,
}

#[derive(Debug, Serialize)]
struct Report {
    mode: &'static str,
    sections: Vec<Section>,
    summary: Summary,
}

impl Report {
    fn new(mode: &'static str, sections: Vec<Section>) -> Self {
        let mut summary = Summary {
            ok: 0,
            warn: 0,
            fail: 0,
        };
        for check in sections.iter().flat_map(|section| &section.checks) {
            match check.verdict {
                Verdict::Ok => summary.ok += 1,
                Verdict::Warn => summary.warn += 1,
                Verdict::Fail => summary.fail += 1,
            }
        }
        Self {
            mode,
            sections,
            summary,
        }
    }
}

pub(super) async fn run(options: DoctorOpts) -> Result<()> {
    let report = match options.gossip {
        Some(mesh) => mesh_report(&mesh, options.no_probe).await,
        None => machine_report(options.no_probe).await,
    };

    match options.output {
        OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&report)?),
        OutputFormat::Human => render_human(&report),
    }

    // Diagnostic-tool convention (flutter/brew): a hard failure is a non-zero
    // exit. `process::exit` rather than returning `Err` so the rendered report
    // is the whole output — no anyhow `Error:` banner tacked on after it.
    if report.summary.fail > 0 {
        std::process::exit(1);
    }
    Ok(())
}

// ---- Mode 1: machine health ------------------------------------------------

async fn machine_report(no_probe: bool) -> Report {
    let mut sections = vec![
        environment_section(&crate::runtime_base()),
        integrations_section(),
    ];
    sections.push(network_section(no_probe).await);
    sections.push(active_meshes_section().await);
    Report::new("machine", sections)
}

/// A refused base is a failure here, not only in `session-file`: a user who runs `doctor` is looking for
/// why gossips are missing, and under a refused base the engine lists none.
fn runtime_dir_check(base: &Path) -> Check {
    let shown = output::home_path(base);
    match base_check::trusted(base) {
        Ok(()) => Check::new("runtime dir", Verdict::Ok, &shown),
        Err(error) => Check::new("runtime dir", Verdict::Fail, &error.to_string()),
    }
}

fn environment_section(base: &Path) -> Section {
    let checks = vec![
        Check::new("agent-gossip", Verdict::Ok, crate::version()),
        Check::new(
            "platform",
            Verdict::Ok,
            &format!("{}/{}", consts::OS, consts::ARCH),
        ),
        Check::new("log dir", Verdict::Ok, &output::home_path(&logs::log_dir())),
        runtime_dir_check(base),
        update_check_row(disabling_variable()),
    ];
    Section {
        title: "Environment".to_owned(),
        checks,
    }
}

/// Always `Ok`: turning the check off is a choice, and `doctor` must not warn about it or exit
/// non-zero for it.
fn update_check_row(disabled_by: Option<&str>) -> Check {
    match disabled_by {
        Some(variable) => Check::new("update check", Verdict::Ok, &format!("off ({variable})")),
        None => Check::new("update check", Verdict::Ok, "on"),
    }
}

fn integrations_section() -> Section {
    let checks = match agent::home_dir() {
        Ok(home) => agent::states(&home)
            .into_iter()
            .map(|(agent, path, state)| {
                let verdict = match state {
                    AgentState::UpToDate => Verdict::Ok,
                    AgentState::OutOfDate | AgentState::NotSetUp | AgentState::Absent => {
                        Verdict::Warn
                    }
                };
                let base = format!("{} ({})", state.label(), output::home_path(&path));
                let detail = if state == AgentState::OutOfDate {
                    format!("{base} — run `agent-gossip plug --agent {}`", agent.label())
                } else {
                    base
                };
                Check::new(agent.label(), verdict, &detail)
            })
            .collect(),
        Err(error) => vec![Check::new("home", Verdict::Fail, &error.to_string())],
    };
    Section {
        title: "Integrations".to_owned(),
        checks,
    }
}

async fn network_section(no_probe: bool) -> Section {
    let checks = if no_probe {
        vec![Check::bare(
            "network probe skipped (--no-probe)",
            Verdict::Warn,
        )]
    } else {
        match net::capability_probe(CAPABILITY_TIMEOUT).await {
            Ok(capability) => capability_checks(&capability),
            Err(error) => vec![Check::new(
                "local endpoint",
                Verdict::Fail,
                &format!("failed to bind: {error}"),
            )],
        }
    };
    Section {
        title: "Network".to_owned(),
        checks,
    }
}

fn capability_checks(capability: &NetworkCapability) -> Vec<Check> {
    let mut checks = Vec::new();

    let local: String = if capability.local_addrs.is_empty() {
        capability.node_id.clone()
    } else {
        let addrs: Vec<String> = capability
            .local_addrs
            .iter()
            .map(ToString::to_string)
            .collect();
        let addrs = addrs.join(", ");
        format!("{} ({addrs})", capability.node_id)
    };
    checks.push(Check::new("local endpoint", Verdict::Ok, &local));

    if !capability.report_obtained {
        checks.push(Check::new(
            "net-report",
            Verdict::Warn,
            "no report completed (offline?) — relying on relay/mDNS/DHT",
        ));
        return checks;
    }

    let udp_v4 = capability.udp_v4.unwrap_or(false);
    let udp_v6 = capability.udp_v6.unwrap_or(false);
    let udp_verdict = if udp_v4 || udp_v6 {
        Verdict::Ok
    } else {
        Verdict::Warn
    };
    checks.push(Check::new(
        "UDP",
        udp_verdict,
        &format!("IPv4 {}, IPv6 {}", yes_no(udp_v4), yes_no(udp_v6)),
    ));

    let (nat_verdict, nat_detail) = match capability.mapping_varies_by_dest {
        Some(false) => (
            Verdict::Ok,
            "endpoint-independent NAT — direct hole punching supported",
        ),
        Some(true) => (
            Verdict::Warn,
            "address-dependent (symmetric) NAT — direct punch unlikely, traffic relays",
        ),
        None => (Verdict::Warn, "unknown (insufficient probes)"),
    };
    checks.push(Check::new("hole punching", nat_verdict, nat_detail));

    match (&capability.public_v4, &capability.public_v6) {
        (None, None) => checks.push(Check::new(
            "public address",
            Verdict::Warn,
            "none discovered",
        )),
        (v4, v6) => {
            let mut parts = Vec::new();
            if let Some(address) = v4 {
                parts.push(address.clone());
            }
            if let Some(address) = v6 {
                parts.push(address.clone());
            }
            checks.push(Check::new("public address", Verdict::Ok, &parts.join(", ")));
        }
    }

    match &capability.preferred_relay {
        Some(relay) => {
            let detail = match capability.preferred_relay_latency_ms {
                Some(latency) => format!("{relay} ({latency}ms)"),
                None => relay.clone(),
            };
            checks.push(Check::new("relay", Verdict::Ok, &detail));
        }
        None => checks.push(Check::new("relay", Verdict::Warn, "no relay reachable")),
    }

    if capability.captive_portal == Some(true) {
        checks.push(Check::new(
            "captive portal",
            Verdict::Warn,
            "detected — HTTP traffic may be intercepted",
        ));
    }

    // Per-protocol port-mapping (UPnP / NAT-PMP / PCP) isn't exposed at this
    // iroh version; the public-address + NAT checks above are the observable
    // signal. Surface that so the absence of a row isn't read as "no mapping".
    checks.push(Check::new(
        "port mapping",
        Verdict::Ok,
        "UPnP/NAT-PMP/PCP not individually probed (see public address)",
    ));

    checks
}

async fn active_meshes_section() -> Section {
    let mut checks = Vec::new();
    for info in info_response::live_daemons().await {
        let detail = format!(
            "{} · <{}> · {} {}",
            info.gossip,
            info.nickname,
            info.peer_count,
            plural(info.peer_count, "member", "members"),
        );
        checks.push(Check::new(&format!("#{}", info.name), Verdict::Ok, &detail));
    }
    if checks.is_empty() {
        checks.push(Check::bare(
            "no active gossips on this machine",
            Verdict::Ok,
        ));
    }
    Section {
        title: "Active gossips".to_owned(),
        checks,
    }
}

// ---- Mode 2: per-mesh connection analysis ---------------------------------

async fn mesh_report(mesh_id: &MeshId, no_probe: bool) -> Report {
    let mesh = match LockedMesh::from_str(mesh_id.as_str()) {
        Ok(mesh) => mesh,
        Err(error) => {
            let section = Section {
                title: "Gossip".to_owned(),
                checks: vec![Check::new(
                    "decode",
                    Verdict::Fail,
                    &format!("could not decode gossip id: {error}"),
                )],
            };
            return Report::new("gossip", vec![section]);
        }
    };

    let mut sections = vec![
        mesh_identity_section(&mesh),
        declared_methods_section(&mesh),
    ];
    // The rendezvous identity and port ladder of a passworded *or* invite-only
    // mesh derive from a secret the bare hash withholds (the stretched key /
    // the invite root), which doctor doesn't hold — probing those derivations
    // would analyze a mesh that doesn't exist (and panic in `effective_seed`).
    if !no_probe
        && !mesh.requires_password()
        && !mesh.requires_invite()
        && let Ok(unlocked) = mesh.clone().unlock(None)
    {
        sections.push(live_reachability_section(&unlocked).await);
    }
    Report::new("gossip", sections)
}

fn mesh_identity_section(mesh: &LockedMesh) -> Section {
    let mut checks = vec![
        Check::new("name", Verdict::Ok, &format!("#{}", mesh.name().as_str())),
        Check::new("network", Verdict::Ok, mesh.network_label()),
    ];
    if mesh.requires_password() {
        checks.push(Check::new(
            "password",
            Verdict::Ok,
            "protected — joining and the rendezvous derivations need --password",
        ));
    }
    Section {
        title: "Gossip".to_owned(),
        checks,
    }
}

fn declared_methods_section(mesh: &LockedMesh) -> Section {
    let lookups = &mesh.config().lookups;
    let mut checks = Vec::new();

    match &lookups.relay_lookup {
        RelayChoice::Disabled => {
            checks.push(Check::new("relay", Verdict::Ok, "disabled"));
        }
        RelayChoice::Pinned => {
            let rungs: Vec<String> = net::relay_ladder(&lookups.relay_lookup)
                .map(|rung| rung.to_string())
                .collect();
            let rungs = rungs.join(", ");
            checks.push(Check::new(
                "relay",
                Verdict::Ok,
                &format!("pinned ladder: {rungs}"),
            ));
        }
        RelayChoice::Custom(ladder) => {
            let rungs: Vec<String> = ladder.iter().map(ToString::to_string).collect();
            let rungs = rungs.join(", ");
            checks.push(Check::new(
                "relay",
                Verdict::Ok,
                &format!("custom ladder: {rungs}"),
            ));
        }
        _ => {}
    }

    checks.push(Check::new(
        "mDNS (LAN)",
        Verdict::Ok,
        if lookups.mdns { "enabled" } else { "disabled" },
    ));
    checks.push(Check::new(
        "mainline DHT",
        Verdict::Ok,
        if lookups.dht { "enabled" } else { "disabled" },
    ));

    if mesh.is_loopback() {
        // The ladder derives from the effective seed, which a passworded or
        // invite-only mesh withholds from the bare hash — deriving it here
        // would panic in `effective_seed`, so report why instead.
        if mesh.requires_invite() {
            checks.push(Check::new(
                "loopback ports",
                Verdict::Ok,
                "invite-derived — need an invite to compute",
            ));
        } else if mesh.requires_password() {
            checks.push(Check::new(
                "loopback ports",
                Verdict::Ok,
                "password-derived — need --password to compute",
            ));
        } else {
            let unlocked = mesh
                .clone()
                .unlock(None)
                .expect("an open mesh unlocks without a password");
            let ports: Vec<String> = unlocked
                .rendezvous_ports()
                .iter()
                .map(ToString::to_string)
                .collect();
            let ports = ports.join(", ");
            checks.push(Check::new(
                "loopback ports",
                Verdict::Ok,
                &format!("127.0.0.1 ladder: {ports}"),
            ));
        }
    }

    Section {
        title: "Declared methods".to_owned(),
        checks,
    }
}

async fn live_reachability_section(mesh: &Mesh) -> Section {
    let lookups = mesh.lookups();
    let mut checks = Vec::new();

    // Relay rungs — show the whole ladder's health, not just the first pick.
    let ladder: Vec<_> = net::relay_ladder(&lookups.relay_lookup).collect();
    let mut first_reachable = None;
    if !ladder.is_empty() {
        for (rung, reachable) in net::probe_ladder(&ladder, RUNG_TIMEOUT).await {
            if reachable && first_reachable.is_none() {
                first_reachable = Some(rung.clone());
            }
            let verdict = if reachable {
                Verdict::Ok
            } else {
                Verdict::Warn
            };
            checks.push(Check::new(
                "relay rung",
                verdict,
                &format!("{rung} {}", if reachable { "online" } else { "offline" }),
            ));
        }
    }

    // Rendezvous reachability + the resulting path type (direct vs relay).
    match net::build_peer_endpoint(lookups).await {
        Ok(endpoint) => {
            let rendezvous_id = mesh.rendezvous_id();
            let mut address = habilis_network::iroh::EndpointAddr::new(rendezvous_id);
            if mesh.is_loopback() {
                for port in mesh.rendezvous_ports() {
                    address = address.with_ip_addr(std::net::SocketAddr::from((
                        std::net::Ipv4Addr::LOCALHOST,
                        port,
                    )));
                }
            } else if let Some(rung) = first_reachable {
                address = address.with_relay_url(rung);
            }

            let reached = net::probe_connect(&endpoint, address, RENDEZVOUS_TIMEOUT).await;
            if reached {
                let (path, relay) = net::conn_path(&endpoint, rendezvous_id).await;
                let detail = match relay {
                    Some(url) => format!("reachable — {} path (relay {url})", path.label()),
                    None => format!("reachable — {} path", path.label()),
                };
                checks.push(Check::new("rendezvous", Verdict::Ok, &detail));
            } else {
                checks.push(Check::new(
                    "rendezvous",
                    Verdict::Warn,
                    "not reachable — peers must resolve via mDNS/DHT",
                ));
            }
            endpoint.close().await;
        }
        Err(error) => {
            checks.push(Check::new(
                "endpoint",
                Verdict::Fail,
                &format!("failed to bind: {error}"),
            ));
        }
    }

    Section {
        title: "Live reachability".to_owned(),
        checks,
    }
}

// ---- rendering -------------------------------------------------------------

fn render_human(report: &Report) {
    for section in &report.sections {
        let header = Style::new().bold();
        anstream::println!("\n{header}{}{header:#}", section.title);
        for check in &section.checks {
            let (symbol, color) = check.verdict.symbol();
            let marked = Style::new().fg_color(Some(color.into())).bold();
            match &check.detail {
                Some(detail) => {
                    anstream::println!("  [{marked}{symbol}{marked:#}] {} — {detail}", check.name);
                }
                None => {
                    anstream::println!("  [{marked}{symbol}{marked:#}] {}", check.name);
                }
            }
        }
    }
    let summary = &report.summary;
    anstream::println!(
        "\n{} ok, {} {}, {} {}",
        summary.ok,
        summary.warn,
        plural(summary.warn, "warning", "warnings"),
        summary.fail,
        plural(summary.fail, "failure", "failures"),
    );
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn plural(count: usize, singular: &'static str, plural: &'static str) -> &'static str {
    if count == 1 { singular } else { plural }
}

#[cfg(test)]
mod tests {
    use habilis_network::protocol::{LockedMesh, Mesh, MeshConfig, MeshName, Seed};

    use super::{Verdict, environment_section, update_check_row};
    use crate::cli::base_check::fixtures::Bases;

    fn runtime_dir_row(base: &std::path::Path) -> (Verdict, String) {
        let section = environment_section(base);
        let row = section
            .checks
            .into_iter()
            .find(|check| check.name == "runtime dir")
            .expect("the environment section has a runtime dir row");
        (row.verdict, row.detail.unwrap_or_default())
    }

    #[test]
    fn a_runtime_dir_that_is_a_link_or_open_to_others_fails_with_the_reason() {
        let bases = Bases::new("doctor");
        for (what, base) in [("a link", &bases.linked), ("a 0777 folder", &bases.open)] {
            let (verdict, detail) = runtime_dir_row(base);
            assert!(
                matches!(verdict, Verdict::Fail),
                "{what}: doctor is where a user looks, so an untrusted base is a failure, got {verdict:?}"
            );
            assert!(
                detail.contains("cannot be trusted"),
                "{what}: the row says why the base is refused, got {detail}"
            );
        }
    }

    #[test]
    fn the_update_check_row_is_ok_on_or_off_and_names_the_variable() {
        let on = update_check_row(None);
        let off = update_check_row(Some("DO_NOT_TRACK"));
        assert!(
            matches!(on.verdict, Verdict::Ok),
            "an enabled check is no fault"
        );
        assert!(matches!(off.verdict, Verdict::Ok), "opting out is no fault");
        assert_eq!(on.detail.as_deref(), Some("on"), "the row says it is on");
        assert_eq!(
            off.detail.as_deref(),
            Some("off (DO_NOT_TRACK)"),
            "the row names the variable that turned it off"
        );
    }

    #[test]
    fn a_private_runtime_dir_is_ok() {
        let bases = Bases::new("doctor-private");
        let (verdict, _detail) = runtime_dir_row(&bases.private);
        assert!(
            matches!(verdict, Verdict::Ok),
            "a private base of this user is no fault, got {verdict:?}"
        );
    }

    #[test]
    fn declared_methods_does_not_derive_ports_for_an_invite_only_mesh() {
        // An invite-only mesh withholds its derivation secret from the bare
        // hash, so the loopback ladder cannot be derived from it. `doctor` must
        // report the reason instead of a panic in `effective_seed`.
        let mut mesh = Mesh::try_new(
            Seed::new([1u8; 32]),
            MeshName::try_new("t").expect("the test literal is a valid mesh name"),
            MeshConfig::loopback(),
        )
        .expect("a mesh without a secret");
        mesh.set_invite();
        let locked: LockedMesh = mesh
            .to_string()
            .parse()
            .expect("the id of an invite-only mesh parses");
        let section = super::declared_methods_section(&locked);
        let ports = section
            .checks
            .iter()
            .find(|check| check.name == "loopback ports")
            .expect("loopback ports check present");
        assert!(
            ports
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("invite")),
            "got: {:?}",
            ports.detail
        );
    }
}
