---
default: patch
---

# Pin habilis-network v0.8.6

The engine moves from v0.7.1 to v0.8.6, which brings these engine changes into the app:

- A daemon that gets SIGTERM, SIGHUP, SIGINT or SIGQUIT while it starts takes the graceful shutdown and removes its state file, where before it left the state file of a dead process. A signal handler that the operating system refuses to register now fails the start (v0.7.2).
- The registry lock is released when its guard drops, even while a spawned child holds a copy of the descriptor until its exec (v0.7.3).
- 18 dependency entries that no engine code used are gone, with no public item change (v0.7.4).
- The member key lock unlocks explicitly when its last holder drops, so a spawned child that still holds a copy of the descriptor cannot keep the next start of the same nickname out (v0.7.5).
- A multihop link costs what its writer measured on it, and a node sends its link vector as soon as a link goes, not only at the next 15 s tick. An invite keeps its whole ttl (v0.8.0). The removed engine constants are not used by the app.
- The daemon lock unlocks explicitly when the daemon drops it, so a restart of the same nickname while a spawned child holds a copy of the descriptor is no longer refused (v0.8.1).
- A probe of a private ladder rung that cannot dial reports silence only after the probe time, so a member that is not meshed no longer asks it, and re-grafts the rendezvous, in a loop (v0.8.3).
- A start that ends before its loop (the daemon lock refuses it, or its chunk store does not open) closes the probe endpoints of its setup and waits for them, so iroh no longer logs "Endpoint dropped without calling `Endpoint::close`" on a refused start (v0.8.4).
- A peer that ended without a goodbye is no longer dialed once it has been quiet for the quiet TTL (1 hour), so its old port, which another program can own by then, gets no more dials (v0.8.6).
- The build moves to the engine's toolchain, nightly-2026-08-21, and the MSRV to 1.100 (v0.8.5).
- A write refused because the slice is at its last version gets its own reason, `version_exhausted`, in place of the catch-all `refused`.
