---
type: Decision
title: The browser client and the CLI behave the same
description: Same behavior, same defaults and same arguments in both clients, unless a difference has a reason that is written down.
tags:
  - browser
  - cli
  - api
status: draft
generated:
  by: claude-code/2.1.355
  at: "2027-01-02T01:46:25Z"
---

# Decision

The goal for the browser client and the command-line client is the same behavior, the same defaults and the same arguments. A difference needs a good reason, written next to the code that makes it.

# Why

A limit or a default that exists in one client only is a special case for every user and every test.

# What to do

If the browser lacks a part that the CLI has, add the missing part. Do not add a limit for the browser only. Share the code between the clients instead of a copy.
