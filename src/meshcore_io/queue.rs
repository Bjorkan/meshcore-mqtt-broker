use super::types::UploadJob;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct QueueStats {
    pub ingress_pending: usize,
    pub jobs_pending: usize,
    pub jobs_processing: usize,
    pub jobs_retrying: usize,
    pub observer_entries: usize,
    pub node_entries: usize,
    pub completed_uploads: u64,
    pub accepted_uploads: u64,
    pub rejected_uploads: u64,
    pub dry_run_uploads: u64,
    pub ingress_dropped: u64,
    pub dropped_uploads: u64,
    pub capacity_rejected_uploads: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JobAdmission {
    Enqueued,
    Duplicate,
    CapacityRejected,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum JobStatus {
    Pending,
    Processing,
    Retry,
}

#[derive(Clone)]
pub(super) struct JobRow {
    pub(super) job: UploadJob,
    pub(super) status: JobStatus,
    pub(super) next_attempt_at: tokio::time::Instant,
    pub(super) attempt_count: u32,
}
