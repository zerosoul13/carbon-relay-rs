//! Validates each Point once and offers it to every matching Route.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use crate::destination::{Destination, Line};
use crate::grafananet::GrafanaNet;
use crate::matcher::Matcher;
use crate::ring::Ring;
use crate::stats::{self, Counter};
use crate::validate::{LegacyLevel, M20Level, validate};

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
}

impl Table {
    pub fn new(routes: Vec<Route>, legacy: LegacyLevel, m20: M20Level, ordered: bool) -> Arc<Self> {
        // Upstream reports it even though nothing here can block a Point.
        stats::counter("unit=Metric.direction=blocklist".into());
        Arc::new(Self {
            routes,
            legacy,
            m20,
            order: ordered.then(Mutex::default),
            received: stats::counter("unit=Metric.direction=in".into()),
            invalid: stats::counter("unit=Err.type=invalid".into()),
            out_of_order: stats::counter("unit=Err.type=out_of_order".into()),
            unroutable: stats::counter("unit=Metric.direction=unroutable".into()),
        })
    }

    /// Counts a Point an Input could not turn into a line.
    pub fn reject(&self) {
        self.received.inc();
        self.invalid.inc();
    }

    pub fn dispatch(&self, raw: &[u8]) {
        self.received.inc();
        let Some(point) = validate(raw, self.legacy, self.m20) else {
            return self.invalid.inc();
        };
        let name = point.fields[0];
        if let Some(order) = &self.order {
            let mut newest = order.lock().unwrap_or_else(PoisonError::into_inner);
            let key = name.strip_prefix(b".").unwrap_or(name);
            let previous = newest.get(key).copied().unwrap_or(0);
            if point.timestamp <= previous {
                return self.out_of_order.inc();
            }
            newest.insert(key.to_vec(), point.timestamp);
        }
        let line: Line = point.fields.join(&b' ').into();
        let mut routed = false;
        for route in self.routes.iter().filter(|r| r.matcher.matches(name)) {
            routed = true;
            route.dispatch(&line);
        }
        if !routed {
            self.unroutable.inc();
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
