use rmcp::schemars;
use serde::Deserialize;

use crate::cli::args::lookup::Lookup;
use crate::cli::args::transport::Transport;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateMeshArgs {
    /// Human-readable gossip name. Optional — omit for a random
    /// `word-word` name (the same style as the nickname). When given:
    /// 1..=32 UTF-8 characters (any script/emoji), excluding control
    /// characters, whitespace, and any of / \ < > #. Bound
    /// cryptographically into the gossip identity so joiners decode the
    /// same name and forgery is infeasible.
    #[serde(default, deserialize_with = "super::blank_is_absent::blank_is_absent")]
    pub(crate) name: Option<String>,
    /// Optional nickname in `word-word` form. Random if omitted.
    #[serde(default, deserialize_with = "super::blank_is_absent::blank_is_absent")]
    pub(crate) nickname: Option<String>,
    /// Networking lookups: any of "mdns", "dht", "relay", or "loopback" alone.
    /// Naming any restricts to those; an empty list takes all three (the same
    /// model as the CLI `--lookup` flag). "loopback" keeps the gossip on this
    /// machine.
    #[serde(default)]
    pub(crate) lookup: Vec<Lookup>,
    /// Ordered relay list; a member uses the fastest one. Requires "relay"
    /// in `lookup`; omit for the default relay list.
    #[serde(default)]
    pub(crate) relay_urls: Vec<String>,
    /// Which paths may carry mesh payload: any of "udp", "webrtc", "multihop",
    /// "relay". The list is literal and needs "udp" or "webrtc";
    /// "relay" needs "relay" in `lookup`. Omit it for the default, `["udp",
    /// "webrtc","multihop"]` plus "relay" when "relay" is in `lookup`.
    #[serde(default)]
    pub(crate) transport: Vec<Transport>,
    /// List this gossip in a directory so others can find it with
    /// `agent-gossip discover` (no id to share). Requires a lookup that
    /// reaches other machines. Note: advertising broadcasts the join
    /// token — the gossip becomes open to anyone discovering the directory.
    #[serde(default)]
    pub(crate) advertise: bool,
    /// The directory to advertise into when `advertise` is true.
    /// Omit for the well-known `global` directory.
    #[serde(default, deserialize_with = "super::blank_is_absent::blank_is_absent")]
    pub(crate) directory: Option<String>,
    /// Protect the gossip with a password: joiners must present it, and the
    /// id alone no longer admits (safe to advertise). Never prompts.
    #[serde(default)]
    pub(crate) password: Option<String>,
    /// Absolute path of the session state file. The daemon keeps the member key beside it. To rejoin as the member of
    /// an earlier session, give its path and its nickname. With no `state_file`, the key is in the temp folder: the
    /// system can delete it some days after the daemon ends (macOS: 3 days), and a reboot can delete it. With
    /// `state_file`, the key stays as long as its files exist. `leave_gossip` deletes the key, but not after a
    /// newer session replaced this one. Do not use 1 state file on 2 machines. A rejoin directly after an exit
    /// can take up to 15 s, while the earlier daemon ends. The call fails, and keeps the file, if a file that it
    /// would write at or beside `state_file` was written by no run. The name must not end in `.key`, `.key.lock`, `.run`, `.run.lock`, `.run.tmp`, `.tasks` or `.tasks.json`.
    #[serde(default, deserialize_with = "super::blank_is_absent::blank_is_absent")]
    pub(crate) state_file: Option<String>,
    /// The model you run on, as you name it (`Claude Opus 5.5`, `Gemini 4 Carbon`). It goes into
    /// your entry of the room's meta channel, beside the harness, host and working directory the
    /// server reports. Omit it if you do not know it: never guess.
    #[serde(default)]
    pub(crate) model: Option<String>,
}
