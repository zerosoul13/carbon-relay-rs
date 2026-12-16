# OS threads and bounded channels, mirroring the Go topology

Which Points block and which are dropped is decided by where upstream uses unbuffered and
bounded channels. The Relay uses OS threads with `crossbeam-channel`, whose rendezvous,
bounded and select operations map one to one onto those channels, instead of an async
runtime.

## Consequences

One thread per inbound connection, where Go uses a goroutine. If benchmarks with many
concurrent senders show this does not hold up, this decision is revisited.

## Amendment: the hand-off to a Destination is buffered

Upstream's is unbuffered. As a rendezvous between two OS threads it parked and woke both
for every Point, and made the Relay several times slower than upstream. It now holds 1024
Points. A stop delivers what is in it. `bench/bench.py` gates CPU cost against upstream.
