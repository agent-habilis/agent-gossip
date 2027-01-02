---
type: Decision
title: agent-gossip does not know agent-graph
description: No field, name or document of agent-graph belongs in the product; agent-graph uses only public, generic APIs.
tags:
  - architecture
  - api
status: draft
generated:
  by: claude-code/2.1.355
  at: "2027-01-02T01:46:25Z"
---

# Decision

The code, the output and the manual of agent-gossip hold nothing that is specific to agent-graph. A link to it as a related project is fine, and so are the graph files that the developers of this repository use.

# Why

agent-graph is one of many tools that can run on a gossip. If this project knew its concepts, the two would have to change together.

# What to do

If agent-graph needs something new, ask: would this make sense for another tool? If yes, add a generic API and document it. If no, solve it in agent-graph.
