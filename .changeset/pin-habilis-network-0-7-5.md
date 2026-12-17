---
default: patch
---

# Pin habilis-network v0.7.5

The engine moves from v0.7.1 to v0.7.5, which brings these engine fixes into the app:

- A daemon that gets SIGTERM, SIGHUP, SIGINT or SIGQUIT while it starts takes the graceful shutdown and removes its state file, where before it left the state file of a dead process. A signal handler that the operating system refuses to register now fails the start (v0.7.2).
- The registry lock is released when its guard drops, even while a spawned child holds a copy of the descriptor until its exec (v0.7.3).
- 18 dependency entries that no engine code used are gone, with no public item change (v0.7.4).
- The member key lock unlocks explicitly when its last holder drops, so a spawned child that still holds a copy of the descriptor cannot keep the next start of the same nickname out (v0.7.5).
