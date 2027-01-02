---
default: patch
---

# The A2A bridge corrects the addresses in a card of A2A 1.0

An Agent Card of A2A 1.0 has its addresses in `supportedInterfaces`. The bridge
read only the `url` of the card itself, which A2A 0.3 has. So a client got the
address of the server and went past the bridge, or did not reach the server at
all. The bridge now corrects the address of each interface. An address for gRPC
stays as it is in both forms, because the bridge carries no gRPC. A card of more
than 1 MiB passes as it is.

Update the side that runs `a2a connect`: it corrects the card. A new
`a2a expose` alone does not help.
