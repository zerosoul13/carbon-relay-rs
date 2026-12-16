# The Spool gets its own on-disk format

Upstream spools through an embedded nsqd disk queue. The Relay keeps the Spool behaviour
but not the file format, because reproducing that format would tie the design to a Go
library for data that only lives for the length of an outage.

## Consequences

Operators must let the Go Relay drain its Spool before cutover. The Relay refuses to start
when it finds Go spool files in `spool_dir`.
