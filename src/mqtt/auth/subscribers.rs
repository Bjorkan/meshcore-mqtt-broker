use crate::config::{AccessPolicy, Subscriber};
use crate::mqtt::errors::{ObserverError, ObserverErrorCode as Code};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use subtle::ConstantTimeEq;

/// Reserved connections per subscriber username: connection ID (one per
/// handshake generation) to its MQTT client ID.
#[derive(Clone, Default)]
pub(super) struct SubscriberConnections {
    connections: Arc<Mutex<HashMap<String, HashMap<String, String>>>>,
}

impl SubscriberConnections {
    pub(super) fn authenticate(
        &self,
        connection_id: &str,
        client_id: &str,
        username: &str,
        password: &[u8],
        subscriber: &Subscriber,
    ) -> Result<Arc<AccessPolicy>, ObserverError> {
        let expected = subscriber.password.as_bytes();
        let matches = expected.len() == password.len() && bool::from(expected.ct_eq(password));
        if !matches {
            return Err(ObserverError::new(
                Code::AuthInvalidPassword,
                format!("subscriber {username} authentication failed. invalid password."),
            ));
        }
        let mut state = self.connections.lock().expect("auth state lock");
        let connections = state.entry(username.to_owned()).or_default();
        // A reconnect that reuses the client ID of one of this account's
        // reserved connections is a session takeover: RMQTT disconnects the
        // old generation, whose disconnect then frees its reservation. Admit
        // it at the limit, so a half-open old socket cannot lock the account
        // out until its keepalive expires.
        let takeover = connections.values().any(|existing| existing == client_id);
        if !takeover
            && !connections.contains_key(connection_id)
            && connections.len() >= subscriber.max_connections
        {
            return Err(ObserverError::new(
                Code::SubscriberConnectionLimit,
                format!(
                    "subscriber connection limit exceeded for {username} ({}/{})",
                    connections.len(),
                    subscriber.max_connections
                ),
            ));
        }
        connections.insert(connection_id.to_owned(), client_id.to_owned());
        Ok(subscriber.policy.clone())
    }

    pub(super) fn release(&self, connection_id: &str, username: &str) {
        let mut state = self.connections.lock().expect("auth state lock");
        if let Some(connections) = state.get_mut(username) {
            connections.remove(connection_id);
            if connections.is_empty() {
                state.remove(username);
            }
        }
    }
}
