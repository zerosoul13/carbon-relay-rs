# Glossary

**Relay**: the process that accepts metrics and delivers them onward.

**Point**: one measurement, written as name, value and timestamp.
_Avoid_: metric, datapoint.

**Series**: all Points sharing one name, including its tags.

**Input**: a listener that accepts Points in one wire protocol (plaintext or pickle).

**Validation**: the decision to accept or reject a Point at an Input.
_Avoid_: filtering.

**Table**: the ordered set of Routes each accepted Point is offered to.

**Matcher**: the name conditions that decide whether a Route or Destination takes a Point.
_Avoid_: rule, filter.

**Route**: a delivery policy over one or more Destinations: send to all matching, to the
first matching, by consistent hashing, or to grafana.net.

**Destination**: one downstream carbon endpoint.
_Avoid_: backend, target.

**Ring**: the mapping from a Series to the Destination that owns its history.

**Spool**: Points held on disk while a Destination cannot take them.

**Drop**: a Point the Relay discards. Every Drop is counted under a reason.

**Oracle**: the pinned upstream Go Relay, used as the reference for correct behaviour.

**Parity**: the Relay and the Oracle behaving the same for the same config and input.
