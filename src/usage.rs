//! Usage events and aggregation shared by every source.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::sources::Harness;

/// One billable request, as reported by a harness log.
#[derive(Debug, Clone, Serialize)]
pub struct UsageEvent {
    pub harness: Harness,
    pub model: String,
    pub project: String,
    pub session: String,
    pub timestamp: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

/// Token totals for a set of events.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct UsageTotals {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl UsageTotals {
    pub fn add_event(&mut self, event: &UsageEvent) {
        self.input += event.input;
        self.output += event.output;
        self.cache_read += event.cache_read;
        self.cache_write += event.cache_write;
    }
}

/// Sum events per model, ordered by model name.
pub fn total_by_model(events: &[UsageEvent]) -> BTreeMap<String, UsageTotals> {
    let mut totals: BTreeMap<String, UsageTotals> = BTreeMap::new();
    for event in events {
        totals
            .entry(event.model.clone())
            .or_default()
            .add_event(event);
    }
    totals
}
