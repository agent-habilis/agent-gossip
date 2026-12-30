---
default: patch
---

# A result that never arrived is not approved

When the result of a worker was lost on its way, the task still moved to review
on the side of the sender. An approval then closed the task on a result that
nobody read. The approval is now refused until the result is there. The error
and the notice say to ask the worker for it again. If the lost result still
arrives, the sender gets it. Before, it was dropped.
