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
                tracing::warn!(client = %id, "shutdown: could not close MQTT session");
            }
            return;
        }
        pending = busy;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}
