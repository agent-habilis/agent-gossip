---
default: patch
---

# The version stamp follows new commits in a worktree

`agent-gossip --version` kept the commit of the first build in a git worktree: after a new commit and a rebuild, it still named the old commit. The build script now reruns when the checked-out branch moves, in a worktree as in a plain clone.
