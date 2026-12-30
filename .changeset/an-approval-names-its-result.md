---
default: patch
---

# An approval closes the task only on the result that it means

A worker can send a second result while the approval of the first one is on its
way, or the second one can be lost. The task then closed on a result that
nobody read. The approval now names its result, and the worker refuses it when
another one is in review. The error says to read that result and to approve
again. The nodes of both sides need this version: an approval that names no
result still means the one in review.
