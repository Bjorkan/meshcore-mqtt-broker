use super::advert::{is_advert_packet, parse_verified_advert};
use super::ingress::{
    IngressEntry, IngressError, MAX_MQTT_PAYLOAD_BYTES, ObserverState, packet_candidate,
    relevant_topic,
};
use super::poster::{HttpMeshcorePoster, format_error};
use super::queue::{JobAdmission, JobRow, JobStatus, NodeState, QueueStats, node_state_live};
use super::radio::parse_radio_params;
use super::types::{MeshcoreIoError, MeshcorePoster, PosterResult, UploadJob};
use crate::config::MeshcoreIoConfig;
use indexmap::IndexMap;
use rand::RngExt;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

const OBSERVER_TTL_MS: u64 = 24 * 60 * 60 * 1_000;
const SEEN_ADVERT_TTL_MS: u64 = 72 * 60 * 60 * 1_000;
const MAX_INGRESS_ENTRIES: usize = 1_024;
const MAX_OBSERVER_ENTRIES: usize = 10_000;
const MAX_NODE_ENTRIES: usize = 50_000;
const MAX_INGRESS_ATTEMPTS: u8 = 5;
/// Delay ingress retries so later status messages can supply missing radio state.
const INGRESS_RETRY_DELAY_MS: u64 = 1_000;
const STATE_SWEEP_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct MeshcoreIoRuntime {
    inner: Arc<RuntimeInner>,
}

struct RuntimeInner {
    config: MeshcoreIoConfig,
    poster: Arc<dyn MeshcorePoster>,
    state: Mutex<RuntimeState>,
    notify: Notify,
    stopped: AtomicBool,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

#[derive(Default)]
struct RuntimeState {
    ingress: VecDeque<IngressEntry>,
    observer_radio: IndexMap<[u8; 32], ObserverState>,
    jobs: Vec<JobRow>,
    node_state: IndexMap<String, NodeState>,
    ingress_in_flight: bool,
    accepted_uploads: u64,
    rejected_uploads: u64,
    dry_run_uploads: u64,
    ingress_dropped: u64,
    dropped_uploads: u64,
    capacity_rejected_uploads: u64,
}
impl RuntimeState {
    fn drop_ingress(&mut self, reason: &str) {
        self.ingress_dropped += 1;
        if self.ingress_dropped.is_power_of_two() {
            tracing::warn!(drops = self.ingress_dropped, reason = %format_error(reason), "MeshCore.io ingress dropped");
        }
    }
}

impl MeshcoreIoRuntime {
    pub fn start(config: MeshcoreIoConfig) -> Result<Option<Self>, MeshcoreIoError> {
        if !config.enabled {
            return Ok(None);
        }
        let poster = Arc::new(HttpMeshcorePoster::new(config.clone())?);
        Ok(Some(Self::with_poster(config, poster, true)))
    }

    pub fn with_poster(
        config: MeshcoreIoConfig,
        poster: Arc<dyn MeshcorePoster>,
        start_workers: bool,
    ) -> Self {
        let runtime = Self {
            inner: Arc::new(RuntimeInner {
                config,
                poster,
                state: Mutex::new(RuntimeState::default()),
                notify: Notify::new(),
                stopped: AtomicBool::new(false),
                tasks: Mutex::new(Vec::new()),
            }),
        };
        if start_workers {
            let ingress = runtime.clone();
            runtime
                .inner
                .tasks
                .lock()
                .unwrap()
                .push(tokio::spawn(async move { ingress.ingress_loop().await }));
            for _ in 0..runtime.inner.config.workers {
                let worker = runtime.clone();
                runtime
                    .inner
                    .tasks
                    .lock()
                    .unwrap()
                    .push(tokio::spawn(async move { worker.worker_loop().await }));
            }
        }
        runtime
    }

    /// Accept only publications already authorized by the broker hooks.
    pub(crate) fn offer_publish(&self, generation: &str, topic: &str, payload: &[u8]) {
        if self.inner.stopped.load(Ordering::Acquire) || !relevant_topic(topic) {
            return;
        }
        // Retained clears contain no integration work.
        if payload.is_empty() {
            return;
        }
        if payload.len() > MAX_MQTT_PAYLOAD_BYTES {
            self.inner
                .state
                .lock()
                .unwrap()
                .drop_ingress("payload too large");
            return;
        }
        let now = now_ms();
        let radio_scope = radio_scope(topic, generation);
        let mut state = self.inner.state.lock().unwrap();
        if self.inner.stopped.load(Ordering::Acquire) {
            return;
        }
        if state.ingress.len() + state.ingress_in_flight as usize >= MAX_INGRESS_ENTRIES {
            state.drop_ingress("queue full");
            return;
        }
        state.ingress.push_back(IngressEntry {
            topic: topic.into(),
            payload: payload.to_vec(),
            radio_scope,
            received_at: now,
            attempts: 0,
            retry_at: tokio::time::Instant::now(),
        });
        drop(state);
        self.inner.notify.notify_waiters();
    }

    pub fn stats(&self) -> QueueStats {
        let now = now_ms();
        let state = self.inner.state.lock().unwrap();
        QueueStats {
            ingress_pending: state.ingress.len() + state.ingress_in_flight as usize,
            jobs_pending: state
                .jobs
                .iter()
                .filter(|row| row.status == JobStatus::Pending)
                .count(),
            jobs_processing: state
                .jobs
                .iter()
                .filter(|row| row.status == JobStatus::Processing)
                .count(),
            jobs_retrying: state
                .jobs
                .iter()
                .filter(|row| row.status == JobStatus::Retry)
                .count(),
            observer_entries: state
                .observer_radio
                .values()
                .filter(|row| row.expires_at > now)
                .count(),
            node_entries: state
                .node_state
                .values()
                .filter(|row| node_state_live(row, now))
                .count(),
            completed_uploads: state.accepted_uploads
                + state.rejected_uploads
                + state.dry_run_uploads,
            accepted_uploads: state.accepted_uploads,
            rejected_uploads: state.rejected_uploads,
            dry_run_uploads: state.dry_run_uploads,
            ingress_dropped: state.ingress_dropped,
            dropped_uploads: state.dropped_uploads,
            capacity_rejected_uploads: state.capacity_rejected_uploads,
        }
    }

    pub async fn stop(&self) {
        if self.inner.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        let tasks = std::mem::take(&mut *self.inner.tasks.lock().unwrap());
        for task in &tasks {
            task.abort();
        }
        for task in tasks {
            let _ = task.await;
        }
    }

    async fn ingress_loop(self) {
        let mut next_sweep = tokio::time::Instant::now() + STATE_SWEEP_INTERVAL;
        while !self.inner.stopped.load(Ordering::Acquire) {
            let now = now_ms();
            let instant = tokio::time::Instant::now();
            let entry = {
                let mut state = self.inner.state.lock().unwrap();
                if instant >= next_sweep {
                    sweep_state(&mut state, now);
                    next_sweep = instant + STATE_SWEEP_INTERVAL;
                }
                let index = state.ingress.iter().position(|row| row.retry_at <= instant);
                let entry = index.and_then(|index| state.ingress.remove(index));
                state.ingress_in_flight = entry.is_some();
                entry
            };
            let Some(mut entry) = entry else {
                tokio::select! {
                    _ = self.inner.notify.notified() => {}
                    _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                }
                continue;
            };
            // Only this task processes ingress. Move the entry out instead of
            // cloning a payload and looking it up later by a synthetic ID.
            let result = self.process_ingress_with_scope(
                &entry.topic,
                &entry.payload,
                entry.received_at,
                entry.radio_scope,
            );
            let mut state = self.inner.state.lock().unwrap();
            state.ingress_in_flight = false;
            match result {
                Ok(()) => {}
                Err(reason) if reason.retryable() => {
                    entry.attempts += 1;
                    if entry.attempts >= MAX_INGRESS_ATTEMPTS {
                        state.drop_ingress("radio status not received");
                    } else {
                        entry.retry_at = tokio::time::Instant::now()
                            + Duration::from_millis(INGRESS_RETRY_DELAY_MS);
                        state.ingress.push_back(entry);
                    }
                }
                Err(reason) => state.drop_ingress(&reason.to_string()),
            }
        }
    }

    #[cfg(test)]
    fn process_ingress(
        &self,
        topic: &str,
        payload: &[u8],
        received_at: u64,
    ) -> Result<(), IngressError> {
        self.process_ingress_with_scope(
            topic,
            payload,
            received_at,
            radio_scope(topic, "test-generation"),
        )
    }

    fn process_ingress_with_scope(
        &self,
        topic: &str,
        payload: &[u8],
        received_at: u64,
        radio_scope: [u8; 32],
    ) -> Result<(), IngressError> {
        // offer_publish admitted an exact status/packets topic after broker
        // authentication and ACL. Do not derive identity from the JSON again.
        let mut parts = topic.splitn(4, '/');
        let (Some("meshcore"), Some(_), Some(_), Some(subtopic)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(IngressError::UnknownTopic);
        };
        if subtopic == "status" {
            self.remember_status(radio_scope, payload, received_at);
            return Ok(());
        }
        if subtopic != "packets" {
            return Err(IngressError::UnknownTopic);
        }
        // Keepalives, retained clears and envelopes without usable raw
        // data are not ADVERT work; do not retry or warn for them.
        let Some(raw_packet) = packet_candidate(payload) else {
            return Ok(());
        };
        if !is_advert_packet(&raw_packet) {
            return Ok(());
        }
        let advert = parse_verified_advert(&raw_packet)?;
        if !advert.uploadable_type {
            return Ok(());
        }
        let params = self
            .inner
            .state
            .lock()
            .unwrap()
            .observer_radio
            .get(&radio_scope)
            .filter(|row| row.expires_at > now_ms())
            .map(|row| row.params)
            .unwrap_or_default()
            .rounded();
        if !params.valid() {
            return Err(IngressError::InvalidRadioParameters);
        }
        let job = UploadJob {
            retries_allowed: self.inner.config.attempts,
            advert_timestamp: advert.timestamp,
            node_public_key: advert.public_key,
            raw_packet_hex: hex::encode(raw_packet),
            radio_params: params,
        };
        match self.admit_job(job) {
            JobAdmission::CapacityRejected => Err(IngressError::UploadQueueAtCapacity),
            JobAdmission::Enqueued | JobAdmission::Duplicate => Ok(()),
        }
    }

    fn remember_status(&self, radio_scope: [u8; 32], payload: &[u8], received_at: u64) {
        let Ok(value) = serde_json::from_slice::<Value>(payload) else {
            return;
        };
        let Some(object) = value.as_object() else {
            return;
        };
        let params = parse_radio_params(object);
        if !params.valid() {
            return;
        }
        let mut state = self.inner.state.lock().unwrap();
        state.observer_radio.shift_remove(&radio_scope);
        state.observer_radio.insert(
            radio_scope,
            ObserverState {
                params,
                expires_at: received_at + OBSERVER_TTL_MS,
            },
        );
        while state.observer_radio.len() > MAX_OBSERVER_ENTRIES {
            state.observer_radio.shift_remove_index(0);
        }
    }

    #[must_use]
    pub fn admit_job(&self, job: UploadJob) -> JobAdmission {
        let now = now_ms();
        let mut state = self.inner.state.lock().unwrap();
        if state
            .node_state
            .get(&job.node_public_key)
            .is_some_and(|node| {
                node.accepted_expires_at > now
                    && (node.accepted_timestamp >= job.advert_timestamp
                        || job.advert_timestamp
                            < node
                                .accepted_timestamp
                                .saturating_add(self.inner.config.min_reupload_seconds as u32))
            })
        {
            return JobAdmission::Duplicate;
        }
        if state
            .jobs
            .iter()
            .any(|row| row.job.node_public_key == job.node_public_key)
        {
            return JobAdmission::Duplicate;
        }
        if state.jobs.len() >= self.inner.config.max_queued_uploads {
            state.capacity_rejected_uploads += 1;
            return JobAdmission::CapacityRejected;
        }
        state.jobs.push(JobRow {
            job,
            status: JobStatus::Pending,
            next_attempt_at: now,
            attempt_count: 0,
        });
        drop(state);
        self.inner.notify.notify_waiters();
        JobAdmission::Enqueued
    }

    async fn worker_loop(self) {
        while !self.inner.stopped.load(Ordering::Acquire) {
            let row = self.claim_job();
            let Some(row) = row else {
                tokio::select! {
                    _ = self.inner.notify.notified() => {}
                    _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                }
                continue;
            };
            self.process_job(row).await;
        }
    }

    fn claim_job(&self) -> Option<JobRow> {
        let now = now_ms();
        let mut state = self.inner.state.lock().unwrap();
        let index = state
            .jobs
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                matches!(row.status, JobStatus::Pending | JobStatus::Retry)
                    && row.next_attempt_at <= now
            })
            .min_by_key(|(_, row)| row.next_attempt_at)
            .map(|(index, _)| index)?;
        state.jobs[index].status = JobStatus::Processing;
        state.jobs[index].attempt_count += 1;
        Some(state.jobs[index].clone())
    }

    async fn process_job(&self, row: JobRow) {
        if row.attempt_count > row.job.retries_allowed.max(1) {
            self.finish_dropped(&row.job.node_public_key, "attempt limit reached");
            return;
        }
        let result = self.inner.poster.post(&row.job).await;
        match result {
            result @ (PosterResult::Accepted
            | PosterResult::PermanentlyRejected(_)
            | PosterResult::DryRun) => {
                self.finish_completed(&row.job, result);
            }
            PosterResult::Retry(_error) if row.attempt_count < row.job.retries_allowed.max(1) => {
                self.schedule_retry(&row.job.node_public_key)
            }
            PosterResult::Retry(error) => self.finish_dropped(&row.job.node_public_key, &error),
        }
    }

    fn schedule_retry(&self, key: &str) {
        let now = now_ms();
        let mut state = self.inner.state.lock().unwrap();
        let Some(row) = state
            .jobs
            .iter_mut()
            .find(|row| row.job.node_public_key == key && row.status == JobStatus::Processing)
        else {
            return;
        };
        let base = self.inner.config.retry_delay_ms;
        let backoff = base
            .saturating_mul(2_u64.saturating_pow(row.attempt_count.saturating_sub(1)))
            .min(300_000);
        let jitter_max = 1_000.min(backoff / 4 + 1);
        let jitter = if jitter_max == 0 {
            0
        } else {
            rand::rng().random_range(0..jitter_max)
        };
        row.status = JobStatus::Retry;
        row.next_attempt_at = now + backoff + jitter;
    }

    fn finish_completed(&self, job: &UploadJob, result: PosterResult) {
        let now = now_ms();
        let mut state = self.inner.state.lock().unwrap();
        state
            .jobs
            .retain(|row| row.job.node_public_key != job.node_public_key);
        match &result {
            PosterResult::Accepted => state.accepted_uploads += 1,
            PosterResult::PermanentlyRejected(_) => state.rejected_uploads += 1,
            PosterResult::DryRun => state.dry_run_uploads += 1,
            PosterResult::Retry(_) => unreachable!("retry is not a completion"),
        }
        if result == PosterResult::Accepted {
            state.node_state.shift_remove(&job.node_public_key);
            state.node_state.insert(
                job.node_public_key.clone(),
                NodeState {
                    accepted_timestamp: job.advert_timestamp,
                    accepted_expires_at: now + SEEN_ADVERT_TTL_MS,
                },
            );
            while state.node_state.len() > MAX_NODE_ENTRIES {
                state.node_state.shift_remove_index(0);
            }
        }
    }

    fn finish_dropped(&self, key: &str, reason: &str) {
        let mut state = self.inner.state.lock().unwrap();
        state.jobs.retain(|row| row.job.node_public_key != key);
        state.dropped_uploads += 1;
        if state.dropped_uploads.is_power_of_two() {
            tracing::warn!(drops = state.dropped_uploads, reason = %format_error(reason), "MeshCore.io uploads dropped");
        }
    }
}

// The canonical topic prefix binds radio to IATA and observer key. The
// exact established RMQTT generation prevents reconnects inheriting old
// radio data. Hashing keeps cache keys bounded even for long client IDs.
fn radio_scope(topic: &str, generation: &str) -> [u8; 32] {
    let namespace = topic.rsplit_once('/').map_or(topic, |(prefix, _)| prefix);
    Sha256::new()
        .chain_update(namespace.as_bytes())
        .chain_update([0])
        .chain_update(generation.as_bytes())
        .finalize()
        .into()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn sweep_state(state: &mut RuntimeState, now: u64) {
    state.observer_radio.retain(|_, row| row.expires_at > now);
    state.node_state.retain(|_, row| node_state_live(row, now));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meshcore_io::RadioParams;
    use crate::meshcore_io::advert::signed_test_packet;
    use async_trait::async_trait;
    use std::sync::atomic::AtomicUsize;

    fn config() -> MeshcoreIoConfig {
        MeshcoreIoConfig {
            enabled: true,
            api_url: "https://example.invalid".into(),
            private_key: Some(hex::encode([7_u8; 32])),
            min_reupload_seconds: 3_600,
            request_timeout_ms: 1_000,
            workers: 1,
            max_queued_uploads: 1,
            attempts: 2,
            retry_delay_ms: 0,
            ..Default::default()
        }
    }

    fn job(suffix: char) -> UploadJob {
        let node_public_key = format!("{}{}", "a".repeat(63), suffix);
        UploadJob {
            retries_allowed: 2,
            advert_timestamp: 100,
            node_public_key,
            raw_packet_hex: "00".into(),
            radio_params: RadioParams {
                freq: Some(869.525),
                cr: Some(5.0),
                sf: Some(11.0),
                bw: Some(125.0),
            },
        }
    }

    struct SequencePoster {
        calls: AtomicUsize,
        retry_first: bool,
    }

    struct BlockingPoster {
        started: tokio::sync::Semaphore,
    }

    #[async_trait]
    impl MeshcorePoster for BlockingPoster {
        async fn post(&self, _job: &UploadJob) -> PosterResult {
            self.started.add_permits(1);
            std::future::pending().await
        }
    }

    #[async_trait]
    impl MeshcorePoster for SequencePoster {
        async fn post(&self, _job: &UploadJob) -> PosterResult {
            let call = self.calls.fetch_add(1, Ordering::AcqRel);
            if self.retry_first && call == 0 {
                PosterResult::Retry("temporary".into())
            } else {
                PosterResult::Accepted
            }
        }
    }

    #[test]
    fn radio_is_scoped_to_generation_and_iata() {
        let runtime = MeshcoreIoRuntime::with_poster(
            config(),
            Arc::new(SequencePoster {
                calls: AtomicUsize::new(0),
                retry_first: false,
            }),
            false,
        );
        let (packet, key) = signed_test_packet(100);
        let status_topic = format!("meshcore/STO/{key}/status");
        let packet_topic = format!("meshcore/STO/{key}/packets");
        let other_iata = format!("meshcore/GOT/{key}/packets");
        let payload = format!(r#"{{"raw":"{}"}}"#, hex::encode(packet));
        let old_scope = radio_scope(&status_topic, "old");
        runtime.remember_status(old_scope, br#"{"radio":"869.525,125,11,5"}"#, now_ms());
        for scope in [
            radio_scope(&status_topic, "new"),
            radio_scope(&other_iata, "old"),
        ] {
            assert!(matches!(
                runtime.process_ingress_with_scope(
                    &packet_topic,
                    payload.as_bytes(),
                    now_ms(),
                    scope
                ),
                Err(IngressError::InvalidRadioParameters)
            ));
        }
        runtime
            .process_ingress_with_scope(&packet_topic, payload.as_bytes(), now_ms(), old_scope)
            .unwrap();
        assert_eq!(
            runtime.claim_job().unwrap().job.radio_params.freq,
            Some(869.525)
        );
    }

    #[test]
    fn capacity_pressure_drops_work_without_an_ingress_retry() {
        assert!(!IngressError::UploadQueueAtCapacity.retryable());
        assert!(IngressError::InvalidRadioParameters.retryable());
    }

    #[test]
    fn ingress_oversize_is_counted_without_admission() {
        let runtime = MeshcoreIoRuntime::with_poster(
            config(),
            Arc::new(SequencePoster {
                calls: AtomicUsize::new(0),
                retry_first: false,
            }),
            false,
        );
        let topic = format!("meshcore/STO/{}/packets", "a".repeat(64));
        runtime.offer_publish(
            "test-generation",
            &topic,
            &vec![0; MAX_MQTT_PAYLOAD_BYTES + 1],
        );
        assert_eq!(runtime.stats().ingress_dropped, 1);
        assert_eq!(runtime.stats().ingress_pending, 0);
    }

    #[tokio::test]
    async fn retry_completion_drop_and_queue_counters_match_contract() {
        let poster = Arc::new(SequencePoster {
            calls: AtomicUsize::new(0),
            retry_first: true,
        });
        let runtime = MeshcoreIoRuntime::with_poster(config(), poster.clone(), false);
        assert_eq!(runtime.admit_job(job('1')), JobAdmission::Enqueued);
        assert_eq!(runtime.admit_job(job('1')), JobAdmission::Duplicate);
        assert_eq!(runtime.admit_job(job('2')), JobAdmission::CapacityRejected);
        assert_eq!(runtime.stats().jobs_pending, 1);
        assert_eq!(runtime.stats().capacity_rejected_uploads, 1);
        let first = runtime.claim_job().unwrap();
        runtime.process_job(first).await;
        assert_eq!(runtime.stats().jobs_retrying, 1);
        let retry = runtime.claim_job().unwrap();
        assert_eq!(retry.attempt_count, 2);
        runtime.process_job(retry).await;
        assert_eq!(runtime.stats().completed_uploads, 1);
        assert_eq!(runtime.stats().accepted_uploads, 1);
        assert_eq!(runtime.stats().dropped_uploads, 0);
        assert_eq!(poster.calls.load(Ordering::Acquire), 2);
        assert_eq!(runtime.admit_job(job('1')), JobAdmission::Duplicate);
        assert_eq!(runtime.admit_job(job('2')), JobAdmission::Enqueued);
        assert_eq!(runtime.stats().jobs_pending, 1);

        let dropping = Arc::new(SequencePoster {
            calls: AtomicUsize::new(0),
            retry_first: true,
        });
        let runtime = MeshcoreIoRuntime::with_poster(
            MeshcoreIoConfig {
                attempts: 1,
                ..config()
            },
            dropping,
            false,
        );
        let mut one_attempt = job('3');
        one_attempt.retries_allowed = 1;
        assert_eq!(runtime.admit_job(one_attempt), JobAdmission::Enqueued);
        let row = runtime.claim_job().unwrap();
        runtime.process_job(row).await;
        assert_eq!(runtime.stats().dropped_uploads, 1);
    }

    #[tokio::test]
    async fn shutdown_cancels_an_in_flight_http_upload_and_joins_workers() {
        let poster = Arc::new(BlockingPoster {
            started: tokio::sync::Semaphore::new(0),
        });
        let runtime = MeshcoreIoRuntime::with_poster(config(), poster.clone(), true);
        assert_eq!(runtime.admit_job(job('1')), JobAdmission::Enqueued);
        let permit = tokio::time::timeout(Duration::from_secs(1), poster.started.acquire())
            .await
            .expect("worker did not start upload")
            .unwrap();
        permit.forget();
        tokio::time::timeout(Duration::from_secs(1), runtime.stop())
            .await
            .expect("shutdown did not cancel in-flight upload");
    }

    #[tokio::test(start_paused = true)]
    async fn idle_ingress_worker_sweeps_expired_state() {
        let runtime = MeshcoreIoRuntime::with_poster(
            config(),
            Arc::new(SequencePoster {
                calls: AtomicUsize::new(0),
                retry_first: false,
            }),
            true,
        );
        tokio::task::yield_now().await;
        runtime.inner.state.lock().unwrap().observer_radio.insert(
            [42; 32],
            ObserverState {
                params: RadioParams::default(),
                expires_at: 0,
            },
        );

        tokio::time::advance(STATE_SWEEP_INTERVAL).await;
        tokio::task::yield_now().await;

        assert!(
            runtime
                .inner
                .state
                .lock()
                .unwrap()
                .observer_radio
                .is_empty()
        );
        runtime.stop().await;
    }

    #[test]
    fn repeated_status_can_restore_the_previous_radio_profile() {
        let runtime = MeshcoreIoRuntime::with_poster(
            config(),
            Arc::new(SequencePoster {
                calls: AtomicUsize::new(0),
                retry_first: false,
            }),
            false,
        );
        let topic = format!("meshcore/STO/{}/status", "b".repeat(64));
        let first = br#"{"radio":"869.525,125,11,5"}"#;
        let second = br#"{"radio":"868.125,125,11,5"}"#;
        for payload in [first.as_slice(), second.as_slice(), first.as_slice()] {
            runtime.offer_publish("test-generation", &topic, payload);
        }
        assert_eq!(runtime.stats().ingress_pending, 3);
        let mut state = runtime.inner.state.lock().unwrap();
        let entries = std::mem::take(&mut state.ingress);
        drop(state);
        for entry in entries {
            runtime
                .process_ingress_with_scope(
                    &entry.topic,
                    &entry.payload,
                    entry.received_at,
                    entry.radio_scope,
                )
                .unwrap();
        }
        assert_eq!(
            runtime
                .inner
                .state
                .lock()
                .unwrap()
                .observer_radio
                .get(&radio_scope(&topic, "test-generation"))
                .unwrap()
                .params
                .freq,
            Some(869.525)
        );
    }

    #[test]
    fn ingress_capacity_is_bounded_and_new_work_can_enter_when_space_frees() {
        let runtime = MeshcoreIoRuntime::with_poster(
            config(),
            Arc::new(SequencePoster {
                calls: AtomicUsize::new(0),
                retry_first: false,
            }),
            false,
        );
        let topic = format!("meshcore/STO/{}/status", "b".repeat(64));
        for _ in 0..MAX_INGRESS_ENTRIES {
            runtime.offer_publish("test-generation", &topic, b"{}");
        }
        runtime.offer_publish("test-generation", &topic, b"{}");
        assert_eq!(runtime.stats().ingress_pending, MAX_INGRESS_ENTRIES);
        assert_eq!(runtime.stats().ingress_dropped, 1);
        runtime.inner.state.lock().unwrap().ingress.pop_front();
        runtime.offer_publish("test-generation", &topic, b"{}");
        assert_eq!(runtime.stats().ingress_pending, MAX_INGRESS_ENTRIES);
        assert_eq!(runtime.stats().ingress_dropped, 1);
    }

    #[test]
    fn concurrent_ingress_and_cleanup_preserve_every_accepted_entry() {
        let runtime = MeshcoreIoRuntime::with_poster(
            config(),
            Arc::new(SequencePoster {
                calls: AtomicUsize::new(0),
                retry_first: false,
            }),
            false,
        );
        std::thread::scope(|scope| {
            for worker in 0..4 {
                let runtime = runtime.clone();
                scope.spawn(move || {
                    let topic = format!("meshcore/STO/{}/status", "b".repeat(64));
                    for index in 0..128 {
                        runtime.offer_publish(
                            "test-generation",
                            &topic,
                            format!("worker-{worker}-message-{index}").as_bytes(),
                        );
                    }
                });
            }
            let runtime = runtime.clone();
            scope.spawn(move || {
                for _ in 0..20 {
                    sweep_state(&mut runtime.inner.state.lock().unwrap(), now_ms());
                    std::thread::yield_now();
                }
            });
        });
        assert_eq!(runtime.stats().ingress_pending, 512);
    }

    #[test]
    fn retained_clears_and_packet_keepalives_create_no_upload_work() {
        let runtime = MeshcoreIoRuntime::with_poster(
            config(),
            Arc::new(SequencePoster {
                calls: AtomicUsize::new(0),
                retry_first: false,
            }),
            false,
        );
        let key = "a".repeat(64);
        let topic = format!("meshcore/STO/{}/status", key.to_ascii_uppercase());
        runtime.process_ingress(&topic, b"", now_ms()).unwrap();
        assert_eq!(runtime.stats().observer_entries, 0);
        let payload = serde_json::json!({"origin_id":key,"radio":"869.525000,125.0,11,5"});
        runtime
            .process_ingress(&topic, payload.to_string().as_bytes(), now_ms())
            .unwrap();
        assert_eq!(runtime.stats().observer_entries, 1);
        let packets = topic.replace("/status", "/packets");
        for payload in [
            b"".as_slice(),
            br#"{"len":"0","raw":""}"#,
            br#"{"raw":"invalid"}"#,
        ] {
            runtime
                .process_ingress(&packets, payload, now_ms())
                .unwrap();
        }
        assert_eq!(runtime.stats().jobs_pending, 0);
    }

    #[test]
    fn unknown_ingress_subtopic_is_a_terminal_error() {
        let runtime = MeshcoreIoRuntime::with_poster(
            config(),
            Arc::new(SequencePoster {
                calls: AtomicUsize::new(0),
                retry_first: false,
            }),
            false,
        );
        let topic = format!("meshcore/STO/{}/other", "a".repeat(64));
        assert!(matches!(
            runtime.process_ingress(&topic, b"{}", now_ms()),
            Err(IngressError::UnknownTopic)
        ));
    }

    #[tokio::test]
    async fn uppercase_hex_advert_reaches_the_upload_poster() {
        let poster = Arc::new(SequencePoster {
            calls: AtomicUsize::new(0),
            retry_first: false,
        });
        let runtime = MeshcoreIoRuntime::with_poster(config(), poster.clone(), false);
        let (packet, key) = signed_test_packet(100);
        let status_topic = format!("meshcore/STO/{key}/status");
        let status = format!(r#"{{"origin_id":"{key}","radio":"869.525000,125.0,11,5"}}"#);
        runtime
            .process_ingress(&status_topic, status.as_bytes(), now_ms())
            .unwrap();

        let packet_topic = format!("meshcore/STO/{key}/packets");
        let payload = format!(
            r#"{{"type":"PACKET","direction":"rx","raw":"{}"}}"#,
            hex::encode_upper(&packet)
        );
        runtime
            .process_ingress(&packet_topic, payload.as_bytes(), now_ms())
            .unwrap();
        let job = runtime
            .claim_job()
            .expect("uppercase ADVERT was not queued");
        assert_eq!(job.job.raw_packet_hex, hex::encode(packet));
        runtime.process_job(job).await;
        assert_eq!(poster.calls.load(Ordering::Acquire), 1);
        assert_eq!(runtime.stats().completed_uploads, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn malformed_ingress_is_dropped_without_retry() {
        let runtime = MeshcoreIoRuntime::with_poster(
            config(),
            Arc::new(SequencePoster {
                calls: AtomicUsize::new(0),
                retry_first: false,
            }),
            true,
        );
        let topic = format!("meshcore/STO/{}/packets", "a".repeat(64));
        runtime.offer_publish("test-generation", &topic, b"xyz");
        tokio::time::advance(Duration::from_millis(1)).await;
        tokio::task::yield_now().await;
        assert_eq!(runtime.stats().ingress_pending, 0);
        runtime.stop().await;
    }

    #[test]
    fn invalid_advert_signature_is_terminal_but_missing_radio_state_retries() {
        let runtime = MeshcoreIoRuntime::with_poster(
            config(),
            Arc::new(SequencePoster {
                calls: AtomicUsize::new(0),
                retry_first: false,
            }),
            false,
        );
        let (mut packet, key) = signed_test_packet(100);
        packet[50] ^= 1;
        let packet_topic = format!("meshcore/STO/{key}/packets");
        let payload = format!(r#"{{"origin_id":"{key}","raw":"{}"}}"#, hex::encode(packet));
        assert!(matches!(
            runtime.process_ingress(&packet_topic, payload.as_bytes(), now_ms()),
            Err(IngressError::InvalidAdvert(_))
        ));

        let (packet, key) = signed_test_packet(101);
        let packet_topic = format!("meshcore/STO/{key}/packets");
        let payload = format!(r#"{{"origin_id":"{key}","raw":"{}"}}"#, hex::encode(packet));
        assert!(matches!(
            runtime.process_ingress(&packet_topic, payload.as_bytes(), now_ms()),
            Err(IngressError::InvalidRadioParameters)
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn status_arriving_after_the_packet_unblocks_it_on_retry() {
        let runtime = MeshcoreIoRuntime::with_poster(
            config(),
            Arc::new(SequencePoster {
                calls: AtomicUsize::new(0),
                retry_first: false,
            }),
            true,
        );
        let (packet, key) = signed_test_packet(100);
        let packets_topic = format!("meshcore/STO/{key}/packets");
        let packet_payload = format!(
            r#"{{"origin_id":"{key}","raw":"{}"}}"#,
            hex::encode(&packet)
        );
        runtime.offer_publish("test-generation", &packets_topic, packet_payload.as_bytes());
        // The status (radio parameters) arrives right after the packet.
        let status_topic = format!("meshcore/STO/{key}/status");
        let status_payload = format!(r#"{{"origin_id":"{key}","radio":"869.525000,125.0,11,5"}}"#);
        runtime.offer_publish("test-generation", &status_topic, status_payload.as_bytes());

        // Before the ~1 s backoff elapses the packet must not have been
        // uploaded: the first attempt failed for missing radio state.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(runtime.stats().completed_uploads, 0);

        // After the backoff the retry sees the freshly remembered radio
        // parameters and completes the upload.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while runtime.stats().completed_uploads == 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(runtime.stats().completed_uploads, 1);
        runtime.stop().await;
    }
}
