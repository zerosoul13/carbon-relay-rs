//! Named counters, using upstream's series names.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

static COUNTERS: Mutex<BTreeMap<String, Counter>> = Mutex::new(BTreeMap::new());

#[derive(Clone, Default)]
pub struct Counter(Arc<AtomicU64>);

impl Counter {
    pub fn inc(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

pub fn counter(name: String) -> Counter {
    let mut counters = COUNTERS.lock().unwrap_or_else(PoisonError::into_inner);
    counters.entry(name).or_default().clone()
}
