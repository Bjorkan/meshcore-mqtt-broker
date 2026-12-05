use crate::meshcore_io::{MeshcoreIoRuntime, QueueStats};
use crate::mqtt::broker::{MemoryRetainStorage, MeshcoreHandler};
use crate::target_mqtt::TargetBridge;
use serde_json::{Value, json};
use std::time::Instant;

#[derive(Clone)]
pub struct StatusState {
    started_at: Instant,
    instance_id: String,
    handler: MeshcoreHandler,
    retained: MemoryRetainStorage,
    target: Option<TargetBridge>,
    meshcore_io: Option<MeshcoreIoRuntime>,
    meshcore_io_enabled: bool,
}

impl StatusState {
    pub fn new(
        instance_id: String,
        handler: MeshcoreHandler,
        retained: MemoryRetainStorage,
        target: Option<TargetBridge>,
        meshcore_io: Option<MeshcoreIoRuntime>,
        meshcore_io_enabled: bool,
    ) -> Self {
        Self {
            started_at: Instant::now(),
            instance_id,
            handler,
            retained,
            target,
            meshcore_io,
            meshcore_io_enabled,
        }
    }

    pub async fn body(&self) -> Value {
        let retained = self.retained.stats().await;
        let target = self.target.as_ref().map_or_else(
            || json!({ "enabled": false }),
            |target| {
                let status = target.status();
                json!({
                    "enabled": status.enabled,
                    "connected": status.connected,
                    "droppedMessages": status.dropped_messages,
                    "successfulMessages": status.successful_messages,
                    "pendingMessages": target.pending_count(),
                })
            },
        );
        let stats = self
            .meshcore_io
            .as_ref()
            .map(MeshcoreIoRuntime::stats)
            .unwrap_or_default();
        json!({
            "status": "ok",
            "storage": "stateless",
            "instanceId": self.instance_id,
            "uptimeMs": self.started_at.elapsed().as_millis() as u64,
            "observers": self.handler.observer_count(),
            "retained": {
                "entries": retained.entries,
                "accountedBytes": retained.accounted_bytes,
                "maxEntries": retained.max_entries,
                "maxAccountedBytes": retained.max_accounted_bytes,
                "capacityRejections": retained.capacity_rejections,
            },
            "target": target,
            "meshcoreIo": meshcore_stats(self.meshcore_io_enabled, stats),
        })
    }
}

fn meshcore_stats(enabled: bool, stats: QueueStats) -> Value {
    json!({
        "enabled": enabled,
        "ingressPending": stats.ingress_pending,
        "jobsPending": stats.jobs_pending,
        "jobsProcessing": stats.jobs_processing,
        "jobsRetrying": stats.jobs_retrying,
        "observerEntries": stats.observer_entries,
        "nodeEntries": stats.node_entries,
        "completedUploads": stats.completed_uploads,
        "acceptedUploads": stats.accepted_uploads,
        "rejectedUploads": stats.rejected_uploads,
        "dryRunUploads": stats.dry_run_uploads,
        "ingressDropped": stats.ingress_dropped,
        "droppedUploads": stats.dropped_uploads,
        "capacityRejectedUploads": stats.capacity_rejected_uploads,
    })
}
