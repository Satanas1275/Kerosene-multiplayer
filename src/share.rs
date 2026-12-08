//! What the two halves of the mod share: the local player's state (written by
//! the script fiber, read by the net thread) and the other players' (the other
//! way round), plus what the HUD shows.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The local player, as the fiber last saw it.
#[derive(Debug, Clone, Copy)]
pub struct Local {
    pub p: [f32; 3],
    pub h: f32,
    pub hp: i32,
    pub alive: bool,
    pub at: Instant,
}

/// Another player, as their packets describe them.
#[derive(Debug, Clone)]
pub struct Peer {
    pub name: String,
    pub p: [f32; 3],
    pub h: f32,
    pub hp: i32,
    pub alive: bool,
    pub seen: Instant,
}

/// What the HUD says, and what `multiprobe` prints.
#[derive(Debug, Clone, Default)]
pub struct Status {
    /// The Multiplayer tab's switch: off means nothing is sent.
    pub enabled: bool,
    pub connected: bool,
    pub node: String,
    pub code: String,
    pub lobby: String,
    pub players: Vec<String>,
    pub ping_ms: u32,
    pub error: String,
    pub since: Option<Instant>,
    /// Last line worth logging, so the fiber logs a change once.
    pub note: String,
}

pub struct Shared {
    local: Mutex<Option<Local>>,
    peers: Mutex<HashMap<String, Peer>>,
    status: Mutex<Status>,
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}

impl Shared {
    pub fn new() -> Shared {
        Shared { local: Mutex::new(None), peers: Mutex::new(HashMap::new()), status: Mutex::new(Status::default()) }
    }

    pub fn set_local(&self, local: Option<Local>) {
        if let Ok(mut slot) = self.local.lock() {
            *slot = local;
        }
    }

    pub fn local(&self) -> Option<Local> {
        self.local.lock().ok().and_then(|l| *l)
    }

    pub fn upsert_peer(&self, uid: &str, peer: Peer) {
        if let Ok(mut peers) = self.peers.lock() {
            peers.insert(uid.to_string(), peer);
        }
    }

    pub fn drop_peer(&self, uid: &str) {
        if let Ok(mut peers) = self.peers.lock() {
            peers.remove(uid);
        }
    }

    pub fn clear_peers(&self) {
        if let Ok(mut peers) = self.peers.lock() {
            peers.clear();
        }
    }

    pub fn peers(&self) -> Vec<(String, Peer)> {
        let now = Instant::now();
        let mut out: Vec<(String, Peer)> = match self.peers.lock() {
            Ok(peers) => peers.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            Err(_) => Vec::new(),
        };
        out.retain(|(_, p)| now.duration_since(p.seen) < Duration::from_secs(15));
        out.sort_by(|a, b| a.1.name.cmp(&b.1.name));
        out
    }

    pub fn status(&self) -> Status {
        self.status.lock().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn update(&self, f: impl FnOnce(&mut Status)) {
        if let Ok(mut status) = self.status.lock() {
            f(&mut status);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(name: &str) -> Peer {
        Peer { name: name.into(), p: [0.0; 3], h: 0.0, hp: 100, alive: true, seen: Instant::now() }
    }

    #[test]
    fn peers_are_kept_by_player_uid_and_sorted_by_name() {
        let s = Shared::new();
        s.upsert_peer("b", peer("zoe"));
        s.upsert_peer("a", peer("adam"));
        let names: Vec<String> = s.peers().into_iter().map(|(_, p)| p.name).collect();
        assert_eq!(names, vec!["adam", "zoe"]);
    }

    #[test]
    fn an_old_peer_is_no_longer_listed() {
        let s = Shared::new();
        let mut old = peer("gone");
        old.seen = Instant::now() - Duration::from_secs(60);
        s.upsert_peer("x", old);
        assert!(s.peers().is_empty());
    }

    #[test]
    fn the_local_state_is_the_last_one_written() {
        let s = Shared::new();
        assert!(s.local().is_none());
        s.set_local(Some(Local { p: [1.0, 2.0, 3.0], h: 1.0, hp: 200, alive: true, at: Instant::now() }));
        assert_eq!(s.local().unwrap().p, [1.0, 2.0, 3.0]);
        s.set_local(None);
        assert!(s.local().is_none());
    }
}
