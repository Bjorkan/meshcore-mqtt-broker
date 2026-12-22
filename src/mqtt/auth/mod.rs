mod jwt;
mod subscribers;

use crate::config::{AccessPolicy, Config};
use crate::mqtt::errors::{ObserverError, ObserverErrorCode as Code};
use jwt::verify_token;
use std::sync::Arc;
use subscribers::SubscriberConnections;

const MAX_TOKEN_BYTES: usize = 4096;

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
    observer_key(username).map(|public_key| Principal::Publisher { public_key })
}

pub(crate) fn observer_key(username: &str) -> Option<String> {
    let public_key = username.strip_prefix("v1_")?.trim().to_ascii_uppercase();
    (public_key.len() == 64 && public_key.bytes().all(|value| value.is_ascii_hexdigit()))
        .then_some(public_key)
}

#[derive(Clone)]
pub struct AuthService {
    config: Arc<Config>,
    subscribers: SubscriberConnections,
}

impl AuthService {
    pub fn new(config: Arc<Config>) -> Self {
        Self {
            config,
            subscribers: SubscriberConnections::default(),
        }
    }

    pub fn authenticate(
        &self,
        connection_id: &str,
        username: &str,
        password: &[u8],
        now: i64,
    ) -> Result<Principal, ObserverError> {
        self.authenticate_with_clock(connection_id, connection_id, username, password, now)
            .map(|(principal, _)| principal)
    }

    /// Authenticate one handshake. `connection_id` identifies this exact
    /// generation; `client_id` is its MQTT client ID, which lets a subscriber
    /// reconnect take over its own session at `max_connections`.
    pub(crate) fn authenticate_with_clock(
        &self,
        connection_id: &str,
        client_id: &str,
        username: &str,
        password: &[u8],
        now: i64,
    ) -> Result<(Principal, bool), ObserverError> {
        if let Some(subscriber) = self.config.subscribers.get(username) {
            let policy = self.subscribers.authenticate(
                connection_id,
                client_id,
                username,
                password,
                subscriber,
            )?;
            return Ok((
                Principal::Subscriber {
                    username: username.to_owned(),
                    policy,
                },
                false,
            ));
        }

        let Some(raw_key) = username.strip_prefix("v1_") else {
            return Err(ObserverError::new(
                Code::AuthInvalidUsernameFormat,
                format!("Username must be v1_<64-hex-public-key>, got {username:?}."),
            ));
        };
        let Some(public_key) = observer_key(username) else {
            return Err(ObserverError::new(
                Code::AuthInvalidPublicKey,
                format!(
                    "Username public key must be 64 hex characters, got length {}.",
                    raw_key.trim().len()
                ),
            ));
        };
        if password.is_empty() {
            return Err(ObserverError::new(
                Code::AuthMissingToken,
                "Missing auth token: password must be a signed JWT for this public key.",
            ));
        }
        if password.len() > MAX_TOKEN_BYTES {
            return Err(ObserverError::new(
                Code::AuthInvalidToken,
                "Observer token exceeds 4096 bytes.",
            ));
        }
        let token = std::str::from_utf8(password)
            .map_err(|_| ObserverError::new(Code::AuthInvalidToken, "Auth token must be UTF-8."))?;
        let claims = verify_token(token, &public_key, now)?;
        if self.config.require_exp && claims.exp.is_none() {
            return Err(ObserverError::new(
                Code::AuthInvalidToken,
                "Auth token requires an exp claim.",
            ));
        }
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
        let max_age = self.config.token_max_age_seconds;
        // With a max age but no explicit future-skew limit, bound a future
        // iat by the max age too; otherwise a far-future iat never ages out.
        let ahead = match self.config.max_iat_ahead_seconds {
            0 if max_age > 0 => max_age.unsigned_abs(),
            ahead => ahead,
        };
        let lifetime = self.config.token_max_lifetime_seconds;
        let stale = ahead > 0 && claims.iat > now && claims.iat.abs_diff(now) > ahead
            || lifetime > 0
                && claims
                    .exp
                    .is_some_and(|exp| exp.abs_diff(claims.iat) > lifetime)
            || max_age > 0 && now.saturating_sub(claims.iat) > max_age;
        if stale {
            return Err(ObserverError::new(
                Code::AuthStaleToken,
                "Auth token is expired or outside the broker clock policy.",
            ));
        }

        // Credential verification only: established ownership activates
        // later, at the connection-establishment boundary (after CONNACK
        // transmission), never here. A merely authenticated (pending)
        // handshake must never invalidate a surviving established owner.
        Ok((
            Principal::Publisher { public_key },
            claims.iat > now.saturating_add(300),
        ))
    }

    pub fn release(&self, connection_id: &str, username: &str) {
        self.subscribers.release(connection_id, username);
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
            stats_log: false,
            expected_audience: "aud".into(),
            token_max_age_seconds: 0,
            require_exp: false,
            ingress: Default::default(),
            max_iat_ahead_seconds: 0,
            token_max_lifetime_seconds: 604_800,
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
        let auth = AuthService::new(config());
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

    #[test]
    fn subscriber_reconnect_with_the_same_client_id_takes_over_at_the_limit() {
        let auth = AuthService::new(config());
        let password = test_password();
        let connect = |connection: &str, client: &str| {
            auth.authenticate_with_clock(connection, client, "viewer", password.as_bytes(), 0)
        };
        assert!(connect("gen-1", "beacon").is_ok());
        // A different client ID at the limit is still refused.
        assert_eq!(
            connect("other", "intruder").unwrap_err().code,
            Code::SubscriberConnectionLimit
        );
        // The same client ID replaces its old, possibly half-open, session.
        assert!(connect("gen-2", "beacon").is_ok());
        // The old generation's disconnect frees only its own reservation;
        // the account is then back at its limit with gen-2.
        auth.release("gen-1", "viewer");
        assert_eq!(
            connect("other", "intruder").unwrap_err().code,
            Code::SubscriberConnectionLimit
        );
        auth.release("gen-2", "viewer");
        assert!(connect("other", "intruder").is_ok());
    }

    #[test]
    fn max_age_bounds_a_future_iat_when_no_skew_limit_is_set() {
        let mut aged = (*config()).clone();
        aged.token_max_age_seconds = 3600;
        aged.max_iat_ahead_seconds = 0;
        let auth = AuthService::new(Arc::new(aged));
        let now = 1_000_000;
        // A far-future iat with no exp would otherwise never age out.
        let (key, token) = signed_observer_token(&format!(r#""iat":{}"#, now + 100_000_000));
        assert_eq!(
            auth.authenticate("far", &format!("v1_{key}"), token.as_bytes(), now)
                .unwrap_err()
                .code,
            Code::AuthStaleToken
        );
        // A modestly fast clock within the max age is still accepted.
        let (key, token) = observer_token_with_claims(now + 600, now + 1200);
        assert!(
            auth.authenticate("fast", &format!("v1_{key}"), token.as_bytes(), now)
                .is_ok()
        );
        // Without a max age, zero skew still permits fast clocks.
        let auth = AuthService::new(config());
        let (key, token) = signed_observer_token(&format!(r#""iat":{}"#, now + 100_000_000));
        assert!(
            auth.authenticate("unbounded", &format!("v1_{key}"), token.as_bytes(), now)
                .is_ok()
        );
    }

    fn observer_token(now: i64) -> (String, String) {
        observer_token_with_claims(now, now + 3600)
    }

    fn observer_token_with_claims(iat: i64, exp: i64) -> (String, String) {
        signed_observer_token(&format!(r#""iat":{iat},"exp":{exp}"#))
    }

    /// Sign `{"publicKey":…,<claims>,"aud":"aud"}` with the fixed test key.
    fn signed_observer_token(claims: &str) -> (String, String) {
        let signing_key = SigningKey::from_bytes(&[7; 32]);
        let public_key = hex::encode_upper(signing_key.verifying_key().to_bytes());
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"Ed25519","typ":"JWT"}"#);
        let payload = URL_SAFE_NO_PAD
            .encode(format!(r#"{{"publicKey":"{public_key}",{claims},"aud":"aud"}}"#).as_bytes());
        let input = format!("{header}.{payload}");
        let signature = signing_key.sign(input.as_bytes());
        (
            public_key,
            format!("{input}.{}", hex::encode_upper(signature.to_bytes())),
        )
    }

    #[test]
    fn handshake_failure_releases_the_reservation_exactly_once() {
        let auth = AuthService::new(config());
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
        let auth = AuthService::new(config());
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
        let auth = AuthService::new(bounded);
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
        // Credential verification succeeds and assigns nothing: there is no
        // ownership state left in the authentication layer. Established
        // ownership lives only in the broker's single observer registry and
        // activates at the connection-establishment boundary.
        let auth = AuthService::new(config());
        let (public_key, token) = observer_token(1_000);
        let username = format!("v1_{public_key}");
        assert!(
            auth.authenticate("pending-conn", &username, token.as_bytes(), 1_000)
                .is_ok()
        );
        auth.release("pending-conn", &username);
        assert!(
            auth.authenticate("pending-conn", &username, token.as_bytes(), 1_000)
                .is_ok()
        );
    }

    #[test]
    fn token_lifetime_and_skew_are_independent() {
        for (iat, exp, ahead, allowed) in [
            (0, 2000, 0, false),
            (1000, 999, 0, false),
            (1000, 1000, 0, true),
            (1000, 605800, 0, true),
            (1000, 605801, 0, false),
            (1300, 2000, 300, true),
            (1301, 2000, 300, false),
            (1301, 2000, 0, true),
        ] {
            let mut cfg = (*config()).clone();
            cfg.max_iat_ahead_seconds = ahead;
            let (key, token) = observer_token_with_claims(iat, exp);
            let result = AuthService::new(Arc::new(cfg)).authenticate(
                "test",
                &format!("v1_{key}"),
                token.as_bytes(),
                1000,
            );
            assert_eq!(result.is_ok(), allowed, "iat={iat}, exp={exp:?}");
        }
        let (key, _) = observer_token(1000);
        let auth = AuthService::new(config());
        // Runtime noise, never a credential literal. Bytes 0xF8..=0xFF are
        // never valid UTF-8, so only the size check can name 4096.
        let noise = uuid::Uuid::new_v4().into_bytes();
        for len in [4096, 4097] {
            let token: Vec<u8> = (0..len).map(|i| noise[i % noise.len()] | 0xf8).collect();
            let err = auth
                .authenticate("test", &format!("v1_{key}"), &token, 1000)
                .unwrap_err();
            assert_eq!(err.message.contains("4096"), len > 4096);
        }
    }

    #[test]
    fn valid_token_at_size_limit_passes_and_one_byte_more_fails() {
        // Pad an unknown claim until the complete signed token has the target
        // length. Unpadded base64url never produces lengths of 1 mod 4, so
        // search every padding size and require both boundaries to be found.
        let sized = |target: usize| {
            (0..4096)
                .map(|n| {
                    let pad = "x".repeat(n);
                    signed_observer_token(&format!(r#""iat":1000,"exp":2000,"pad":"{pad}""#))
                })
                .find(|(_, token)| token.len() == target)
                .unwrap_or_else(|| panic!("no padding produces a {target}-byte token"))
        };
        let auth = AuthService::new(config());
        let (key, token) = sized(4096);
        assert!(
            auth.authenticate("test", &format!("v1_{key}"), token.as_bytes(), 1000)
                .is_ok()
        );
        let (key, token) = sized(4097);
        let err = auth
            .authenticate("test", &format!("v1_{key}"), token.as_bytes(), 1000)
            .unwrap_err();
        assert_eq!(err.code, Code::AuthInvalidToken);
        assert!(err.message.contains("4096"));
    }

    #[test]
    fn omitted_expiry_is_allowed_by_default_and_respects_max_age() {
        let (key, token) = signed_observer_token(r#""iat":1000"#);
        let user = format!("v1_{key}");
        let auth = AuthService::new(config());
        assert!(
            auth.authenticate("test", &user, token.as_bytes(), 700_000)
                .is_ok()
        );

        let mut cfg = (*config()).clone();
        cfg.token_max_age_seconds = 60;
        let auth = AuthService::new(Arc::new(cfg));
        let err = auth
            .authenticate("test", &user, token.as_bytes(), 1061)
            .unwrap_err();
        assert_eq!(err.code, Code::AuthStaleToken);
    }

    #[test]
    fn expiry_requirement_and_validation_are_independent() {
        for required in [false, true] {
            let mut cfg = (*config()).clone();
            cfg.require_exp = required;
            cfg.token_max_lifetime_seconds = 0;
            let auth = AuthService::new(Arc::new(cfg));
            for (claims, error) in [
                (r#""iat":1000"#, required.then_some(Code::AuthInvalidToken)),
                (r#""iat":1000,"exp":2000"#, None),
                (r#""iat":1000,"exp":null"#, Some(Code::AuthInvalidToken)),
                (r#""iat":1000,"exp":"2000""#, Some(Code::AuthInvalidToken)),
                (r#""iat":1000,"exp":1001"#, Some(Code::AuthStaleToken)),
            ] {
                let (key, token) = signed_observer_token(claims);
                let user = format!("v1_{key}");
                let result = auth.authenticate("test", &user, token.as_bytes(), 1100);
                assert_eq!(result.err().map(|e| e.code), error, "{claims}");
            }
        }
    }

    #[test]
    fn token_time_boundaries_never_overflow_and_apply_clock_policy() {
        let mut bounded = (*config()).clone();
        bounded.token_max_age_seconds = 60;
        bounded.max_iat_ahead_seconds = 300;
        let auth = AuthService::new(Arc::new(bounded));

        let (key, token) = observer_token_with_claims(i64::MIN, 1000);
        assert_eq!(
            auth.authenticate("ancient", &format!("v1_{key}"), token.as_bytes(), 0)
                .unwrap_err()
                .code,
            Code::AuthStaleToken
        );

        let (key, token) = observer_token_with_claims(i64::MAX, i64::MAX);
        assert_eq!(
            auth.authenticate("future", &format!("v1_{key}"), token.as_bytes(), 0)
                .unwrap_err()
                .code,
            Code::AuthStaleToken
        );

        let (key, token) = observer_token_with_claims(i64::MAX, i64::MAX);
        assert!(
            auth.authenticate("maximum", &format!("v1_{key}"), token.as_bytes(), i64::MAX)
                .is_ok()
        );

        let (key, token) = observer_token_with_claims(100, 200);
        assert_eq!(
            auth.authenticate("old", &format!("v1_{key}"), token.as_bytes(), 161)
                .unwrap_err()
                .code,
            Code::AuthStaleToken
        );

        let (key, token) = observer_token_with_claims(0, -1);
        assert_eq!(
            auth.authenticate("expired", &format!("v1_{key}"), token.as_bytes(), 0)
                .unwrap_err()
                .code,
            Code::AuthStaleToken
        );
    }
}
