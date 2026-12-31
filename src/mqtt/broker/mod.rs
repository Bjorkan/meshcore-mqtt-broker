mod denials;
mod heartbeat;
mod hooks;
mod notifications;
mod observer;
mod retained;
mod router;

pub use heartbeat::{BROKER_HEARTBEAT_INTERVAL, HeartbeatPublisher};
pub use hooks::MeshcoreHandler;
pub use observer::ObserverRegistry;
pub use retained::{MemoryRetainStorage, RetainedStats};
pub use router::PolicyRouter;

/// Run `operation` while holding the per-client entry lock for `id`.
/// A busy lock (another delayed close, sweep or handshake on the same client
/// ID) is retried `attempts` times, `retry` apart; no lock is held across a
/// sleep. Returns `None` if the lock never became free.
async fn with_entry_lock<T>(
    scx: &rmqtt::context::ServerContext,
    id: &rmqtt::types::Id,
    attempts: u32,
    retry: std::time::Duration,
    mut operation: impl FnMut(&dyn rmqtt::shared::Entry) -> T,
) -> Option<T> {
    for attempt in 0..attempts {
        let entry = scx.extends.shared().await.entry(id.clone());
        if let Ok(locked) = entry.try_lock().await {
            return Some(operation(locked.as_ref()));
        }
        if attempt + 1 < attempts {
            tokio::time::sleep(retry).await;
        }
    }
    None
}

/// A delayed disconnect or observer takeover targets one connection generation.
enum CloseResult {
    Closed,
    Stale,
    Busy,
}
async fn kick_session(scx: &rmqtt::context::ServerContext, id: rmqtt::types::Id) -> CloseResult {
    let entry = scx.extends.shared().await.entry(id.clone());
    let Ok(mut locked) = entry.try_lock().await else {
        return CloseResult::Busy;
    };
    if locked.id_same() != Some(true) {
        return CloseResult::Stale;
    }
    if let Err(error) = locked.kick(true, true, false).await {
        tracing::debug!(%error,"session close failed");
        return CloseResult::Busy;
    }
    CloseResult::Closed
}

/// Close every MQTT session at shutdown, live and offline.
///
/// The peer map's iterator holds a read lock on its current shard, and a
/// successful kick removes the peer from that same shard, so kicking while
/// iterating can block forever inside one poll (a timeout cannot interrupt
/// it). Snapshot the IDs first and drop the iterator, then close each one
/// only if it is still the current generation. Entries busy with another
/// operation are retried briefly; the caller bounds the total time.
pub async fn close_all_sessions(scx: &rmqtt::context::ServerContext) {
    let ids: Vec<rmqtt::types::Id> = scx
        .extends
        .shared()
        .await
        .iter()
        .map(|entry| entry.id())
        .collect();
    let mut pending = ids;
    for attempt in 0..20 {
        let mut busy = Vec::new();
        for id in pending {
            match kick_session(scx, id.clone()).await {
                CloseResult::Closed | CloseResult::Stale => {}
                CloseResult::Busy => busy.push(id),
            }
        }
        if busy.is_empty() {
            return;
        }
        if attempt == 19 {
            for id in &busy {
                denials::client_event!(warn, id, "shutdown: could not close MQTT session");
            }
            return;
        }
        pending = busy;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::with_entry_lock;
    use rmqtt::context::ServerContext;
    use rmqtt::types::Id;
    use std::time::Duration;

    #[tokio::test]
    async fn entry_lock_is_retried_until_free_and_gives_up_when_held() {
        let scx = ServerContext::new().build().await;
        let id = Id::from(0, "busy-client".into());
        let held = scx
            .extends
            .shared()
            .await
            .entry(id.clone())
            .try_lock()
            .await
            .expect("test lock");
        // Held for the whole budget: no operation runs.
        let mut ran = false;
        let outcome = with_entry_lock(&scx, &id, 3, Duration::from_millis(5), |_| ran = true).await;
        assert!(outcome.is_none());
        assert!(!ran);
        // Released while the caller is retrying: the operation then runs
        // exactly once, under the lock.
        let release = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(held);
        });
        let mut runs = 0;
        let outcome =
            with_entry_lock(&scx, &id, 100, Duration::from_millis(5), |_| runs += 1).await;
        release.await.unwrap();
        assert_eq!(outcome, Some(()));
        assert_eq!(runs, 1);
    }
}
