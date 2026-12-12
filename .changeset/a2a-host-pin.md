---
default: patch
---

# Refuse A2A requests with a non-loopback Host header

The local A2A endpoint (`--a2a-serve`) answers `403` to any request whose `Host` header is not `127.0.0.1` or `localhost` (any port or none, any case), or that has no `Host` header or two. This defeats DNS rebinding. Agent Cards stay unauthenticated but need a loopback `Host`. JSON-RPC still requires the bearer token, now compared in constant time. A reverse proxy in front of the endpoint must send a loopback `Host`, and a client that sends no `Host` header (an HTTP/1.0 client, for example) is refused.
