---
default: patch
---

# A program from `cargo install --git` no longer says `dirty:true`

`cargo install --git` writes a file of its own, `.cargo-ok`, into the checkout that it builds, and `--version` counted that file as a change. The version now says `dirty:true` only when a file that git tracks differs from the commit, staged or not.

A release build in a folder that was built before also follows an edit now: it says `dirty:true` after the edit, and `dirty:false` when the edit is taken back or committed.
