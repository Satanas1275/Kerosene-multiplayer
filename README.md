# Kerosene Multi

Co-op for GTA VI on ViceHook: the players of a lobby see each other in free roam.
Built as `Multi.asi`, installed beside `ViceHook.dll`.

This repository is **the mod only**. Kerosene, the menu that loads ViceHook and
draws the Multiplayer page, is a separate project: nothing here needs its
sources, and nothing here is part of the emulator.

There is no host and no server of ours. Every client is the only authority on
its own ped; the [ROCKNITE](https://online-services.rocknite-studio.com/nodes.json)
nodes relay each player's packets to the other members of the lobby, which is
what makes it work behind NAT without anyone hosting anything.

## Playing

1. `./install.sh` builds and installs `Multi.asi` + `Multi/settings.ini` in the
   prefix's mods folder (`%LOCALAPPDATA%\victory\mods`).
2. The first player leaves `lobby_code=` empty: the mod creates a **private
   lobby** and shows its 6-character code (corner of the screen, and
   `ViceHook.log`).
3. The others set `lobby_code=ABC234` in `Multi/settings.ini` and start.

Prerequisites: ViceHook.dll already installed in that mods folder (it comes
with Kerosene), a Rust toolchain with the `x86_64-pc-windows-msvc` target, and
an MSVC SDK for `lld-link` — taken from `$KM_MSVC_SYSROOT`, or from the
emulator's `deps/msvc`, two directories up when this checkout sits in its
`apps/` (or beside it, standalone). The prefix is `$WINEPREFIX` or
`--prefix DIR`: for the emulator in `VIctory-xmem-kerosene/`, that is
`--prefix local/prefix`.

No account is needed. A player without one is placed in the node's `crack`
lobby — the protocol's anonymous class — and that is what the mod joins. The
node list already carries `gta-vi`, so the product id is the plain string.

`F8` shows and hides the status line: the node, the lobby code, the ping and
who is there.

## The Multiplayer page in Kerosene's menu

Kerosene's menu carries a **Multiplayer** page with the same information and
the two things you actually change while playing: a switch that takes the mod
off the network (and removes the other players' peds) and puts it back, and the
lobby code and your name. It lives in Kerosene's own sources, not here.

The two mods share no memory. The page edits `Multi/settings.ini`, which is
re-read here once a second (a change drops the session and redials with it),
and it shows `Multi/status.ini`, which the mod rewrites once a second. Because
the page is inside `Kerosene.asi`, it needs a Kerosene built from source.

## What it syncs

| | |
|---|---|
| Position, heading | 10 times a second (`sync_hz`), eased between packets |
| Health, alive/dead | each packet |
| Remote player | a ped of `ped_model` (the protagonist by default), invincible, no control |
| Not (yet) | vehicles, weapons, damage, animations, peds' tasks |

The local ped is read with `PLAYER_PED_ID` / `GET_ENTITY_COORDS` /
`GET_ENTITY_HEADING` / `GET_ENTITY_HEALTH`; remote ones are moved with
`SET_ENTITY_COORDS`. Model names become keys with the game's own hash
(MurmurHash3_x64_128, low 64 bits), checked in [`src/model.rs`](src/model.rs)
against the player key Kerosene verified in game. The model is requested and
waited for before the first spawn — a script that spawns a ped whose model is
not streamed in gets nothing — and the ped itself is created through the game's
own async create: ViceHook's `spawnPed` looks for the calling script program on
TLS slot 16, which this build does not use, so every call fails there (Kerosene
hit the same wall and wrote the sequence; [`src/game.rs`](src/game.rs)'s
`create` module is that sequence). ViceHook's `spawnPed` is still tried when
that path is unavailable, so a build where it works needs none of it.

## How it is laid out

| File | |
|---|---|
| [`src/netio.rs`](src/netio.rs) | URLs, `native-tls` streams (SChannel on Windows), one HTTP GET |
| [`src/ws.rs`](src/ws.rs) | WebSocket client that buffers partial frames: the mod polls, it never blocks |
| [`src/net.rs`](src/net.rs) | node list, `hello`, `create_lobby`/`join`, `relay`, ping, reconnect with backoff |
| [`src/proto.rs`](src/proto.rs) | the envelopes and our packet (`{"t":"s","n":…,"p":[…],"h":…,"hp":…,"a":…}`) |
| [`src/share.rs`](src/share.rs) | what the net thread and the script fiber exchange |
| [`src/live.rs`](src/live.rs) | the two files Kerosene's Multiplayer page shares with the mod |
| [`src/game.rs`](src/game.rs) | ViceHook's exports (resolved with `GetProcAddress`), the fiber, the puppets, the HUD |
| [`src/bin/multiprobe.rs`](src/bin/multiprobe.rs) | the network half without the game |

The network thread never calls a native and the script fiber never blocks: the
fiber writes the local ped into `Shared` once a frame and reads the peers back,
the thread does everything else.

## Testing it without the game

```sh
cargo test                        # protocol, framing, hashing, settings
cargo run --bin multiprobe -- --create --seconds 30
cargo run --bin multiprobe -- --join ABC234 --seconds 30
cargo run --bin multiprobe -- --join ABC234 --bot

./test-lobby.sh                   # a lobby of its own: it prints the code
./test-lobby.sh ABC234            # or joins the game's lobby as a bot
```

`test-lobby.sh` is the one-game test without a command to remember: it builds
`multiprobe` and leaves a lobby up for a day, printing the code to type in
Kerosene's Multiplayer page.  A `bot` ped then circles your player once you are
in, and the script prints every packet it receives.

`multiprobe` is the real network code with a fake ped turning in place; it
prints the lobby code, the ping and every peer packet it receives. Two of them
against the live nodes is the end-to-end test (create with one, join with the
code on the other, each prints the other's ped), and it runs both natively
(OpenSSL) and under Wine (SChannel), so the TLS path the game uses is the one
that was tested:

With the game running, `--bot` is the test that needs only one game. It joins
the lobby the game created, reads where the game's player is from the relay,
and walks the ped it stands in for in a slow circle around them, always facing
them — no invented position, nothing sent until a real player has spoken:

```sh
./install.sh --bot ABC234
```

which is the same as `cargo run --bin multiprobe -- --join ABC234 --bot` with a
day-long deadline. The node sees an ordinary player called `bot`, the mod spawns
it like any other, and the terminal shows every packet it receives — the first
place to look when no ped appears.

The same probe as the Windows binary the mod ships as:

```sh
target/x86_64-pc-windows-msvc/release/multiprobe.exe --create --seconds 30
```

## Limits

- A lobby is local to one node: everyone must be on the same node, which the
  node list handles by picking the quietest one. `node_id=` pins one.
- A private lobby's code is a secret of six characters, and only the creator
  needs to share it.
- The status line is drawn by ViceHook; while Kerosene's own menu is open both
  are drawn, which is harmless.
- A play run inside an isolated network namespace cannot reach the nodes; run
  it on the real network.
