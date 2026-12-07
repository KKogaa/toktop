//! Background `ao` refresher for the TUI so the event loop never blocks on spawning `ao`.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::quota::runner::SystemRunner;
use crate::usage::now_ms;

use super::{refresh_store, AoConfig, AoStore};

pub struct AoRefresher {
    config: AoConfig,
    interval: Duration,
    latest: Arc<Mutex<AoStore>>,
    in_flight: Arc<Mutex<bool>>,
    last_started: Option<Instant>,
}

impl AoRefresher {
    pub fn new(config: AoConfig, interval: Duration) -> Self {
        let initial = AoStore::load(&config.cache_path);
        Self {
            config,
            interval,
            latest: Arc::new(Mutex::new(initial)),
            in_flight: Arc::new(Mutex::new(false)),
            last_started: None,
        }
    }

    pub fn latest(&self) -> AoStore {
        self.latest.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// Start a background refresh when online, not already running, and due.
    pub fn start_if_due(&mut self, now: Instant) {
        if self.config.offline {
            return;
        }
        if let Some(last) = self.last_started {
            if now.duration_since(last) < self.interval {
                return;
            }
        }
        let mut guard = match self.in_flight.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        if *guard {
            return;
        }
        *guard = true;
        drop(guard);

        self.last_started = Some(now);
        let config = self.config.clone();
        let latest = Arc::clone(&self.latest);
        let in_flight = Arc::clone(&self.in_flight);
        thread::spawn(move || {
            let store = refresh_store(&config, &SystemRunner, false, now_ms());
            if let Ok(mut slot) = latest.lock() {
                *slot = store;
            }
            if let Ok(mut running) = in_flight.lock() {
                *running = false;
            }
        });
    }
}
