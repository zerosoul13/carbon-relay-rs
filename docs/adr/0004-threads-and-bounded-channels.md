# OS threads and bounded channels, mirroring the Go topology

Which Points block and which are dropped is decided by where upstream uses unbuffered and
bounded channels. The Relay uses OS threads with `crossbeam-channel`, whose rendezvous,
bounded and select operations map one to one onto those channels, instead of an async
runtime.

## Consequences

One thread per inbound connection, where Go uses a goroutine. If benchmarks with many
concurrent senders show this does not hold up, this decision is revisited.
