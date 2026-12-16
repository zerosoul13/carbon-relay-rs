# A burst during an outage is spooled, not dropped

Upstream hands Points to the Spool through a channel holding 10, and drops what does not
fit (`slow_spool`). In the parity outage scenario the Oracle lost 881 and 900 of 2000
Points that way. The Relay's intake holds `spoolbuf` Points (default 10000), and Points
replayed from disk or taken back from a failed connection are never dropped.

## Consequences

Under the same outage the Relay delivers more than upstream. `spoolsleep` is accepted and
ignored: redelivery goes straight to disk, so there is no pace to set. Replay order is not
preserved and delivery is at-least-once, as upstream.
