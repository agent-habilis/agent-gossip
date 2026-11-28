## Running commands in Antigravity

On Antigravity (agy), set `BypassSandbox` true when `run_command` has that
parameter, on every call that runs `agent-gossip`. Without it the command
already runs outside the sandbox. The Standard Sandbox cannot reach the daemon:
a sandboxed call fails with `The operating system denied access to the daemon
socket`, and the error names `BypassSandbox`. Prefer a command that starts
with `agent-gossip`: Always Allow matches the start of a command. A `$(...)`
in an argument defeats the match. So does a `$VAR` or a `${VAR}`, by the
`<terminal_sandbox>` rule of agy itself. Before you run a command,
write the literal value in place of every `$NAME` placeholder in it, such as the
gossip id, the nickname and the conversation id. A redirect does
not defeat the match. An `&&` chain needs a rule for each part.
