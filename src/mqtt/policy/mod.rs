mod delivery;
mod publish;
mod subscribe;
mod topics;

pub use delivery::delivery_allows;
pub(crate) use delivery::recipient_allows;
pub use publish::{AllowedPublish, authorize_publish_with_retain};
pub use subscribe::authorize_subscribe;
pub use topics::{MeshcoreTopic, parse_meshcore_topic};

use crate::mqtt::errors::{ObserverError, ObserverErrorCode as Code};
pub(crate) use topics::normalized_topic;

fn denied(code: Code, message: impl Into<String>, topic: &str) -> ObserverError {
    ObserverError::new(code, message).topic(topic)
}

fn denied_iata(code: Code, message: impl Into<String>, topic: &str, iata: &str) -> ObserverError {
    denied(code, message, topic).iata(iata)
}

/// Build a denial for a successfully parsed topic: the emitted `topic` is the
/// canonical `meshcore/<IATA>/<KEY>/<subtopic>` form and the normalized IATA is
/// attached for clients handling a denial.
fn denied_parsed(code: Code, message: impl Into<String>, parsed: &MeshcoreTopic) -> ObserverError {
    ObserverError::new(code, message)
        .topic(normalized_topic(parsed))
        .iata(&parsed.iata)
}

#[cfg(test)]
mod tests {
    use super::publish::{FIRMWARE_NEIGHBORS_JSON_BUFFER_BYTES, SERIAL_MAX_BYTES};
    use super::*;
    use crate::config::{Config, Subscriber, builtin};
    use crate::mqtt::auth::Principal;
    use std::collections::{HashMap, HashSet};
    use std::net::SocketAddr;

    const KEY: &str = "4852B69364572B52EFA1B6BB3E6D0ABED4F389A1CBFBB60A9BBA2CCE649CAF0E";
    const OTHER_KEY: &str = "0000000000000000000000000000000000000000000000000000000000000000";

    fn config() -> Config {
        Config {
            listener: "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
            trusted_proxies: Vec::new(),
            ws_max_payload_bytes: 65_536,
            json_publish_max_bytes: 8_192,
            broker_name: "test".into(),
            expected_audience: "".into(),
            token_max_age_seconds: 0,
            subscribers: HashMap::from([
                (
                    "admin".into(),
                    Subscriber {
                        password: "x".into(),
                        policy: builtin("1"),
                        max_connections: 1,
                    },
                ),
                (
                    "full".into(),
                    Subscriber {
                        password: "x".into(),
                        policy: builtin("2"),
                        max_connections: 1,
                    },
                ),
            ]),
            allowed_iata: HashSet::from(["STO".into()]),
            secondary_iata: HashMap::from([("ARN".into(), "STO".into())]),
            allow_test_ingress: false,
            target_mqtt: Default::default(),
            meshcore_io: Default::default(),
            healthcheck: crate::config::HealthcheckConfig {
                url: "http://127.0.0.1:8883/status".into(),
                timeout_ms: 8_000,
            },
        }
    }

    fn publisher() -> Principal {
        Principal::Publisher {
            public_key: KEY.into(),
        }
    }

    fn body() -> Vec<u8> {
        format!(r#"{{"origin_id":"{KEY}"}}"#).into_bytes()
    }

    #[test]
    fn iata_is_case_insensitive_and_topics_are_canonicalized() {
        for (iata, expected) in [("sto", "STO"), ("StO", "STO")] {
            let allowed = authorize_publish_with_retain(
                &config(),
                &publisher(),
                true,
                &format!("meshcore/{iata}/{}/packets", KEY.to_ascii_lowercase()),
                &body(),
                false,
            )
            .unwrap();
            assert_eq!(allowed.topic, format!("meshcore/{expected}/{KEY}/packets"));
        }
    }

    #[test]
    fn publish_retain_flag_is_dropped_for_all_authorized_topics() {
        for subtopic in [
            "neighbors",
            "NEIGHBORS",
            "packets",
            "status",
            "vendor/extension",
            "vendor/neighbors",
            "neighbors/extra",
        ] {
            for retain in [false, true] {
                let allowed = authorize_publish_with_retain(
                    &config(),
                    &publisher(),
                    true,
                    &format!("meshcore/STO/{KEY}/{subtopic}"),
                    &body(),
                    retain,
                )
                .unwrap();
                assert!(!allowed.retain, "{subtopic} retain={retain}");
            }
        }
        for subtopic in ["status", "packets", "neighbors", "serial/responses"] {
            for retain in [false, true] {
                assert!(
                    authorize_publish_with_retain(
                        &config(),
                        &publisher(),
                        true,
                        &format!("meshcore/STO/{KEY}/{subtopic}"),
                        b"",
                        retain,
                    )
                    .is_err(),
                    "{subtopic} retain={retain}"
                );
            }
        }
    }

    #[test]
    fn packet_identity_may_be_implicit_but_never_conflicting() {
        let topic = format!("meshcore/STO/{KEY}/packets");
        let body = br#"{"origin":"observer","type":"PACKET","direction":"rx","raw":"0200","SNR":"9.0","RSSI":"-90"}"#;
        assert!(
            authorize_publish_with_retain(&config(), &publisher(), true, &topic, body, false)
                .is_ok()
        );
        assert_eq!(
            authorize_publish_with_retain(&config(), &publisher(), false, &topic, body, false)
                .unwrap_err()
                .code,
            Code::PublishStaleConnection
        );
        let other_topic = format!("meshcore/STO/{OTHER_KEY}/packets");
        assert_eq!(
            authorize_publish_with_retain(&config(), &publisher(), true, &other_topic, body, false)
                .unwrap_err()
                .code,
            Code::PublishKeyMismatch
        );
        for value in [
            serde_json::json!(OTHER_KEY),
            serde_json::json!(null),
            serde_json::json!(42),
            serde_json::json!(""),
        ] {
            let payload = serde_json::json!({"origin_id": value, "raw": "0200"});
            assert!(
                authorize_publish_with_retain(
                    &config(),
                    &publisher(),
                    true,
                    &topic,
                    payload.to_string().as_bytes(),
                    false
                )
                .is_err()
            );
        }
        for leaf in [
            "status",
            "neighbors",
            "polling",
            "telemetry",
            "battery",
            "pollkey",
        ] {
            let topic = format!("meshcore/STO/{KEY}/{leaf}");
            assert_eq!(
                authorize_publish_with_retain(&config(), &publisher(), true, &topic, b"{}", false)
                    .unwrap_err()
                    .code,
                Code::PublishOriginMissing
            );
        }
    }

    #[test]
    fn denials_attach_normalized_iata_and_canonical_topic() {
        let lowercase_status = format!("meshcore/sto/{}/status", KEY.to_ascii_lowercase());
        let expected_topic = format!("meshcore/STO/{KEY}/status");

        let invalid_json = authorize_publish_with_retain(
            &config(),
            &publisher(),
            true,
            &lowercase_status,
            b"not json",
            false,
        )
        .unwrap_err();
        assert_eq!(invalid_json.code, Code::PublishInvalidJson);
        assert_eq!(invalid_json.iata.as_deref(), Some("STO"));
        assert_eq!(invalid_json.topic.as_deref(), Some(expected_topic.as_str()));

        let origin_missing = authorize_publish_with_retain(
            &config(),
            &publisher(),
            true,
            &lowercase_status,
            br#"{"no":"origin"}"#,
            false,
        )
        .unwrap_err();
        assert_eq!(origin_missing.code, Code::PublishOriginMissing);
        assert_eq!(origin_missing.iata.as_deref(), Some("STO"));
        assert_eq!(
            origin_missing.topic.as_deref(),
            Some(expected_topic.as_str())
        );

        let origin_mismatch = authorize_publish_with_retain(
            &config(),
            &publisher(),
            true,
            &lowercase_status,
            format!(r#"{{"origin_id":"{OTHER_KEY}"}}"#).as_bytes(),
            false,
        )
        .unwrap_err();
        assert_eq!(origin_mismatch.code, Code::PublishOriginMismatch);
        assert_eq!(origin_mismatch.iata.as_deref(), Some("STO"));
        assert_eq!(
            origin_mismatch.topic.as_deref(),
            Some(expected_topic.as_str())
        );

        let reserved = authorize_publish_with_retain(
            &config(),
            &publisher(),
            true,
            &format!("meshcore/sto/{}/error", KEY.to_ascii_lowercase()),
            &body(),
            false,
        )
        .unwrap_err();
        assert_eq!(reserved.code, Code::PublishReservedSubtopic);
        assert_eq!(reserved.iata.as_deref(), Some("STO"));
        assert_eq!(
            reserved.topic.as_deref(),
            Some(format!("meshcore/STO/{KEY}/error").as_str())
        );

        let secondary = authorize_publish_with_retain(
            &config(),
            &publisher(),
            true,
            &format!("meshcore/arn/{}/packets", KEY.to_ascii_lowercase()),
            &body(),
            false,
        )
        .unwrap_err();
        assert_eq!(secondary.code, Code::PublishSecondaryIata);
        assert_eq!(secondary.iata.as_deref(), Some("ARN"));
        assert_eq!(
            secondary.topic.as_deref(),
            Some(format!("meshcore/ARN/{KEY}/packets").as_str())
        );
    }

    #[test]
    fn publish_denial_matrix_has_the_compatible_codes() {
        let cases = [
            ("other/topic".to_owned(), Code::PublishNotMeshcoreTopic),
            (format!("meshcore/STO/{KEY}"), Code::PublishBadTopicShape),
            (
                format!("meshcore/XXX/{KEY}/packets"),
                Code::PublishPlaceholderIata,
            ),
            (
                format!("meshcore/test/{KEY}/packets"),
                Code::PublishTestIngressDisabled,
            ),
            (
                format!("meshcore/AB/{KEY}/packets"),
                Code::PublishInvalidIataFormat,
            ),
            (
                format!("meshcore/ARN/{KEY}/packets"),
                Code::PublishSecondaryIata,
            ),
            (
                format!("meshcore/ABC/{KEY}/packets"),
                Code::PublishUnknownIata,
            ),
            (
                format!("meshcore/STO/{OTHER_KEY}/packets"),
                Code::PublishKeyMismatch,
            ),
            (
                format!("meshcore/STO/{KEY}/raw"),
                Code::PublishReservedSubtopic,
            ),
            (
                format!("meshcore/STO/{KEY}/internal/x"),
                Code::PublishReservedSubtopic,
            ),
            (
                format!("meshcore/STO/{KEY}/error"),
                Code::PublishReservedSubtopic,
            ),
            (
                format!("meshcore/STO/{KEY}/serial/commands"),
                Code::PublishReservedSubtopic,
            ),
        ];
        for (topic, code) in cases {
            let error = authorize_publish_with_retain(
                &config(),
                &publisher(),
                true,
                &topic,
                &body(),
                false,
            )
            .unwrap_err();
            assert_eq!(error.code, code, "{topic}");
        }
        let stale = authorize_publish_with_retain(
            &config(),
            &publisher(),
            false,
            &format!("meshcore/STO/{KEY}/packets"),
            &body(),
            false,
        )
        .unwrap_err();
        assert_eq!(stale.code, Code::PublishStaleConnection);
    }

    #[test]
    fn subscriber_admission_accepts_ordinary_filters_and_delivery_enforces_scope() {
        let admin = Principal::Subscriber {
            username: "admin".into(),
            policy: builtin("1"),
        };
        let full = Principal::Subscriber {
            username: "full".into(),
            policy: builtin("2"),
        };
        assert!(authorize_subscribe(&config(), &admin, true, "$SYS/#").is_ok());
        for accepted in [
            "meshcore/#",
            "heartbeat/",
            &format!("meshcore/STO/{KEY}/error"),
        ] {
            assert!(
                authorize_subscribe(&config(), &full, true, accepted).is_ok(),
                "{accepted}"
            );
        }
        for denied_topic in [
            "heartbeat",
            "heartbeat/#",
            "$SYS/#",
            &format!("meshcore/STO/{KEY}/internal/#"),
            &format!("meshcore/STO/{KEY}/serial/#"),
        ] {
            assert!(
                authorize_subscribe(&config(), &full, true, denied_topic).is_ok(),
                "{denied_topic}"
            );
            assert!(!delivery_allows(&full, denied_topic, true));
        }
    }

    #[test]
    fn protected_roots_and_namespace_apply_even_to_wildcard_grants() {
        let c = config();
        for (root, admin, full) in [
            ("serial", true, false),
            ("sErIaL/a", true, false),
            ("INTERNAL", true, false),
            ("eRrOr/private", true, false),
            ("RaW/a", false, false),
            ("vendor/extension", true, true),
            ("vendor/neighbors", true, true),
            ("neighbors/extra", true, true),
        ] {
            let topic = format!("meshcore/STO/{KEY}/{root}");
            for (id, expected) in [("1", admin), ("2", full), ("3", full)] {
                let p = Principal::Subscriber {
                    username: "test".into(),
                    policy: builtin(id),
                };
                assert_eq!(
                    recipient_allows(&c, &p, &topic, true, true),
                    expected,
                    "{id} {topic}"
                );
                for malformed in [
                    "$meshcore/denied-will",
                    "other/topic",
                    "meshcore/AB/no-key/status",
                ] {
                    assert!(!recipient_allows(&c, &p, malformed, true, true));
                }
            }
        }
        let admin = Principal::Subscriber {
            username: "admin".into(),
            policy: builtin("1"),
        };
        let rejected_topic = format!("meshcore/XXX/{KEY}/error");
        assert!(recipient_allows(&c, &admin, &rejected_topic, true, true));
        assert!(!recipient_allows(&c, &admin, &rejected_topic, true, false));
        assert!(!recipient_allows(
            &c,
            &admin,
            &format!("meshcore/ARN/{KEY}/status"),
            true,
            true
        ));
    }

    #[test]
    fn observer_subscription_matrix_preserves_error_access_and_ownership() {
        for accepted in [
            format!("meshcore/XXX/{KEY}/error"),
            format!("meshcore/STO/{KEY}/error/#"),
            format!("meshcore/STO/{KEY}/serial/commands"),
        ] {
            assert!(authorize_subscribe(&config(), &publisher(), true, &accepted).is_ok());
        }
        let bad_iata = authorize_subscribe(
            &config(),
            &publisher(),
            true,
            &format!("meshcore/ABC/{KEY}/serial/commands"),
        )
        .unwrap_err();
        assert_eq!(bad_iata.code, Code::PublishUnknownIata);
        let stale = authorize_subscribe(
            &config(),
            &publisher(),
            false,
            &format!("meshcore/STO/{KEY}/error"),
        )
        .unwrap_err();
        assert_eq!(stale.code, Code::PublishStaleConnection);
    }

    #[test]
    fn observer_reserved_subscription_flags_close_but_stale_and_bad_iata_do_not() {
        // Subscribing outside the observer's own error/serial topics is the
        // one publisher-subscribe denial the legacy broker closed the socket for.
        let reserved = authorize_subscribe(
            &config(),
            &publisher(),
            true,
            &format!("meshcore/STO/{KEY}/status"),
        )
        .unwrap_err();
        assert_eq!(reserved.code, Code::PublishReservedSubtopic);
        assert!(reserved.close);

        // A replaced observer keeps its socket until it reads its stale notice,
        // and a misconfigured IATA keeps the socket to preserve the error channel.
        let stale = authorize_subscribe(
            &config(),
            &publisher(),
            false,
            &format!("meshcore/STO/{KEY}/error"),
        )
        .unwrap_err();
        assert_eq!(stale.code, Code::PublishStaleConnection);
        assert!(!stale.close);

        let bad_iata = authorize_subscribe(
            &config(),
            &publisher(),
            true,
            &format!("meshcore/ABC/{KEY}/serial/commands"),
        )
        .unwrap_err();
        assert_eq!(bad_iata.code, Code::PublishUnknownIata);
        assert!(!bad_iata.close);
    }

    #[test]
    fn neighbors_use_the_firmware_json_limit() {
        let payload = format!(
            r#"{{"origin_id":"{KEY}","padding":"{}"}}"#,
            "x".repeat(8_500)
        );
        assert!(
            authorize_publish_with_retain(
                &config(),
                &publisher(),
                true,
                &format!("meshcore/STO/{KEY}/neighbors"),
                payload.as_bytes(),
                false,
            )
            .is_ok()
        );
        assert_eq!(
            authorize_publish_with_retain(
                &config(),
                &publisher(),
                true,
                &format!("meshcore/STO/{KEY}/packets"),
                payload.as_bytes(),
                false,
            )
            .unwrap_err()
            .code,
            Code::PublishPayloadTooLarge
        );
    }

    #[test]
    fn topic_levels_count_empty_segments_with_mqtt_semantics() {
        use crate::config::{MAX_TOPIC_LEVELS, topic_levels};
        assert_eq!(topic_levels("#"), 1);
        assert_eq!(topic_levels("heartbeat/"), 2);
        assert_eq!(topic_levels("a//b"), 3);
        assert_eq!(topic_levels("meshcore/STO/KEY/packets"), 4);
        assert_eq!(topic_levels(&vec!["a"; 32].join("/")), 32);
        assert_eq!(topic_levels(&vec!["a"; 33].join("/")), 33);
        assert!(topic_levels(&vec!["a"; 32].join("/")) <= MAX_TOPIC_LEVELS);
        assert!(topic_levels(&vec!["a"; 33].join("/")) > MAX_TOPIC_LEVELS);
    }

    #[test]
    fn deep_topics_are_rejected_before_routing() {
        use crate::config::topic_levels;
        let deep_filter = vec!["f"; 33].join("/");
        let deep_topic = format!("meshcore/STO/{KEY}/{}", vec!["x"; 30].join("/"));
        let shallow_topic = format!("meshcore/STO/{KEY}/{}", vec!["x"; 29].join("/"));
        assert_eq!(topic_levels(&deep_filter), 33);
        assert_eq!(topic_levels(&deep_topic), 33);
        assert_eq!(topic_levels(&shallow_topic), 32);
        let admin = Principal::Subscriber {
            username: "admin".into(),
            policy: builtin("1"),
        };
        let full = Principal::Subscriber {
            username: "full".into(),
            policy: builtin("2"),
        };
        // Subscription admission rejects deep filters for every account.
        for principal in [&admin, &full, &publisher()] {
            assert!(
                authorize_subscribe(&config(), principal, true, &deep_filter).is_err(),
                "{deep_filter}"
            );
        }
        // Publish authorization rejects deep topics on every path, including
        // Last Wills which share this decision.
        assert!(
            authorize_publish_with_retain(
                &config(),
                &publisher(),
                true,
                &deep_topic,
                &body(),
                false
            )
            .is_err()
        );
        assert!(
            authorize_publish_with_retain(&config(), &admin, true, &deep_topic, b"x", false)
                .is_err()
        );
        // The final delivery gate also refuses deep topics.
        assert!(!delivery_allows(&admin, &deep_topic, true));
        assert!(!delivery_allows(&admin, &deep_topic, true));
        assert!(delivery_allows(&admin, &shallow_topic, true));
    }

    #[test]
    fn subscriber_command_case_sensitivity_matches_canonical_grant() {
        let admin = Principal::Subscriber {
            username: "admin".into(),
            policy: builtin("1"),
        };
        let key_lower = KEY.to_ascii_lowercase();
        // Existing IATA and public-key normalization still works.
        let allowed = authorize_publish_with_retain(
            &config(),
            &admin,
            true,
            &format!("meshcore/sto/{key_lower}/serial/commands"),
            b"a.b.c",
            false,
        )
        .unwrap();
        assert_eq!(allowed.topic, format!("meshcore/STO/{KEY}/serial/commands"));
        // MQTT ACL filters are case-sensitive: the canonical built-in grant
        // covers exactly `serial/commands`.
        for denied_topic in [
            format!("meshcore/STO/{KEY}/SERIAL/COMMANDS"),
            format!("meshcore/STO/{KEY}/Serial/Commands"),
            format!("meshcore/STO/{KEY}/serial/COMMANDS"),
        ] {
            let error = authorize_publish_with_retain(
                &config(),
                &admin,
                true,
                &denied_topic,
                b"a.b.c",
                false,
            )
            .unwrap_err();
            assert_eq!(error.code, Code::PublishReservedSubtopic, "{denied_topic}");
        }
        // A regional command policy cannot publish outside its IATA, and
        // read-only policies cannot publish commands at all.
        // Commands stay within the allowed IATA set even for administrators
        // (the test config allows only STO).
        assert!(
            authorize_publish_with_retain(
                &config(),
                &admin,
                true,
                &format!("meshcore/GOT/{KEY}/serial/commands"),
                b"a.b.c",
                false
            )
            .is_err()
        );
        for (name, id) in [("full", "2"), ("limited", "3")] {
            let reader = Principal::Subscriber {
                username: name.into(),
                policy: builtin(id),
            };
            assert!(
                authorize_publish_with_retain(
                    &config(),
                    &reader,
                    true,
                    &format!("meshcore/STO/{KEY}/serial/commands"),
                    b"a.b.c",
                    false
                )
                .is_err(),
                "{name}"
            );
        }
    }

    #[test]
    fn payload_limits_accept_exact_boundary_and_reject_one_byte_more() {
        let config = config();
        for (subtopic, limit) in [
            ("packets", config.json_publish_max_bytes),
            (
                "neighbors",
                config
                    .json_publish_max_bytes
                    .max(FIRMWARE_NEIGHBORS_JSON_BUFFER_BYTES),
            ),
        ] {
            let prefix = format!(r#"{{"origin_id":"{KEY}","padding":""#);
            let suffix = r#""}"#;
            let padding = "x".repeat(limit - prefix.len() - suffix.len());
            let exact = format!("{prefix}{padding}{suffix}");
            assert_eq!(exact.len(), limit);
            assert!(
                authorize_publish_with_retain(
                    &config,
                    &publisher(),
                    true,
                    &format!("meshcore/STO/{KEY}/{subtopic}"),
                    exact.as_bytes(),
                    false,
                )
                .is_ok(),
                "{subtopic} exact boundary"
            );
            let too_large = exact.replacen(suffix, &format!("x{suffix}"), 1);
            assert_eq!(too_large.len(), limit + 1);
            assert_eq!(
                authorize_publish_with_retain(
                    &config,
                    &publisher(),
                    true,
                    &format!("meshcore/STO/{KEY}/{subtopic}"),
                    too_large.as_bytes(),
                    false,
                )
                .unwrap_err()
                .code,
                Code::PublishPayloadTooLarge
            );
        }

        let exact_serial = format!("{}.b.c", "a".repeat(SERIAL_MAX_BYTES - 4));
        assert_eq!(exact_serial.len(), SERIAL_MAX_BYTES);
        assert!(
            authorize_publish_with_retain(
                &config,
                &publisher(),
                true,
                &format!("meshcore/STO/{KEY}/serial/responses"),
                exact_serial.as_bytes(),
                false,
            )
            .is_ok()
        );
        let too_large_serial = format!("a{exact_serial}");
        assert_eq!(
            authorize_publish_with_retain(
                &config,
                &publisher(),
                true,
                &format!("meshcore/STO/{KEY}/serial/responses"),
                too_large_serial.as_bytes(),
                false,
            )
            .unwrap_err()
            .code,
            Code::PublishPayloadTooLarge
        );
    }
}
