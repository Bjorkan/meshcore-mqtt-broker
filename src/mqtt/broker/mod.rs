mod heartbeat;
mod hooks;
mod notifications;
mod observer;
mod retained;
mod router;
mod status_guard;

pub use heartbeat::{BROKER_HEARTBEAT_INTERVAL, HeartbeatPublisher};
pub use hooks::MeshcoreHandler;
pub use observer::ObserverRegistry;
pub use retained::MemoryRetainStorage;
pub use router::PolicyRouter;

/// A delayed disconnect or observer takeover targets one connection generation.
async fn kick_session(scx: &rmqtt::context::ServerContext, id: rmqtt::types::Id) {
    let entry = scx.extends.shared().await.entry(id.clone());
    if let Ok(mut locked) = entry.try_lock().await
        && locked.id_same() == Some(true)
        && let Err(error) = locked.kick(true, true, false).await
    {
        tracing::debug!(client = %id, %error, "session close failed");
    }
}
