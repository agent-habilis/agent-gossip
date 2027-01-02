---
default: patch
---

# A daemon records its version, and a daemon that runs another binary or that answers nothing is reported

A daemon keeps the binary of its start, so an upgrade does not reach a daemon that already runs. The state file now has a `version` field, the text that `--version` prints. `doctor` lists each daemon that runs another version than the binary, with a warning, and each daemon that stopped its state writes, with a failure and the `kill -9` that ends it. Each command that talks to such a daemon prints a `warning:` line on stderr first.
