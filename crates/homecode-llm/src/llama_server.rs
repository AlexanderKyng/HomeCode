use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};
use tokio::sync::Notify;

use crate::types::LlmError;

struct EndpointSlots {
    leases: HashMap<String, usize>,
    active_subagents: HashSet<String>,
    next_subagent_slot: usize,
    waiters: VecDeque<(String, Arc<Notify>)>,
}

impl EndpointSlots {
    fn new() -> Self {
        Self {
            leases: HashMap::new(),
            active_subagents: HashSet::new(),
            next_subagent_slot: 1,
            waiters: VecDeque::new(),
        }
    }
}

#[derive(Clone, Default)]
pub struct SlotManager {
    endpoints: Arc<Mutex<HashMap<String, EndpointSlots>>>,
    prefix_hashes: Arc<Mutex<HashMap<String, Vec<String>>>>,
}

pub struct SlotGuard {
    manager: SlotManager,
    endpoint: String,
    session_id: String,
    pub slot_id: usize,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        self.manager.release(&self.endpoint, &self.session_id);
    }
}

impl SlotManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn acquire(
        &self,
        endpoint: &str,
        session_id: &str,
        total_slots: usize,
        is_subagent: bool,
    ) -> Result<SlotGuard, LlmError> {
        let max_concurrent_subagents = total_slots.saturating_sub(1).max(1);

        loop {
            let maybe_waiter = {
                let mut map = self
                    .endpoints
                    .lock()
                    .map_err(|_| LlmError::Slot("slot mutex poisoned".into()))?;
                let state = map
                    .entry(endpoint.to_string())
                    .or_insert_with(EndpointSlots::new);

                if let Some(&existing) = state.leases.get(session_id) {
                    return Ok(SlotGuard {
                        manager: self.clone(),
                        endpoint: endpoint.to_string(),
                        session_id: session_id.to_string(),
                        slot_id: existing,
                    });
                }

                if !is_subagent {
                    if state.leases.values().any(|&s| s == 0) {
                        return Err(LlmError::Slot(
                            "llama-server primary slot 0 is already in use by another active session."
                                .into(),
                        ));
                    }
                    state.leases.insert(session_id.to_string(), 0);
                    return Ok(SlotGuard {
                        manager: self.clone(),
                        endpoint: endpoint.to_string(),
                        session_id: session_id.to_string(),
                        slot_id: 0,
                    });
                }

                if state.active_subagents.len() < max_concurrent_subagents {
                    let slot_id = if total_slots > 1 {
                        let candidate = (0..(total_slots - 1))
                            .map(|offset| {
                                ((state.next_subagent_slot - 1 + offset) % (total_slots - 1)) + 1
                            })
                            .find(|cand| !state.leases.values().any(|used| used == cand))
                            .unwrap_or(state.next_subagent_slot);
                        state.next_subagent_slot = (candidate % (total_slots - 1)) + 1;
                        candidate
                    } else {
                        0
                    };
                    state.leases.insert(session_id.to_string(), slot_id);
                    state.active_subagents.insert(session_id.to_string());
                    return Ok(SlotGuard {
                        manager: self.clone(),
                        endpoint: endpoint.to_string(),
                        session_id: session_id.to_string(),
                        slot_id,
                    });
                }

                let notify = Arc::new(Notify::new());
                state
                    .waiters
                    .push_back((session_id.to_string(), Arc::clone(&notify)));
                notify
            };

            maybe_waiter.notified().await;
        }
    }

    pub fn release(&self, endpoint: &str, session_id: &str) {
        let Ok(mut map) = self.endpoints.lock() else {
            return;
        };
        let Some(state) = map.get_mut(endpoint) else {
            return;
        };
        state.leases.remove(session_id);
        let was_subagent = state.active_subagents.remove(session_id);
        state.waiters.retain(|(sid, _)| sid != session_id);

        if was_subagent && let Some((_, notify)) = state.waiters.pop_front() {
            notify.notify_one();
        }
        if state.leases.is_empty() && state.waiters.is_empty() {
            map.remove(endpoint);
        }
        if let Ok(mut hashes) = self.prefix_hashes.lock() {
            hashes.remove(session_id);
        }
    }

    /// Verifies in O(N_new) time that the serialized prefix hashes of prior messages did not drift.
    pub fn check_prefix_stability(
        &self,
        session_id: &str,
        item_hashes: &[String],
    ) -> Result<(), LlmError> {
        let mut map = self
            .prefix_hashes
            .lock()
            .map_err(|_| LlmError::Slot("prefix cache mutex poisoned".into()))?;
        let prev = map.entry(session_id.to_string()).or_default();
        let common = prev.len().min(item_hashes.len());
        if prev[..common] != item_hashes[..common] {
            return Err(LlmError::Slot(
                "strict KV-cache violation: serialized prompt prefix mutated between turns".into(),
            ));
        }
        if item_hashes.len() >= prev.len() {
            *prev = item_hashes.to_vec();
        }
        Ok(())
    }
}

pub fn hash_json_item(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn primary_slot_zero_is_exclusive_and_subagents_share_pool() {
        let mgr = SlotManager::new();
        let g0 = mgr.acquire("local", "ses_1", 3, false).await.unwrap();
        assert_eq!(g0.slot_id, 0);

        let err = mgr.acquire("local", "ses_2", 3, false).await;
        assert!(err.is_err());

        let s1 = mgr.acquire("local", "sub_1", 3, true).await.unwrap();
        assert!(s1.slot_id >= 1);
        drop(g0);
        drop(s1);

        let g0_again = mgr.acquire("local", "ses_2", 3, false).await.unwrap();
        assert_eq!(g0_again.slot_id, 0);
    }

    #[test]
    fn prefix_stability_detects_drift() {
        let mgr = SlotManager::new();
        mgr.check_prefix_stability("s1", &["a".into(), "b".into()])
            .unwrap();
        mgr.check_prefix_stability("s1", &["a".into(), "b".into(), "c".into()])
            .unwrap();
        assert!(
            mgr.check_prefix_stability("s1", &["a".into(), "MUTATED".into(), "c".into()])
                .is_err()
        );
    }
}
