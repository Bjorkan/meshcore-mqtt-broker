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
