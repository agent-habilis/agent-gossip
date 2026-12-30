---
default: major
---

# A cursor names the daemon that gave it

An event has a `cursor`, such as `9f3c0a6b51d2e874.12`: 16 hex digits that the daemon draws at its start, and the number of the event at that daemon. So a cursor names its daemon. A cursor of another daemon has read nothing, and the answer says so: `--after` leads with `{"event":"other_daemon","cursor":...}`, `fetch_messages` answers `"other_daemon":true` with a `current_cursor` of this daemon that the next read can wait on, and `ack` confirms nothing and answers with `"other_daemon":true`. No other form is taken.

The field `cursor` takes the place of `seq` in each event, `missed_before` carries a cursor, and `current_cursor` of `fetch_messages` takes the place of `current_seq`. `after` takes a cursor or `start`. The answer that a plugin reads has `confirm`, the cursor that it passes to `ack`.

Restart each open agent session after this update. A plugin that is older than the program shows a notice that says so, about 1 each minute, until you restart the session. The next release removes that notice. An agy session that was open at the update gets no notice: restart it.
