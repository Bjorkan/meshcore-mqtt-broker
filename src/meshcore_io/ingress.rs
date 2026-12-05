use super::advert::AdvertError;
use super::types::RadioParams;
use serde_json::Value;

pub(super) const MAX_MQTT_PAYLOAD_BYTES: usize = 16 * 1_024;
const MAX_PACKET_HEX_CHARS: usize = 1_024;

pub(super) struct IngressEntry {
    pub(super) topic: String,
    pub(super) payload: Vec<u8>,
    pub(super) radio_scope: [u8; 32],
    pub(super) radio_snapshot: Option<RadioParams>,
    pub(super) received_at: u64,
    pub(super) expires_at: u64,
    pub(super) attempts: u8,
    pub(super) retry_at: tokio::time::Instant,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum IngressError {
    #[error("unknown ingress topic")]
    UnknownTopic,
    #[error(transparent)]
    InvalidAdvert(#[from] AdvertError),
    #[error("invalid radio parameters")]
    InvalidRadioParameters,
    #[error("upload queue at capacity")]
    UploadQueueAtCapacity,
}

impl IngressError {
    pub(super) fn retryable(&self) -> bool {
        matches!(
            self,
            Self::InvalidRadioParameters | Self::UploadQueueAtCapacity
        )
    }
}

#[derive(Clone)]
pub(super) struct ObserverState {
    pub(super) params: RadioParams,
    pub(super) updated_at: u64,
    pub(super) expires_at: u64,
}

pub(super) fn relevant_topic(topic: &str) -> bool {
    let mut parts = topic.split('/');
    parts.next() == Some("meshcore")
        && parts.next().is_some_and(|iata| iata != "test")
        && parts.next().is_some_and(is_public_key)
        && matches!(parts.next(), Some("status" | "packets"))
        && parts.next().is_none()
}

fn is_public_key(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Parse only the original radio bytes. Identity was checked by broker ACL.
pub(super) fn packet_candidate(payload: &[u8]) -> Option<Vec<u8>> {
    let value = serde_json::from_slice::<Value>(payload).ok()?;
    let raw = value.get("raw")?.as_str()?.replace(' ', "");
    if raw.is_empty() || raw.len() > MAX_PACKET_HEX_CHARS {
        return None;
    }
    hex::decode(raw).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_exact_non_test_observer_telemetry_enters_the_integration() {
        let key = "a".repeat(64);
        assert!(relevant_topic(&format!("meshcore/STO/{key}/status")));
        assert!(relevant_topic(&format!("meshcore/STO/{key}/packets")));
        assert!(!relevant_topic(&format!("meshcore/STO/{key}/status/extra")));
        assert!(!relevant_topic(&format!("meshcore/test/{key}/packets")));
        assert!(!relevant_topic(&format!("meshcore/STO/{key}/neighbors")));
    }

    #[test]
    fn actual_packet_envelopes_use_raw() {
        let key = "a".repeat(64);
        for raw in ["AB00", "ab00", "AB 00"] {
            for payload in [
                serde_json::json!({"origin_id": key, "raw": raw}),
                serde_json::json!({"origin":"observer","type":"PACKET","direction":"rx","raw":raw,"SNR":"9.0","RSSI":"-90"}),
            ] {
                assert_eq!(
                    packet_candidate(payload.to_string().as_bytes()).unwrap(),
                    [0xab, 0]
                );
            }
        }
        for payload in [
            b"0200".as_slice(),
            br#""0200""#,
            br#"{"raw":"0X0200"}"#,
            br#"{"raw":"xyz"}"#,
            br#"{"raw":""}"#,
            br#"{"packet":"0200"}"#,
            br#"{"payload":"0200"}"#,
            br#"{"data":"0200"}"#,
            b"",
        ] {
            assert!(packet_candidate(payload).is_none());
        }
        assert!(packet_candidate(br#"{"len":"0"}"#).is_none());
    }
}
