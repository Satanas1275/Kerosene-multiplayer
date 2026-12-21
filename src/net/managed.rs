//! Optional node-managed lobbies. Never accept authority from relay contents.
use super::*;
use crate::share::{Admin, Controls, valid_title};

#[derive(Default)]
pub(super) struct Routing {
    owner: String,
    star: bool,
    local_host: bool,
}

impl Routing {
    pub fn update(
        &mut self,
        shared: &Shared,
        lobby: &str,
        members: &[Member],
        msg: &Message,
    ) -> Option<&'static str> {
        if msg.text("lobby_id") != lobby {
            return None;
        }
        let owner = msg.text("owner_uid");
        let mode = msg.text("mode");
        let public = msg.payload["public"].as_bool()?;
        let local = members.iter().find(|p| p.local)?;
        if owner.is_empty()
            || !members.iter().any(|p| p.uid == owner)
            || !matches!(mode.as_str(), "p2p" | "host")
            || (mode == HOST && msg.text("host_uid") != owner)
        {
            return None;
        }
        let changed = self.owner != owner;
        self.owner = owner;
        self.star = mode == HOST;
        self.local_host = local.uid == self.owner;
        let role = if self.local_host { HOST } else { "client" };
        if changed {
            shared.set_world(None);
            shared.clear_remotes();
            shared.clear_peers();
        }
        let title = msg.text("name");
        shared.update(|s| {
            let was_public = !s.room.is_empty();
            s.room = if public { lobby.into() } else { String::new() };
            if public {
                s.code.clear();
            } else if self.local_host {
                s.code = msg.text("code");
            } else if was_public {
                s.code.clear();
            }
            s.role = role.into();
            s.controls = Some(Controls {
                owner: self.local_host,
                host_mode: self.star,
                title,
            });
            s.note = if changed && self.local_host {
                "Multi: you are the host".into()
            } else if public {
                "Multi: public lobby".into()
            } else {
                "Multi: private lobby".into()
            };
        });
        Some(role)
    }

    pub fn request(&self, lobby: &str, members: &[Member], action: Admin) -> Option<String> {
        if !self.local_host {
            return None;
        }
        let mut payload = json!({"lobby_id":lobby});
        let op = match action {
            Admin::Rename(title) if valid_title(&title) => {
                payload["name"] = json!(title.trim());
                "update_lobby"
            }
            Admin::Public(public) => {
                payload["public"] = json!(public);
                "update_lobby"
            }
            Admin::Kick(ref uid) | Admin::Ban(ref uid)
                if self.star
                    && !uid.is_empty()
                    && members.iter().any(|m| !m.local && m.uid == *uid) =>
            {
                payload["player_uid"] = json!(uid);
                if matches!(action, Admin::Kick(_)) {
                    "kick_player"
                } else {
                    "ban_player"
                }
            }
            _ => return None,
        };
        Some(proto::envelope(op, payload))
    }

    // Clients can reach only the host. The host rebroadcasts one copy with
    // the node-authenticated sender. Never forward a wrapper twice.
    pub fn route(
        &self,
        msg: &mut Message,
        members: &[Member],
        lobby: &str,
    ) -> Option<Option<String>> {
        if self.owner.is_empty() {
            return Some(None);
        }
        let mut from = msg.text("from");
        let direct_owner = from == self.owner;
        let data = msg.payload.get_mut("data")?;
        if data["t"] == "multi_forward" {
            if !self.star || self.local_host || !direct_owner {
                return None;
            }
            from = data["uid"].as_str()?.to_owned();
            if from == self.owner {
                return None;
            }
            *data = data.get_mut("packet")?.take();
        } else if self.star && !self.local_host && !direct_owner {
            return None;
        }
        let sender = members.iter().find(|p| !p.local && p.uid == from)?;
        let host = from == self.owner;
        match data["t"].as_str()? {
            "s" => {
                data["n"] = json!(sender.name);
                data["r"] = json!(if host { HOST } else { "client" });
                if !host {
                    data.as_object_mut()?.remove("w");
                }
            }
            "e" if host => data["r"] = json!(HOST),
            "f" | "chat" | "opus16" => (),
            _ => return None,
        }
        let forward = if self.star && self.local_host && members.len() > 2 {
            Some(proto::envelope(
                "relay",
                json!({
                    "lobby_id": lobby, "data": {"t":"multi_forward","uid":from,"packet":data}
                }),
            ))
        } else {
            None
        };
        msg.payload["from"] = Value::String(from);
        Some(forward)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn roster(local: &str) -> Vec<Member> {
        ["host", "one", "two"]
            .into_iter()
            .map(|id| Member {
                uid: id.into(),
                name: id.into(),
                local: id == local,
            })
            .collect()
    }
    fn packet(from: &str, data: Value) -> Message {
        Message::parse(&proto::envelope(
            "data_relay",
            json!({"from":from,"data":data}),
        ))
        .unwrap()
    }
    #[test]
    fn only_the_owner_can_forward_and_clients_cannot_supply_world_state() {
        let host = Routing {
            owner: "host".into(),
            star: true,
            local_host: true,
        };
        let client = Routing {
            owner: "host".into(),
            star: true,
            local_host: false,
        };
        let mut input = packet("one", json!({"t":"s","n":"spoof","r":"host","w":{"wl":5}}));
        let out = host
            .route(&mut input, &roster("host"), "l")
            .unwrap()
            .unwrap();
        assert_eq!(input.payload["data"]["r"], "client");
        assert!(input.payload["data"]["w"].is_null());
        let data = Message::parse(&out).unwrap().payload["data"].clone();
        let mut forwarded = packet("host", data.clone());
        assert!(
            client
                .route(&mut forwarded, &roster("two"), "l")
                .unwrap()
                .is_none()
        );
        assert_eq!(forwarded.text("from"), "one");
        assert_eq!(forwarded.payload["data"]["n"], "one");
        assert!(
            client
                .route(&mut packet("host", data.clone()), &roster("one"), "l")
                .is_none()
        );
        assert!(
            host.route(&mut packet("two", data), &roster("host"), "l")
                .is_none()
        );
        assert!(
            host.route(&mut packet("one", json!({"t":"e"})), &roster("host"), "l")
                .is_none()
        );
    }
    #[test]
    fn management_requires_ownership_and_moderation_requires_star_mode() {
        let mut r = Routing::default();
        let players = roster("host");
        assert!(r.request("l", &players, Admin::Public(true)).is_none());
        r.local_host = true;
        assert!(r.request("l", &players, Admin::Public(true)).is_some());
        assert!(
            r.request("l", &players, Admin::Kick("one".into()))
                .is_none()
        );
        r.star = true;
        assert!(
            r.request("l", &players, Admin::Ban("host".into()))
                .is_none()
        );
        assert!(
            r.request("l", &players, Admin::Kick("gone".into()))
                .is_none()
        );
        assert!(
            r.request("l", &players, Admin::Rename("z".repeat(49)))
                .is_none()
        );
        assert!(
            r.request("l", &players, Admin::Rename("é".repeat(48)))
                .is_some()
        );
        assert!(
            r.request("l", &players, Admin::Rename("a\u{202e}b".into()))
                .is_none()
        );
    }

    #[test]
    fn direct_routes_survive_legacy_and_p2p() {
        let mut msg = packet("two", json!({"t":"s","n":"old"}));
        assert_eq!(Routing::default().route(&mut msg, &[], "l"), Some(None));
        assert_eq!(msg.payload["data"]["n"], "old");
        let p2p = Routing {
            owner: "host".into(),
            star: false,
            local_host: false,
        };
        assert_eq!(p2p.route(&mut msg, &roster("one"), "l"), Some(None));
    }
}

#[cfg(test)]
mod loopback {
    use super::*;
    use crate::share::Local;
    use std::thread;

    fn wait(check: impl Fn() -> bool) {
        let start = Instant::now();
        while !check() {
            assert!(
                start.elapsed() < Duration::from_secs(4),
                "node event timed out"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn local_node() -> Node {
        let port: u16 = std::env::var("MULTI_TEST_PORT").unwrap().parse().unwrap();
        Node {
            id: "local".into(),
            url: format!("ws://127.0.0.1:{port}"),
            ..Default::default()
        }
    }

    fn rejected(target: Target) {
        let log: Log = Arc::new(|_| {});
        let shared = Shared::new();
        let result = attach(
            &shared,
            &Config::default(),
            &log,
            &local_node(),
            &target,
            shared.epoch(),
            None,
        );
        assert!(matches!(result,Err(e) if e.starts_with("lobby_not_found:")));
    }

    fn connect(name: &str, target: Target) -> Arc<Shared> {
        let node = local_node();
        let cfg = Config {
            name: name.into(),
            chat: true,
            ..Default::default()
        };
        let log: Log = Arc::new(|line| eprintln!("{line}"));
        let shared = Arc::new(Shared::new());
        shared.set_local(Some(Local {
            p: [1., 2., 3.],
            h: 0.,
            hp: 100,
            alive: true,
            at: Instant::now(),
            look: None,
            vehicle: None,
            gun: Default::default(),
        }));
        let mut joined = attach(&shared, &cfg, &log, &node, &target, shared.epoch(), None).unwrap();
        let g = shared.clone();
        let epoch = g.epoch();
        thread::spawn(move || {
            let live = Live::new(Default::default(), Default::default(), cfg.clone());
            let result = relay(&g, &cfg, &live, &log, &mut joined, live.version(), epoch);
            g.update(|s| {
                s.connected = false;
                s.error = result.err().unwrap_or_default();
            });
        });
        wait(|| shared.status().connected);
        shared
    }

    #[test]
    #[ignore = "requires a local node named local on MULTI_TEST_PORT"]
    fn administer_without_changing_lobby_or_socket() {
        let host = connect(
            "Owner",
            Target::Create {
                public: true,
                title: "Demo".into(),
                legacy: false,
            },
        );
        wait(|| host.status().controls.is_some());
        let original = host.status();
        let start = original.since.unwrap();
        let guest = connect(
            "Guest",
            Target::JoinRoom {
                id: original.room.clone(),
                node: "local".into(),
            },
        );
        let guest_since = guest.status().since;
        wait(|| host.status().players.len() == 2);
        host.manage(start, Admin::Rename("Soirée".into()));
        wait(|| guest.status().controls.is_some_and(|c| c.title == "Soirée"));
        host.manage(start, Admin::Public(false));
        wait(|| host.status().code.len() == 6 && guest.status().room.is_empty());
        assert!(guest.status().code.is_empty());
        rejected(Target::JoinRoom {
            id: original.room.clone(),
            node: "local".into(),
        });
        let invitation = Target::JoinCode(host.status().code);
        let third = connect("Third", invitation.clone());
        wait(|| host.status().players.len() == 3);
        host.manage(start, Admin::Public(true));
        wait(|| {
            [&host, &guest, &third].iter().all(|p| {
                let s = p.status();
                s.players.len() == 3 && s.room == original.room && s.code.is_empty()
            })
        });
        rejected(invitation);
        assert_eq!(host.status().since, Some(start));
        assert_eq!(guest.status().since, guest_since);
        let id = |name: &str| {
            host.status()
                .players
                .into_iter()
                .find(|p| p.name == name)
                .unwrap()
                .uid
        };
        host.manage(start, Admin::Kick(id("Guest")));
        wait(|| guest.status().error.contains("kicked") && host.status().players.len() == 2);
        host.manage(start, Admin::Ban(id("Third")));
        wait(|| third.status().error.contains("banned") && host.status().players.len() == 1);
        assert!(host.status().connected);
        host.bump_epoch();
    }

    #[test]
    #[ignore = "requires a local node named local on MULTI_TEST_PORT"]
    fn legacy_lobby_accepts_new_clients_without_managed_routing() {
        let host = connect(
            "Legacy",
            Target::Create {
                public: true,
                title: String::new(),
                // Against a pre-controls node, request normal hosting to test fallback.
                legacy: std::env::var_os("MULTI_TEST_OLD_NODE").is_none(),
            },
        );
        let client = connect(
            "Guest",
            Target::JoinRoom {
                id: host.status().room,
                node: "local".into(),
            },
        );
        wait(|| host.peers().len() == 1 && client.peers().len() == 1);
        assert!(host.status().controls.is_none() && client.status().controls.is_none());
        host.bump_epoch();
        client.bump_epoch();
    }

    #[test]
    #[ignore = "requires a local node named local on MULTI_TEST_PORT"]
    fn three_players_and_host_migration() {
        let host = connect(
            "Owner",
            Target::Create {
                public: true,
                title: "Demo".into(),
                legacy: false,
            },
        );
        wait(|| {
            host.status()
                .controls
                .is_some_and(|c| c.owner && c.host_mode && c.title == "Demo")
        });
        let target = Target::JoinRoom {
            id: host.status().room,
            node: "local".into(),
        };
        let a = connect("Alice", target.clone());
        let b = connect("Bob", target);
        wait(|| [&host, &a, &b].iter().all(|p| p.peers().len() == 2));
        let alice = a
            .status()
            .players
            .into_iter()
            .find(|p| p.local)
            .unwrap()
            .uid;
        a.fire(Shot::new(42, [0.; 3], [1.; 3], 10));
        wait(|| {
            b.take_shots()
                .iter()
                .any(|(uid, s)| *uid == alice && s.w == 42)
        });
        assert!(a.take_shots().is_empty());
        host.set_local_world(Some(proto::World::at(14, 32, 1, 0)));
        wait(|| {
            a.world().is_some_and(|w| w.tm == [14, 32])
                && b.world().is_some_and(|w| w.tm == [14, 32])
        });
        a.chat.send("hello Bob").unwrap();
        wait(|| b.chat.lines(true).iter().any(|s| s.contains("hello Bob")));
        host.bump_epoch();
        wait(|| {
            [&a, &b]
                .iter()
                .all(|p| p.status().players.len() == 2 && p.peers().len() == 1)
        });
        assert_ne!(a.status().role, b.status().role);
        a.bump_epoch();
        b.bump_epoch();
    }
}
