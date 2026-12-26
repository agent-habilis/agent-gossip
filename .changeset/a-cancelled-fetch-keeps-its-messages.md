---
default: patch
---

# A cancelled `fetch_messages` keeps its messages

A call of the MCP tool `fetch_messages` with no `long` moved the read cursor when the daemon served it. If the agent cancelled that call before the answer was written, the messages in it were lost: the next call started after them. A long call did not have this defect.

For a call with no `long`, the daemon now holds what it served until the answer is written, and a cancelled call gives it back. The next call gets the same messages.

A daemon that an older version started stays in use until its session leaves the room. Such a daemon does not know the new read: a call of `fetch_messages` with no argument fails and says that the daemon is older. Leave the gossip, then join it again.

The price: two calls with no `long` are served one after the other, and the second one waits until the first answer is confirmed. That takes a few milliseconds. After a call that was cancelled late, the next call can wait up to about 2.3 seconds.
