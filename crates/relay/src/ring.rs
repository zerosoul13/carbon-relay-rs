//! Series ownership for `consistentHashing`, placement-compatible with carbon and upstream.

use md5::{Digest, Md5};

use crate::go_sort;

/// Points per Destination on the Ring.
const REPLICAS: usize = 100;

fn position(key: &[u8]) -> u16 {
    let hash = Md5::digest(key);
    u16::from_be_bytes([hash[0], hash[1]])
}

pub struct Ring {
    /// Sorted by position, host, instance.
    entries: Vec<(u16, String, String, usize)>,
}

impl Ring {
    /// `destinations` are `(address, instance)` pairs. `v2` moves colliding positions on.
    pub fn new(destinations: &[(&str, &str)], v2: bool) -> Self {
        let mut entries: Vec<(u16, String, String, usize)> = Vec::new();
        for (index, (address, instance)) in destinations.iter().enumerate() {
            let host = address.split(':').next().unwrap_or_default();
            let instance_repr = if instance.is_empty() {
                "None".to_string()
            } else {
                format!("'{instance}'")
            };
            // Upstream only checks collisions against earlier Destinations.
            let added: Vec<_> = (0..REPLICAS)
                .map(|replica| {
                    let mut at =
                        position(format!("('{host}', {instance_repr}):{replica}").as_bytes());
                    while v2 && entries.iter().any(|e| e.0 == at) {
                        at = at.wrapping_add(1);
                    }
                    (at, host.to_string(), instance.to_string(), index)
                })
                .collect();
            entries.extend(added);
            // Entries of different Destinations can be equal here, so the algorithm matters.
            go_sort::sort(&mut entries, |a, b| (a.0, &a.1, &a.2) < (b.0, &b.1, &b.2));
        }
        Self { entries }
    }

    /// The index of the Destination that owns `series`.
    pub fn owner(&self, series: &[u8]) -> usize {
        let at = position(series);
        let first = self.entries.partition_point(|e| e.0 < at);
        self.entries[first % self.entries.len()].3
    }
}
