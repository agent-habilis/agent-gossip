---
default: patch
---

# A send from the command line says that peers do not get it

The answer to a send has `refused_by` and `peers`, but `a2a broadcast`, `a2a msg`, `a2a status` and `a2a artifact` printed only the id, so a node that peers refuse read a success. These commands now also write a warning to stderr when `refused_by` is above 0. stdout has the id only, as before.
