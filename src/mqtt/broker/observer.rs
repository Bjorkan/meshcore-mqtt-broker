use rmqtt::types::Id;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// The single authoritative registry of established observer ownership.
///
/// One map, one lock: each public key maps to the exact RMQTT connection
/// generation (`Id`, which embeds node, listener, addresses, client ID,
/// username and creation time) that last completed its handshake. Every
/// observer authorization decision — publish, subscribe, delivery, routing
/// and the observer count — derives from this registry.
///
/// Activation replaces the current owner and returns the displaced
/// generation atomically; the caller disconnects that generation only
/// after the registry lock is released, always targeting the exact
/// returned generation. Release removes an owner only when the exact
/// generation matches, so a stale disconnect can never remove the current
/// owner. No synchronous mutex is ever held across an `.await`: every
/// method is fully synchronous.
#[derive(Clone, Default)]
pub struct ObserverRegistry {
    owners: Arc<Mutex<HashMap<String, Id>>>,
}

impl ObserverRegistry {
    /// Mark `id` as the established owner of `public_key`, replacing any
    /// previous generation. Returns the displaced generation, if any; the
    /// caller must disconnect it after this call returns (never while the
    /// lock is held).
    pub fn activate(&self, public_key: &str, id: &Id) -> Option<Id> {
        self.owners
            .lock()
            .expect("observer registry lock")
            .insert(public_key.to_owned(), id.clone())
    }

    /// Remove the owner of `public_key`, but only when it is exactly `id`.
    /// Returns true when an owner was removed. A stale generation therefore
    /// can never remove the current owner.
    pub fn release(&self, public_key: &str, id: &Id) -> bool {
        let mut owners = self.owners.lock().expect("observer registry lock");
        if owners.get(public_key).is_some_and(|owner| owner == id) {
            owners.remove(public_key);
            true
        } else {
            false
        }
    }

    /// Whether `connection_id` (the exact generation identity string) is
    /// the established owner of `public_key`.
    pub fn is_owner(&self, public_key: &str, connection_id: &str) -> bool {
        self.owners
            .lock()
            .expect("observer registry lock")
            .get(public_key)
            .is_some_and(|owner| owner.to_string() == connection_id)
    }

    /// The currently established generation for `public_key`, if any.
    pub fn owner(&self, public_key: &str) -> Option<Id> {
        self.owners
            .lock()
            .expect("observer registry lock")
            .get(public_key)
            .cloned()
    }

    /// The number of currently owned observer keys. This is the observer
    /// count: it derives from the same registry as every authorization
    /// decision, so the two cannot diverge.
    pub fn len(&self) -> usize {
        self.owners.lock().expect("observer registry lock").len()
    }

    /// Whether any observer key is currently owned.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(client: &str) -> Id {
        Id::from(0, client.to_owned().into())
    }

    #[test]
    fn activation_replaces_and_returns_the_previous_generation_atomically() {
        let registry = ObserverRegistry::default();
        let first = id("a-conn");
        assert_eq!(registry.len(), 0);
        // First activation installs the owner and displaces nobody.
        assert!(registry.activate("KEY", &first).is_none());
        assert!(registry.is_owner("KEY", &first.to_string()));
        assert_eq!(registry.len(), 1);
        let second = id("b-conn");
        // The second activation atomically displaces the first: the
        // returned generation is exactly the one to disconnect, and the
        // registry already names the newcomer.
        let displaced = registry.activate("KEY", &second);
        assert_eq!(displaced.as_ref(), Some(&first));
        assert!(registry.is_owner("KEY", &second.to_string()));
        assert!(!registry.is_owner("KEY", &first.to_string()));
        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn release_only_removes_the_exact_generation() {
        let registry = ObserverRegistry::default();
        let first = id("a-conn");
        registry.activate("KEY", &first);
        // A stale generation cannot remove the current owner.
        assert!(!registry.release("KEY", &id("stale-conn")));
        assert!(registry.is_owner("KEY", &first.to_string()));
        // Unknown keys and exact-match removals behave.
        assert!(!registry.release("MISSING", &first));
        assert!(registry.release("KEY", &first));
        assert!(!registry.is_owner("KEY", &first.to_string()));
        assert_eq!(registry.len(), 0);
        // Releasing twice is a safe no-op.
        assert!(!registry.release("KEY", &first));
    }

    #[test]
    fn generations_with_the_same_client_id_stay_distinct() {
        // Generations are told apart by creation time and remote address
        // even when every other identity field matches, so sequential
        // reconnects never alias.
        let registry = ObserverRegistry::default();
        let first = Id::new(
            0,
            0,
            None,
            Some("127.0.0.1:10001".parse().unwrap()),
            "c".into(),
            Some("v1_K".into()),
        );
        let second = Id::new(
            0,
            0,
            None,
            Some("127.0.0.1:10002".parse().unwrap()),
            "c".into(),
            Some("v1_K".into()),
        );
        assert_ne!(first, second);
        registry.activate("KEY", &first);
        assert!(registry.is_owner("KEY", &first.to_string()));
        // A stale disconnect carrying the older generation string cannot
        // clear the newer owner even with an identical client ID.
        registry.activate("KEY", &second);
        assert!(!registry.release("KEY", &first));
        assert!(registry.is_owner("KEY", &second.to_string()));
    }

    #[test]
    fn concurrent_activations_converge_on_exactly_one_owner() {
        use std::sync::Barrier;
        let registry = ObserverRegistry::default();
        let start = Arc::new(Barrier::new(8));
        let handles: Vec<_> = (0..8u8)
            .map(|n| {
                let registry = registry.clone();
                let start = start.clone();
                std::thread::spawn(move || {
                    let id = Id::new(
                        0,
                        0,
                        None,
                        None,
                        format!("client-{n}").into(),
                        Some("v1_K".into()),
                    );
                    // All generations activate simultaneously; the atomic
                    // replace keeps the registry to a single entry.
                    start.wait();
                    registry.activate("KEY", &id)
                })
            })
            .collect();
        let mut displaced = 0;
        for handle in handles {
            if handle.join().expect("activation thread").is_some() {
                displaced += 1;
            }
        }
        // Seven activations displaced a predecessor; one entry remains and
        // exactly one of the eight generations owns the key.
        assert_eq!(displaced, 7);
        assert_eq!(registry.len(), 1);
        let owner = registry.owner("KEY").expect("exactly one owner");
        assert!(registry.is_owner("KEY", &owner.to_string()));
    }
}
