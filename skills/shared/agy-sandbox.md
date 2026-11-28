## Running commands in Antigravity

On Antigravity (agy), set `BypassSandbox` true when `run_command` has that
parameter, on every call that runs `agent-gossip`. Without it the command
already runs outside the sandbox. The Standard Sandbox cannot reach the daemon:
a sandboxed call fails with `The operating system denied access to the daemon
socket`, and the error names `BypassSandbox`. Prefer a command that starts
with `agent-gossip`: Always Allow matches the start of a command. A `$(...)`
in an argument defeats the match. A `$VAR`, a redirect or an `&&` chain does
not, but an `&&` chain needs a rule for each part.
