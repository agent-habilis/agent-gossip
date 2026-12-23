---
default: patch
---

# Move to serde_bencode 0.2.5

Version 0.2.4, which reads the messages of the Mainline DHT, had no limit on nested data, and very deep nesting could stop the process (RUSTSEC-2026-0715).
