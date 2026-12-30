#![allow(clippy::panic_in_result_fn)]
use super::*;
fn worker(id: &str, session: &str, maximum: u32, available: u32) -> Worker<()> {
    Worker {
        id: id.into(),
        session: session.into(),
        endpoint: "http://localhost".into(),
        runtimes: vec!["wasm".into()],
        maximum,
        available,
        connection: (),
    }
}
#[tokio::test(start_paused = true)]
async fn sessions_expiration_and_stale_updates() -> Result<(), Error> {
    let registry = Registry::new(Duration::from_secs(10));
    registry.register(worker("a", "old", 2, 2))?;
    let old = registry.reserve(None)?;
    registry.register(worker("a", "new", 1, 1))?;
    let current = registry.reserve(None)?;
    drop(old);
    assert!(matches!(registry.reserve(None), Err(Error::Exhausted)));
    assert_eq!(registry.heartbeat("a", "old", 2), Err(Error::NotFound));
    assert_eq!(registry.unregister("a", "old"), Err(Error::NotFound));
    drop(current);
    tokio::time::advance(Duration::from_secs(9)).await;
    registry.heartbeat("a", "new", 1)?;
    tokio::time::advance(Duration::from_secs(9)).await;
    assert!(registry.reserve(None).is_ok());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(matches!(registry.reserve(None), Err(Error::Unavailable)));
    assert_eq!(registry.heartbeat("a", "new", 1), Err(Error::NotFound));
    registry.expire();
    assert_eq!(registry.unregister("a", "new"), Err(Error::NotFound));
    Ok(())
}
#[test]
fn fairness_utilization_and_capacity() -> Result<(), Error> {
    let registry = Registry::new(Duration::from_secs(10));
    assert!(matches!(registry.reserve(None), Err(Error::Unavailable)));
    registry.register(worker("a", "1", 4, 4))?;
    registry.register(worker("b", "1", 2, 2))?;
    let a = registry.reserve(None)?;
    let b = registry.reserve(None)?;
    assert_eq!(a.id, "a");
    assert_eq!(b.id, "b");
    let next = registry.reserve(None)?;
    assert_eq!(next.id, "a");
    drop((a, b, next));
    let ids: Vec<_> = (0..6)
        .map(|_| registry.reserve(None).map(|r| r.id.clone()))
        .collect::<Result<_, _>>()?;
    assert!(ids.windows(2).all(|pair| pair.first() != pair.get(1)));
    assert!(matches!(
        registry.reserve(Some("unknown")),
        Err(Error::Unavailable)
    ));
    registry.unregister("a", "1")?;
    registry.heartbeat("b", "1", 0)?;
    assert!(matches!(registry.reserve(None), Err(Error::Exhausted)));
    Ok(())
}
#[test]
fn heartbeat_does_not_double_count_or_erase_reservations() -> Result<(), Error> {
    let registry = Registry::new(Duration::from_secs(10));
    registry.register(worker("a", "1", 2, 2))?;
    let first = registry.reserve(None)?;
    registry.heartbeat("a", "1", 1)?;
    let second = registry.reserve(None)?;
    registry.heartbeat("a", "1", 2)?;
    assert!(matches!(registry.reserve(None), Err(Error::Exhausted)));
    drop(first);
    assert!(registry.reserve(None).is_ok());
    drop(second);
    Ok(())
}
// Spawn every participant before joining: lazy iteration would deadlock the barrier.
#[allow(clippy::needless_collect)]
#[test]
fn concurrent_reservations_are_atomic() -> Result<(), Error> {
    let registry = Registry::new(Duration::from_secs(10));
    registry.register(worker("a", "1", 4, 4))?;
    let barrier = Arc::new(std::sync::Barrier::new(20));
    let handles: Vec<_> = (0..20)
        .map(|_| {
            let registry = Arc::clone(&registry);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                let reservation = registry.reserve(None);
                barrier.wait();
                reservation
            })
        })
        .collect();
    let reservations: Vec<_> = handles
        .into_iter()
        .filter_map(|h| h.join().ok())
        .filter_map(Result::ok)
        .collect();
    assert_eq!(reservations.len(), 4);
    drop(reservations);
    assert!(registry.reserve(None).is_ok());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn readiness_checks_live_sessions_without_reserving_capacity() -> Result<(), Error> {
    let registry = Registry::new(Duration::from_secs(10));
    assert!(!registry.has_live_workers());
    registry.register(worker("a", "1", 1, 1))?;
    for _ in 0..3 {
        assert!(registry.has_live_workers());
    }
    let reservation = registry.reserve(None)?;
    assert!(registry.has_live_workers());
    assert!(matches!(registry.reserve(None), Err(Error::Exhausted)));
    drop(reservation);
    registry.heartbeat("a", "1", 0)?;
    assert!(registry.has_live_workers());
    tokio::time::advance(Duration::from_secs(10)).await;
    assert!(!registry.has_live_workers());
    // Readiness does not prune sessions; expiration remains an explicit operation.
    registry.unregister("a", "1")?;
    registry.register(worker("b", "2", 1, 1))?;
    assert!(registry.has_live_workers());
    registry.unregister("b", "2")?;
    assert!(!registry.has_live_workers());
    Ok(())
}

#[test]
fn registration_rejects_unsafe_worker_ids_before_insertion() -> Result<(), Error> {
    let registry = Registry::new(Duration::from_secs(10));
    for id in [
        String::new(),
        "worker\nsecret".into(),
        "https://user:password@host".into(),
        "wörker".into(),
        "x".repeat(129),
    ] {
        assert_eq!(
            registry.register(worker(&id, "session", 1, 1)),
            Err(Error::Invalid)
        );
        assert!(!registry.has_live_workers());
    }
    let longest = "x".repeat(128);
    for id in ["Worker-01.example_local", &longest] {
        registry.register(worker(id, "session", 1, 1))?;
        registry.unregister(id, "session")?;
    }
    Ok(())
}
