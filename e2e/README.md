# agent-gossip e2e

End-to-end tests for `agent-gossip` on real machines. The tests are in Bun and
TypeScript. One machine is the controller: it runs `bun run.ts` and starts
nodes on the test hosts over ssh. The controller runs no node, except with
`--local`.

Runs on real hosts are manual only: you need your own hosts, and CI never sees
a hosts file. CI (`.github/workflows/e2e.yml`) runs the type check, the unit
tests, and `bun run.ts smoke --local` on Linux, with the agent-gossip that the
commit builds. On macOS, run `bun run.ts smoke --local` yourself.

## Keep your hosts private

`hosts.json` and `results/` name your machines: host names, OS versions, IPs,
paths, and the raw peer and topology output. Both are in `.gitignore`. Do not
commit them, and do not paste them into an issue, a PR, or a gossip. To share a
result, copy the verdict and the numbers by hand, with the host tags and not
the host names.

## Rules

- A test runs only while the runner runs. The suite installs no launchd,
  systemd, or cron job. Every node, warden, and sampler is a child of a run.
- When the runner stops (done, error, Ctrl-C, or SIGTERM), it stops every
  process and removes every file of the run on every host. Then it checks that
  0 processes and 0 files are left. If something is left, the run fails.
- If the runner dies without a cleanup (laptop asleep, ssh dropped, SIGKILL),
  the warden on each host removes the run when the heartbeat stops for 5 min.
  Each node also has a life limit (`--ttl`, default 1800 s).
- Personal hosts (`"personal": true`) are never in the default set. A run uses
  one only when `--allow-personal <name>` names it.
- Do not run a scenario on a host that another person or run uses now. The
  preflight refuses a host with another active run, unless you add `--force`.

## Requirements

- On the controller: Bun 1.4 or later, and ssh keys for each host
  (`ssh -o BatchMode=yes <host> true` must work).
- On each host: `agent-gossip`, `bun` (for the node supervisor, ms time, and
  SHA-256), and a `/tmp` with free space. The preflight checks these. The
  suite needs no other language: the controller copies `lib/host/host.ts` to
  each host at the start of a run.
- All hosts must have the same `agent-gossip` version. If not, the run stops,
  unless you add `--allow-skew`.

## Set up

Use a dedicated user for the suite on each test host, if you can (see
[A test user on macOS](#a-test-user-on-macos)). The runtime folder of
agent-gossip is per user, so the nodes of a run then share it with no other
agent-gossip, and the daemon starts of your own agents do not sweep it during a
run.

1. In `e2e/`, run `bun install`.
2. Copy `hosts.example.json` to `hosts.json`. `hosts.json` is in `.gitignore`.
3. Edit `hosts.json`. Give each host a `name` (the ssh name), a `tag` (2 to 4
   characters, `[a-z0-9]`), a `site` (hosts on 1 LAN share a site), and a
   `bin`. Add `bun` if bun is not at `$HOME/.bun/bin/bun`, where its installer
   puts it (for example `/opt/homebrew/bin/bun`). `bin` and `bun` must be
   absolute paths or start with `$HOME/`: the ssh shell is not a login shell,
   and `~` does not expand inside quotes.

## Run

```sh
bun run.ts preflight                 # check the hosts; starts no node
bun run.ts formation                 # 1 scenario on the default hosts
bun run.ts delivery --local          # 1 scenario with 3 nodes on the controller
bun run.ts formation --repeat 3      # 3 runs in a row, for a stability check
bun run.ts all                       # every scenario except soak
bun run.ts smoke --local             # what CI runs: formation, delivery, large-file
bun run.ts soak --hours 8 --mode load
bun run.ts cleanup                   # stop every suite run on every host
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
| `cap` | grow past `--max-connections` (`--option A`: cap 16, `--option B`: cap 4); roster, cap, broadcasts, 3 directed msgs to each peer past the cap |
| `leftovers` | stop a node by `leave`, SIGTERM, and SIGKILL; 0 processes and 0 files must be left |
| `beacon-churn` | kill the creator (the beacon holder); a new node must meet all |
| `late-joiner` | form a mesh, wait `--late-wait` s (default 300), join the far node; it must meet all |
| `directed-cap` | cap 4, 6 nodes, 20 directed msgs to a peer past the cap; reports the pass count |
| `large-file` | 10 MB and 100 MB as a task artifact (`a2a artifact --file`) to the far node; size, SHA-256, throughput; then the mesh must still deliver |
| `task-flow` | `a2a call`, working, artifact, approve, completed across hosts; time per step |
| `soak` | `--hours` (default 8), `--mode idle` or `load`, 4 nodes per host; a sampler per host every `--sample-min` min (default 10) with an RSS kill guard at 2 GiB; RSS slope, CPU, fd, threads, restarts, lost msgs, against the 2026-08-02 baseline |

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

- All files of a run are in `/tmp/agent-gossip-tests/<run-id>/`, mode 700.
  `agent-gossip` refuses a state folder that other users can write, and the
  umask of some hosts gives 775.
- A node starts as `bun host.ts start <ttl> agent-gossip ...`. `start` spawns
  a supervisor in a new session (setsid), so neither an ssh hangup nor a
  Ctrl-C on the controller reaches it, and returns. The supervisor is the
  parent of the daemon, and the daemon stops when its parent stops. After the
  life limit, the supervisor sends SIGTERM, then SIGKILL. It costs about 14 MB
  of memory per node. The warden and the soak sampler start the same way.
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

## A test user on macOS

```sh
sudo sysadminctl -addUser gossip-test -fullName "gossip test" -password -   # prompts for a password
sudo dscl . create /Users/gossip-test IsHidden 1                            # not on the login window
sudo dseditgroup -o edit -a gossip-test -t user com.apple.access_ssh       # if Remote Login allows only some users
sudo -u gossip-test -i sh -c 'mkdir -m 700 -p ~/.ssh && cat >> ~/.ssh/authorized_keys' < ~/.ssh/id_ed25519.pub
sudo -u gossip-test -i sh -c 'curl -fsSL https://bun.sh/install | bash'
```

- Turn on Remote Login in System Settings > General > Sharing.
- `agent-gossip` from Homebrew (`/opt/homebrew/bin/agent-gossip`) works for
  every user. Point `bin` at it, or install a copy in the test user's home.
- In `hosts.json`, `name` is an ssh name, so add a `Host` block with
  `User gossip-test` to `~/.ssh/config` on the controller.
- Check the `mdns` lookup once with `bun run.ts lookup --hosts <tag>`: macOS
  asks for Local Network access per app, and a process started over ssh may not
  get it.

## Development

```sh
bun test          # unit tests (lib/<module>/<module>.test.ts); start no agent-gossip process
bun run check     # tsc --noEmit
```
