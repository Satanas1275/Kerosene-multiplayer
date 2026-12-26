# Kerosene Multi

Co-op for America on ViceHook: the players of a lobby see each other in free roam.
Built as `Multi.asi`, installed beside `ViceHook.dll`.

This repository is **the mod only**. [Kerosene](https://kerosene.gg), the menu that loads ViceHook and
carries the mod's page, is a separate project: nothing here needs its sources,
and nothing here is part of the emulator.

There is no server of ours. The [ROCKNITE](https://online-services.rocknite-studio.com/nodes.json)
nodes handle connections behind NAT. In host mode, clients exchange traffic
through the host for movement and shots. Updated nodes distribute voice and
text directly to other lobby members. Only the host supplies world data.

The creator starts as **host**. Managed nodes elect a successor on departure. Its game also
owns the world the others copy — the clock, the sky and the wanted level — so the
police and the time of day are the same on every screen. Each client stays the
only authority on its own ped. The host supplies nearby street movement.
Each game keeps its own story progress.

## Installing the release ZIP

Close the game. Install Kerosene 0.10.0-alpha or newer with ViceHook.
Copy `Multi.asi` directly into `%LOCALAPPDATA%\victory\mods`. On a fresh
install also copy `Multi/settings.ini` into the corresponding subfolder.
When upgrading, keep your settings. Update everyone in the lobby to 1.5.0
for managed lobbies, moderation and dedicated chat channels. Use Kerosene 0.13.5 or later for movable widgets
and rebindable hotkeys. Continue at step 2 below.

## Playing

1. `./install.sh` builds and installs `Multi.asi` + `Multi/settings.ini` in the
   prefix's mods folder (`%LOCALAPPDATA%\victory\mods`).
2. In game, open Kerosene's menu, then **Addons > Kerosene Multi >
   Multiplayer**: that is the mod's page. The mod ships **off** (`enabled=0`),
   so nothing is dialed out until that switch is on.
3. Create a **private lobby** from that page: it shows its 6-character code
   in the Multiplayer menu. Or create a **public** one, which
   has no code and appears in everyone's lobby list.
4. The others join it from the same page — `Join with a code`, or `Public
   lobbies` for the listed ones.

The player who created the lobby is the **host** and says so on the status line;
the others are `client`s and copy its world. A lobby made by two players who both
left the code empty is two lobbies: the code is what puts everyone in the same
one.

Prerequisites: ViceHook.dll already installed in that mods folder (it comes
with Kerosene), a Rust toolchain with the `x86_64-pc-windows-msvc` target, and
`clang-cl` and an MSVC SDK for `lld-link` — taken from `$KM_MSVC_SYSROOT`, or from the
emulator's `deps/msvc`, two directories up when this checkout sits in its
`apps/` (or beside it, standalone). The prefix is `$WINEPREFIX` or
`--prefix DIR`: for the emulator in `VIctory-xmem-kerosene/`, that is
`--prefix local/prefix`.

No account is needed. A player without one is placed in the node's `crack`
lobby — the protocol's anonymous class — and that is what the mod joins. The
node list carries `america` (the product id this mod asks for; `gta-vi` was the
one it used before), so the id is the plain string.

The game itself has to reach the network. The VIctory launcher starts it in a
network namespace with no interface — nothing it loads can dial out — so a mod
that does fails on every address, IPv4 included. Set `VICTORY_NET=1` in the
emulator's `run.conf` (or run `VICTORY_NET=1 ./run.sh play` once).

## HUD widgets

With Kerosene 0.13.5 or later, open **Settings → HUD Widgets** to move,
resize, fade or hide each Multi widget. The editor uses sample data so you
can position everything before joining a lobby.

- **Lobby** shows connection, visibility, count, role and server. Ctrl+H toggles
  it for this session. The Multiplayer page's **Status line** switch
  remembers the setting. Both that switch and the widget must be enabled.
- **Players** appears while you hold the player list key (initially
  `players_key`, Alt by default), independently of the lobby bar.
- **Chat** includes recent lines, history and the message editor. Hiding
  it disables keyboard entry. The menu still accepts short messages.
- **Voice** shows the live microphone, current speaker or audio errors.
  Hiding this indicator does not mute the microphone.

Use **Settings → Hotkeys → Addon Hotkeys** to check or reassign all five
shortcuts, including any left unbound due to conflicts. Clean recording
mode hides widgets by default. Lobby changes use Kerosene notifications.
Older versions retain the ViceHook overlay and F8 shortcut.

## The menu (Addons > Kerosene Multi)

The mod is an **addon**: Kerosene's own menu carries it, under
**Addons > Kerosene Multi > Multiplayer**. The public lobby list is one row
further, on its own page. The **Chat** submenu holds text and voice settings.

| Entry | What it does |
|---|---|
| `On` | The switch. Off: nothing is sent, no ped is drawn. It is `enabled=` in the file, so it survives a restart. |
| `Status line` | Shows or hides the lobby status and remembers it. |
| `Name` | Your name, as the others see it. Changing it disconnects you from the lobby and dials **that same lobby** again under the new name — by its code if it is private, by its id if it is public. If the lobby no longer exists (host gone, last player left, admin deleted it), it does **not** make a new one: you stay offline until you pick a lobby. |
| `New lobby name` | Optional name for the next rooms you create, up to 48 characters. |
| `Legacy lobby` | Enable before creating a lobby for older Multi clients. This disables names and administration. |
| `Host controls` | Rename, change visibility or moderate players on supported nodes. |
| `Create a private lobby` | A lobby of your own with a 6-character code, shown in the Multiplayer menu. |
| `Create a public lobby` | A lobby of your own, listed for everyone: no code. |
| `Join with a code` | Type a private lobby's 6 characters. |
| `Public lobbies` | A page of its own: id, players, full or open, class. `Refresh` asks the nodes again, and the list keeps itself fresh while Kerosene's menu is open (the service publishes it with a 30 s ttl). Picking a row joins it on the node that hosts it. |
| `Leave` | Leave the lobby and stay out until you pick another. |
| `State`, `Players` | What the mod is doing, and who is in it, live. |

Kerosene keeps the keyboard while its menu is up, so the game does not walk,
drive or fire behind it; the mod itself never takes the keys any more.

### Node shutdown warnings

On a planned stop or restart, Multi displays the node countdown in the status
widget and Multiplayer menu. The first update triggers one notification.
Updates come from the node outside lobby chat, even if chat is disabled.
External tools can read `node_status` and `seconds_remaining` in `status.ini`.
A countdown does not guarantee that the same room survives a restart.

### Host controls

Multi requests host mode when the node confirms `lobby_controls`. Older
nodes still use the original protocol. In legacy rooms the creator ignores
remote world updates. Joining clients accept world updates from only one
member present when they joined. Legacy nodes cannot confirm that member's
role. Prefer a managed lobby for private sessions.

Managed rooms require compatible
clients. Joining an existing managed P2P room keeps direct relays and allows
only the owner to rename the room or change visibility.

**Make private** generates a new six-character code. Multi asks the node to send the new code only to the host. Existing players
stay connected and need the code from the host to rejoin after disconnecting.
Keep the menu off stream while sharing the code.
**Make public** invalidates it. Both actions keep the room and all current
connections. Public listings may take a little time to refresh.

In **Host controls**, select the action twice within five seconds. Check
the ID suffix when names match. Use **Next page** to see additional actions.
**Kick** removes a player. **Ban** blocks that ID from rejoining the room.
**Block chat** disables writing only. The player can still read, play and
use voice. **Mute mic** blocks voice transmission for the whole lobby,
while preserving the right to listen and type. **Restore mic**, **Restore chat**
and **Unban** work even after the player leaves.
All three lists belong to the lobby and follow the next host until the room closes.
Only actions supported by the current node are available.

For WSS connections the game keeps a random guest key per node endpoint
in `Multi/guest-keys/`. Never share this folder or include it in releases.
The key allows a node to recognize a guest after a reconnect or name change.
This is a local identity, not proof of an account. A fresh installation,
temporary client or lost key can yield a different identity.

## Giving it to someone else

The mod is **one file**: `Multi.asi` — the release build
(`target/x86_64-pc-windows-msvc/release/kerosene_multi.dll`), copied under that
name — plus `Multi/settings.ini` beside it. There is no separate `.dll` to hand
over: the `.dll` and the `.asi` are the same file, and ViceHook loads plugins by
extension.

What they need besides that:

- `ViceHook.dll` in the same `%LOCALAPPDATA%\victory\mods` (it comes with
  Kerosene, and the mod does nothing without it), with the game running through
  the VIctory launcher;
- a game that can dial out: `VICTORY_NET=1` in the emulator's `run.conf` (see
  above; the sandbox has no network interface otherwise);
- your 6-character code in `lobby_code=`.

Nothing to build on their side, and no account.

## Addon, not a patch

The mod used to patch a **Multiplayer** page into Kerosene's own sources
(`Kerosene/src/multi.cpp`). Kerosene 0.10 dropped that page and grew an addon
API, so the mod is a plain addon now: nothing of Kerosene is edited, and a
Kerosene update no longer takes the page away.

The two still share no memory. The page writes `Multi/settings.ini`, which is
re-read here once a second (a change drops the session and redials with it), and
it reads `Multi/status.ini`, which the mod rewrites once a second. Editing
either file by hand does the same thing.

## What it syncs

| | |
|---|---|
| Position, heading | 20 times a second (`sync_hz`), walked frame by frame between the last two packets |
| Health, alive/dead | each packet |
| Remote player | each player’s own character model, with `ped_model` as fallback |
| Appearance | clothing, accessories and hair on game build 1.0.2.1, sampled twice per second and sent on change and every two seconds |
| A player in a car | the driver moves one shared vehicle and passengers reference its ID |
| Clock, weather, wanted level | read in the host's game, in every packet, applied by the clients |
| Host / client | the current host owns the world. The status line shows your role |
| Pedestrians and vehicles near the host | its own nearby list, 24 nearest within `ent_radius`, `ent_hz` times a second, rebuilt as puppets |
| Their gait and their drivers | host positions and headings, optional ped locomotion (`peds_walk`) and visual drivers (`drivers`) |
| Player gunfire | crosshair impacts relayed separately. The receiving game tests the shot against local cover and applies damage |
| Not (yet) | full NPC behaviour, missions and story progress |

Both players need the updated Multi.asi for appearance sync. The adapter in
`native/metaped.cpp` uses Kerosene’s wardrobe routines (see `native/LICENSE-Kerosene`).
It copies up to 32 distinct wearable items per outfit. Story pieces without a
loadable key may retain the model’s default appearance. If the game build or
clothing routines are unsupported, only the player model is synchronized.
Changing an outfit does not write to the local player’s wardrobe or save.

The **host's game is the clock, the sky and the police for everybody**: it reads
`GET_CLOCK_HOURS` / `GET_CLOCK_MINUTES`, `GET_NEXT_WEATHER_TYPE_HASH_NAME` and
`GET_PLAYER_WANTED_LEVEL` and puts them in its packets; a client applies them with
`SET_CLOCK_TIME` (when the two drifted more than five game minutes apart),
`SET_WEATHER_TYPE` (when the weather changed) and
`CLEAR_PLAYER_WANTED_LEVEL` + `VI_RAISE_PLAYER_WANTED_LEVEL` (that one only
raises, hence the clear first). The game then sends its own patrols after every
player from the same wanted level, so a chase in one place is a chase on both
screens. The other side of that: a client's own crimes do not raise its stars —
the host's level is the one that counts.

## The host's street

The pedestrians and the vehicles are replicated the same way the clock is: the
host reads the list its own game keeps of what is around it
(`GET_PED_NEARBY_PEDS` / `GET_PED_NEARBY_VEHICLES` — those do not fill the buffer
they are given, they write a pointer to the game's managed array in its first
cell, the layout Kerosene read in game on 2026-12-02), keeps the 24 nearest
within `ent_radius`, and sends them `ent_hz` times a second. A client
`REQUEST_MODEL`s each model, creates a puppet through the game's own async
create — peds and vehicles both, the vehicle cells being Kerosene's — and
deletes it when the host has not had it for three packets.

The client interpolates each street actor between two host snapshots and
applies position, heading and velocity. Movement stops at the last confirmed
pose if packets stop. A correction above 12 m/s for a pedestrian or 60 m/s
for a car snaps to the new pose with zero velocity. Local physics can still
affect a copy between updates.

With `peds_walk=1`, pedestrians use the player pace tracker and stride
orders to animate walking, running and sprinting. The client keeps each
pedestrian on the host segment while preserving the animation task. With
`drivers=1`, a visual driver sits in each replicated car. Cars receive no
local driving orders.

A remote player's packet gives
a segment — where it was and where it is now, `sync_hz` apart — and the puppet
is placed *inside* that segment on every frame ([`src/glide.rs`](src/glide.rs)):
a peer walking the street is drawn walking at the game's own frame rate, not
moved a packet's worth of ground at a time, which is what read as a teleport
every few seconds. Tasking the ped to walk to the packet itself reads worse: the
task starts when that position is already stale, and a task that never finishes
is only corrected by a placement, which is the jump. A packet lost on the way
does not freeze the puppet either: it is carried a quarter of a segment past the
newest packet, and waits there for the next one.

The ped has a gait too. This build has **no animation task** (`TASK_PLAY_ANIM`
is not among GTA VI 1.0.2.1's natives, as Kerosene's `npc.cpp` found), so the
only walking the engine plays is the one a movement order asks for — and the
orders a given game accepts are not the same: the plain walk order gives a
double legs under VIctory and is refused under larp, whose doubles only walk
behind the follow order a hidden guide is given. `gait` names the way a double
is given legs, `0` (carried, it slides) to `16`, and its default `11` is the
automatic way: it gives the walk order and reads back what the engine reports
(the walk, run and sprint state, and the move blend), and where there is none
after 1.5 s of the peer walking it moves the double down the ladder — the hidden
guide and its follow order, the guide's ped group, the forced locomotion state
— until one shows a walk; the first way that does is kept, and it is judged
only while the double is within 60 m of its player, on its feet and on the
ground. A player who stops has their tasks cleared (`CLEAR_PED_TASKS`) so the
ped idles, and one who leaves the ground has the double placed where it is and
put back on its legs when it lands (`in_air`). `legs_test=1` makes two doubles
of the mod's own walk, run and sprint in front of you with no lobby, trying the
ways in turn and writing what the engine made of each to `Multi\legs-test.log`.

There are no ids on the wire and none are needed: an entity reference means
nothing in another game, and the pool hands a freed slot to whatever is created
next. So a snapshot entry is matched to the nearest puppet of the same model,
within `MATCH_RANGE` ([`src/entities.rs`](src/entities.rs)): a car that drives
keeps its puppet, one that has moved further than that between two packets is
simply a new one.

With `local_population=0` (default), a connected client blocks ambient road
population when ViceHook supports both disable and restore. It also sets six
density multipliers and the ambient vehicle range (when supported) to zero
each frame. Suppression lasts from joining as a client until disconnect or
role change, even before the first snapshot and during packet loss. A
selective sweep follows the client, protecting replicas, drivers and player
cars. Outside the host's streamed area the street may be empty. Set
`local_population=1` to keep local traffic alongside the host's.

## Shared cars

The driver sends the vehicle ID, model, position and heading. Each other game
creates one copy and moves it between updates. When you board another player's
car, your game sends a passenger reference to that same vehicle. The driver
sees you in their car. A passenger leaving the car only releases their seat.

If the passenger packet arrives before the driver or the car finishes loading,
the passenger waits for the matching vehicle. Two cars of the same model can
park together without sharing an ID. The exact passenger seat may differ
between games.

This is also why a stolen car used to look like a teleporting pedestrian: only
the ped crossed over, it was tasked to walk after a car doing 30 m/s it could
never catch, and the fallback put it back on the packet every couple of packets.
The host's own car is left out of the nearby list for the same reason: it is
already crossing over as a car, not as one more vehicle of the street.

For PvP, update both games. Remote player copies accept hits and use a
separate relationship group so the game can allow firing at a protagonist.
The client refreshes these settings and the reported health once a second.
The player's own game resolves incoming shots, checks the first obstruction
and caps damage by weapon group. A dead player's copy disappears until the
next live state. There is no rewind for latency, so moving targets can differ
between games.

Each game still simulates local physics and damage, and retains
the missions, the jobs and the story progress, which are the save's. A guest
script cannot carry the story machine from one game to another.

The local ped is read with `PLAYER_PED_ID` / `GET_ENTITY_COORDS` /
`GET_ENTITY_HEADING` / `GET_ENTITY_HEALTH`; remote ones are moved with
`SET_ENTITY_COORDS_NO_OFFSET` on the segment, with the velocity that segment
implies — every frame for a double with no legs (`gait=0`), for one that is off
the ground or has strayed from its path, and for the first frames of any way:
the engine's order moves it the rest of the time, or it would slide on its idle
clip. `SET_ENTITY_COORDS` places a ped's *centre*, so the puppets hovered their
own height above the ground, gravity pulling them down between two packets.
Model names become keys with the game's own hash
(MurmurHash3_x64_128, low 64 bits), checked in [`src/model.rs`](src/model.rs)
against the player key Kerosene verified in game. Multi waits for the model to load before spawning a ped.
On game build 1.0.2.1, Multi first tries the game's asynchronous creation
sequence adapted from Kerosene (see the `create` module in
[`src/game.rs`](src/game.rs)). If that path returns an error, Multi tries
ViceHook's `spawnPed`. A successful spawn alone doesn't tell us which path
created the ped.

## How it is laid out

| File | |
|---|---|
| [`src/netio.rs`](src/netio.rs) | URLs, `native-tls` streams (SChannel on Windows), one HTTP GET |
| [`src/ws.rs`](src/ws.rs) | WebSocket client that buffers partial frames: the mod polls, it never blocks |
| [`src/net.rs`](src/net.rs) | node list, `hello`, `create_lobby`/`join`, `relay`, ping, reconnect with backoff |
| [`src/proto.rs`](src/proto.rs) | the envelopes and our packet (`{"t":"s","n":…,"p":[…],"h":…,"hp":…,"a":…,"r":"host","w":{"tm":[21,40],"wt":…,"wl":3}}`) |
| [`src/entities.rs`](src/entities.rs) | the host's peds and vehicles on the wire, and matching them to the puppets a client draws |
| [`src/legs.rs`](src/legs.rs) | the ways of giving a double legs (`gait`), the automatic one, and the legs test |
| [`src/share.rs`](src/share.rs) | what the net thread and the script fiber exchange |
| [`src/addon.rs`](src/addon.rs) | Kerosene's addon page (API 1.1): its rows turn into the same `Command`s |
| [`src/live.rs`](src/live.rs) | `Multi/settings.ini` and `Multi/status.ini`, re-read and rewritten while the game runs |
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
cargo run --bin synccheck -- --join ABC234

./test-lobby.sh                   # a lobby of its own: it prints the code
./test-lobby.sh ABC234            # or joins the game's lobby as a bot
./install.sh --check ABC234       # what the host's packets hold, and what not
```

`test-lobby.sh` is the one-game test without a command to remember: it builds
`multiprobe` and leaves a lobby up for a day, printing the code to type in the
page under Addons > Kerosene Multi.  A `bot` ped then circles your player once you are
in, and the script prints every packet it receives.

`multiprobe` is the real network code with a fake ped turning in place; it
prints the lobby code, the ping and every peer packet it receives. Two of them
against the live nodes is the end-to-end test (create with one, join with the
code on the other, each prints the other's ped), and it runs both natively
(OpenSSL) and under Wine (SChannel), so the TLS path the game uses is the one
that was tested:

### Test the client's street with a bot hosting

Run `cargo run --release --bin multiprobe -- --world-host`. The bot creates
a private lobby for two and prints its code. Use `--public` for a listed room,
`--node ID` to choose a node or `--seconds N` to change the 30-minute limit.
Join as a client with `entities=1` and `local_population=0`. Stand on foot on
flat ground facing at least 40 metres of open space before joining. The scene
stays at the first live client's initial position and orientation.

| Seconds | Host street | Check on the client |
| --- | --- | --- |
| 0–10 | No street packets | Local suppression starts on join. Existing traffic clears. |
| 10–40 | Three walking peds and two cars | Local ambient traffic clears nearby. The host avatar is separate. |
| 40–55 | One ped and one car | Three replicas disappear after three missing updates. |
| 55–65 | Empty snapshots | No host street actors remain. The host still controls population density. |
| 65–80 | Five actors again | The street is rebuilt. |
| 80–95 | Street packets stop | Replicas expire. Local spawning stays suppressed until disconnect. |

The host avatar stands four metres ahead of the joining position. Shoot it
to test outgoing PvP events. The bot counts reported impacts near its body,
logs its remaining health out of 200 and respawns five seconds after death.
This simulates a target only. Testing actual cover and incoming damage
requires a second game.

The cycle repeats. The Banshee and Buffalo drive opposite each other around a 20 m diameter loop at 5 m/s. Pedestrians walk 20 m across the foreground. Drivers added by the
client are separate from the five replicated entities. Mission entities and
recent player vehicles can stay. Pass `--client-log /path/to/ViceHook.log`
to follow new client counts and sweep messages from a local game. Counts
alone cannot confirm visual placement. The default leaves the clock, weather
and wanted level alone. Optional `--clock` sets noon and zero wanted level.
Stop with Ctrl+C.

### Test appearances and shared cars with one game

Host a public lobby with the updated mod, then run `./install.sh --solo` with
the same Wine prefix. It reads the live room and node from `Multi/status.ini`.
It stops when you leave or switch lobbies. It waits for one live host even
if other people join. It never creates a room.

On foot, face an open area. The bot stands three metres in front of you.
Every minute it mirrors your character and clothes, switches to a different
model at 15 seconds, and returns at 25 seconds. Change clothes to test an
update on the same model. From 40 to 50 seconds it replays the previous
appearance if it has seen one. Enter a car as driver and check that the bot
sits beside you in the same car, stays seated while driving, then reappears
on foot when you leave. With the default name `sync-bot` and `--status`, the bot prints
the host’s local game measurements when they change. Look for matching model
keys, a full clothing count with zero extras, and `seat=same-car bot_replica=false`
while riding together. These checks read game entities, so visual details and
physics still need checking in game. The measurements stay in the local status
file and console.

For manual control, set `KM_BOT_CONTROL` to a local text file path before
starting the solo check. Change the single word in it to `mirror`, `alternate`,
`previous`, `outside` (step out while parked), `auto` or `stop`. The first
three modes also work in a car. Use `mirror` to get back in.
The direct command also supports `--room ID --node NODE` or `--join CODE`
instead of `--status FILE`, plus `--alternate MODEL` and `--control FILE`.

```sh
cargo run --bin multiprobe -- --solo --status "$mods/Multi/status.ini" --seconds 1800
```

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

**`synccheck` is the check that answers "is the sync right?"**, not "is anything
coming?". It joins the lobby as an ordinary player, watches for the window it is
given, and prints a report on what the host sends: whether exactly one player
calls itself host, how often its packets come and how long the worst gap is,
whether its position is a position, whether the clock, the weather and the
wanted level ride in every packet and stay sane, how many pedestrians and cars
it replicates and how often, whether any of them is outside `ent_radius` or
listed twice in one packet. Green lines are what holds, `warn` is something to
look at, `FAIL` is a bug; it exits 1 if there is one, so it can be run in a loop
or pasted into a report.

```sh
./install.sh --check ABC234
cargo run --bin synccheck -- --join ABC234 --seconds 120
```

It sends its own ped, too, standing in a slow circle three metres round the
host — so the host's game draws a player while the audit runs, which covers the
other direction: if that ped appears, both halves of the relay work.

The same probe as the Windows binary the mod ships as:

```sh
target/x86_64-pc-windows-msvc/release/multiprobe.exe --create --seconds 30
```

## Limits

- A lobby is local to one node: everyone must be on the same node, which the
  node list handles by picking the quietest one. `node_id=` pins one.
- A private lobby's code is a secret of six characters, and only the creator
  needs to share it. A public one has no code: the service lists it
  (`GET /v1/online/lobbies`) and it is joined by its id, on the node the list
  names. The list is a few seconds behind: a lobby made now appears shortly.
- The menu takes the keyboard while it is open: the game does not walk, drive
  or fire on the keys it reads, and it keeps them until the keys that closed it
  are released. Kerosene's own menu blocks input the same way.
- The default `game_id` is `america`, the product the node list carries for this
  mod. A node that still only knows `gta-vi` will not take it.
- A play run inside an isolated network namespace cannot reach the nodes; run it
  on the real network.

## Verification note

- this mod was made by Satanas1275 (me)
- my discord is satanas1275
- my fluxer is Satanas1275#1589
  
## Licence

The mod's own code is under the Creative Commons
[Attribution-NonCommercial-ShareAlike 4.0 International](https://creativecommons.org/licenses/by-nc-sa/4.0/)
licence (`LICENSE`): play it, change it, pass it on — with credit, without
selling it, and under the same terms.

What it links against keeps its own terms: ViceHook is MIT, and the natives it
exposes (`sdk/inc/natives.h`) are CC BY 4.0. The emulator and the game are not
this repository's, and neither is their licence.


## Discord Rich Presence

With `discord_rpc=1` (default), the desktop Discord client displays your role,
public/private lobby type, player count and elapsed time. The mod never
sends the lobby code, node, player names or join links to Discord. Set
`discord_rpc=0` to opt out. The VI Multi icon is in `assets/vi-multi.png`.

Windows and Wine with a Discord IPC bridge use the named pipe directly.
For native Linux Discord without a bridge, run `./discord-wine.sh` from the
mod source directory alongside the game. It uses the same local Discord IPC
protocol and clears the activity if the game's status file stops updating.
Pass the path to `Multi/status.ini` for a nonstandard prefix. Use only one
bridge at a time.

The release ZIP includes an optional Linux helper. Copy the contents of
`linux/` into `apps/kerosene-multi/` under VIctory, make `discord-play.sh`,
`discord-wine.sh` and `target/release/multi-discord` executable, then append
`discord-run.conf` once to VIctory's `run.conf`. Skip this if already set up.

For automatic startup on Linux with the mod checkout at `apps/kerosene-multi`,
build `cargo build --release --locked --bin multi-discord` and append the
contents of `discord-run.conf` once to VIctory's local `run.conf`. The helper
follows the launcher PID during `./run.sh play` and exits with it. Remove
that block to disable automatic startup.

## Lobby chat

Open **Addons → Kerosene Multi → Multiplayer → Chat**. Toggle **Text chat**
to send and receive messages. Switching off clears the history and draft.
With Kerosene 0.14, select **Open chat** (T) or **Chat history** (hold F6)
to rebind them directly on this page. Kerosene remembers the bindings.
Press Enter to send up to 120 characters or Esc to cancel. **Lobby chat**
also accepts short messages on older versions. Everyone in the lobby with
chat enabled can read them. History stays in memory until you leave.
On updated managed nodes the server checks membership, sender, text length,
rate and chat bans before delivery. Older rooms use the original relay.
Messages have no end-to-end encryption.

## Voice chat

On the same page choose **Disabled** (default, also mutes reception),
**Push to talk** (hold N by default), or **Open mic** (broadcast while
playing). Your choice persists across launches. The HUD shows the mic
or last speaker. The menu, typing and losing focus pause capture.
Select **Push-to-talk key** to rebind it on Kerosene 0.14.

**Multiplayer → Chat → Proximity voice** is off by default. When enabled,
voices keep their individual level up to 5 metres, then fade to silence at
35 metres. Missing or stale positions are silent in this mode. This only
changes what you hear. Other players can still hear your microphone from
anywhere if they leave the setting off. Saved as `voice_proximity=0` or `1`.

Under **Multiplayer → Chat → Player volumes**, adjust each incoming voice
in 5% steps. 0% mutes, 100% is the original level and 200% doubles the
signal. Loud voices can clip at higher levels. Settings affect only your
playback and reset when you leave or reconnect to the lobby.

**Input device** and **Output device** list Windows or Wine audio endpoints.
Choose **System default** to follow your system settings. Restart to refresh
the list after connecting hardware. If a selected device is unavailable,
choose another one. Settings are saved in Multi/settings.ini as
`voice=0`, `voice=1` or `voice=open`, plus `voice_input` and `voice_output`.
`voice_key` is the initial binding and the fallback on older Kerosene.

On nodes with `voice_v1`, Multi sends one 60 ms Opus packet per binary
WebSocket message. The node distributes it even when the host has voice off.
Use **Legacy lobby** when playing with older builds. Older nodes and legacy
rooms use the previous JSON audio relay and lack lobby-wide voice moderation.

Everyone in the lobby with voice enabled can hear you. Audio is relayed
without end-to-end encryption. The mod does not record it to disk.
Both ends need a build with voice support. The codec is Opus at 16 kHz
mono, using [opus-pure](https://crates.io/crates/opus-pure) under the
[BSD-3-Clause license](LICENSE-opus-pure).
