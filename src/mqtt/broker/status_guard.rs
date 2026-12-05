use crate::mqtt::errors::{ObserverError, ObserverErrorCode as Code};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

/// A status message whose device
/// timestamp is older than the newest accepted one for the same public key
/// is rejected with `PUBLISH_STALE_STATUS`. Equal timestamps are accepted
/// (two observers may legitimately re-send the same device timestamp).
/// Missing or unparseable timestamps skip the guard entirely.
pub const STALE_STATUS_GUARD_TTL_MS: u64 = 48 * 60 * 60 * 1_000;
const MAX_OBSERVED_OBSERVERS: usize = 50_000;
const SWEEP_INTERVAL_MS: u64 = 60 * 1_000;

#[derive(Clone)]
pub struct StatusGuard {
    state: Arc<Mutex<State>>,
    capacity: usize,
}

#[derive(Default)]
struct State {
    latest: HashMap<String, StatusRecord>,
    insertion_order: VecDeque<String>,
    last_sweep_at: u64,
}

struct StatusRecord {
    device_timestamp: i64,
    received_at_ms: u64,
}

impl StatusGuard {
    pub fn new() -> Self {
        Self::with_capacity(MAX_OBSERVED_OBSERVERS)
    }

    fn with_capacity(capacity: usize) -> Self {
        assert!(capacity > 0, "status guard capacity must be positive");
        Self {
            state: Arc::new(Mutex::new(State::default())),
            capacity,
        }
    }

    pub fn accept_status(&self, public_key: &str, payload: &[u8]) -> Result<(), ObserverError> {
        self.accept_status_at(public_key, payload, now_ms())
    }

    fn accept_status_at(
        &self,
        public_key: &str,
        payload: &[u8],
        now: u64,
    ) -> Result<(), ObserverError> {
        let Some(timestamp) = device_timestamp(payload) else {
            return Ok(());
        };
        let key = public_key.to_ascii_uppercase();
        let mut state = self.state.lock().expect("status guard lock");
        // Sweep once per minute: entry age is
        // measured from broker receipt time, never the device timestamp,
        // so a slow device clock cannot expire the record early.
        if now.saturating_sub(state.last_sweep_at) >= SWEEP_INTERVAL_MS {
            state.latest.retain(|_, record| {
                record
                    .received_at_ms
                    .saturating_add(STALE_STATUS_GUARD_TTL_MS)
                    > now
            });
            let State {
                latest,
                insertion_order,
                ..
            } = &mut *state;
            insertion_order.retain(|key| latest.contains_key(key));
            state.last_sweep_at = now;
        }
        if state
            .latest
            .get(&key)
            .is_some_and(|record| timestamp < record.device_timestamp)
        {
            return Err(ObserverError::new(
                Code::PublishStaleStatus,
                "Stale status message discarded: device timestamp is older than the latest accepted status. Check the observer clock.",
            ));
        }
        let new_key = !state.latest.contains_key(&key);
        state.latest.insert(
            key.clone(),
            StatusRecord {
                device_timestamp: timestamp,
                received_at_ms: now,
            },
        );
        if new_key {
            state.insertion_order.push_back(key);
        }
        while state.latest.len() > self.capacity {
            let Some(oldest) = state.insertion_order.pop_front() else {
                break;
            };
            state.latest.remove(&oldest);
        }
        Ok(())
    }
}

impl Default for StatusGuard {
    fn default() -> Self {
        Self::new()
    }
}

/// The freshness contract is positive epoch milliseconds or RFC 3339.
/// Missing, unsupported or non-positive values skip the guard.
fn device_timestamp(payload: &[u8]) -> Option<i64> {
    let value: Value = serde_json::from_slice(payload).ok()?;
    let raw = value.get("timestamp")?;
    let timestamp = match raw {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))?,
        Value::String(text) => parse_timestamp(text.trim())?,
        _ => return None,
    };
    (timestamp > 0).then_some(timestamp)
}

fn parse_timestamp(text: &str) -> Option<i64> {
    let parsed = time::OffsetDateTime::parse(
        text,
        &time::format_description::well_known::Rfc3339,
    )
    .ok()?;
    i64::try_from(parsed.unix_timestamp_nanos().div_euclid(1_000_000)).ok()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "4852B69364572B52EFA1B6BB3E6D0ABED4F389A1CBFBB60A9BBA2CCE649CAF0E";

    fn status(timestamp: impl Into<Value>) -> Vec<u8> {
        format!(
            r#"{{"origin_id":"{KEY}","timestamp":{}}}"#,
            timestamp.into()
        )
        .into_bytes()
    }

    #[test]
    fn newer_equal_and_older_timestamps_follow_freshness_policy() {
        let guard = StatusGuard::new();
        assert!(
            guard
                .accept_status_at(KEY, &status(Value::from("2026-01-02T00:00:00.000Z")), 1_000)
                .is_ok()
        );
        // Equal timestamps are accepted: observers may re-send the same one.
        assert!(
            guard
                .accept_status_at(KEY, &status(Value::from("2026-01-02T00:00:00.000Z")), 2_000)
                .is_ok()
        );
        // Older device timestamp -> PUBLISH_STALE_STATUS.
        assert_eq!(
            guard
                .accept_status_at(KEY, &status(Value::from("2026-01-01T00:00:00.000Z")), 3_000)
                .unwrap_err()
                .code,
            Code::PublishStaleStatus
        );
        // Newer timestamps recover acceptance, in epoch-ms form too.
        assert!(
            guard
                .accept_status_at(KEY, &status(Value::from(1_800_000_000_000_i64)), 4_000)
                .is_ok()
        );
    }

    #[test]
    fn missing_null_zero_and_unparseable_timestamps_skip_the_guard() {
        let guard = StatusGuard::new();
        for payload in [
            format!(r#"{{"origin_id":"{KEY}"}}"#).into_bytes(),
            format!(r#"{{"origin_id":"{KEY}","timestamp":null}}"#).into_bytes(),
            format!(r#"{{"origin_id":"{KEY}","timestamp":0}}"#).into_bytes(),
            format!(r#"{{"origin_id":"{KEY}","timestamp":"not a date"}}"#).into_bytes(),
            format!(r#"{{"origin_id":"{KEY}","timestamp":false}}"#).into_bytes(),
            b"not json".to_vec(),
        ] {
            assert!(guard.accept_status_at(KEY, &payload, 1_000).is_ok());
        }
        // None of the skipped messages recorded a device timestamp, so even
        // an ancient timestamp is still accepted afterwards.
        assert!(
            guard
                .accept_status_at(KEY, &status(Value::from("1970-01-01T00:00:00Z")), 2_000)
                .is_ok()
        );
    }

    #[test]
    fn guard_state_is_keyed_per_public_key_and_expires_by_receipt_time() {
        let other = "0000000000000000000000000000000000000000000000000000000000000000";
        let guard = StatusGuard::new();
        assert!(
            guard
                .accept_status_at(KEY, &status(Value::from("2026-01-02T00:00:00.000Z")), 1_000)
                .is_ok()
        );
        // A different public key keeps its own independent history.
        assert!(
            guard
                .accept_status_at(
                    other,
                    &status(Value::from("2026-01-01T00:00:00.000Z")),
                    2_000
                )
                .is_ok()
        );
        // Sweep after the guard TTL expires the KEY record: an older
        // timestamp is accepted again once the record is gone.
        let later = 1_000 + STALE_STATUS_GUARD_TTL_MS + 10_000;
        assert!(
            guard
                .accept_status_at(KEY, &status(Value::from("2026-01-01T00:00:00.000Z")), later)
                .is_ok()
        );
    }

    #[test]
    fn rfc3339_timestamps_with_offsets_are_equivalent() {
        let expected = time::OffsetDateTime::parse(
            "2026-01-02T03:04:05Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap()
        .unix_timestamp_nanos()
        .div_euclid(1_000_000) as i64;
        for value in [
            "2026-01-02T03:04:05Z",
            "2026-01-02T03:04:05+00:00",
            "2026-01-02T05:04:05+02:00",
            "2026-01-02T02:04:05-01:00",
        ] {
            assert_eq!(parse_timestamp(value), Some(expected), "{value}");
        }
        for unsupported in [
            "2026-01-02",
            "2026-01-02T03:04:05",
            "2026-01-02 03:04:05",
            "Fri, 02 Jan 2026 03:04:05 GMT",
        ] {
            assert_eq!(parse_timestamp(unsupported), None, "{unsupported}");
        }
    }

    #[test]
    fn fractional_seconds_and_invalid_dates_follow_rfc3339() {
        let expected = time::OffsetDateTime::parse(
            "2026-01-02T03:04:05.123Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap()
        .unix_timestamp_nanos()
        .div_euclid(1_000_000) as i64;
        for value in [
            "2026-01-02T03:04:05.123Z",
            "2026-01-02T03:04:05.123+00:00",
            "2026-01-02T05:04:05.123+02:00",
        ] {
            assert_eq!(parse_timestamp(value), Some(expected), "{value}");
        }
        for value in [
            "2026-02-30",
            "2026-01-02T25:04:05Z",
            "2026-01-02T03:04:05+99:00",
            "not a date",
        ] {
            assert_eq!(parse_timestamp(value), None, "{value}");
        }
    }

    #[test]
    fn numeric_timestamp_strings_are_not_epoch_millis() {
        // Only JSON numbers carry epoch-millisecond meaning.
        assert_eq!(parse_timestamp("1700000000000"), None);
        assert_eq!(parse_timestamp("42"), None);
        assert_eq!(parse_timestamp("0"), None);
    }

    #[test]
    fn numeric_timestamp_strings_skip_the_guard_instead_of_reading_as_stale() {
        let guard = StatusGuard::new();
        // A valid ISO status is recorded (~1767312000000 ms).
        assert!(
            guard
                .accept_status_at(KEY, &status(Value::from("2026-01-02T00:00:00.000Z")), 1_000)
                .is_ok()
        );
        // Unsupported timestamp strings do not modify freshness history.
        assert!(
            guard
                .accept_status_at(KEY, &status(Value::from("1700000000000")), 2_000)
                .is_ok()
        );
        // The JSON number form, however, really is epoch milliseconds.
        assert_eq!(
            guard
                .accept_status_at(KEY, &status(Value::from(1_700_000_000_000_i64)), 3_000)
                .unwrap_err()
                .code,
            Code::PublishStaleStatus
        );
    }

    #[test]
    fn capacity_evicts_the_oldest_inserted_observer_deterministically() {
        let guard = StatusGuard::with_capacity(2);
        let first = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let second = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
        let third = "CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC";
        assert!(guard.accept_status_at(first, &status(100), 1).is_ok());
        assert!(guard.accept_status_at(second, &status(100), 2).is_ok());
        // Updating a JS Map entry does not move its insertion position.
        assert!(guard.accept_status_at(first, &status(200), 3).is_ok());
        assert!(guard.accept_status_at(third, &status(100), 4).is_ok());

        // `first` was the oldest inserted key and was evicted, while `second`
        // remains guarded. Check `second` before reinserting `first`, because
        // that insertion intentionally causes the next capacity eviction.
        assert_eq!(
            guard
                .accept_status_at(second, &status(50), 5)
                .unwrap_err()
                .code,
            Code::PublishStaleStatus
        );
        assert!(guard.accept_status_at(first, &status(50), 6).is_ok());
    }
}
