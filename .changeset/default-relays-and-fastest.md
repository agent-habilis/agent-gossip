---
default: minor
---

# The default relays are 3 relays of the project, and a member uses the fastest one

The default relays are now `nyc-relay1`, `ams-relay1` and `sfo-relay1` under agent-habilis.com. The relays of n0 and the relays behind a tunnel are gone from the default list. A member times each relay and uses the fastest one that accepts it. A gossip that names its own relays with `--relay-url` keeps them.

A member of an older release can be on a relay that is not in the new list. A member of this release finds it only when the two share a way to meet that is enabled and works: a member on a shared relay, mDNS or the DHT. With `--lookup relay`, only the first remains.

For Rust users of the crate, `RelayLadder` and `RelayLadderError` are now `RelayList` and `RelayListError`.
