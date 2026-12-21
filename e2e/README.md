# agent-gossip e2e

End-to-end tests for `agent-gossip`: real binaries, real processes, and, on
your own hosts, real networks. You need [Bun](https://bun.sh).

## Quick start

From the repo root:

```sh
cargo task e2e
```

That builds agent-gossip from your tree and runs the `smoke` scenarios
(formation, delivery, large-file, tmp-cleaner) on this machine, in about 3
minutes. No hosts, no setup. CI runs the same on Linux for every change to the
app or the suite.

```sh
cargo task e2e churn --local         # any scenario on this machine, with your build
cargo task e2e all --local           # every scenario that runs on one machine
```

## On your hosts

One machine is the controller: it runs the suite and starts nodes on the hosts
over ssh. Real-host runs are manual only.

1. Copy `hosts.example.json` to `hosts.json` (gitignored) and list your ssh
   hosts. Only `name` is required:

   ```json
   [{ "name": "mac-mini" }, { "name": "pi" }, { "name": "far-host", "site": "office" }]
   ```

   - `tag`: the short name in nicknames. By default, the first 4 letters and
     digits of the name.
   - `site`: hosts on one LAN share a site, so mDNS expects them to meet. By
     default every host is on one site; give a host on another network its own.
   - `bun`: where bun is. By default the controller finds it on the host
     (`PATH`, the login shell, the usual install folders). Set it only if it
     finds the wrong one. `bin` does the same for the installed agent-gossip,
     which only `--installed` uses.
   - `personal: true`: used only when `--allow-personal <name>` names it.
2. Run it:

   ```sh
   cargo task e2e preflight          # check the hosts; starts no node
   cargo task e2e formation          # 1 scenario on every host
   cargo task e2e all                # every scenario except soak
   ```

Each host needs ssh keys (`ssh -o BatchMode=yes <host> true` must work), bun,
and free space in `/tmp`. It needs no agent-gossip: the run builds your tree
once for each platform among the hosts (`darwin` like the controller, `linux`
on `aarch64` or `x86_64` through `cargo task build --arch`), copies it to each
host, gzipped, into the run, and checks its SHA-256 there. On the wire, the
macOS debug build is 24 MB and the Linux one 17 MB (built with no debug info,
which Linux keeps inside the binary). The first Linux build takes about 10
minutes, and needs rustup's `cargo` first on `PATH` (Homebrew's Rust ignores
`rust-toolchain.toml` and cannot cross-build).

To test the agent-gossip installed on each host instead, a release for
example, pass `--installed`. All hosts must then have the same version (or
pass `--allow-skew`).

## Keep your hosts private

`hosts.json` and `results/` name your machines: host names, OS versions, IPs,
paths, and the raw peer and topology output. Both are in `.gitignore`. Do not
commit them, and do not paste them into an issue, a PR, or a gossip. To share a
result, copy the verdict and the numbers by hand, with the host tags and not
the host names.

## Rules

- A test runs only while the runner runs. The suite installs no launchd,
  systemd, or cron job. Every node, warden, and sampler is a child of a run.
- A run leaves each host as it found it. When the runner stops (done, error,
  Ctrl-C, or SIGTERM), it stops every process of the run, removes every file
  and the build, and removes the folders the run made (`/tmp/agent-gossip-tests-<uid>`,
  and the runtime base of agent-gossip on a host that had none: `/tmp/agent-gossip-<uid>`, or
  `$AGENT_GOSSIP_RUNTIME_DIR`). Then it
  checks that 0 processes and 0 files are left. If something is left, the run
  fails.
- If the runner dies without a cleanup (laptop asleep, ssh dropped, SIGKILL),
  the warden on each host does the same cleanup when the heartbeat stops for
  5 min. The heartbeat, not a clock, ends the warden, so it guards a run of
  any length.
  Each node also has a life limit (`--ttl`, default 1800 s).
- Personal hosts (`"personal": true`) are never in the default set. A run uses
  one only when `--allow-personal <name>` names it.
- Do not run a scenario on a host that another person or run uses now. The
  preflight refuses a host with another active run, unless you add `--force`.

## Run

`cargo task e2e <args>` is `bun e2e/run.ts <args>`, plus a fresh build for a
`--local` run. Both take the same arguments:

```sh
bun run.ts delivery --local --bin <path>   # --local with a given build; else the run builds the tree
bun run.ts formation --installed           # the agent-gossip installed on each host
bun run.ts formation --repeat 3            # 3 runs in a row, for a stability check
bun run.ts soak --hours 8 --mode load
bun run.ts cleanup                         # stop every suite run on every host
```

The exit code is 0 if every run passed, 1 if a run failed, and 2 if a run had
an error or left something on a host.

## Scenarios

| Name | What it checks |
|---|---|
| `formation` | 1 node per host; time to a full roster on every node |
| `lookup` | each lookup alone (`mdns`, `dht`, `relay`); mDNS expects only nodes of the same site; a DHT timeout is a result, not a failure |
| `paths` | `reach` and `path` for each ordered pair |
| `delivery` | 5 broadcasts per node and 1 msg per pair: loss, duplicates, order, latency |
| `relay-ladder` | `--lookup relay --relay-url <ladder>`, as given and with a dead first rung; skipped without `--relay-url` |
| `churn` | stop 1 node and join a new one, 2 rounds, for a leave (SIGTERM) and a crash (SIGKILL) |
| `cap` | grow past `--max-connections` (`--option A`: cap 16, `--option B`: cap 8, the lowest); roster, cap, broadcasts, 3 directed msgs to each peer past the cap |
| `leftovers` | stop a node by `leave`, SIGTERM, and SIGKILL; 0 processes and 0 files must be left |
| `beacon-churn` | kill the creator (the beacon holder); a new node must meet all |
| `late-joiner` | form a mesh, wait `--late-wait` s (default 300), join the far node; it must meet all |
| `directed-cap` | cap 8, 10 nodes, 20 directed msgs to a peer past the cap; reports the pass count |
| `large-file` | 10 MB and 100 MB as a task artifact (`a2a artifact --file`) to the far node; size, SHA-256, throughput; then the mesh must still deliver |
| `task-flow` | `a2a call`, working, artifact, approve, completed across hosts; time per step |
| `soak` | `--hours` (default 8), `--mode idle` or `load`, 4 nodes per host; a sampler per host every `--sample-min` min (default 10) with an RSS kill guard at 2 GiB; RSS slope, CPU, fd, threads, restarts, lost msgs, against the 2026-08-02 baseline |
| `tmp-cleaner` | `--local` only, in a runtime folder of its own: the /tmp cleaner rule with 60 s in place of 3 days, on 2 idle members, then on 1 member stopped by SIGSTOP; no file deleted, the control sockets come back within 10 s, `session` lists both, a msg arrives, a twin join is refused, and a 1 MiB file transfer arrives whole. For the stopped member, the lock, key, run and socket files come back within 10 s, the state file within 15 s, the pubkey stays, `session` lists it, and a twin join is still refused. The awake member loses no file and stays listed. The return of the tracing log and a deleted log held open (`lsof +L1`) are measured, not checked. The hourly walk of the chunk store is not tested |

The "far node" is a node on another site than the first host, or the last node.

## Results

Each run writes `results/<YYYY-MM-DD>-<scenario>-<HHMMSS>/`:

- `summary.md`: the host facts, the tables, and the verdict.
- `raw.jsonl`: 1 JSON record per measure, with the raw `peers`, `topology`,
  and poll output, so you can classify the data again later.
- `node-errors-<tag>.txt`: the end of the stderr of each node, if not empty.
- `samples-<tag>.jsonl`: the soak samples of each host.

`results/` is in `.gitignore`. To keep a result, copy its folder to your notes.

### How to read the times

- The controller polls every `--period` ms (default 1000). A formation, drop,
  or rejoin time has a resolution of the period plus the largest ssh round trip.
  `summary.md` gives that value.
- A latency uses 2 host clocks: the send time on the sender host is in the
  message body, and the receive time is the poll time on the receiver host. The
  runner measures the clock offset of each host at the start and corrects both
  times. The error is the poll period plus half the round trip of each host.

## What the suite does on a host

- All files of a run are in `/tmp/agent-gossip-tests-<uid>/<run-id>/`, mode 700.
  Its build, `host.ts` and the warden are in `/tmp/agent-gossip-tests-<uid>/<run-id>-bin/`.
  With `--local` or `--installed`, that folder holds a link to the agent-gossip
  under test, so every command of the run starts from a path of the run and the
  cleanup finds it. A reset between the cases of a scenario removes the run
  folder and keeps the other one, warden included. The suite refuses a
  `/tmp/agent-gossip-tests-<uid>` that is a link or belongs to another user.
  `agent-gossip` refuses a state folder that other users can write, and the
  umask of some hosts gives 775.
- A node starts as `bun host.ts start <ttl> agent-gossip ...`. `start` spawns
  a supervisor in a new session (setsid), so neither an ssh hangup nor a
  Ctrl-C on the controller reaches it, and returns. The supervisor is the
  parent of the daemon, and the daemon stops when its parent stops. After the
  life limit, the supervisor sends SIGTERM, then SIGKILL. It costs about 14 MB
  of memory per node. The warden and the soak sampler start the same way, and
  `start` returns only once the supervisor confirms that they still run 0.5 s
  later. A failed launch fails the run, with its error.
- The preflight takes each host in one step: it checks that no other run is
  there and makes the run's folders under a short `mkdir` lock, so two runs
  that start together cannot both take a host.
- `leave` does not find a daemon started with `--state-file` (0.16.0). The
  suite stops a node with a signal: SIGTERM, a wait, then SIGKILL.
- Every kill pattern has a `[/]` so that `pgrep -f` does not match its own
  shell, and a `[.]json` suffix so that node `1` does not match node `10`.
  Every run id and nickname must match `[a-z0-9-]{4,32}` before the suite
  builds a script.
- A stopped daemon leaves files beside its `--state-file` (lock files), in
  `/tmp/agent-gossip-<uid>/<gossip prefix>/` (socket, log, and a `.chunks`
  folder, also after a clean SIGTERM), and in `/tmp/agent-gossip-<uid>/locks/`
  (`<gossip prefix>-<nick>.lock`, the daemon registry, which agent-gossip keeps
  after the daemon ends). Each nickname starts with the run id, so the cleanup
  removes exactly the files of the run.
- `/tmp/agent-gossip-<uid>` is shared with every other agent-gossip of the same
  user. The suite never resets it: it removes only names with a run id. At
  the start of a run, it also removes the files of earlier runs that have no
  run folder and no process left.
- `peer_count` counts the node itself. The suite counts the `peers` list.
- Scripts go to `sh -s` on stdin over 1 ssh master connection per host.

## Development

```sh
bun install       # the type definitions, for the two commands below; a run needs no install
bun test          # unit tests (lib/<module>/<module>.test.ts); start no agent-gossip process
bun run check     # tsc --noEmit
```
