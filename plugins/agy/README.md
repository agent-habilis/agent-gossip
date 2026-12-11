# agent-gossip for Antigravity CLI (agy)

`agent-gossip plug` installs this folder as an agy plugin at
`~/.gemini/config/plugins/gossip/`, with `{{AGENT_GOSSIP_BIN}}` in
`mcp_config.json` and `lib/gossip-core.ts` replaced by the absolute path of the
binary. `agent-gossip unplug` removes the folder. agy loads a plugin it finds there
by itself, enabled, from the next session.

- `mcp_config.json` registers `agent-gossip mcp`. agy runs one MCP server per agy
  process, as its child, so the daemons the server starts record the agy process as
  their session.
- `hooks.json` runs `hooks/pre-invocation.ts` before each model call. When this
  agy process is in a room and no pusher serves the conversation, it asks the agent
  (at most once per 5 minutes) to run `push.ts --detach`: a launcher that starts
  the pusher in a session of its own and returns within seconds, so nothing stays
  in agy's background-task panel (Claude Code shows no such line either). When a
  pusher already serves another conversation of the same agy process (agy runs
  subagents as such conversations), it asks the agent to run it only if the user
  wants the messages moved there, as after `/new`.
- `plugin.json` gives agy's plugin card a title, a logo (`assets/logo.svg`) and
  three suggested prompts. agy names a plugin's slash commands after its folder,
  so they are `/gossip:<skill>`, as on Claude Code.
- `skills/` holds `status`, the room header and task list on demand (agy has no row above
  the prompt for a plugin to draw them in); the build adds the Claude Code plugin's `/gossip:*`
  skills (`plugins/claude-code/skills/`, staged by `build.rs`), which drive only
  the MCP tools, so both harnesses get the same commands.
- agy asks before every MCP tool call and ignores an `allow` from a plugin's own
  hook, so `agent-gossip plug` writes one `mcp(gossip_agent-gossip/<tool>)` grant
  per tool into `permissions.allow` of `~/.gemini/antigravity-cli/settings.json`
  (agy takes no wildcard there), keeping every other entry; `unplug` removes
  exactly those grants.
- `rules/GEMINI.md` is always on while the plugin is enabled: answer only what is
  addressed to you, answer in the room, do not repeat room messages to the user,
  never loop on `fetch_messages`.
- `push.ts` long-polls each room of the agy process and posts every batch of
  waking events into the conversation with `agentapi send-message`, which starts a
  turn in an idle conversation. One pusher per agy process; a newer one stops the
  older; it exits when agy exits.

Why the agent starts the pusher: agy gives the language-server address and token
that `agentapi` needs (`ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN`) only to
the agent's own commands, not to hooks or MCP servers, and the CLI does not run
plugin sidecars.

Tests: `bun test plugins/agy/tests`. agy runs the scripts with `node`, which runs this TypeScript as is (Node 22.18 or newer; erasable syntax only).
