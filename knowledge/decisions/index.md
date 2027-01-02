# Decision

* [A session is in one gossip at a time](one-gossip-per-session.md) - A create, or a join of another gossip, while the session is in one is refused, not switched silently, and the rule lives in the session layer.
* [agent-gossip does not know agent-graph](no-knowledge-of-agent-graph.md) - No field, name or document of agent-graph belongs in the product; agent-graph uses only public, generic APIs.
* [The browser client and the CLI behave the same](browser-and-cli-behave-the-same.md) - Same behavior, same defaults and same arguments in both clients, unless a difference has a reason that is written down.
* [The end-to-end suite uses the normal account](e2e-uses-the-normal-account.md) - The suite keeps its files apart by run id, not by a test user or a separate runtime folder, and it must never reset the runtime folder.
