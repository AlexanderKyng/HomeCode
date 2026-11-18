use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rand::Rng;

const BASE62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const RANDOM_LEN: usize = 14;

static LAST_STATE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prefix {
    Session,
    Message,
    Part,
    Permission,
    Question,
    Pty,
    Tool,
    Workspace,
    Job,
    Event,
    Project,
}

impl Prefix {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Session => "ses",
            Self::Message => "msg",
            Self::Part => "prt",
            Self::Permission => "per",
            Self::Question => "que",
            Self::Pty => "pty",
            Self::Tool => "tool",
            Self::Workspace => "wrk",
            Self::Job => "job",
            Self::Event => "evt",
            Self::Project => "prj",
        }
    }
}

pub fn ascending(prefix: Prefix) -> String {
    create(prefix.as_str(), false)
}

pub fn descending(prefix: Prefix) -> String {
    create(prefix.as_str(), true)
}

fn next_monotonic_stamp() -> u64 {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);

    loop {
        let prev = LAST_STATE.load(Ordering::Relaxed);
        let prev_ms = prev >> 12;
        let next = if now_ms > prev_ms {
            (now_ms << 12) | 1
        } else {
            prev.saturating_add(1)
        };
        if LAST_STATE
            .compare_exchange_weak(prev, next, Ordering::SeqCst, Ordering::Relaxed)
            .is_ok()
        {
            return next;
        }
    }
}

pub fn create(prefix: &str, descending_order: bool) -> String {
    let raw = next_monotonic_stamp() & 0xFFFF_FFFF_FFFF;
    let encoded = if descending_order {
        (!raw) & 0xFFFF_FFFF_FFFF
    } else {
        raw
    };

    let mut rng = rand::rng();
    let mut rand_buf = String::with_capacity(RANDOM_LEN);
    for _ in 0..RANDOM_LEN {
        let idx = rng.random_range(0..BASE62.len());
        rand_buf.push(BASE62[idx] as char);
    }

    format!("{prefix}_{encoded:012x}{rand_buf}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascending_ids_sort_monotonically() {
        let a = ascending(Prefix::Message);
        let b = ascending(Prefix::Message);
        let c = ascending(Prefix::Message);
        assert!(a.starts_with("msg_"));
        assert_eq!(a.len(), 4 + 26);
        assert!(a < b);
        assert!(b < c);
    }

    #[test]
    fn descending_ids_sort_in_reverse() {
        let a = descending(Prefix::Session);
        let b = descending(Prefix::Session);
        assert!(a.starts_with("ses_"));
        assert!(a > b);
    }
}
