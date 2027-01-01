---
default: patch
---

# A program from `cargo install --git` no longer says `dirty:true`

`cargo install --git` writes a file of its own, `.cargo-ok`, into the checkout that it builds, and `--version` counted that file as a change. The version now says `dirty:true` only when a file that git tracks differs from the commit, staged or not.
