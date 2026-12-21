//! What the two halves of the mod share: the local player's state (written by
//! the script fiber, read by the net thread) and the other players' (the other
//! way round), plus what the HUD shows.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::entities::Seen;
use crate::proto::{Gun, Ride, Shot, World};

/// How long the host's neighbourhood stays usable without a new packet.
const REMOTES_ALIVE: Duration = Duration::from_secs(2);

/// How many rounds may wait in either direction.  A burst is a dozen; past
/// this the oldest is dropped rather than the queue growing without end.
const MAX_SHOTS: usize = 96;

/// The local player, as the fiber last saw it.
#[derive(Debug, Clone, Copy)]
pub struct Local {
    pub p: [f32; 3],
    pub h: f32,
    pub hp: i32,
    pub alive: bool,
    pub at: Instant,
    pub look: Option<crate::appearance::Appearance>,
    /// The car this player is sitting in, when it is in one.
    pub vehicle: Option<Ride>,
    /// The gun in this player's hands, and whether it is firing.
    pub gun: Gun,
}

impl Local {
    /// A join can race an in-flight game tick from a previous lobby.
    pub(crate) fn look_since(&self, joined: Instant) -> Option<crate::appearance::Appearance> {
        self.look.filter(|_| self.at >= joined)
    }
}

/// Another player, as their packets describe them.
#[derive(Debug, Clone)]
pub struct Peer {
    pub is_host: bool,
    pub name: String,
    pub p: [f32; 3],
    pub h: f32,
    pub hp: i32,
    pub alive: bool,
    pub seen: Instant,
    pub look: Option<crate::appearance::Appearance>,
    /// The car this peer is sitting in, when the packet said it was in one.
    pub vehicle: Option<Ride>,
    /// The gun this peer has in hand, as their own game read it.
    pub gun: Gun,
}

/// One node roster entry. Names are not unique.
#[derive(Debug, Clone)]
pub struct Member {
    pub uid: String,
    pub name: String,
    pub local: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Controls {
    pub chat_v1: bool,
    pub voice_v1: bool,
    pub moderation: bool,
    pub bans: std::sync::Arc<BanList>,
    pub owner: bool,
    pub host_mode: bool,
    pub title: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct BanList {
    pub players: Vec<(String, String)>,
    pub chat: Vec<(String, String)>,
    pub voice: Vec<(String, String)>,
}

pub fn valid_title(name: &str) -> bool {
    name.chars().count() <= 48 && !name.chars().any(|c| c.is_control() ||
        matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeAction {
    Restart,
    Stop,
}

impl NodeAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Restart => "restarting",
            Self::Stop => "stopping",
        }
    }
}

impl Status {
    pub fn countdown(&self) -> Option<(NodeAction, u8)> {
        let (action, left, received) = self.node_notice?;
        (self.connected && received.elapsed() < Duration::from_secs(3)).then_some((action, left))
    }

    pub fn node_warning(&self) -> Option<String> {
        let (action, seconds) = self.countdown()?;
        Some(format!("Node {} in {seconds}s", action.label()))
    }


    pub fn lobby_size(&self, remote: impl FnOnce() -> usize) -> usize {
        if !self.connected {
            0
        } else if self.players.is_empty() {
            remote() + 1
        } else {
            self.players.len()
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Status {
    /// Local script-fiber measurements for the solo bot, never relayed.
    pub solo_check: Option<(Instant, String)>,
    /// The Multiplayer tab's switch: off means nothing is sent.
    pub enabled: bool,
    pub connected: bool,
    pub node: String,
    /// The node's id, which a public lobby is rejoined by.
    pub node_id: String,
    pub node_notice: Option<(NodeAction, u8, Instant)>,
    pub code: String,
    /// A public lobby's id (`public::…`); empty for a private one.
    pub room: String,
    pub lobby: String,
    /// The name this player is in the lobby under.
    pub name: String,
    pub players: Vec<Member>,
    pub controls: Option<Controls>,
    pub ping_ms: u32,
    /// `"host"` on the player whose lobby it is, `"client"` on the others.
    pub role: String,
    pub error: String,
    pub since: Option<Instant>,
    /// Last line worth logging, so the fiber logs a change once.
    pub note: String,
}

/// A public lobby the service lists, as the Addons page shows it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Room {
    pub mode: String,
    pub title: String,
    pub id: String,
    pub node: String,
    pub class: String,
    pub status: String,
    pub players: u32,
    pub max: u32,
    pub full: bool,
    pub region: String,
}

/// What the Addons page asks the net thread to do.  The thread owns the
/// socket; the fiber only ever queues these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Switch the mod on or off (`enabled` in the file too).
    Enabled(bool),
    /// Play under another name: the session drops and rejoins its lobby.
    Name(String),
    /// Leave whatever we are in and create a lobby of our own.
    Create { public: bool, title: String, legacy: bool },
    /// Leave whatever we are in and join a private lobby by its code.
    JoinCode(String),
    /// Leave whatever we are in and join a listed lobby by its id.
    JoinRoom { id: String, node: String },
    /// Leave, and stay out until told otherwise.
    Leave,
    /// Fetch the public lobby list again.
    Refresh,
}

/// Requests that stay on the current socket. Never bump the session epoch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Admin {
    Rename(String),
    Public(bool),
    Kick(String),
    Ban(String),
    Unban(String),
    BanVoice(String),
    UnbanVoice(String),
    BanChat(String),
    UnbanChat(String),
}

pub struct Shared {
    admin: Mutex<Vec<(Instant, Admin)>>,
    pub chat: crate::chat::Chat,
    pub voice: crate::voice::Voice,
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
    /// Queued menu actions, taken by the net thread.
    commands: Mutex<Vec<Command>>,
    /// Bumped when the session must drop and dial again (a rename, a new
    /// lobby); the relay loop compares it with the one it started with.
    epoch: AtomicU64,
    /// The public lobby list the net thread last fetched.
    rooms: Mutex<Rooms>,
    /// Until when the page wants the list kept fresh.
    ask: Mutex<Option<Instant>>,
    /// Rounds this game fired, waiting for the net thread to send them.
    fired: Mutex<Vec<Shot>>,
    /// Rounds the other players fired, waiting for the fiber to fire them here.
    shots: Mutex<Vec<(String, Shot)>>,
}

/// The public lobby list, and what went wrong fetching it.
#[derive(Debug, Clone, Default)]
pub struct Rooms {
    pub list: Vec<Room>,
    pub error: String,
    pub at: Option<Instant>,
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}

impl Shared {
    pub fn new() -> Shared {
        Shared {
            admin: Mutex::new(Vec::new()),
            chat: Default::default(),
            voice: Default::default(),
            local: Mutex::new(None),
            local_world: Mutex::new(None),
            world: Mutex::new(None),
            local_remotes: Mutex::new(None),
            remotes: Mutex::new(None),
            peers: Mutex::new(HashMap::new()),
            status: Mutex::new(Status::default()),
            commands: Mutex::new(Vec::new()),
            epoch: AtomicU64::new(0),
            rooms: Mutex::new(Rooms::default()),
            ask: Mutex::new(None),
            fired: Mutex::new(Vec::new()),
            shots: Mutex::new(Vec::new()),
        }
    }

    pub fn manage(&self, since: Instant, action: Admin) -> bool {
        if let Ok(mut q) = self.admin.lock() && q.len() < 16 {
            q.push((since, action));
            return true;
        }
        false
    }

    pub(crate) fn take_admin(&self) -> Vec<(Instant, Admin)> {
        self.admin.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default()
    }

    /// Queues one menu action for the net thread.
    ///
    /// Anything but a refresh also drops the session in progress: the thread
    /// that owns the socket only looks at the queue between two sessions, so
    /// without this a player inside a lobby could not leave it, create another
    /// one or join one -- the action would sit there until the socket died.
    pub fn ask(&self, command: Command) {
        let refresh = command == Command::Refresh;
        let queued = if let Ok(mut queue) = self.commands.lock() {
            // One refresh is enough, however many times the page asks.
            if refresh && queue.iter().any(|c| *c == Command::Refresh) {
                return;
            }
            queue.push(command);
            true
        } else {
            false
        };
        if queued && !refresh {
            self.bump_epoch();
        }
    }

    /// Everything the page asked since the last call, oldest first.
    pub fn take_commands(&self) -> Vec<Command> {
        self.commands.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default()
    }

    /// Makes the running session drop and dial again.
    pub fn bump_epoch(&self) {
        self.epoch.fetch_add(1, Ordering::Relaxed);
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Relaxed)
    }

    /// The list is wanted for the next few seconds: the page is open on it.
    pub fn ask_lobbies(&self) {
        if let Ok(mut until) = self.ask.lock() {
            *until = Some(Instant::now() + Duration::from_secs(10));
        }
    }

    pub fn lobbies_asked(&self) -> bool {
        self.ask.lock().ok().and_then(|u| *u).is_some_and(|until| Instant::now() < until)
    }

    pub fn set_rooms(&self, list: Vec<Room>, error: String) {
        if let Ok(mut rooms) = self.rooms.lock() {
            rooms.list = list;
            rooms.error = error;
            rooms.at = Some(Instant::now());
        }
    }

    pub fn rooms(&self) -> Rooms {
        self.rooms.lock().map(|r| r.clone()).unwrap_or_default()
    }

    /// One round this game fired, for the net thread.  A burst can produce
    /// more than a state packet could carry, so they are queued rather than
    /// squeezed into one: the queue is bounded, and the oldest goes first.
    pub fn fire(&self, shot: Shot) {
        if let Ok(mut queue) = self.fired.lock() {
            if queue.len() >= MAX_SHOTS {
                queue.remove(0);
            }
            queue.push(shot);
        }
    }

    /// The rounds fired since the last call, oldest first.
    pub fn take_fired(&self) -> Vec<Shot> {
        self.fired.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default()
    }

    /// One round another player fired, for the fiber.
    pub fn push_shot(&self, from: &str, shot: Shot) {
        if let Ok(mut queue) = self.shots.lock() {
            if queue.len() >= MAX_SHOTS {
                queue.remove(0);
            }
            queue.push((from.to_string(), shot));
        }
    }

    /// The rounds the other players fired since the last call, oldest first.
    pub fn take_shots(&self) -> Vec<(String, Shot)> {
        self.shots.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default()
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

    /// The same list with the instant its packet arrived, so a caller can tell
    /// a new packet from the one it already applied.
    pub fn remotes_stamped(&self) -> Option<(Vec<Seen>, Instant)> {
        self.street_after(None)
    }

    /// Avoid copying the last packet on every render frame. Check under
    /// the same lock as the clone so that a new arrival cannot be lost.
    fn street_after(&self, applied: Option<Instant>) -> Option<(Vec<Seen>, Instant)> {
        let slot = self.remotes.lock().ok()?;
        let (list, at) = slot.as_ref()?;
        if applied == Some(*at) || at.elapsed() > REMOTES_ALIVE {
            return None;
        }
        Some((list.clone(), *at))
    }

    pub fn is_client(&self) -> bool {
        self.status.lock().is_ok_and(|s| s.connected && s.role == "client")
    }

    /// Session identity for local replication, including a host with no guests.
    /// The previous timestamp can still be present during retry or after leaving.
    pub fn connected_since(&self) -> Option<Instant> {
        let status = self.status.lock().ok()?;
        if status.connected { status.since } else { None }
    }

    pub fn suppress_population(&self, entities: bool, local_population: bool) -> bool {
        entities && !local_population && self.is_client()
    }

    /// Only joined clients draw fresh street snapshots.
    pub fn client_street(&self) -> Option<(Vec<Seen>, Instant)> {
        self.client_street_after(None)
    }

    pub fn client_street_after(&self, applied: Option<Instant>) -> Option<(Vec<Seen>, Instant)> {
        if !self.is_client() {
            return None;
        }
        self.street_after(applied)
    }

    pub fn clear_remotes(&self) {
        if let Ok(mut slot) = self.remotes.lock() {
            *slot = None;
        }
    }

    pub fn upsert_peer(&self, uid: &str, mut peer: Peer) {
        if let Ok(mut peers) = self.peers.lock() {
            if peer.look.is_none() {
                peer.look = peers.get(uid).and_then(|old| old.look);
            }
            peers.insert(uid.to_string(), peer);
        }
    }

    pub fn voice_source(&self, uid: &str) -> Option<(String, Option<f32>)> {
        let (name, pos, age) = {
            let peers = self.peers.lock().ok()?;
            let peer = peers.get(uid)?;
            (peer.name.clone(), peer.p, peer.seen.elapsed())
        };
        if age >= Duration::from_secs(5) { return None; }
        let distance = self.local().filter(|l| age < Duration::from_secs(2)
            && l.at.elapsed() < Duration::from_secs(2)).map(|l| {
            let [x,y,z] = l.p;
            ((x-pos[0]).powi(2) + (y-pos[1]).powi(2) + (z-pos[2]).powi(2)).sqrt()
        });
        Some((name, distance))
    }

    pub fn peer_name(&self, uid: &str) -> Option<String> {
        let peers = self.peers.lock().ok()?;
        let peer = peers.get(uid)?;
        (peer.seen.elapsed() < Duration::from_secs(5)).then(|| peer.name.clone())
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

    pub fn remote_labels(&self, status: &Status) -> Vec<(String, String)> {
        if !status.connected { return Vec::new(); }
        let mut labels: Vec<_> = if status.players.is_empty() {
            self.peers().into_iter().map(|(id, p)| (id, p.name)).collect()
        } else {
            status.players.iter().filter(|p| !p.local)
                .map(|p| (p.uid.clone(), p.name.clone())).collect()
        };
        labels.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
        labels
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
            is_host: false,
            name: name.into(),
            p: [0.0; 3],
            h: 0.0,
            hp: 100,
            alive: true,
            seen: Instant::now(),
            look: None,
            vehicle: None,
            gun: Gun::default(),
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
    fn client_population_stays_off_before_during_and_after_street_packets() {
        let s = Shared::new();
        s.update(|status| status.role = "client".into());
        assert!(!s.suppress_population(true, false));
        s.update(|status| status.connected = true);
        assert!(s.suppress_population(true, false));
        s.set_remotes(vec![]);
        assert!(s.suppress_population(true, false));
        s.clear_remotes();
        assert!(s.suppress_population(true, false));
        assert!(!s.suppress_population(false, false));
        assert!(!s.suppress_population(true, true));
        s.update(|status| status.role = "host".into());
        assert!(!s.suppress_population(true, false));
    }

    #[test]
    fn only_a_connected_client_draws_live_snapshots() {
        let s = Shared::new();
        s.update(|status| status.role = "client".into());
        s.set_remotes(vec![]);
        assert!(s.client_street().is_none());
        s.update(|status| status.connected = true);
        assert!(s.client_street().unwrap().0.is_empty());
        s.update(|status| status.role = "host".into());
        assert!(s.client_street().is_none());
        s.update(|status| status.role = "client".into());
        s.remotes.lock().unwrap().as_mut().unwrap().1 -= super::REMOTES_ALIVE;
        assert!(s.client_street().is_none());
        s.set_remotes(vec![]);
        s.clear_remotes();
        assert!(s.client_street().is_none());
    }

    #[test]
    fn street_snapshot_is_copied_once_but_empty_updates_still_count() {
        let s = Shared::new();
        s.update(|status| { status.connected = true; status.role = "client".into(); });
        s.set_remotes(vec![crate::entities::Seen::ped(1, [0.; 3], 0.)]);
        let (_, stamp) = s.client_street_after(None).unwrap();
        assert!(s.client_street_after(Some(stamp)).is_none());
        s.set_remotes(vec![]);
        s.remotes.lock().unwrap().as_mut().unwrap().1 = stamp + std::time::Duration::from_millis(1);
        assert!(s.client_street_after(Some(stamp)).unwrap().0.is_empty());
        s.update(|status| status.connected = false);
        assert!(s.client_street_after(None).is_none());
    }

    #[test]
    fn menu_actions_are_queued_once_and_taken_once() {
        let s = Shared::new();
        assert!(s.take_commands().is_empty());
        s.ask(Command::Refresh);
        s.ask(Command::Refresh);
        s.ask(Command::Create { public: true, title: String::new(), legacy: false });
        s.ask(Command::JoinCode("ABC234".into()));
        assert_eq!(
            s.take_commands(),
            vec![Command::Refresh, Command::Create { public: true, title: String::new(), legacy: false }, Command::JoinCode("ABC234".into())]
        );
        assert!(s.take_commands().is_empty());
    }

    #[test]
    fn a_menu_action_drops_the_session_it_was_asked_in() {
        let s = Shared::new();
        let before = s.epoch();
        // A refresh is not a reason to leave the lobby we are in.
        s.ask(Command::Refresh);
        assert_eq!(s.epoch(), before);
        // Leaving, creating or joining one is: the socket is dropped for it.
        for command in [Command::Leave, Command::Create { public: true, title: String::new(), legacy: false }, Command::JoinCode("ABC234".into())] {
            let epoch = s.epoch();
            s.ask(command);
            assert_ne!(s.epoch(), epoch);
        }
    }

    #[test]
    fn an_epoch_change_is_what_drops_a_session() {
        let s = Shared::new();
        let before = s.epoch();
        s.bump_epoch();
        assert_ne!(s.epoch(), before);
    }

    #[test]
    fn the_menu_asks_for_the_list_and_gets_it() {
        let s = Shared::new();
        assert!(!s.lobbies_asked());
        s.ask_lobbies();
        assert!(s.lobbies_asked());
        s.set_rooms(
            vec![Room { id: "public::1".into(), players: 2, ..Room::default() }],
            String::new(),
        );
        let rooms = s.rooms();
        assert_eq!(rooms.list.len(), 1);
        assert_eq!(rooms.list[0].players, 2);
        assert!(rooms.error.is_empty());
        assert!(rooms.at.is_some());
    }

    #[test]
    fn appearance_follows_the_live_session_not_the_switch_or_player_count() {
        let shared = Shared::new();
        let first = Instant::now();
        let second = first + Duration::from_millis(1);
        shared.update(|s| s.enabled = true);
        assert_eq!(shared.connected_since(), None);
        shared.update(|s| {
            s.role = "host".into();
            s.connected = true;
            s.since = Some(first);
        });
        assert_eq!(shared.connected_since(), Some(first));
        shared.update(|s| s.connected = false);
        assert_eq!(shared.connected_since(), None);
        shared.update(|s| {
            s.role = "client".into();
            s.connected = true;
            s.since = Some(second);
        });
        assert_eq!(shared.connected_since(), Some(second));
        let mut local = Local {
            p: [0.0; 3], h: 0.0, hp: 100, alive: true, at: first,
            look: Some(crate::appearance::Appearance { model: 7, outfit: None }),
            vehicle: None, gun: Gun::default(),
        };
        assert_eq!(local.look_since(second), None);
        local.at = second;
        assert_eq!(local.look_since(second), local.look);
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
            look: None,
            vehicle: None,
            gun: Gun::default(),
        }));
        assert_eq!(s.local().unwrap().p, [1.0, 2.0, 3.0]);
        s.set_local(None);
        assert!(s.local().is_none());
    }

    #[test]
    fn shots_are_queued_once_and_taken_once() {
        let s = Shared::new();
        assert!(s.take_fired().is_empty());
        assert!(s.take_shots().is_empty());
        let a = Shot::new(1, [0.0; 3], [1.0; 3], 20);
        let b = Shot::new(2, [2.0; 3], [3.0; 3], 30);
        s.fire(a);
        s.fire(b);
        assert_eq!(s.take_fired(), vec![a, b]);
        assert!(s.take_fired().is_empty());
        s.push_shot("peer", a);
        let got = s.take_shots();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "peer");
        assert_eq!(got[0].1, a);
        assert!(s.take_shots().is_empty());
    }

    #[test]
    fn a_burst_is_bounded_in_both_directions() {
        let s = Shared::new();
        for i in 0..(MAX_SHOTS as i32 + 10) {
            s.fire(Shot::new(1, [0.0; 3], [0.0; 3], i));
            s.push_shot("p", Shot::new(1, [0.0; 3], [0.0; 3], i));
        }
        let fired = s.take_fired();
        assert_eq!(fired.len(), MAX_SHOTS);
        // The oldest went, the newest stayed.
        assert_eq!(fired.last().unwrap().dm, MAX_SHOTS as i32 + 9);
        assert_eq!(s.take_shots().len(), MAX_SHOTS);
    }
}
