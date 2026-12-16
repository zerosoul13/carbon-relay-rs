# A burst during an outage is spooled, not dropped

Upstream hands Points to the Spool through a channel holding 10, and drops what does not
fit (`slow_spool`). In the parity outage scenario the Oracle lost 881 and 900 of 2000
Points that way. The Relay's intake holds `spoolbuf` Points (default 10000), and Points
replayed from disk or taken back from a failed connection are never dropped.

## Consequences

Under the same outage the Relay delivers more than upstream. `spoolsleep` is accepted and
ignored: redelivery goes straight to disk, so there is no pace to set. Replay order is not
preserved and delivery is at-least-once, as upstream.

## Limit: a crash of the Relay loses Points in flight

The Spool's read position moves when a Point is handed to delivery, and Points written to a
connection are remembered in memory only, for 10 to 20 seconds. Killing the Relay loses
those not yet received downstream, as it does upstream. Points still waiting on disk are
safe. A full connection queue drops (`slow_conn`) with or without a Spool, as upstream.
