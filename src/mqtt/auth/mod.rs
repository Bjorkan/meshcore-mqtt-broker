mod jwt;
mod ownership;
mod subscribers;

pub use ownership::ObserverOwnership;

use crate::config::{AccessPolicy, Config};
use crate::mqtt::errors::{ObserverError, ObserverErrorCode as Code};
use jwt::verify_token;
use std::sync::Arc;
use subscribers::SubscriberConnections;

const MAX_FUTURE_IAT_SKEW_SECONDS: i64 = 300;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Principal {
    Publisher {
        public_key: String,
    },
    Subscriber {
        username: String,
        policy: Arc<AccessPolicy>,
    },
}

pub fn principal_from_username(config: &Config, username: &str) -> Option<Principal> {
    if let Some(subscriber) = config.subscribers.get(username) {
        return Some(Principal::Subscriber {
            username: username.to_owned(),
            policy: subscriber.policy.clone(),
        });
    }
    let public_key = username.strip_prefix("v1_")?.trim().to_ascii_uppercase();
    (public_key.len() == 64 && public_key.bytes().all(|value| value.is_ascii_hexdigit()))
        .then_some(Principal::Publisher { public_key })
}

#[derive(Clone)]
pub struct AuthService {
    config: Arc<Config>,
    subscribers: SubscriberConnections,
    ownership: ObserverOwnership,
}

impl AuthService {
    pub fn new(config: Arc<Config>, ownership: ObserverOwnership) -> Self {
        Self {
            config,
            subscribers: SubscriberConnections::default(),
            ownership,
        }
    }

    pub fn authenticate(
        &self,
        connection_id: &str,
        username: &str,
        password: &[u8],
        now: i64,
    ) -> Result<Principal, ObserverError> {
        if let Some(subscriber) = self.config.subscribers.get(username) {
            let policy =
                self.subscribers
                    .authenticate(connection_id, username, password, subscriber)?;
            return Ok(Principal::Subscriber {
                username: username.to_owned(),
                policy,
            });
        }

        let Some(raw_key) = username.strip_prefix("v1_") else {
            return Err(ObserverError::new(
                Code::AuthInvalidUsernameFormat,
                format!("Username must be v1_<64-hex-public-key>, got {username:?}."),
            ));
        };
        let public_key = raw_key.trim().to_ascii_uppercase();
        if public_key.len() != 64 || !public_key.bytes().all(|v| v.is_ascii_hexdigit()) {
            return Err(ObserverError::new(
                Code::AuthInvalidPublicKey,
                format!(
                    "Username public key must be 64 hex characters, got length {}.",
                    public_key.len()
                ),
            ));
        }
        if password.is_empty() {
            return Err(ObserverError::new(
                Code::AuthMissingToken,
                "Missing auth token: password must be a signed JWT for this public key.",
            ));
        }
        let token = std::str::from_utf8(password)
            .map_err(|_| ObserverError::new(Code::AuthInvalidToken, "Auth token must be UTF-8."))?;
        let claims = verify_token(token, &public_key, now)?;
        if !self.config.expected_audience.is_empty()
            && claims.aud.as_deref() != Some(self.config.expected_audience.as_str())
        {
            return Err(ObserverError::new(
                Code::AuthWrongAudience,
                format!(
                    "Token audience {:?} does not match broker audience {:?}.",
                    claims.aud.unwrap_or_default(),
                    self.config.expected_audience
                ),
            ));
        }
        let stale = claims.iat > now.saturating_add(MAX_FUTURE_IAT_SKEW_SECONDS)
            || self.config.token_max_age_seconds > 0
                && now.saturating_sub(claims.iat) > self.config.token_max_age_seconds;
        if stale {
            return Err(ObserverError::new(
                Code::AuthStaleToken,
                "Auth token is expired or outside the broker clock policy.",
            ));
        }

        // Credential verification only: ownership activates later, in the
        // ClientConnected hook, after the session is stored and before it
        // can process normal traffic. A merely authenticated (pending)
        // handshake must never invalidate a surviving established owner.
        Ok(Principal::Publisher { public_key })
    }

    /// Mark an observer generation as the established owner of its public
    /// key. Called only from the ClientConnected hook, i.e. once the new
    /// session is stored in the shared map. Unconditional: a successful
    /// handshake is exactly one new owner.
    pub fn activate_observer_owner(&self, public_key: &str, connection_id: &str) {
        self.ownership.set(public_key, connection_id);
    }

    pub fn is_observer_owner(&self, public_key: &str, connection_id: &str) -> bool {
        self.ownership.is_owner(public_key, connection_id)
    }

    /// Re-assign a key to its surviving live peer after a failed handshake
    /// cleared the failed generation. Only fills a vacancy; a newer
    /// established owner is never displaced.
    pub(crate) fn restore_observer_owner(
        &self,
        public_key: &str,
        peer_connection_id: &str,
    ) -> bool {
        self.ownership
            .restore_if_vacant(public_key, peer_connection_id)
    }

    pub fn release(&self, connection_id: &str, username: &str) {
        self.subscribers.release(connection_id, username);
        if let Some(Principal::Publisher { public_key }) =
            principal_from_username(&self.config, username)
        {
            self.ownership.release(&public_key, connection_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Subscriber, builtin};
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use ed25519_dalek::{Signer, SigningKey};
    use std::collections::{HashMap, HashSet};
    use std::net::SocketAddr;
    /// Runtime-generated test password shared by the unit-test fixture and
    /// its assertions. Generated once per test process via uuid so no
    /// credential literal appears in the source; each real broker test uses
    /// its own per-broker password instead.
    fn test_password() -> String {
        static PASSWORD: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        PASSWORD
            .get_or_init(|| format!("unit-{}", uuid::Uuid::new_v4()))
            .clone()
    }
    fn config() -> Arc<Config> {
        Arc::new(Config {
            listener: "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
            trusted_proxies: Vec::new(),
            ws_max_payload_bytes: 65536,
            json_publish_max_bytes: 8192,
            broker_name: "test".into(),
            expected_audience: "aud".into(),
            token_max_age_seconds: 0,
            subscribers: HashMap::from([(
                "viewer".into(),
                Subscriber {
                    password: test_password(),
                    policy: builtin("3"),
                    max_connections: 1,
                },
            )]),
            allowed_iata: HashSet::from(["STO".into()]),
            secondary_iata: HashMap::new(),
            allow_test_ingress: false,
            target_mqtt: Default::default(),
            meshcore_io: Default::default(),
            healthcheck: crate::config::HealthcheckConfig {
                url: "http://127.0.0.1:8883/status".into(),
                timeout_ms: 8_000,
            },
        })
    }
    #[test]
    fn subscriber_password_and_limit_are_enforced() {
        let auth = AuthService::new(config(), ObserverOwnership::default());
        assert_eq!(
            auth.authenticate("one", "viewer", test_password().as_bytes(), 0)
                .unwrap(),
            Principal::Subscriber {
                username: "viewer".into(),
                policy: builtin("3")
            }
        );
        assert_eq!(
            auth.authenticate("two", "viewer", test_password().as_bytes(), 0)
                .unwrap_err()
                .code,
            Code::SubscriberConnectionLimit
        );
        auth.release("one", "viewer");
        assert!(
            auth.authenticate("two", "viewer", test_password().as_bytes(), 0)
                .is_ok()
        );
        assert_eq!(
            auth.authenticate(
                "bad",
                "viewer",
                format!("{}-bad", test_password()).as_bytes(),
                0
            )
            .unwrap_err()
            .code,
            Code::AuthInvalidPassword
        );
    }

    fn observer_token(now: i64) -> (String, String) {
        observer_token_with_claims(now, None)
    }

    fn observer_token_with_claims(iat: i64, exp: Option<i64>) -> (String, String) {
        let signing_key = SigningKey::from_bytes(&[7; 32]);
        let public_key = hex::encode_upper(signing_key.verifying_key().to_bytes());
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"Ed25519","typ":"JWT"}"#);
        let expiration = exp.map_or_else(String::new, |value| format!(",\"exp\":{value}"));
        let payload = URL_SAFE_NO_PAD.encode(
            format!(r#"{{"publicKey":"{public_key}","iat":{iat}{expiration},"aud":"aud"}}"#)
                .as_bytes(),
        );
        let input = format!("{header}.{payload}");
        let signature = signing_key.sign(input.as_bytes());
        (
            public_key,
            format!("{input}.{}", hex::encode_upper(signature.to_bytes())),
        )
    }

    #[test]
    fn handshake_failure_releases_the_reservation_exactly_once() {
        let auth = AuthService::new(config(), ObserverOwnership::default());
        // A successful authentication followed by a failed handshake (release)
        // and the later disconnect (second release) must be idempotent: the
        // slot is freed exactly once and reusable afterwards.
        assert!(
            auth.authenticate("conn-1", "viewer", test_password().as_bytes(), 0)
                .is_ok()
        );
        auth.release("conn-1", "viewer");
        auth.release("conn-1", "viewer");
        assert!(
            auth.authenticate("conn-2", "viewer", test_password().as_bytes(), 0)
                .is_ok()
        );
        auth.release("conn-2", "viewer");
    }

    #[test]
    fn failed_authentication_leaves_no_reservation_behind() {
        let auth = AuthService::new(config(), ObserverOwnership::default());
        assert_eq!(
            auth.authenticate(
                "bad",
                "viewer",
                format!("{}-bad", test_password()).as_bytes(),
                0
            )
            .unwrap_err()
            .code,
            Code::AuthInvalidPassword
        );
        // Unknown users and repeated failures never consume capacity.
        assert!(
            auth.authenticate("ghost", "nobody", test_password().as_bytes(), 0)
                .unwrap_err()
                .code
                == Code::AuthInvalidUsernameFormat
        );
        auth.release("bad", "viewer");
        auth.release("ghost", "nobody");
        assert!(
            auth.authenticate("good", "viewer", test_password().as_bytes(), 0)
                .is_ok()
        );
        auth.release("good", "viewer");
    }

    #[test]
    fn stale_subscriber_disconnect_cannot_release_a_replacement() {
        let bounded = Arc::new(Config {
            subscribers: HashMap::from([(
                "shared".into(),
                Subscriber {
                    password: test_password(),
                    policy: builtin("2"),
                    max_connections: 2,
                },
            )]),
            ..(*config()).clone()
        });
        let auth = AuthService::new(bounded, ObserverOwnership::default());
        assert!(
            auth.authenticate("first", "shared", test_password().as_bytes(), 0)
                .is_ok()
        );
        assert!(
            auth.authenticate("second", "shared", test_password().as_bytes(), 0)
                .is_ok()
        );
        // The stale disconnect frees only its own generation.
        auth.release("first", "shared");
        assert!(
            auth.authenticate("third", "shared", test_password().as_bytes(), 0)
                .is_ok()
        );
        // At capacity again: second + third are live, first is gone.
        assert_eq!(
            auth.authenticate("fourth", "shared", test_password().as_bytes(), 0)
                .unwrap_err()
                .code,
            Code::SubscriberConnectionLimit
        );
        // Releasing the stale generation again is a safe no-op.
        auth.release("first", "shared");
        auth.release("second", "shared");
        assert!(
            auth.authenticate("fourth", "shared", test_password().as_bytes(), 0)
                .is_ok()
        );
    }

    #[test]
    fn authentication_alone_never_assigns_observer_ownership() {
        let auth = AuthService::new(config(), ObserverOwnership::default());
        let (public_key, token) = observer_token(1_000);
        let username = format!("v1_{public_key}");
        // Credential verification succeeds but assigns nothing: the key
        // stays ownerless until the handshake completes.
        assert!(
            auth.authenticate("pending-conn", &username, token.as_bytes(), 1_000)
                .is_ok()
        );
        assert!(!auth.is_observer_owner(&public_key, "pending-conn"));
        // Only handshake completion activates the generation.
        auth.activate_observer_owner(&public_key, "pending-conn");
        assert!(auth.is_observer_owner(&public_key, "pending-conn"));
        auth.release("pending-conn", &username);
        assert!(!auth.is_observer_owner(&public_key, "pending-conn"));
    }

    #[test]
    fn failed_handshake_restores_the_surviving_peer_only_when_vacant() {
        let auth = AuthService::new(config(), ObserverOwnership::default());
        let (public_key, token) = observer_token(1_000);
        // Live peer owns the key; a pending replacement authenticates
        // without disturbing it, then fails before activation.
        assert!(
            auth.authenticate(
                "live-conn",
                &format!("v1_{public_key}"),
                token.as_bytes(),
                1_000
            )
            .is_ok()
        );
        auth.activate_observer_owner(&public_key, "live-conn");
        assert!(
            auth.authenticate(
                "failed-conn",
                &format!("v1_{public_key}"),
                token.as_bytes(),
                1_000
            )
            .is_ok()
        );
        assert!(auth.is_observer_owner(&public_key, "live-conn"));
        // A handshake that completed and then failed: activation took
        // ownership, failure cleanup releases exactly that generation,
        // leaving a vacancy.
        auth.activate_observer_owner(&public_key, "failed-conn");
        auth.release("failed-conn", &format!("v1_{public_key}"));
        assert!(!auth.is_observer_owner(&public_key, "live-conn"));
        // Vacancy can be handed back to the surviving live peer.
        assert!(auth.restore_observer_owner(&public_key, "live-conn"));
        assert!(auth.is_observer_owner(&public_key, "live-conn"));
        // A newer established owner is never displaced by a restore.
        assert!(
            auth.authenticate(
                "newer-conn",
                &format!("v1_{public_key}"),
                token.as_bytes(),
                1_000
            )
            .is_ok()
        );
        auth.activate_observer_owner(&public_key, "newer-conn");
        assert!(!auth.restore_observer_owner(&public_key, "live-conn"));
        assert!(auth.is_observer_owner(&public_key, "newer-conn"));
    }

    #[test]
    fn newer_observer_connection_owns_the_key_and_old_release_cannot_erase_it() {
        let auth = AuthService::new(config(), ObserverOwnership::default());
        let (public_key, token) = observer_token(1_000);
        let username = format!("v1_{public_key}");

        assert!(
            auth.authenticate("old-socket", &username, token.as_bytes(), 1_000)
                .is_ok()
        );
        auth.activate_observer_owner(&public_key, "old-socket");
        assert!(auth.is_observer_owner(&public_key, "old-socket"));

        // A pending authentication alone changes nothing.
        assert!(
            auth.authenticate("new-socket", &username, token.as_bytes(), 1_000)
                .is_ok()
        );
        assert!(auth.is_observer_owner(&public_key, "old-socket"));
        // Only the completed handshake takes over.
        auth.activate_observer_owner(&public_key, "new-socket");
        assert!(!auth.is_observer_owner(&public_key, "old-socket"));
        assert!(auth.is_observer_owner(&public_key, "new-socket"));

        auth.release("old-socket", &username);
        assert!(auth.is_observer_owner(&public_key, "new-socket"));
        auth.release("new-socket", &username);
        assert!(!auth.is_observer_owner(&public_key, "new-socket"));
    }

    #[test]
    fn token_time_boundaries_never_overflow_and_apply_clock_policy() {
        let mut bounded = (*config()).clone();
        bounded.token_max_age_seconds = 60;
        let auth = AuthService::new(Arc::new(bounded), ObserverOwnership::default());

        let (key, token) = observer_token_with_claims(i64::MIN, None);
        assert_eq!(
            auth.authenticate("ancient", &format!("v1_{key}"), token.as_bytes(), 0)
                .unwrap_err()
                .code,
            Code::AuthStaleToken
        );

        let (key, token) = observer_token_with_claims(i64::MAX, None);
        assert_eq!(
            auth.authenticate("future", &format!("v1_{key}"), token.as_bytes(), 0)
                .unwrap_err()
                .code,
            Code::AuthStaleToken
        );

        let (key, token) = observer_token_with_claims(i64::MAX, Some(i64::MAX));
        assert!(
            auth.authenticate("maximum", &format!("v1_{key}"), token.as_bytes(), i64::MAX)
                .is_ok()
        );

        let (key, token) = observer_token_with_claims(0, Some(-1));
        assert_eq!(
            auth.authenticate("expired", &format!("v1_{key}"), token.as_bytes(), 0)
                .unwrap_err()
                .code,
            Code::AuthStaleToken
        );
    }
}
