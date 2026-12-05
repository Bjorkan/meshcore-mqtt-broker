use super::advert::AdvertError;
use super::types::RadioParams;
use serde_json::Value;

pub(super) const MAX_MQTT_PAYLOAD_BYTES: usize = 16 * 1_024;
const MAX_PACKET_HEX_CHARS: usize = 1_024;

pub(super) struct IngressEntry {
    pub(super) topic: String,
    pub(super) payload: Vec<u8>,
    pub(super) received_at: u64,
    pub(super) expires_at: u64,
    pub(super) attempts: u8,
    pub(super) retry_at: tokio::time::Instant,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum IngressError {
    #[error("unknown ingress topic")]
    UnknownTopic,
    #[error("unparseable packet ingress")]
    UnparseablePacket,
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

pub(super) struct PacketCandidate {
    pub(super) raw_packet: Vec<u8>,
    pub(super) observer_id: String,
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

/// The authorized topic supplies the observer identity; packet origin_id is optional.
pub(super) fn observer_identity(
    topic: &str,
    object: &serde_json::Map<String, Value>,
) -> Option<String> {
    let topic_key = topic.split('/').nth(2)?;
    if !is_public_key(topic_key) {
        return None;
    }
    match object.get("origin_id") {
        Some(origin)
            if !origin
                .as_str()
                .is_some_and(|id| id.eq_ignore_ascii_case(topic_key)) =>
        {
            return None;
        }
        None if !topic.ends_with("/packets") => return None,
        _ => {}
    }
    Some(topic_key.to_ascii_lowercase())
}

pub(super) fn packet_candidate(topic: &str, payload: &[u8]) -> Option<PacketCandidate> {
    if payload.len() > MAX_MQTT_PAYLOAD_BYTES {
        return None;
    }
    let value = serde_json::from_slice::<Value>(payload).ok()?;
    let object = value.as_object()?;
    let observer_id = observer_identity(topic, object)?;
    let raw = object.get("raw")?.as_str()?;
    let normalized = raw.replace(' ', "");
    if normalized.is_empty() || normalized.len() > MAX_PACKET_HEX_CHARS {
        return None;
    }
    Some(PacketCandidate {
        raw_packet: hex::decode(normalized).ok()?,
        observer_id,
    })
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
    fn actual_packet_envelopes_use_raw_and_topic_identity() {
        let key = "a".repeat(64);
        let topic = format!("meshcore/STO/{}/packets", key.to_ascii_uppercase());
        for raw in ["AB00", "ab00", "AB 00"] {
            for payload in [
                serde_json::json!({"origin_id": key, "raw": raw}),
                serde_json::json!({"origin":"observer","type":"PACKET","direction":"rx","raw":raw,"SNR":"9.0","RSSI":"-90"}),
            ] {
                let candidate = packet_candidate(&topic, payload.to_string().as_bytes()).unwrap();
                assert_eq!(candidate.raw_packet, [0xab, 0]);
                assert_eq!(candidate.observer_id, key);
            }
        }
        for payload in [
            b"0200".as_slice(),
            br#""0200""#,
            br#"{"origin_id":null,"raw":"0200"}"#,
            br#"{"raw":"0X0200"}"#,
            br#"{"raw":"xyz"}"#,
            br#"{"raw":""}"#,
            br#"{"packet":"0200"}"#,
            br#"{"payload":"0200"}"#,
            br#"{"data":"0200"}"#,
            b"",
        ] {
            assert!(packet_candidate(&topic, payload).is_none());
        }
        let wrong = serde_json::json!({"origin_id": "b".repeat(64), "raw": "0200"});
        assert!(packet_candidate(&topic, wrong.to_string().as_bytes()).is_none());
    }
}
