---
default: major
---

# A connection that is not there reads as `null`

The `path` of a row of `peers`, and of a link of `topology`, is `null` when there is no
connection. It was `"unknown"`.
