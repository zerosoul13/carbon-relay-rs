//! Validates each Point once and offers it to every matching Route.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use crate::destination::{Destination, Line};
use crate::grafananet::GrafanaNet;
use crate::input::Protocol;
use crate::matcher::Matcher;
use crate::prom;
use crate::ring::Ring;
use crate::stats::{self, Counter};
use crate::validate::{LegacyLevel, M20Level, validate};

fn protocol_index(protocol: Protocol) -> usize {
    match protocol {
        Protocol::Plain => 0,
        Protocol::Pickle => 1,
    }
}

fn protocol_label(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::Plain => "plaintext",
        Protocol::Pickle => "pickle",
    }
}

pub enum Policy {
    /// Every Destination whose matcher accepts the line.
    All(Vec<Matcher>),
    /// The first Destination whose matcher accepts the line.
    First(Vec<Matcher>),
    Hash(Ring),
    GrafanaNet(GrafanaNet),
}

pub struct Route {
    pub matcher: Matcher,
    pub policy: Policy,
    pub destinations: Vec<Destination>,
}

impl Route {
    fn dispatch(&self, line: &Line) {
        match &self.policy {
            Policy::GrafanaNet(route) => route.send(line),
            // Destination matchers see the whole line, not only the name.
            Policy::All(matchers) => {
                for (matcher, destination) in matchers.iter().zip(&self.destinations) {
                    if matcher.matches(line) {
                        destination.send(line.clone());
                    }
                }
            }
            Policy::First(matchers) => {
                if let Some((_, destination)) = matchers
                    .iter()
                    .zip(&self.destinations)
                    .find(|(matcher, _)| matcher.matches(line))
                {
                    destination.send(line.clone());
                }
            }
            Policy::Hash(ring) => {
                if let Some(space) = line.iter().position(|c| *c == b' ') {
                    self.destinations[ring.owner(&line[..space])].send(line.clone());
                }
            }
        }
    }
}

pub struct Table {
    routes: Vec<Route>,
    legacy: LegacyLevel,
    m20: M20Level,
    /// Newest timestamp per name, when `validate_order` is on.
    order: Option<Mutex<HashMap<Vec<u8>, u32>>>,
    received: Counter,
    invalid: Counter,
    out_of_order: Counter,
    unroutable: Counter,
    prom_received: [prom::Counter; 2],
    prom_accepted: [prom::Counter; 2],
    prom_invalid: [prom::Counter; 2],
    prom_out_of_order: [prom::Counter; 2],
    prom_unroutable: [prom::Counter; 2],
    prom_framing: [prom::Counter; 2],
}

impl Table {
    pub fn new(routes: Vec<Route>, legacy: LegacyLevel, m20: M20Level, ordered: bool) -> Arc<Self> {
        // Upstream reports it even though nothing here can block a Point.
        stats::counter("unit=Metric.direction=blocklist".into());
        let protocols = [Protocol::Plain, Protocol::Pickle];
        let protocol_metric = |name: &'static str,
                               help: &'static str,
                               protocol: Protocol,
                               reason: Option<&'static str>| {
            let protocol = protocol_label(protocol);
            match reason {
                Some(reason) => {
                    prom::counter(name, help, &[("protocol", protocol), ("reason", reason)])
                }
                None => prom::counter(name, help, &[("protocol", protocol)]),
            }
        };
        Arc::new(Self {
            routes,
            legacy,
            m20,
            order: ordered.then(Mutex::default),
            received: stats::counter("unit=Metric.direction=in".into()),
            invalid: stats::counter("unit=Err.type=invalid".into()),
            out_of_order: stats::counter("unit=Err.type=out_of_order".into()),
            unroutable: stats::counter("unit=Metric.direction=unroutable".into()),
            prom_received: protocols.map(|protocol| {
                protocol_metric(
                    "carbon_relay_points_received_total",
                    "Points received from inputs before validation.",
                    protocol,
                    None,
                )
            }),
            prom_accepted: protocols.map(|protocol| {
                protocol_metric(
                    "carbon_relay_points_accepted_total",
                    "Valid points accepted into the pipeline, including unroutable points.",
                    protocol,
                    None,
                )
            }),
            prom_invalid: protocols.map(|protocol| {
                protocol_metric(
                    "carbon_relay_points_rejected_total",
                    "Points rejected before routing, by protocol and reason.",
                    protocol,
                    Some("invalid"),
                )
            }),
            prom_out_of_order: protocols.map(|protocol| {
                protocol_metric(
                    "carbon_relay_points_rejected_total",
                    "Points rejected before routing, by protocol and reason.",
                    protocol,
                    Some("out_of_order"),
                )
            }),
            prom_unroutable: protocols.map(|protocol| {
                protocol_metric(
                    "carbon_relay_points_unroutable_total",
                    "Accepted points that matched no route.",
                    protocol,
                    None,
                )
            }),
            prom_framing: protocols.map(|protocol| {
                protocol_metric(
                    "carbon_relay_framing_errors_total",
                    "Input framing errors that ended a connection or frame.",
                    protocol,
                    None,
                )
            }),
        })
    }

    /// Counts a Point an Input could not turn into a line.
    pub fn reject(&self, protocol: Protocol) {
        let index = protocol_index(protocol);
        self.received.inc();
        self.invalid.inc();
        self.prom_received[index].inc();
        self.prom_invalid[index].inc();
    }

    /// Counts an input framing error (for example an oversized plaintext line).
    pub fn framing_error(&self, protocol: Protocol) {
        self.prom_framing[protocol_index(protocol)].inc();
    }

    pub fn dispatch(&self, protocol: Protocol, raw: &[u8]) {
        let index = protocol_index(protocol);
        self.received.inc();
        self.prom_received[index].inc();
        let Some(point) = validate(raw, self.legacy, self.m20) else {
            self.invalid.inc();
            return self.prom_invalid[index].inc();
        };
        let name = point.fields[0];
        if let Some(order) = &self.order {
            let mut newest = order.lock().unwrap_or_else(PoisonError::into_inner);
            let key = name.strip_prefix(b".").unwrap_or(name);
            let previous = newest.get(key).copied().unwrap_or(0);
            if point.timestamp <= previous {
                self.out_of_order.inc();
                return self.prom_out_of_order[index].inc();
            }
            newest.insert(key.to_vec(), point.timestamp);
        }
        self.prom_accepted[index].inc();
        let line: Line = point.fields.join(&b' ').into();
        let mut routed = false;
        for route in self.routes.iter().filter(|r| r.matcher.matches(name)) {
            routed = true;
            route.dispatch(&line);
        }
        if !routed {
            self.unroutable.inc();
            self.prom_unroutable[index].inc();
        }
    }

    /// Flushes and stops every Destination.
    pub fn stop(&self) {
        for route in &self.routes {
            route.destinations.iter().for_each(Destination::stop);
            if let Policy::GrafanaNet(grafana) = &route.policy {
                grafana.stop();
            }
        }
    }
}
