---
default: patch
---

# A daemon with no free place for a read says so

A daemon holds a limited number of reads that wait. When that number is reached, a `fetch_messages` call without `long` that must wait for its turn now gets an error that says that nothing was read, and not an empty answer: call it again.
