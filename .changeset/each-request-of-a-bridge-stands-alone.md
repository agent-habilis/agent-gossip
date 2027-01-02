---
default: patch
---

# `a2a connect` reads each request and each answer

On a connection that a client uses again, the bridge read only the first request
head. The local token of each later request went on to the A2A server, and the
address of a later Agent Card could stay as the server sent it. An answer with
no body, such as the one to a `HEAD` request or a 304, never reached a client
that keeps its connection open. The bridge now treats each request and each
answer alone: it checks the token, takes it out, and knows where the answer
ends. It also corrects the address in an Agent Card that comes in chunks
from a path of a card. A card in chunks from another path, or inside a JSON-RPC
answer, keeps the address of the server, as before.

Update the side that runs `a2a connect`: it does this work. A new `a2a expose`
alone does not help.

A client sees 5 differences:

- An answer that breaks off is an error, 502 if its head did not go out yet.
- A client that closes its write side before the answer gets none.
- The head of an answer passes up to 400 KiB. A longer one can become a 502.
- Of the protocol upgrades only WebSocket passes, and `CONNECT` gets 501.
- The A2A server is asked for an answer with no compression.
