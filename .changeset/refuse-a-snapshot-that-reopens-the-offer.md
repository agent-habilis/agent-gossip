---
default: patch
---

# A worker cannot put a started task back to its offer

The initiator of a task takes the phase from a snapshot of the worker when legs
were lost. It now refuses a snapshot that says "submitted" for a task that has
started. A correct worker sends no such snapshot, but a faulty one could make
the alarm say that nobody took the task up.
