//! What the two halves of the mod share: the local player's state (written by
//! the script fiber, read by the net thread) and the other players' (the other
//! way round), plus what the HUD shows.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::entities::Seen;
use crate::proto::{Ride, World};

/// How long the host's neighbourhood stays usable without a new packet.
const REMOTES_ALIVE: Duration = Duration::from_secs(2);

/// The local player, as the fiber last saw it.
#[derive(Debug, Clone, Copy)]
pub struct Local {
    pub p: [f32; 3],
    pub h: f32,
    pub hp: i32,
    pub alive: bool,
    pub at: Instant,
    /// The car this player is sitting in, when it is in one.
    pub vehicle: Option<Ride>,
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
    /// The car this peer is sitting in, when the packet said it was in one.
    pub vehicle: Option<Ride>,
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
    /// `"host"` on the player whose lobby it is, `"client"` on the others.
    pub role: String,
    pub error: String,
    pub since: Option<Instant>,
    /// Last line worth logging, so the fiber logs a change once.
    pub note: String,
}

pub struct Shared {
    local: Mutex<Option<Local>>,
    /// What this player's own game says: the fiber writes it, the net thread
    /// sends it when this player is the host.
    local_world: Mutex<Option<World>>,
    /// What the host's game says: the net thread writes it, the fiber applies
    /// it when this player is a client.
    world: Mutex<Option<World>>,
    /// The peds and vehicles around this player, for the net thread to send
    /// when this player is the host.
    local_remotes: Mutex<Option<Vec<Seen>>>,
    /// The peds and vehicles around the host, and when the packet arrived.
    remotes: Mutex<Option<(Vec<Seen>, Instant)>>,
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
        Shared {
            local: Mutex::new(None),
            local_world: Mutex::new(None),
            world: Mutex::new(None),
            local_remotes: Mutex::new(None),
            remotes: Mutex::new(None),
            peers: Mutex::new(HashMap::new()),
            status: Mutex::new(Status::default()),
        }
    }

    pub fn set_local(&self, local: Option<Local>) {
        if let Ok(mut slot) = self.local.lock() {
            *slot = local;
        }
    }

    pub fn local(&self) -> Option<Local> {
        self.local.lock().ok().and_then(|l| *l)
    }

    /// The world this player's own game has, as the fiber last read it.
    pub fn set_local_world(&self, world: Option<World>) {
        if let Ok(mut slot) = self.local_world.lock() {
            *slot = world;
        }
    }

    pub fn local_world(&self) -> Option<World> {
        self.local_world.lock().ok().and_then(|w| *w)
    }

    /// The world the host's game has, as the net thread last heard it.
    pub fn set_world(&self, world: Option<World>) {
        if let Ok(mut slot) = self.world.lock() {
            *slot = world;
        }
    }

    pub fn world(&self) -> Option<World> {
        self.world.lock().ok().and_then(|w| *w)
    }

    /// The neighbourhood this player's own game has, as the fiber last read it.
    pub fn set_local_remotes(&self, list: Option<Vec<Seen>>) {
        if let Ok(mut slot) = self.local_remotes.lock() {
            *slot = list;
        }
    }

    pub fn local_remotes(&self) -> Option<Vec<Seen>> {
        self.local_remotes.lock().ok().and_then(|l| l.clone())
    }

    /// The neighbourhood the host last sent.
    pub fn set_remotes(&self, list: Vec<Seen>) {
        if let Ok(mut slot) = self.remotes.lock() {
            *slot = Some((list, Instant::now()));
        }
    }

    /// The host's neighbourhood, while it is fresh.
    pub fn remotes(&self) -> Option<Vec<Seen>> {
        let slot = self.remotes.lock().ok()?;
        let (list, at) = slot.as_ref()?;
        if at.elapsed() > REMOTES_ALIVE {
            return None;
        }
        Some(list.clone())
    }

    pub fn clear_remotes(&self) {
        if let Ok(mut slot) = self.remotes.lock() {
            *slot = None;
        }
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
        Peer {
            name: name.into(),
            p: [0.0; 3],
            h: 0.0,
            hp: 100,
            alive: true,
            seen: Instant::now(),
            vehicle: None,
        }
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
    fn the_hosts_world_and_our_own_are_kept_apart() {
        let s = Shared::new();
        let mine = World::at(9, 15, 1, 0);
        let theirs = World::at(21, 40, 2, 3);
        s.set_local_world(Some(mine));
        assert!(s.world().is_none());
        s.set_world(Some(theirs));
        assert_eq!(s.local_world(), Some(mine));
        assert_eq!(s.world(), Some(theirs));
        s.set_world(None);
        assert!(s.world().is_none());
    }

    #[test]
    fn a_neighbourhood_is_dropped_when_the_host_goes_quiet() {
        let s = Shared::new();
        assert!(s.remotes().is_none());
        s.set_remotes(vec![Seen::ped(1, [0.0; 3], 0.0)]);
        assert_eq!(s.remotes().unwrap().len(), 1);
        s.set_local_remotes(Some(vec![Seen::vehicle(2, [1.0; 3], 0.5)]));
        assert_eq!(s.local_remotes().unwrap()[0].m, 2);
        s.clear_remotes();
        assert!(s.remotes().is_none());
    }

    #[test]
    fn the_local_state_is_the_last_one_written() {
        let s = Shared::new();
        assert!(s.local().is_none());
        s.set_local(Some(Local {
            p: [1.0, 2.0, 3.0],
            h: 1.0,
            hp: 200,
            alive: true,
            at: Instant::now(),
            vehicle: None,
        }));
        assert_eq!(s.local().unwrap().p, [1.0, 2.0, 3.0]);
        s.set_local(None);
        assert!(s.local().is_none());
    }
}
