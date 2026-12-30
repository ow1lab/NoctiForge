//! In-memory, transport-independent scheduling with session-scoped reservations.
#[cfg(test)]
mod tests;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::time::Instant;

#[derive(Debug, Clone, Copy, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("Invalid worker registration")]
    Invalid,
    #[error("Unknown worker registration")]
    NotFound,
    #[error("No compatible online workers")]
    Unavailable,
    #[error("No available worker capacity")]
    Exhausted,
}

/// Registration data; the connection is supplied by the transport adapter.
pub struct Worker<C> {
    pub id: String,
    pub session: String,
    pub endpoint: String,
    pub runtimes: Vec<String>,
    pub maximum: u32,
    pub available: u32,
    pub connection: C,
}
struct Entry<C> {
    worker: Worker<C>,
    reservations: u32,
    heartbeat: Instant,
    selected: u64,
}
struct State<C> {
    entries: BTreeMap<String, Entry<C>>,
    sequence: u64,
}
pub struct Registry<C> {
    state: Mutex<State<C>>,
    timeout: Duration,
}

/// Compare utilization using exact integer cross-products, without floats.
#[must_use]
pub fn utilization(
    busy: u32,
    maximum: u32,
    other_busy: u32,
    other_maximum: u32,
) -> std::cmp::Ordering {
    u64::from(busy)
        .saturating_mul(u64::from(other_maximum))
        .cmp(&u64::from(other_busy).saturating_mul(u64::from(maximum)))
}

impl<C> Registry<C> {
    #[must_use]
    pub fn new(timeout: Duration) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                entries: BTreeMap::new(),
                sequence: 0,
            }),
            timeout,
        })
    }
    fn lock(&self) -> MutexGuard<'_, State<C>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    /// Replace a worker session. Session identifiers must be unique across restarts.
    /// # Errors
    /// Rejects worker IDs outside 1–128 ASCII alphanumeric/`._-` bytes,
    /// empty sessions or runtimes, and invalid capacity.
    pub fn register(&self, worker: Worker<C>) -> Result<(), Error> {
        if worker.id.is_empty()
            || worker.id.len() > 128
            || !worker
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
            || worker.session.is_empty()
            || worker.runtimes.is_empty()
            || worker.runtimes.iter().any(String::is_empty)
            || worker.maximum == 0
            || worker.available > worker.maximum
        {
            return Err(Error::Invalid);
        }
        let worker_id = worker.id.clone();
        let maximum = worker.maximum;
        let available = worker.available;
        let mut state = self.lock();
        state.entries.insert(
            worker.id.clone(),
            Entry {
                worker,
                reservations: 0,
                heartbeat: Instant::now(),
                selected: 0,
            },
        );
        drop(state);
        tracing::info!(
            event = "worker_registered",
            %worker_id,
            max_concurrency = maximum,
            available_capacity = available,
            "Worker registered"
        );
        Ok(())
    }
    /// Refresh a live session without changing its reservations.
    /// # Errors
    /// Returns `NotFound` for stale/expired sessions, `Invalid` for invalid capacity.
    pub fn heartbeat(&self, id: &str, session: &str, available: u32) -> Result<(), Error> {
        let mut state = self.lock();
        let entry = state
            .entries
            .get_mut(id)
            .filter(|e| e.worker.session == session && e.heartbeat.elapsed() < self.timeout)
            .ok_or(Error::NotFound)?;
        if available > entry.worker.maximum {
            return Err(Error::Invalid);
        }
        entry.worker.available = available;
        entry.heartbeat = Instant::now();
        drop(state);
        Ok(())
    }
    /// Remove only the matching session.
    /// # Errors
    /// Returns `NotFound` for unknown sessions.
    pub fn unregister(&self, id: &str, session: &str) -> Result<(), Error> {
        let mut state = self.lock();
        if state
            .entries
            .get(id)
            .is_none_or(|e| e.worker.session != session)
        {
            return Err(Error::NotFound);
        }
        state.entries.remove(id);
        drop(state);
        tracing::info!(
            event = "worker_unregistered",
            worker_id = id,
            "Worker unregistered"
        );
        Ok(())
    }
    /// Readiness checks live sessions, regardless of available capacity, without reserving work.
    #[must_use]
    pub fn has_live_workers(&self) -> bool {
        self.lock()
            .entries
            .values()
            .any(|entry| entry.heartbeat.elapsed() < self.timeout)
    }

    pub fn expire(&self) {
        let mut expired = Vec::new();
        self.lock().entries.retain(|id, entry| {
            let live = entry.heartbeat.elapsed() < self.timeout;
            if !live {
                expired.push(id.clone());
            }
            live
        });
        // Never hold the registry lock while a subscriber writes diagnostics.
        for id in expired {
            tracing::info!(event = "worker_expired", worker_id = %id, "Worker session expired");
        }
    }
}
impl<C: Clone> Registry<C> {
    /// Atomically select and reserve. Unknown runtimes deliberately defer compatibility to workers.
    /// # Errors
    /// Returns `Unavailable` or `Exhausted` when no worker can be selected.
    pub fn reserve(self: &Arc<Self>, runtime: Option<&str>) -> Result<Reservation<C>, Error> {
        let mut state = self.lock();
        let online: Vec<_> = state
            .entries
            .values()
            .filter(|e| {
                e.heartbeat.elapsed() < self.timeout
                    && runtime
                        .is_none_or(|r| e.worker.runtimes.iter().any(|supported| supported == r))
            })
            .collect();
        if online.is_empty() {
            return Err(Error::Unavailable);
        }
        // Reported busy slots can already include our dispatched calls. Use the
        // larger occupancy estimate, never their sum (which double-counts them).
        let effective = |e: &Entry<C>| {
            e.worker
                .maximum
                .saturating_sub(e.worker.available)
                .max(e.reservations)
        };
        let chosen = online
            .iter()
            .filter(|e| effective(e) < e.worker.maximum)
            .min_by(|a, b| {
                utilization(
                    effective(a),
                    a.worker.maximum,
                    effective(b),
                    b.worker.maximum,
                )
                .then_with(|| a.selected.cmp(&b.selected))
            })
            .ok_or(Error::Exhausted)?
            .worker
            .id
            .clone();
        state.sequence = state.sequence.saturating_add(1);
        let sequence = state.sequence;
        let entry = state.entries.get_mut(&chosen).ok_or(Error::Unavailable)?;
        entry.reservations = entry.reservations.checked_add(1).ok_or(Error::Exhausted)?;
        entry.selected = sequence;
        let reservation = Reservation {
            registry: Arc::clone(self),
            id: chosen,
            session: entry.worker.session.clone(),
            connection: entry.worker.connection.clone(),
        };
        drop(state);
        Ok(reservation)
    }
}
/// Dropping this guard releases capacity on success, failure, timeout, or cancellation.
pub struct Reservation<C> {
    registry: Arc<Registry<C>>,
    pub id: String,
    session: String,
    pub connection: C,
}
impl<C> Drop for Reservation<C> {
    fn drop(&mut self) {
        if let Some(entry) = self
            .registry
            .lock()
            .entries
            .get_mut(&self.id)
            .filter(|e| e.worker.session == self.session)
        {
            entry.reservations = entry.reservations.saturating_sub(1);
        }
    }
}
