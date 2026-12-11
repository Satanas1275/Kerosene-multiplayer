//! A remote player's legs.
//!
//! [`Pacer`] reads how fast a peer is going off its packets and says which of
//! the engine's three gaits that is.  The legs test ([`tour`], [`Anchor`]) is a
//! double of our own that walks, runs and sprints in front of the player with
//! no lobby at all, so every way of giving a double legs can be looked at in
//! one game, by one player.
//!
//! This is the arithmetic alone, so it is tested on the host: the game half
//! (`game.rs`) hands the results to the engine.

use std::time::{Duration, Instant};

/// Which of the engine's three gaits a double is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    Walk,
    Run,
    Sprint,
}

impl Pace {
    /// The move-blend ratio a walk task is given for it.
    pub fn blend(self) -> f32 {
        match self {
            Pace::Walk => 1.0,
            Pace::Run => 2.0,
            Pace::Sprint => 3.0,
        }
    }
}

/// How long a speed is averaged over, in seconds.  One packet's speed is not a
/// speed: the script fiber and the relay both deliver packets unevenly, and a
/// gait picked from each one flickers between a walk and a run.
const SMOOTH: f32 = 0.30;
/// A packet that moved less than this did not move.
const STILL_STEP: f32 = 0.01;
/// A peer that has not moved for this long has stopped.  Longer than one
/// packet: a sender whose game runs slower than its packet rate repeats a
/// position while it walks.
const STILL_FOR: Duration = Duration::from_millis(110);
/// Further than this in one packet is a teleport, not a stride.
const JUMP: f32 = 8.0;
/// No packet for this long: the peer is gone or frozen, and its double stands.
const SILENCE: Duration = Duration::from_millis(600);
/// The speeds a gait is entered and left at, in metres per second.  Each pair
/// is apart, so a peer going at the edge of one does not change gait with
/// every packet.
const START: f32 = 0.6;
const STOP: f32 = 0.3;
const RUN_UP: f32 = 2.9;
const RUN_DOWN: f32 = 2.3;
const SPRINT_UP: f32 = 6.2;
const SPRINT_DOWN: f32 = 5.4;
/// A peer setting off is on a walk first, whatever its first packet measured.
const FIRST: f32 = 1.5;

/// How fast a peer is going, and on which gait, read off its packets.
#[derive(Debug, Clone, Copy)]
pub struct Pacer {
    /// The newest packet: where, and when it landed.
    last: Option<([f32; 3], Instant)>,
    /// When a packet last moved.
    moved: Option<Instant>,
    /// Metres per second, averaged over [`SMOOTH`].
    speed: f32,
    pace: Option<Pace>,
}

impl Default for Pacer {
    fn default() -> Pacer {
        Pacer::new()
    }
}

impl Pacer {
    pub fn new() -> Pacer {
        Pacer { last: None, moved: None, speed: 0.0, pace: None }
    }

    /// A packet landed at `at`, whether or not it moved the peer.
    pub fn heard(&mut self, p: [f32; 3], at: Instant) {
        let Some((was, then)) = self.last else {
            self.last = Some((p, at));
            return;
        };
        if at <= then {
            return;
        }
        self.last = Some((p, at));
        let dt = at.duration_since(then).as_secs_f32();
        let d = ((p[0] - was[0]).powi(2) + (p[1] - was[1]).powi(2) + (p[2] - was[2]).powi(2)).sqrt();
        if d > JUMP || dt > 1.0 {
            // A teleport, or the first packet after a silence: nothing to read
            // a gait from.
            self.stand();
            return;
        }
        if d < STILL_STEP {
            if self.moved.is_none_or(|moved| at.duration_since(moved) >= STILL_FOR) {
                self.stand();
                return;
            }
        } else {
            self.moved = Some(at);
        }
        if d >= STILL_STEP && self.pace.is_none() {
            self.speed = self.speed.max((d / dt.max(0.02)).min(FIRST));
        } else {
            // The average of `d / dt` over `dt`, folded into the one kept:
            // what a packet adds is its distance, however late or early it
            // landed, so a packet that arrives on the heels of a late one
            // gives back exactly what the late one seemed to lose.
            let kept = (-dt / SMOOTH).exp();
            self.speed = self.speed * kept + d * (1.0 - kept) / dt.max(1.0e-4);
        }
        // Only a packet that moved changes the gait: the ones that repeat a
        // place lower the average while a stop is being confirmed, and a
        // sprinter who stops must not be put on a run for those few packets.
        if d >= STILL_STEP {
            self.pace = step(self.pace, self.speed);
        }
    }

    fn stand(&mut self) {
        self.speed = 0.0;
        self.pace = None;
        self.moved = None;
    }

    /// The gait the peer is on at `now`; `None` while it stands.
    pub fn pace(&self, now: Instant) -> Option<Pace> {
        let (_, at) = self.last?;
        if now.saturating_duration_since(at) > SILENCE {
            return None;
        }
        self.pace
    }

    /// The averaged speed, in metres per second.
    pub fn speed(&self) -> f32 {
        self.speed
    }
}

/// One gait up or down from `pace`, or the same, for `speed`.
fn step(pace: Option<Pace>, speed: f32) -> Option<Pace> {
    match pace {
        None if speed >= START => Some(Pace::Walk),
        None => None,
        Some(Pace::Walk) if speed < STOP => None,
        Some(Pace::Walk) if speed > RUN_UP => Some(Pace::Run),
        Some(Pace::Run) if speed < RUN_DOWN => Some(Pace::Walk),
        Some(Pace::Run) if speed > SPRINT_UP => Some(Pace::Sprint),
        Some(Pace::Sprint) if speed < SPRINT_DOWN => Some(Pace::Run),
        same => same,
    }
}

// ---- The legs test ----------------------------------------------------------

/// The ways a double may be given legs (`gait=` in the settings), in the order
/// the legs test shows them.  Under larp the walk order (`1`, `4` to `7`) does
/// nothing, and a ped put somewhere every frame stops walking (the double held
/// on its path after its guide, `8`, never showed a walk; the one put back each
/// time it strayed, `9`, lost its legs at every run).  The forced locomotion
/// state is the exception: a double forced into its gait and held on its path
/// (`3`) walked, ran and sprinted on the recording of the first test, though
/// the engine's flags said so only half the time.  So the tour shows the forced
/// state pushed onto its spot instead of put there (`13`) and the guide pushed
/// the same way (`12`).  The guided double has the more natural gait but is
/// slow to set off at a run, and pushed up to speed it slides into the run;
/// so the tour starts with the guided double ordered once its peer's pace has
/// held and nudged only when its legs are up to speed (`14`).  Every order
/// starts the double again, though, and the follow order goes the faster the
/// further off its guide is: so the tour starts with the double ordered once,
/// at a sprint, its guide's distance alone setting its gait (`15`).  That one
/// looked right but was a second or two getting into a run, so the tour
/// starts with the same double put into its run once as it sets off (`16`),
/// then `15` and `14` to compare, and the automatic way.
pub const TOUR: [u8; 4] = [16, 15, 14, AUTO];
/// The same, followed by the guided ways of the first runs, the carried
/// double, and the walk orders, for a game that takes them (`legs_test=2`).
pub const LONG_TOUR: [u8; 16] = [16, 15, 14, AUTO, 12, 13, 3, 9, 0, 8, 10, 1, 4, 5, 2, 6];
/// How long the test stays on one way, in seconds: one lap of the line.
pub const LAP: f32 = 24.0;
/// The line the test double goes up and down, in metres, and how far in front
/// of the player it is laid.
pub const LINE: f32 = 16.0;
pub const AHEAD: f32 = 5.0;
/// How much further away the second line is: its double is made of another
/// model and goes the other way, so the two pass each other in the middle.
pub const FAR: f32 = 2.5;
/// The test double's packets per second: the mod's own default rate, so the
/// double is drawn from what a real peer's packets would have been.
pub const PACKETS: f32 = 20.0;
/// What the test double does in a lap: a rest, then the line at each speed.
const REST: f32 = 1.5;
const SPEEDS: [f32; 3] = [1.4, 4.2, 7.0];
/// How fast it gets up to each of them, in m/s per second.
const SET_OFF: f32 = 6.0;

/// What `gait=` asks for, in a few words, for the screen and the log.
pub fn way_name(mode: u8) -> &'static str {
    match mode {
        0 => "no legs, the old slide (to compare)",
        1 => "walk order (setting A), held on its path",
        2 => "walk order + forced leg motion",
        3 => "forced leg motion only",
        4 => "walk order (setting A), left on its own legs",
        5 => "walk order (setting A), held on its path, no push",
        6 => "walk order (setting B: the street walk's own), held on its path",
        7 => "walk order (setting C: the first patches'), held on its path",
        8 => "follows a hidden guide (follow order), held on its path",
        9 => "follows a hidden guide (follow order), on its own legs",
        10 => "follows a hidden guide as its group leader, on its own legs",
        12 => "follows a hidden guide on its own legs, pushed onto its path",
        13 => "forced leg motion, pushed onto its path",
        14 => "follows a hidden guide, nudged onto its path once it is up to speed",
        15 => "follows a hidden guide on one order, its distance sets the gait",
        16 => "follows a hidden guide on one order, started into its runs",
        AUTO => "automatic: the walk order, or the first way that gives legs here",
        _ => "unknown",
    }
}

/// The highest `gait=` there is; a higher one in the settings means automatic.
pub const LAST_GAIT: u8 = 16;

/// How long a peer's pace must have held before a guided double is ordered
/// after it (`gait=14`), in seconds.
pub const STEADY: f32 = 0.25;
/// `gait=14`: the share of its peer's speed a double must have reached on its
/// own legs before it is pushed, and the share of its own speed it is pushed
/// by at most.
pub const GENTLE_FROM: f32 = 0.6;
pub const GENTLE_SHARE: f32 = 0.3;

/// The most a guided double going at `own` m/s is pushed (`gait=14`), in m/s,
/// its spot moving at `spot` m/s: nothing while it is still getting up to
/// speed (pushed then, it slides into its run).
pub fn gentle(own: f32, spot: f32) -> Option<f32> {
    if !own.is_finite() || !spot.is_finite() || own < GENTLE_FROM * spot || own < 0.5 {
        return None;
    }
    Some((GENTLE_SHARE * own).min(PUSH_MAX))
}

/// Whether `gait=mode` walks the double after a hidden guide.
pub fn guided(mode: u8) -> bool {
    matches!(mode, 8..=10 | 12 | 14..=16)
}

/// Whether `gait=mode` steers the double with pushes rather than putting it
/// on its spot.
pub fn pushed(mode: u8) -> bool {
    matches!(mode, 12..=16)
}

// ---- A peer off the ground -----------------------------------------------------
//
// A double on its own legs walks on the ground, so it cannot go after a peer
// who is not on it: one flying (Kerosene's noclip), on a ladder, swimming, or
// somewhere this game has no floor for.  Such a peer's double is placed where
// its packets say, frame by frame, as a double with no legs is, and walks
// again once the peer is back on the ground.  No packet says a peer is in the
// air.  It is read off where the packets put it: high over the ground this
// game finds under it, or going faster than legs go.  A peer that is coming
// down fast is falling, not flying, and its double is left to fall after it
// on its own, as it always has.

/// How far over the ground under it a peer must be to be taken as off it, and
/// under which it is taken as back on it, in metres.  A ped's position is
/// about a metre over the ground it stands on and a jump lifts it one more;
/// the two are apart, so a peer at the edge of one is not taken off the
/// ground and put back with every look.
pub const ALOFT_OVER: f32 = 3.0;
pub const ALOFT_UNDER: f32 = 2.0;
/// The speed over which a peer is not on its legs whatever is under it, and
/// the one under which it may be again, in metres per second: a sprint is 7
/// to 7.5, and Kerosene's noclip flies at 10.
pub const ALOFT_FAST: f32 = 9.0;
pub const ALOFT_SLOW: f32 = 8.2;
/// How fast a peer comes down when it is falling, in metres per second: half
/// a second into a fall it is past this.
pub const ALOFT_FALLING: f32 = 3.0;
/// How long a peer must have looked off the ground, and back on it, before
/// its double is treated so, in seconds.  The first is longer than a jump off
/// a ledge takes to turn into a fall (the way up, and a third of a second of
/// the way down).
pub const ALOFT_AFTER: f32 = 1.0;
pub const ALOFT_LANDED: f32 = 0.3;

/// Whether a peer is off the ground: `gap` metres over the ground under it
/// (`None` when this game knows no ground there), going `speed` m/s and coming
/// down at `sink` m/s, and taken as off the ground (`up`) until now.  `None`:
/// nothing says either way.
pub fn off_ground(gap: Option<f32>, speed: f32, sink: f32, up: bool) -> Option<bool> {
    let gap = gap.filter(|gap| !gap.is_nan());
    if up {
        // Off it until it is seen near the ground at a speed legs go at.
        if speed > ALOFT_SLOW {
            return Some(true);
        }
        return gap.map(|gap| gap > ALOFT_UNDER);
    }
    // Coming down fast, it is falling: its double falls after it by itself.
    if sink > ALOFT_FALLING {
        return Some(false);
    }
    if speed > ALOFT_FAST {
        return Some(true);
    }
    gap.map(|gap| gap > ALOFT_OVER)
}

/// A peer's standing with the ground: on it or off it, since when it has
/// looked the other, and how high it was at the last look.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aloft {
    up: bool,
    since: Option<Instant>,
    seen: Option<(f32, Instant)>,
}

impl Default for Aloft {
    fn default() -> Aloft {
        Aloft::new()
    }
}

impl Aloft {
    /// A peer is on the ground until its packets say otherwise.
    pub fn new() -> Aloft {
        Aloft { up: false, since: None, seen: None }
    }

    /// Whether the peer is taken as off the ground.
    pub fn up(&self) -> bool {
        self.up
    }

    /// One look at the peer: at height `z`, `gap` metres over the ground under
    /// it (`None` when this game knows none there), going `speed` m/s.
    /// `Some(true)` on the look it leaves the ground with, `Some(false)` on the
    /// one it lands with: a look counts once what it shows has held for
    /// [`ALOFT_AFTER`] or [`ALOFT_LANDED`], and one that shows nothing starts
    /// the wait over.
    pub fn look(&mut self, gap: Option<f32>, speed: f32, z: f32, now: Instant) -> Option<bool> {
        // How fast it came down since the last look; a first look, or one
        // after a long gap, says nothing of that.
        let sink = match self.seen {
            Some((was, then)) if now > then => {
                let dt = now.duration_since(then).as_secs_f32();
                if dt <= 1.0 { (was - z) / dt } else { 0.0 }
            }
            _ => 0.0,
        };
        self.seen = Some((z, now));
        let Some(off) = off_ground(gap, speed, sink, self.up).filter(|off| *off != self.up) else {
            self.since = None;
            return None;
        };
        let since = *self.since.get_or_insert(now);
        let hold = if off { ALOFT_AFTER } else { ALOFT_LANDED };
        if now.saturating_duration_since(since).as_secs_f32() < hold {
            return None;
        }
        self.up = off;
        self.since = None;
        Some(off)
    }
}

/// How far over the ground found under it a ped that stands on it is, at the
/// least and at the most, in metres.
pub const STAND_LOW: f32 = 0.2;
pub const STAND_HIGH: f32 = 2.2;
/// How many readings under the local player must fit a ped standing on the
/// ground, and how far apart the lowest and the highest ground among them
/// must be, in metres, before the reading is used for anyone else: a reading
/// that is the same wherever the player goes is not the ground.
pub const GAUGE_GOOD: u32 = 6;
pub const GAUGE_SPAN: f32 = 0.02;
/// After this many readings with no trust the log says so, once.
pub const GAUGE_DOUBT: u32 = 60;

/// The check of the game's reading of the ground just under a ped (asked for
/// from above its head, so that a roof over it is not taken for the ground).
/// Kerosene only ever asks from high over a place, so this reading is tried on
/// the one ped known to stand on the ground, the local player on its feet,
/// before it decides anything for another player.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gauge {
    read: u32,
    good: u32,
    low: f32,
    high: f32,
    trusted: bool,
}

impl Default for Gauge {
    fn default() -> Gauge {
        Gauge::new()
    }
}

impl Gauge {
    pub fn new() -> Gauge {
        Gauge { read: 0, good: 0, low: f32::INFINITY, high: f32::NEG_INFINITY, trusted: false }
    }

    /// Whether the reading is used.  Once it is, it stays so.
    pub fn trusted(&self) -> bool {
        self.trusted
    }

    /// One reading under the local player while it stands on its feet at
    /// height `z`: the ground the game found under it, if any.  A line for the
    /// log on the reading that settles it, and once when it will not settle.
    pub fn sample(&mut self, z: f32, found: Option<f32>) -> Option<String> {
        if self.trusted {
            return None;
        }
        self.read += 1;
        let gap = found.map(|ground| z - ground);
        if let (Some(ground), Some(gap)) = (found, gap)
            && ground.is_finite()
            && (STAND_LOW..=STAND_HIGH).contains(&gap)
        {
            self.good += 1;
            self.low = self.low.min(ground);
            self.high = self.high.max(ground);
            if self.good >= GAUGE_GOOD && self.high - self.low >= GAUGE_SPAN {
                self.trusted = true;
                return Some(format!(
                    "ground: the game's reading under a ped is used (you stand {gap:.2} m over it; {} of {} readings fit)",
                    self.good, self.read
                ));
            }
        }
        (self.read == GAUGE_DOUBT).then(|| {
            format!(
                "ground: the game's reading under a ped is not used yet ({} of {} readings fit a ped standing on it; the last {}); a player under a roof is left on its legs",
                self.good,
                self.read,
                gap.map_or("found no ground".to_string(), |gap| format!("put the ground {gap:.2} m under you"))
            )
        })
    }
}

// ---- `gait=11`: whichever way gives legs here ----------------------------------
//
// The walk order gives a double legs on one emulator and is refused on another
// (larp), so the automatic way finds out on the machine it runs on: it gives
// the walk order, and a double whose engine reports no walk while its peer
// keeps moving is moved down the ladder to the next way.  The first way that
// shows a walk is kept, and a new double starts where the last one had to go.

/// `gait=` for the automatic way.
pub const AUTO: u8 = 11;
/// The ways it tries, in order: the walk order, the guide followed on one
/// order (the most natural gait under larp), the forced state pushed along its path
/// (it walks, runs and sprints there too, but looks forced; held on the path
/// it moves in jerks), the forced state held, the guide pushed along, the
/// guide on its own, and the carried double when none of them gives legs.
pub const LADDER: [u8; 7] = [1, 15, 13, 3, 12, 9, 0];
/// How long a way is watched, in seconds of the peer moving with the way's
/// order on the double, before it is given up.
pub const JUDGE: f32 = 1.5;
/// The same for a way that follows a guide, which sets off slower.
pub const JUDGE_GUIDED: f32 = 5.0;
/// How near the player a double must be for its way to be judged, in metres:
/// further off the engine does not animate it.
pub const JUDGE_REACH: f32 = 60.0;

/// An automatic double: which rung of [`LADDER`] it is on, and how long that
/// rung has been watched without a walk.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Auto {
    rung: usize,
    watched: f32,
    last: Option<Instant>,
    settled: bool,
}

/// What [`Auto::judge`] decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// Nothing yet.
    Wait,
    /// This way gives legs: kept.
    Keep(u8),
    /// This way gave none in time: the next is tried (the last is kept).
    Next { from: u8, to: u8 },
}

impl Auto {
    /// An automatic double starting on rung `rung` (where the last one had to
    /// go: a way this machine refused once, it refuses again).
    pub fn new(rung: usize) -> Auto {
        let rung = rung.min(LADDER.len() - 1);
        Auto { rung, watched: 0.0, last: None, settled: rung == LADDER.len() - 1 }
    }

    /// The way it is on.
    pub fn mode(&self) -> u8 {
        LADDER[self.rung]
    }

    pub fn rung(&self) -> usize {
        self.rung
    }

    /// Whether its way is decided (it walks, or nothing below it is left).
    pub fn settled(&self) -> bool {
        self.settled
    }

    /// One frame: whether the way's order is on the double (or its group
    /// made), whether its peer moves, and whether the engine reports legs (a
    /// walk, a run or a sprint, or a desired move blend of 0.5 or more).
    /// A frame that says nothing about the way (the double is out of sight, or
    /// off its feet): the time it took is not counted against the way.
    pub fn pause(&mut self, now: Instant) {
        self.last = Some(now);
    }

    pub fn judge(&mut self, ordered: bool, moving: bool, legs: bool, now: Instant) -> Turn {
        if self.settled {
            return Turn::Wait;
        }
        // Frames are counted, not a span of time: a peer that walks in short
        // bursts is watched over all of them.
        let dt = self.last.map_or(0.0, |last| now.saturating_duration_since(last).as_secs_f32().min(0.1));
        self.last = Some(now);
        if !(ordered && moving) {
            return Turn::Wait;
        }
        if legs {
            self.settled = true;
            return Turn::Keep(self.mode());
        }
        self.watched += dt;
        // A guided double is a second or two setting off: it is given longer.
        let patience = if guided(self.mode()) { JUDGE_GUIDED } else { JUDGE };
        if self.watched < patience {
            return Turn::Wait;
        }
        let from = self.mode();
        self.rung = (self.rung + 1).min(LADDER.len() - 1);
        self.watched = 0.0;
        self.settled = self.rung == LADDER.len() - 1;
        Turn::Next { from, to: self.mode() }
    }
}

// ---- The probe -----------------------------------------------------------------
//
// Before the tour, the legs test asks the game which movement orders it takes
// at all.  Each trial gives one order to the two copies, which stand where they
// were made and are not placed while it runs, and the last gives the walk
// order to a pedestrian of the street instead.  Kerosene's orders are given
// with Kerosene's own arguments: what walks there is what this game takes.

/// One order the probe tries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trial {
    /// The walk order exactly as the tour gives it (setting A), to a point
    /// [`TRIAL_REACH`] metres along the line.
    Straight,
    /// The same after `CLEAR_PED_TASKS_IMMEDIATELY`: what Kerosene does to
    /// every bodyguard it spawns before it gives it anything.
    ClearedStraight,
    /// The walk order with no time limit (`-1`, never warp): larp ignores it
    /// with 20 s and with 3 s, and a limit the game's clock misreads would
    /// end it at once.
    StraightForever,
    /// `TASK_GO_TO_COORD_ANY_MEANS` to that point, as Kerosene's lab gives it.
    AnyMeans,
    /// `TASK_WANDER_STANDARD`, as Kerosene's lab gives it.
    Wander,
    /// `TASK_FOLLOW_TO_OFFSET_OF_ENTITY` after the player, with the arguments
    /// Kerosene's bodyguards are given.
    FollowPlayer,
    /// The walk order with no time limit, given to a pedestrian of the
    /// street: whether this game takes it at all, or only refuses it from the
    /// copies.
    Street,
}

/// The probe's trials, in order (`legs_test=1`): what the first run left open.
/// Under larp the go-to and follow orders walk, the walk order with a time
/// limit does nothing: is it the limit, and is it only the copies?
pub const SHORT_TRIALS: [Trial; 2] = [Trial::StraightForever, Trial::Street];
/// All of them (`legs_test=2`).
pub const ALL_TRIALS: [Trial; 7] = [
    Trial::Straight,
    Trial::ClearedStraight,
    Trial::StraightForever,
    Trial::AnyMeans,
    Trial::Wander,
    Trial::FollowPlayer,
    Trial::Street,
];

/// The trials a legs test level runs.
pub fn trials(level: u8) -> &'static [Trial] {
    if level >= 2 { &ALL_TRIALS } else { &SHORT_TRIALS }
}
/// How long each trial runs, in seconds.
pub const TRIAL_SECONDS: f32 = 4.0;
/// How far along the line the point a copy is sent to is, in metres; the
/// street's pedestrian is sent as far.
pub const TRIAL_REACH: f32 = 6.0;
/// A copy that has gone less than this did not move, in metres.
const TRIAL_MOVED: f32 = 1.0;
/// A desired move-blend ratio from this up is a ped that wants to walk.
const TRIAL_MBR: f32 = 0.5;

impl Trial {
    /// What it gives, in a few words, for the screen and the log.
    pub fn name(self) -> &'static str {
        match self {
            Trial::Straight => "walk order, as the tour gives it",
            Trial::ClearedStraight => "walk order after clearing the ped at once",
            Trial::StraightForever => "walk order with no time limit",
            Trial::AnyMeans => "go-to order (Kerosene's lab)",
            Trial::Wander => "wander order (Kerosene's lab)",
            Trial::FollowPlayer => "follow order after you (Kerosene's bodyguards)",
            Trial::Street => "walk order with no time limit, to a pedestrian of the street",
        }
    }
}

/// The length of a probe of `n` trials, in seconds.
pub fn probe_seconds(n: usize) -> f32 {
    n as f32 * TRIAL_SECONDS
}

/// Which of `n` trials is on `elapsed` seconds into the probe, and how many
/// seconds into it; `None` once every trial is over.
pub fn trial_at(elapsed: f32, n: usize) -> Option<(usize, f32)> {
    let elapsed = elapsed.max(0.0);
    let i = (elapsed / TRIAL_SECONDS).floor() as usize;
    (i < n).then_some((i, elapsed - i as f32 * TRIAL_SECONDS))
}

/// Where a copy standing at `s` metres along a line is sent in a trial:
/// [`TRIAL_REACH`] metres towards the middle of it.
pub fn trial_reach(s: f32) -> f32 {
    if s <= LINE * 0.5 { s + TRIAL_REACH } else { s - TRIAL_REACH }
}

/// The point `offset` (right, forward) metres from `p` for a ped facing `h`:
/// where an order relative to an entity sends a ped.
pub fn offset_from(p: [f32; 3], h: f32, offset: [f32; 2]) -> [f32; 3] {
    let forward = [-h.sin(), h.cos()];
    let right = [h.cos(), h.sin()];
    [
        p[0] + right[0] * offset[0] + forward[0] * offset[1],
        p[1] + right[1] * offset[0] + forward[1] * offset[1],
        p[2],
    ]
}

/// What a ped did in one trial, as the engine reported it frame by frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tally {
    /// Where it stood when the order was given, and where it was sent (no
    /// point for an order that has none: the wander).
    pub start: [f32; 3],
    pub target: Option<[f32; 3]>,
    /// Where it was last seen, and the furthest it got from `start`.
    pub last: [f32; 3],
    pub moved: f32,
    /// The highest speed and desired move-blend ratio the engine reported,
    /// and whether it ever said walking, running or sprinting.
    pub top_speed: f32,
    pub top_mbr: f32,
    pub gait: bool,
    /// The order's status under its two names, when it was given and a
    /// second later.
    pub status_now: (u32, u32),
    pub status_later: Option<(u32, u32)>,
}

/// What a trial came to, for one ped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// It went, and the engine said it was walking: an order this game takes.
    Walked,
    /// It went, with no walk reported.
    Slid,
    /// The engine said it wanted to walk, and it stayed where it was.
    Tried,
    /// Nothing: the order was not taken.
    Nothing,
}

impl Verdict {
    pub fn word(self) -> &'static str {
        match self {
            Verdict::Walked => "WALKED",
            Verdict::Slid => "MOVED WITHOUT A WALK",
            Verdict::Tried => "WANTED TO WALK, STAYED",
            Verdict::Nothing => "NOTHING",
        }
    }
}

impl Tally {
    pub fn new(start: [f32; 3], target: Option<[f32; 3]>, status_now: (u32, u32)) -> Tally {
        Tally {
            start,
            target,
            last: start,
            moved: 0.0,
            top_speed: 0.0,
            top_mbr: 0.0,
            gait: false,
            status_now,
            status_later: None,
        }
    }

    /// One frame's reading: where the ped is, its speed and desired move-blend
    /// ratio, and whether the engine calls it walking, running or sprinting.
    pub fn sample(&mut self, at: [f32; 3], speed: f32, mbr: f32, gait: bool) {
        self.last = at;
        let d = ((at[0] - self.start[0]).powi(2) + (at[1] - self.start[1]).powi(2)).sqrt();
        if d.is_finite() {
            self.moved = self.moved.max(d);
        }
        if speed.is_finite() {
            self.top_speed = self.top_speed.max(speed);
        }
        if mbr.is_finite() {
            self.top_mbr = self.top_mbr.max(mbr);
        }
        self.gait |= gait;
    }

    pub fn verdict(&self) -> Verdict {
        let wanted = self.gait || self.top_mbr >= TRIAL_MBR;
        match (self.moved >= TRIAL_MOVED, wanted) {
            (true, true) => Verdict::Walked,
            (true, false) => Verdict::Slid,
            (false, true) => Verdict::Tried,
            (false, false) => Verdict::Nothing,
        }
    }

    /// The measurements, in words, for the log.
    pub fn describe(&self) -> String {
        let flat = |a: [f32; 3], b: [f32; 3]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt();
        let towards = match self.target {
            Some(to) => format!(" ({:.1} -> {:.1} m from its point)", flat(self.start, to), flat(self.last, to)),
            None => String::new(),
        };
        let later = match self.status_later {
            Some((a, b)) => format!(", a second later {a}/{b}"),
            None => String::new(),
        };
        format!(
            "{} - went {:.1} m{towards}, top speed {:.2} m/s, walk reported: {}, move blend up to {:.2}, status at once {}/{}{later}",
            self.verdict().word(),
            self.moved,
            self.top_speed,
            if self.gait { "yes" } else { "no" },
            self.top_mbr,
            self.status_now.0,
            self.status_now.1,
        )
    }
}

// ---- The hidden guide (`gait=8`, `9`, `10`) ------------------------------------

/// How far ahead of the double, along the way its peer goes, the guide is put
/// while the peer moves: further than the follow order's stopping distance
/// (0.75 m), so the double never arrives while there is ground to cover.
pub const GUIDE_LEAD: f32 = 2.0;
/// How far a double on its own legs (`9`, `10`) may be from its spot before
/// it is put back.
pub const GUIDE_GAP: f32 = 3.0;

/// Where the guide goes: [`GUIDE_LEAD`] metres ahead of `goal` along the
/// ground velocity `v` while the peer moves, on `goal` itself while it stands.
pub fn guide_spot(goal: [f32; 3], v: [f32; 3], moving: bool) -> [f32; 3] {
    guide_spot_at(goal, v, moving, GUIDE_LEAD)
}

/// The same, `lead` metres ahead.
pub fn guide_spot_at(goal: [f32; 3], v: [f32; 3], moving: bool, lead: f32) -> [f32; 3] {
    let speed = (v[0] * v[0] + v[1] * v[1]).sqrt();
    if !moving || !speed.is_finite() || speed < 0.05 || !lead.is_finite() {
        return goal;
    }
    [goal[0] + v[0] / speed * lead, goal[1] + v[1] / speed * lead, goal[2]]
}

// ---- The push (`gait=12`, `13`) ------------------------------------------------
//
// This game moves a ped on foot by its animation: a velocity set on it is
// undone the next frame, and a ped put somewhere every frame stops walking
// (Kerosene's Run Speed notes, measured in game; the legs test saw the same).
// What moves a walking ped without stopping it is a relative force of type 1
// applied every frame: about 0.8 m/s more for each unit of force, while it
// lasts, and nothing that builds up while the ped is on the ground.  So a
// double on its own legs is pushed towards its spot, not put there, and its
// guide's lead adapts until the double's own legs keep the pace and the push
// is only there to correct.

/// Extra speed per unit of force on the ground, in m/s (Kerosene's measure).
pub const PUSH_PER_UNIT: f32 = 0.8;
/// How much faster a double is pushed for each metre it is off, in m/s.
pub const PUSH_GAIN: f32 = 1.2;
/// The most extra speed a push gives, in m/s.
pub const PUSH_MAX: f32 = 3.0;
/// Closer than this to its spot, a double is not pushed.
pub const PUSH_DEAD: f32 = 0.15;
/// Further than this, a moving double is put back after all: it is stuck, or
/// the peer jumped.  A warp stops its legs, so it is rare.
pub const PUSH_FAR: f32 = 10.0;
/// A double standing still this far from its standing peer's spot is put on
/// it (a warp costs nothing when no legs are moving).
pub const STAND_GAP: f32 = 1.5;
/// The same two for a double that is only nudged (`gait=14` to `16`): it
/// trails its spot by metres as it sets off, and putting it there is a jump.
pub const PUSH_FAR_LOOSE: f32 = 25.0;
pub const STAND_GAP_LOOSE: f32 = 3.0;

/// The force that moves a double at `here`, facing `h`, towards `goal`, in its
/// own frame (x right, y forward), and the extra velocity that gives it in the
/// world; `None` close enough to the spot.
pub fn push(here: [f32; 3], goal: [f32; 3], h: f32) -> Option<([f32; 2], [f32; 2])> {
    push_with(here, goal, h, [0.0; 2], PUSH_MAX)
}

/// The most a double that is not up to its peer's speed is pushed, in m/s:
/// a sprint's worth, for the moment before its legs have set off.
pub const FEED_MAX: f32 = 6.0;
/// The share of the missing speed that is pushed in (less than all of it: the
/// engine's speed is read a frame late, and the push would swing).
pub const FEED_GAIN: f32 = 0.7;
/// The most a double faster than its peer is held back, in m/s.
pub const FEED_BACK: f32 = 2.0;
/// The most a double pushed up to its peer's speed is pushed in all, in m/s.
pub const PUSH_MAX_FED: f32 = 7.0;

/// The push that brings a double going at `speed` up (or down) to the speed
/// its spot moves at, `v`, along the spot's way, in m/s: what the forced gait
/// lacks while it sets off, when the double would otherwise fall metres
/// behind a sprint before the push of [`push`] has caught it up.
pub fn feed(v: [f32; 3], speed: f32) -> [f32; 2] {
    let pace = (v[0] * v[0] + v[1] * v[1]).sqrt();
    if !pace.is_finite() || !speed.is_finite() || pace < 0.5 {
        return [0.0; 2];
    }
    let lack = (FEED_GAIN * (pace - speed)).clamp(-FEED_BACK, FEED_MAX);
    [v[0] / pace * lack, v[1] / pace * lack]
}

/// [`push`], with `feed` (m/s, world frame) added to it and the whole capped
/// at `most`.
pub fn push_with(
    here: [f32; 3],
    goal: [f32; 3],
    h: f32,
    feed: [f32; 2],
    most: f32,
) -> Option<([f32; 2], [f32; 2])> {
    let e = [goal[0] - here[0], goal[1] - here[1]];
    let d = (e[0] * e[0] + e[1] * e[1]).sqrt();
    if !d.is_finite() || !h.is_finite() || !feed[0].is_finite() || !feed[1].is_finite() {
        return None;
    }
    let mut dv = feed;
    if d >= PUSH_DEAD {
        let speed = (PUSH_GAIN * d).min(PUSH_MAX);
        dv = [dv[0] + e[0] / d * speed, dv[1] + e[1] / d * speed];
    }
    let total = (dv[0] * dv[0] + dv[1] * dv[1]).sqrt();
    if total < PUSH_GAIN * PUSH_DEAD {
        return None;
    }
    if total > most {
        dv = [dv[0] / total * most, dv[1] / total * most];
    }
    let f = [dv[0] / PUSH_PER_UNIT, dv[1] / PUSH_PER_UNIT];
    let right = [h.cos(), h.sin()];
    let forward = [-h.sin(), h.cos()];
    Some((
        [f[0] * right[0] + f[1] * right[1], f[0] * forward[0] + f[1] * forward[1]],
        dv,
    ))
}

/// Where a ped following its guide settles behind it at each pace, in metres:
/// the first lead a double is given.  4.7 m is what the legs test measured at
/// a walk; the run and the sprint are guesses the lead corrects.
pub const LEAD_START: [f32; 3] = [4.7, 7.0, 9.0];
/// The same for a double ordered once at a sprint (`gait=15`): the follow
/// order went 1.4 m/s at 4.7 m on a walk order, a speed that grows with the
/// order's pace and the distance past where it stops (0.75 m).
pub const LEAD_START_ONE: [f32; 3] = [2.1, 4.7, 7.3];
pub const LEAD_MIN: f32 = 1.5;
pub const LEAD_MAX: f32 = 14.0;
/// How fast the lead grows while the double has to be pushed forwards along
/// its way (and shrinks while it is pushed back), in metres per second for
/// each m/s of push.
pub const LEAD_GAIN: f32 = 0.6;

/// The index of a pace in [`LEAD_START`].
pub fn pace_index(pace: Pace) -> usize {
    match pace {
        Pace::Walk => 0,
        Pace::Run => 1,
        Pace::Sprint => 2,
    }
}

/// The lead after `dt` seconds of a push of `dv` (m/s, in the world) on a
/// double going along `v`.
pub fn lead_step(lead: f32, dv: [f32; 2], v: [f32; 3], dt: f32) -> f32 {
    let speed = (v[0] * v[0] + v[1] * v[1]).sqrt();
    if !speed.is_finite() || speed < 0.05 || !dt.is_finite() {
        return lead;
    }
    let along = (dv[0] * v[0] + dv[1] * v[1]) / speed;
    (lead + LEAD_GAIN * along * dt.clamp(0.0, 0.1)).clamp(LEAD_MIN, LEAD_MAX)
}

/// Where the legs test is, `elapsed` seconds after it began.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step {
    /// How many laps are behind it.
    pub lap: u32,
    /// Which of the tour's ways it is on, out of how many, and that way.
    pub way: usize,
    pub of: usize,
    pub mode: u8,
    /// Seconds into this lap, and seconds left of it.
    pub t: f32,
    pub left: f32,
}

/// The ways `legs_test` goes through: the short tour, or the long one for `2`.
pub fn ways(legs_test: u8) -> &'static [u8] {
    if legs_test >= 2 { &LONG_TOUR } else { &TOUR }
}

pub fn tour(elapsed: f32, ways: &[u8]) -> Step {
    let elapsed = elapsed.max(0.0);
    let lap = (elapsed / LAP).floor();
    let t = elapsed - lap * LAP;
    let lap = lap as u32;
    let of = ways.len().max(1);
    let way = lap as usize % of;
    Step { lap, way, of, mode: ways.get(way).copied().unwrap_or(0), t, left: LAP - t }
}

/// How far along the line (0 to [`LINE`] metres from its first end) the test
/// double is `t` seconds into lap `lap`, and which way it faces: `1.0` towards
/// the far end, `-1.0` back.  A lap walks the line, runs it back, sprints it
/// again, so it ends at the other end: every second lap is the mirror image.
pub fn along(lap: u32, t: f32) -> (f32, f32) {
    // When the next leg starts, where the double stands until then and which
    // way it faces there, and the way that leg goes.
    let mut at = REST;
    let mut s = 0.0;
    let mut facing = 1.0;
    let mut sign = 1.0;
    for speed in SPEEDS {
        if t < at {
            break;
        }
        // It gets up to speed as a player does, not at once: a double is
        // judged on how it keeps up with that, not with a jump to a sprint.
        let ramp = speed / SET_OFF;
        let took = LINE / speed + ramp * 0.5;
        if t < at + took {
            let u = t - at;
            let gone = if u < ramp { 0.5 * SET_OFF * u * u } else { speed * (u - ramp * 0.5) };
            return mirrored(lap, s + sign * gone.min(LINE), sign);
        }
        s += sign * LINE;
        facing = sign;
        at += took + REST;
        sign = -sign;
    }
    mirrored(lap, s, facing)
}

fn mirrored(lap: u32, s: f32, sign: f32) -> (f32, f32) {
    if lap.is_multiple_of(2) { (s, sign) } else { (LINE - s, -sign) }
}

/// The heading that looks along (`dx`, `dy`), in the game's own unit: radians,
/// `0` looking along +Y and growing anticlockwise, so a heading of `h` looks
/// along `(-sin h, cos h)` (Kerosene's `headingTo`).
pub fn heading_along(dx: f32, dy: f32) -> f32 {
    (-dx).atan2(dy).rem_euclid(std::f32::consts::TAU)
}

/// The line the test double goes up and down.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Anchor {
    /// The line's first end.
    origin: [f32; 3],
    /// The unit vector from it to the far end.
    dir: [f32; 2],
}

impl Anchor {
    /// A line across the view of a player standing at `p` and facing `h`:
    /// [`AHEAD`] metres in front, half to the left and half to the right, at
    /// the height of the player's own feet (so on flat ground).
    pub fn facing(p: [f32; 3], h: f32) -> Anchor {
        Anchor::facing_at(p, h, AHEAD)
    }

    /// The same line `ahead` metres in front instead.
    pub fn facing_at(p: [f32; 3], h: f32, ahead: f32) -> Anchor {
        let forward = [-h.sin(), h.cos()];
        let right = [h.cos(), h.sin()];
        let centre = [p[0] + forward[0] * ahead, p[1] + forward[1] * ahead];
        Anchor {
            origin: [
                centre[0] - right[0] * LINE * 0.5,
                centre[1] - right[1] * LINE * 0.5,
                p[2],
            ],
            dir: right,
        }
    }

    /// The middle of the line.
    pub fn centre(&self) -> [f32; 3] {
        self.pose(LINE * 0.5, 1.0).0
    }

    /// The position `s` metres along the line, and the heading of a double
    /// going `sign` along it.
    pub fn pose(&self, s: f32, sign: f32) -> ([f32; 3], f32) {
        (
            [
                self.origin[0] + self.dir[0] * s,
                self.origin[1] + self.dir[1] * s,
                self.origin[2],
            ],
            heading_along(self.dir[0] * sign, self.dir[1] * sign),
        )
    }

    /// The test double's newest packet `elapsed` seconds into the test: where
    /// it is, which way it faces, and how many seconds into the test that
    /// packet was sent.
    pub fn packet(&self, elapsed: f32) -> ([f32; 3], f32, f32) {
        self.packet_on(elapsed, false)
    }

    /// [`Anchor::packet`] for a double that starts at the other end
    /// (`mirror`): it goes the other way, leg for leg.
    pub fn packet_on(&self, elapsed: f32, mirror: bool) -> ([f32; 3], f32, f32) {
        let stamp = (elapsed.max(0.0) * PACKETS).floor() / PACKETS;
        let lap = (stamp / LAP).floor();
        let (s, sign) = along(lap as u32 + u32::from(mirror), stamp - lap * LAP);
        let (p, h) = self.pose(s, sign);
        (p, h, stamp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A peer going at `speed` along +X and sending twenty packets a second,
    /// each landing `late[i]` seconds after it was sent (cycled), for
    /// `seconds`: the pace after every packet.
    fn paces(speed: f32, late: &[f32], seconds: f32) -> Vec<Option<Pace>> {
        let start = Instant::now();
        let mut pacer = Pacer::new();
        let mut out = Vec::new();
        let mut i = 0usize;
        loop {
            let sent = i as f32 * 0.05;
            if sent >= seconds {
                break;
            }
            let at = start + Duration::from_secs_f32(sent + late[i % late.len()]);
            pacer.heard([speed * sent, 0.0, 0.0], at);
            out.push(pacer.pace(at));
            i += 1;
        }
        out
    }

    #[test]
    fn a_steady_peer_is_on_one_gait() {
        for (speed, pace) in [(1.4, Pace::Walk), (4.2, Pace::Run), (7.0, Pace::Sprint)] {
            let seen = paces(speed, &[0.0], 4.0);
            // It is walking by its second packet, and on its gait within a second.
            assert_eq!(seen[1], Some(Pace::Walk), "{speed} m/s sets off on a walk");
            assert!(seen[20..].iter().all(|p| *p == Some(pace)), "{speed} m/s is {pace:?}: {:?}", &seen[20..24]);
        }
    }

    #[test]
    fn uneven_packets_do_not_change_the_gait() {
        // Packets sent evenly and delivered in bunches: every other one late,
        // one in four very late, two in three nearly on top of the next.
        for late in [&[0.0, 0.03][..], &[0.0, 0.0, 0.0, 0.045][..], &[0.04, 0.04, 0.0][..]] {
            for (speed, pace) in [(1.4, Pace::Walk), (4.2, Pace::Run), (7.0, Pace::Sprint)] {
                let seen = paces(speed, late, 6.0);
                let settled = &seen[seen.len() / 3..];
                assert!(
                    settled.iter().all(|p| *p == Some(pace)),
                    "{speed} m/s with packets {late:?} late stays {pace:?}: {settled:?}"
                );
            }
        }
    }

    #[test]
    fn a_gait_is_gone_up_one_at_a_time_and_never_flickers_on_the_way() {
        let seen = paces(7.0, &[0.0], 3.0);
        let mut changes = 0;
        for pair in seen.windows(2) {
            if pair[0] != pair[1] {
                changes += 1;
            }
        }
        // Standing, walk, run, sprint: three changes and no more.
        assert_eq!(changes, 3, "{seen:?}");
    }

    #[test]
    fn a_peer_that_stops_is_standing_within_a_few_packets() {
        let start = Instant::now();
        let mut pacer = Pacer::new();
        let mut at = start;
        for i in 0..40 {
            at = start + Duration::from_millis(50 * i);
            pacer.heard([4.2 * 0.05 * i as f32, 0.0, 0.0], at);
        }
        assert_eq!(pacer.pace(at), Some(Pace::Run));
        let stopped = [4.2 * 0.05 * 39.0, 0.0, 0.0];
        // Its packets go on arriving, and say the same place.
        let mut standing_after = None;
        for i in 1..=6 {
            let at = at + Duration::from_millis(50 * i);
            pacer.heard(stopped, at);
            if pacer.pace(at).is_none() && standing_after.is_none() {
                standing_after = Some(i);
            }
        }
        assert_eq!(standing_after, Some(3), "three unmoved packets at 20 a second");
        assert_eq!(pacer.speed(), 0.0);
    }

    #[test]
    fn a_repeated_position_from_a_slow_sender_is_not_a_stop() {
        // A sender at 12 frames a second sends 20 packets a second: every
        // other packet or so repeats the one before.
        let start = Instant::now();
        let mut pacer = Pacer::new();
        let mut walked = 0;
        for i in 0..80u32 {
            let t = i as f32 * 0.05;
            let frame = (t * 12.0).floor() / 12.0;
            let at = start + Duration::from_secs_f32(t);
            pacer.heard([1.4 * frame, 0.0, 0.0], at);
            if i > 20 && pacer.pace(at) == Some(Pace::Walk) {
                walked += 1;
            }
        }
        assert_eq!(walked, 59, "it walks through every repeated packet");
    }

    #[test]
    fn a_teleport_and_a_silence_are_not_a_sprint() {
        let start = Instant::now();
        let mut pacer = Pacer::new();
        for i in 0..20 {
            pacer.heard([1.4 * 0.05 * i as f32, 0.0, 0.0], start + Duration::from_millis(50 * i));
        }
        let at = start + Duration::from_millis(1000);
        pacer.heard([500.0, 0.0, 0.0], at);
        assert_eq!(pacer.pace(at), None, "a jump across the map is not a gait");

        let mut pacer = Pacer::new();
        for i in 0..20 {
            pacer.heard([1.4 * 0.05 * i as f32, 0.0, 0.0], start + Duration::from_millis(50 * i));
        }
        let last = start + Duration::from_millis(950);
        assert_eq!(pacer.pace(last), Some(Pace::Walk));
        // The packets stop coming: the double must not walk on for ever.
        assert_eq!(pacer.pace(last + Duration::from_millis(700)), None);
    }

    #[test]
    fn the_tour_shows_every_way_once_a_round() {
        for (legs_test, expect) in [(1u8, &TOUR[..]), (2, &LONG_TOUR[..]), (9, &LONG_TOUR[..])] {
            let ways = ways(legs_test);
            let seen: Vec<u8> =
                (0..ways.len()).map(|i| tour(i as f32 * LAP + 1.0, ways).mode).collect();
            assert_eq!(seen, expect);
            // The round starts again after the last way.
            let again = tour(ways.len() as f32 * LAP + 0.5, ways);
            assert_eq!((again.way, again.of, again.mode), (0, ways.len(), 16));
        }
        // The short tour starts with the pushed ways, the held forced state to
        // compare and the automatic way; the long one adds the guided ways of
        // the first runs, the carried double, and the walk orders.
        assert_eq!(TOUR, [16, 15, 14, AUTO]);
        assert_eq!(LONG_TOUR[..TOUR.len()], TOUR);
        let mut all = LONG_TOUR.to_vec();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), LONG_TOUR.len(), "no way twice");
        for mode in all {
            assert_ne!(way_name(mode), "unknown");
        }
        for mode in 0..=LAST_GAIT {
            assert_ne!(way_name(mode), "unknown", "gait={mode}");
        }
        assert_eq!(way_name(LAST_GAIT + 1), "unknown");
        assert!(guided(12) && guided(9) && !guided(13));
        assert!(pushed(12) && pushed(13) && !pushed(9) && !pushed(AUTO) && !pushed(0));
        assert!(!guided(0) && !guided(1) && !guided(3) && !guided(7) && !guided(AUTO));
        // Every way the automatic one may land on is a way of its own.
        for mode in LADDER {
            assert_ne!(way_name(mode), "unknown");
            assert_ne!(mode, AUTO);
        }
        let step = tour(LAP + 4.0, &TOUR);
        assert_eq!((step.lap, step.way, step.mode), (1, 1, 15));
        assert!((step.t - 4.0).abs() < 1e-4 && (step.left - (LAP - 4.0)).abs() < 1e-4);
    }

    #[test]
    fn the_probe_gives_each_trial_its_turn_then_ends() {
        for n in [SHORT_TRIALS.len(), ALL_TRIALS.len()] {
            assert_eq!(trial_at(0.0, n), Some((0, 0.0)));
            assert_eq!(trial_at(-3.0, n), Some((0, 0.0)));
            let (i, t) = trial_at(TRIAL_SECONDS + 1.5, n).unwrap();
            assert_eq!(i, 1);
            assert!((t - 1.5).abs() < 1e-4);
            let last = trial_at(probe_seconds(n) - 0.01, n).unwrap();
            assert_eq!(last.0, n - 1);
            assert_eq!(trial_at(probe_seconds(n), n), None);
            assert_eq!(trial_at(probe_seconds(n) + 100.0, n), None);
        }
        // Every trial has a name; the street's is last, so the copies' come
        // first and back to back.  The short probe asks what the first runs
        // left open; the long one has every trial once.
        for list in [&SHORT_TRIALS[..], &ALL_TRIALS[..]] {
            for trial in list {
                assert!(!trial.name().is_empty());
            }
            assert_eq!(list[list.len() - 1], Trial::Street);
        }
        assert_eq!(trials(1), &SHORT_TRIALS[..]);
        assert_eq!(trials(2), &ALL_TRIALS[..]);
        assert_eq!(SHORT_TRIALS[0], Trial::StraightForever);
        for (i, a) in ALL_TRIALS.iter().enumerate() {
            assert!(!ALL_TRIALS[i + 1..].contains(a), "{a:?} twice");
        }
        assert!(SHORT_TRIALS.iter().all(|t| ALL_TRIALS.contains(t)));
    }

    #[test]
    fn a_trial_sends_a_copy_along_its_line_towards_the_middle() {
        // The near copy stands at the first end, the far one at the other.
        assert_eq!(trial_reach(0.0), TRIAL_REACH);
        assert_eq!(trial_reach(LINE), LINE - TRIAL_REACH);
        for s in [0.0, 3.0, LINE * 0.5, 12.0, LINE] {
            let to = trial_reach(s);
            assert!((0.0..=LINE).contains(&to), "{s} -> {to}");
            assert!(((to - s).abs() - TRIAL_REACH).abs() < 1e-4);
        }
        // Both copies' starts, as the tour lays them, and where they are sent.
        let near = Anchor::facing([0.0, 0.0, 1.0], 0.3);
        let (start, _, _) = near.packet_on(0.0, false);
        let (far_start, _, _) = near.packet_on(0.0, true);
        assert!(along_line(&near, start).abs() < 1e-3);
        assert!((along_line(&near, far_start) - LINE).abs() < 1e-3);
    }

    #[test]
    fn an_offset_is_taken_in_the_frame_of_the_one_it_is_from() {
        let p = [10.0, -4.0, 2.0];
        for h in [0.0f32, 1.0, 2.5, 4.0, 6.0] {
            // Straight ahead is along (-sin h, cos h); to the right is
            // (cos h, sin h): the frame `Anchor::facing` lays its line in.
            let ahead = offset_from(p, h, [0.0, 3.0]);
            assert!((ahead[0] - (p[0] - 3.0 * h.sin())).abs() < 1e-4);
            assert!((ahead[1] - (p[1] + 3.0 * h.cos())).abs() < 1e-4);
            let right = offset_from(p, h, [2.0, 0.0]);
            assert!((right[0] - (p[0] + 2.0 * h.cos())).abs() < 1e-4);
            assert!((right[1] - (p[1] + 2.0 * h.sin())).abs() < 1e-4);
            assert_eq!(right[2], p[2]);
            let line = Anchor::facing(p, h);
            let (a, _) = line.pose(0.0, 1.0);
            let (b, _) = line.pose(LINE, 1.0);
            let along = [(b[0] - a[0]) / LINE, (b[1] - a[1]) / LINE];
            let r = [right[0] - p[0], right[1] - p[1]];
            assert!((r[0] - along[0] * 2.0).abs() < 1e-3 && (r[1] - along[1] * 2.0).abs() < 1e-3);
        }
    }

    #[test]
    fn a_tally_says_what_the_ped_did() {
        let start = [0.0, 0.0, 0.0];
        let to = Some([6.0, 0.0, 0.0]);
        // Refused: nothing moves, nothing wants to.
        let mut tally = Tally::new(start, to, (7, 7));
        for _ in 0..100 {
            tally.sample(start, 0.0, 0.0, false);
        }
        assert_eq!(tally.verdict(), Verdict::Nothing);
        assert!(tally.describe().starts_with("NOTHING - went 0.0 m (6.0 -> 6.0 m from its point)"), "{}", tally.describe());
        assert!(tally.describe().ends_with("status at once 7/7"), "{}", tally.describe());
        // Taken: it walks to its point.
        let mut tally = Tally::new(start, to, (0, 7));
        for i in 0..100 {
            let x = (i as f32 * 0.05 * 1.4).min(5.4);
            tally.sample([x, 0.0, 0.0], 1.4, 1.0, true);
        }
        tally.status_later = Some((1, 7));
        assert_eq!(tally.verdict(), Verdict::Walked);
        let words = tally.describe();
        assert!(words.starts_with("WALKED - went 5.4 m (6.0 -> 0.6 m from its point), top speed 1.40 m/s, walk reported: yes"), "{words}");
        assert!(words.ends_with("status at once 0/7, a second later 1/7"), "{words}");
        // Carried by something else, with no gait: moved, but not a walk.
        let mut tally = Tally::new(start, None, (7, 7));
        tally.sample([3.0, 0.0, 0.0], 0.0, 0.0, false);
        assert_eq!(tally.verdict(), Verdict::Slid);
        assert!(!tally.describe().contains("from its point"));
        // Wants to walk and stays put: something holds it.
        let mut tally = Tally::new(start, to, (1, 1));
        tally.sample([0.2, 0.0, 0.0], 0.1, 1.0, false);
        assert_eq!(tally.verdict(), Verdict::Tried);
        // A reading that is not a number is no reading.
        let mut tally = Tally::new(start, to, (7, 7));
        tally.sample([f32::NAN, 0.0, 0.0], f32::NAN, f32::INFINITY, false);
        assert_eq!(tally.verdict(), Verdict::Nothing);
    }

    /// Frames of 1/27 s from `start`, for `seconds`.
    fn frames(start: Instant, seconds: f32) -> Vec<Instant> {
        (0..(seconds * 27.0) as u32).map(|i| start + Duration::from_secs_f32(i as f32 / 27.0)).collect()
    }

    #[test]
    fn the_automatic_way_keeps_the_walk_order_where_it_gives_legs() {
        let start = Instant::now();
        let mut auto = Auto::new(0);
        assert_eq!(auto.mode(), 1);
        let mut turns = Vec::new();
        for (i, now) in frames(start, 5.0).into_iter().enumerate() {
            // The engine reports a walk a few frames after the order.
            let turn = auto.judge(true, true, i > 6, now);
            if turn != Turn::Wait {
                turns.push(turn);
            }
        }
        assert_eq!(turns, [Turn::Keep(1)]);
        assert!(auto.settled());
        assert_eq!(auto.mode(), 1);
    }

    #[test]
    fn the_automatic_way_goes_down_the_ladder_until_a_way_gives_legs() {
        let start = Instant::now();
        let mut auto = Auto::new(0);
        let mut turns = Vec::new();
        let mut on_3_since = None;
        for now in frames(start, 10.0) {
            // Only the forced state held on its path gives legs, and only a few
            // frames after it is asked for.
            if auto.mode() == 15 && on_3_since.is_none() {
                on_3_since = Some(now);
            }
            let legs = on_3_since.is_some_and(|since| now.duration_since(since) > Duration::from_millis(300));
            let turn = auto.judge(true, true, legs, now);
            if turn != Turn::Wait {
                turns.push((turn, now.duration_since(start).as_secs_f32()));
            }
        }
        assert_eq!(turns.len(), 2, "{turns:?}");
        assert_eq!(turns[0].0, Turn::Next { from: 1, to: 15 });
        // Given up after JUDGE seconds of watching, not before.
        assert!((turns[0].1 - JUDGE).abs() < 0.1, "{turns:?}");
        assert_eq!(turns[1].0, Turn::Keep(15));
        assert_eq!(auto.mode(), 15);
        assert_eq!(auto.rung(), 1);
    }

    #[test]
    fn the_automatic_way_only_watches_a_moving_peer_with_an_order_on() {
        let start = Instant::now();
        let mut auto = Auto::new(0);
        // A peer standing still, or a double with no order yet, says nothing
        // about the way, however long it lasts.
        for (i, now) in frames(start, 6.0).into_iter().enumerate() {
            let turn = auto.judge(i % 2 == 0, i % 2 == 1, false, now);
            assert_eq!(turn, Turn::Wait);
        }
        assert_eq!(auto.mode(), 1);
        // A peer walking in bursts of half a second is watched over all of
        // them: the way is given up after three bursts or so, not never.
        let later = start + Duration::from_secs(10);
        let mut gave_up = None;
        for (i, now) in frames(later, 6.0).into_iter().enumerate() {
            let moving = (i / 13) % 2 == 0;
            if let Turn::Next { from, to } = auto.judge(true, moving, false, now) {
                gave_up = Some((from, to, now.duration_since(later).as_secs_f32()));
                break;
            }
        }
        let (from, to, at) = gave_up.expect("given up");
        assert_eq!((from, to), (1, 15));
        assert!(at > 2.0 && at < 3.5, "after about three bursts: {at}");
    }

    #[test]
    fn the_automatic_way_ends_on_the_carried_double_when_nothing_gives_legs() {
        let start = Instant::now();
        let mut auto = Auto::new(0);
        let mut tried = vec![auto.mode()];
        for now in frames(start, 20.0) {
            if let Turn::Next { to, .. } = auto.judge(true, true, false, now) {
                tried.push(to);
            }
        }
        assert_eq!(tried, LADDER);
        assert!(auto.settled());
        assert_eq!(auto.mode(), 0);
        // A double made after that starts where the last one ended up.
        let next = Auto::new(auto.rung());
        assert!(next.settled());
        assert_eq!(next.mode(), 0);
        assert_eq!(Auto::new(99).mode(), 0);
        let mid = Auto::new(2);
        assert_eq!(mid.mode(), 13);
        assert!(!mid.settled());
    }

    #[test]
    fn a_push_points_at_the_spot_in_the_doubles_own_frame() {
        let here = [10.0, 10.0, 1.0];
        // On its spot, or near enough: no push.
        assert_eq!(push(here, here, 0.3), None);
        assert_eq!(push(here, [10.1, 10.05, 1.0], 0.3), None);
        assert_eq!(push(here, [f32::NAN, 10.0, 1.0], 0.3), None);
        for h in [0.0f32, 0.7, 2.0, 3.5, 5.9] {
            let forward = [-h.sin(), h.cos()];
            let right = [h.cos(), h.sin()];
            // A spot 2 m straight ahead: all forward, none sideways.
            let ahead = [here[0] + forward[0] * 2.0, here[1] + forward[1] * 2.0, here[2]];
            let (f, dv) = push(here, ahead, h).unwrap();
            assert!(f[0].abs() < 1e-4, "{h}: {f:?}");
            assert!((f[1] - PUSH_GAIN * 2.0 / PUSH_PER_UNIT).abs() < 1e-3, "{h}: {f:?}");
            assert!((dv[0] * forward[0] + dv[1] * forward[1] - PUSH_GAIN * 2.0).abs() < 1e-3);
            // A spot 1 m to its right: all sideways.
            let side = [here[0] + right[0], here[1] + right[1], here[2]];
            let (f, _) = push(here, side, h).unwrap();
            assert!(f[1].abs() < 1e-4 && f[0] > 0.0, "{h}: {f:?}");
            // Behind it: a push back.
            let behind = [here[0] - forward[0] * 0.5, here[1] - forward[1] * 0.5, here[2]];
            assert!(push(here, behind, h).unwrap().0[1] < 0.0);
        }
        // Far off, the push is capped: never more than PUSH_MAX of extra speed.
        let (f, dv) = push(here, [here[0] + 9.0, here[1] + 9.0, here[2]], 1.0).unwrap();
        let speed = (dv[0] * dv[0] + dv[1] * dv[1]).sqrt();
        assert!((speed - PUSH_MAX).abs() < 1e-3);
        assert!(((f[0] * f[0] + f[1] * f[1]).sqrt() - PUSH_MAX / PUSH_PER_UNIT).abs() < 1e-3);
    }

    #[test]
    fn a_double_short_of_its_peers_speed_is_pushed_up_to_it() {
        let v = [0.0, 7.0, 0.0];
        // Not set off yet: most of a sprint, along the way, capped.
        let f = feed(v, 0.0);
        assert!(f[0].abs() < 1e-4 && (f[1] - (FEED_GAIN * 7.0).min(FEED_MAX)).abs() < 1e-3, "{f:?}");
        // At the peer's speed: nothing.  Faster: held back, within bounds.
        assert_eq!(feed(v, 7.0), [0.0, 0.0]);
        assert!((feed(v, 8.0)[1] + FEED_GAIN).abs() < 1e-3);
        assert!((feed(v, 30.0)[1] + FEED_BACK).abs() < 1e-3);
        // A spot that barely moves, or a reading that is no number: nothing.
        assert_eq!(feed([0.1, 0.2, 0.0], 0.0), [0.0, 0.0]);
        assert_eq!(feed(v, f32::NAN), [0.0, 0.0]);
        // On its spot but too slow: pushed all the same, forwards.
        let here = [10.0, 10.0, 1.0];
        let (force, dv) = push_with(here, here, 0.0, f, PUSH_MAX_FED).unwrap();
        assert!(force[1] > 0.0 && force[0].abs() < 1e-4);
        assert!((dv[1] - f[1]).abs() < 1e-4);
        // Behind and too slow: both, capped in all.
        let (_, dv) = push_with(here, [10.0, 19.0, 1.0], 0.0, f, PUSH_MAX_FED).unwrap();
        assert!(((dv[0] * dv[0] + dv[1] * dv[1]).sqrt() - PUSH_MAX_FED).abs() < 1e-3);
        // With nothing fed in it is `push`.
        let spot = [11.0, 12.0, 1.0];
        assert_eq!(push_with(here, spot, 0.4, [0.0; 2], PUSH_MAX), push(here, spot, 0.4));
        assert_eq!(push_with(here, here, 0.4, [0.0; 2], PUSH_MAX), None);
    }

    #[test]
    fn a_guided_double_is_only_nudged_once_it_is_up_to_speed() {
        // Setting off: not pushed at all.
        assert_eq!(gentle(0.1, 6.8), None);
        assert_eq!(gentle(3.9, 6.8), None);
        assert_eq!(gentle(f32::NAN, 1.4), None);
        // Up to speed: by a share of its own speed, never more than PUSH_MAX.
        assert!((gentle(1.4, 1.4).unwrap() - 0.42).abs() < 1e-3);
        assert!((gentle(6.0, 6.8).unwrap() - 1.8).abs() < 1e-3);
        assert_eq!(gentle(30.0, 7.0), Some(PUSH_MAX));
        // A capped push is capped in all.
        let here = [0.0, 0.0, 0.0];
        let (_, dv) = push_with(here, [0.0, 5.0, 0.0], 0.0, [0.0; 2], 0.42).unwrap();
        assert!(((dv[0] * dv[0] + dv[1] * dv[1]).sqrt() - 0.42).abs() < 1e-3);
    }

    #[test]
    fn the_lead_grows_while_the_double_is_pushed_on_and_shrinks_while_held_back() {
        let v = [1.4, 0.0, 0.0];
        let mut lead = LEAD_START[pace_index(Pace::Walk)];
        // A double that keeps falling behind is pushed forwards: its guide goes
        // further ahead, a second at a time, until the cap.
        for _ in 0..27 {
            lead = lead_step(lead, [1.0, 0.0], v, 1.0 / 27.0);
        }
        assert!((lead - (4.7 + LEAD_GAIN)).abs() < 1e-3, "{lead}");
        for _ in 0..2000 {
            lead = lead_step(lead, [3.0, 0.0], v, 0.05);
        }
        assert_eq!(lead, LEAD_MAX);
        // One ahead of its spot is pushed back: the guide comes closer, down
        // to the floor.
        for _ in 0..2000 {
            lead = lead_step(lead, [-3.0, 0.0], v, 0.05);
        }
        assert_eq!(lead, LEAD_MIN);
        // A push across the way changes nothing; nor does a standing peer, a
        // long frame counts as a short one, and a reading that is not a number
        // is no reading.
        assert_eq!(lead_step(5.0, [0.0, 2.0], v, 0.05), 5.0);
        assert_eq!(lead_step(5.0, [2.0, 0.0], [0.0, 0.0, 0.0], 0.05), 5.0);
        assert!((lead_step(5.0, [1.0, 0.0], v, 3.0) - (5.0 + LEAD_GAIN * 0.1)).abs() < 1e-4);
        assert_eq!(lead_step(5.0, [1.0, 0.0], [f32::NAN, 0.0, 0.0], 0.05), 5.0);
        // The first leads go up with the pace.
        assert!(LEAD_START[0] < LEAD_START[1] && LEAD_START[1] < LEAD_START[2]);
        assert!(LEAD_START.iter().all(|l| (LEAD_MIN..=LEAD_MAX).contains(l)));
        // And the guide goes that far ahead.
        let spot = guide_spot_at([0.0, 0.0, 2.0], v, true, 6.5);
        assert!((spot[0] - 6.5).abs() < 1e-4 && spot[1].abs() < 1e-4 && spot[2] == 2.0);
        assert_eq!(guide_spot_at([0.0, 0.0, 2.0], v, false, 6.5), [0.0, 0.0, 2.0]);
        assert_eq!(guide_spot_at([0.0, 0.0, 2.0], v, true, f32::NAN), [0.0, 0.0, 2.0]);
        // A double this far off when moving is stuck, past anything a push fixes.
        assert!(PUSH_FAR > LEAD_MAX * 0.5 && PUSH_FAR > STAND_GAP);
    }

    #[test]
    fn the_guide_walks_ahead_of_a_moving_double_and_waits_on_a_standing_one() {
        let goal = [5.0, 5.0, 1.0];
        // Standing, or a push too small to have a way: on the goal itself.
        assert_eq!(guide_spot(goal, [1.4, 0.0, 0.0], false), goal);
        assert_eq!(guide_spot(goal, [0.01, 0.01, 0.0], true), goal);
        assert_eq!(guide_spot(goal, [f32::NAN, 0.0, 0.0], true), goal);
        // Moving: GUIDE_LEAD ahead along the ground, whatever the speed, at
        // the goal's height.
        for v in [[1.4, 0.0, 0.3], [0.0, -4.2, 0.0], [4.9, 4.9, -1.0]] {
            let spot = guide_spot(goal, v, true);
            let d = ((spot[0] - goal[0]).powi(2) + (spot[1] - goal[1]).powi(2)).sqrt();
            assert!((d - GUIDE_LEAD).abs() < 1e-4, "{v:?}: {d}");
            let speed = (v[0] * v[0] + v[1] * v[1]).sqrt();
            let along = ((spot[0] - goal[0]) * v[0] + (spot[1] - goal[1]) * v[1]) / speed;
            assert!((along - GUIDE_LEAD).abs() < 1e-4);
            assert_eq!(spot[2], goal[2]);
        }
        // The double is put back before it is a whole lead behind its guide.
        assert!(GUIDE_GAP > GUIDE_LEAD && GUIDE_LEAD > 0.75);
    }

    #[test]
    fn a_lap_walks_runs_and_sprints_the_line_without_a_jump() {
        let dt = 0.01f32;
        for lap in 0..4u32 {
            let mut fastest = 0.0f32;
            let mut speeds = std::collections::BTreeSet::new();
            let mut t = 0.0;
            let mut before = along(lap, 0.0).0;
            while t + dt < LAP {
                t += dt;
                let (s, _) = along(lap, t);
                assert!((0.0..=LINE).contains(&s), "on the line at {t}: {s}");
                let v = (s - before).abs() / dt;
                fastest = fastest.max(v);
                if v > 0.1 {
                    speeds.insert((v * 10.0).round() as i32);
                }
                before = s;
            }
            assert!(fastest < 7.2, "no jump in lap {lap}: {fastest}");
            for speed in SPEEDS {
                assert!(speeds.contains(&((speed * 10.0).round() as i32)), "lap {lap} goes at {speed}: {speeds:?}");
            }
            // The end of a lap is where the next one starts.
            let end = along(lap, LAP - 0.001).0;
            let next = along(lap + 1, 0.0).0;
            assert!((end - next).abs() < 0.01, "lap {lap} ends at {end}, the next starts at {next}");
        }
    }

    #[test]
    fn the_test_double_faces_the_way_it_goes() {
        for lap in 0..2u32 {
            let dt = 0.05f32;
            let mut t = dt;
            while t < LAP {
                let (a, _) = along(lap, t - dt);
                let (b, sign) = along(lap, t);
                if (b - a).abs() > 1e-4 {
                    assert_eq!((b - a).signum(), sign, "lap {lap} at {t}");
                }
                t += dt;
            }
        }
    }

    #[test]
    fn the_line_is_laid_across_the_players_view() {
        for h in [0.0f32, 0.7, 1.5708, 3.0, 4.4, 6.0] {
            let p = [100.0, -50.0, 12.5];
            let anchor = Anchor::facing(p, h);
            let centre = anchor.centre();
            // In front of the player (a heading looks along (-sin h, cos h)),
            // and at the height of their feet.
            let ahead = [centre[0] - p[0], centre[1] - p[1]];
            assert!((ahead[0] + h.sin() * AHEAD).abs() < 1e-3 && (ahead[1] - h.cos() * AHEAD).abs() < 1e-3);
            assert_eq!(centre[2], p[2]);
            let (a, _) = anchor.pose(0.0, 1.0);
            let (b, _) = anchor.pose(LINE, 1.0);
            let length = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
            assert!((length - LINE).abs() < 1e-3);
            // Across the view: at right angles to the way the player faces.
            let across = (b[0] - a[0]) * -h.sin() + (b[1] - a[1]) * h.cos();
            assert!(across.abs() < 1e-3);
            // A double going along it looks along it, both ways.
            for sign in [1.0f32, -1.0] {
                let (_, facing) = anchor.pose(3.0, sign);
                let looks = [-facing.sin(), facing.cos()];
                let goes = [(b[0] - a[0]) / LINE * sign, (b[1] - a[1]) / LINE * sign];
                assert!((looks[0] - goes[0]).abs() < 1e-3 && (looks[1] - goes[1]).abs() < 1e-3);
                assert!((0.0..std::f32::consts::TAU).contains(&facing));
            }
        }
    }

    #[test]
    fn the_far_double_goes_the_other_way_on_a_line_further_out() {
        let p = [10.0, 20.0, 5.0];
        for h in [0.0f32, 2.0, 5.0] {
            let near = Anchor::facing(p, h);
            let far = Anchor::facing_at(p, h, AHEAD + FAR);
            let (nc, fc) = (near.centre(), far.centre());
            assert!((flat_apart(nc, p) - AHEAD).abs() < 1e-3);
            assert!((flat_apart(fc, p) - (AHEAD + FAR)).abs() < 1e-3);
            let mut t = 0.0f32;
            while t < 3.0 * LAP {
                let (a, ha, _) = near.packet_on(t, false);
                let (b, hb, _) = far.packet_on(t, true);
                // Mirror images across the middle of the view, facing apart.
                let sa = along_line(&near, a);
                let sb = along_line(&far, b);
                assert!((sa + sb - LINE).abs() < 1e-2, "at {t}: {sa} and {sb}");
                assert!((crate::glide::shortest_angle(ha - hb).abs() - std::f32::consts::PI).abs() < 1e-3);
                t += 0.37;
            }
        }
    }

    fn flat_apart(a: [f32; 3], b: [f32; 3]) -> f32 {
        ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
    }

    /// How far along `line` the point `q` is, from its first end.
    fn along_line(line: &Anchor, q: [f32; 3]) -> f32 {
        let (o, _) = line.pose(0.0, 1.0);
        (q[0] - o[0]) * line.dir[0] + (q[1] - o[1]) * line.dir[1]
    }

    #[test]
    fn a_sprinter_who_stops_is_not_put_on_a_run_first() {
        let start = Instant::now();
        let mut pacer = Pacer::new();
        let mut at = start;
        let mut x = 0.0f32;
        for i in 0..60 {
            at = start + Duration::from_millis(50 * i);
            x = 7.0 * 0.05 * i as f32;
            pacer.heard([x, 0.0, 0.0], at);
        }
        assert_eq!(pacer.pace(at), Some(Pace::Sprint));
        for i in 1..=4 {
            let then = at + Duration::from_millis(50 * i);
            pacer.heard([x, 0.0, 0.0], then);
            let pace = pacer.pace(then);
            assert!(pace == Some(Pace::Sprint) || pace.is_none(), "packet {i} after the stop: {pace:?}");
        }
    }

    #[test]
    fn the_test_double_sends_twenty_packets_a_second() {
        let anchor = Anchor::facing([0.0, 0.0, 0.0], 0.0);
        // Inside one packet's time nothing changes; the next packet has moved.
        let (a, _, stamp_a) = anchor.packet(3.001);
        let (b, _, stamp_b) = anchor.packet(3.049);
        let (c, _, stamp_c) = anchor.packet(3.051);
        assert_eq!((a, stamp_a), (b, stamp_b));
        assert!(stamp_c > stamp_b && c != b);
        assert!((stamp_c - stamp_b - 1.0 / PACKETS).abs() < 1e-4);
        // And the pacer reads the walk, the run and the sprint off them.
        let start = Instant::now();
        let mut pacer = Pacer::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut frame = 0.0f32;
        while frame < LAP {
            let (p, _, stamp) = anchor.packet(frame);
            let at = start + Duration::from_secs_f32(stamp);
            pacer.heard(p, at);
            seen.insert(format!("{:?}", pacer.pace(start + Duration::from_secs_f32(frame))));
            frame += 1.0 / 27.0; // a 27 fps script fiber
        }
        assert_eq!(
            seen.into_iter().collect::<Vec<_>>(),
            ["None", "Some(Run)", "Some(Sprint)", "Some(Walk)"]
        );
    }

    #[test]
    fn a_peer_high_over_the_ground_or_too_fast_for_legs_is_off_it() {
        // Standing, on a slope, at the top of a jump: on the ground.
        for gap in [0.2, 1.0, 1.4, 2.9] {
            assert_eq!(off_ground(Some(gap), 0.0, 0.0, false), Some(false), "{gap} m over it");
        }
        // High over it, or with no floor at all under it.
        assert_eq!(off_ground(Some(3.1), 0.0, 0.0, false), Some(true));
        assert_eq!(off_ground(Some(40.0), 0.0, 0.0, false), Some(true));
        assert_eq!(off_ground(Some(f32::INFINITY), 0.0, 0.0, false), Some(true));
        // Rising is flying too; coming down fast is a fall, whatever the speed.
        assert_eq!(off_ground(Some(40.0), 10.0, -10.0, false), Some(true));
        assert_eq!(off_ground(Some(40.0), 0.0, 2.0, false), Some(true));
        assert_eq!(off_ground(Some(40.0), 6.0, 6.0, false), Some(false));
        assert_eq!(off_ground(Some(40.0), 25.0, 25.0, false), Some(false));
        // The two heights are apart: between them a peer stays what it was.
        assert_eq!(off_ground(Some(2.5), 0.0, 0.0, false), Some(false));
        assert_eq!(off_ground(Some(2.5), 0.0, 0.0, true), Some(true));
        assert_eq!(off_ground(Some(1.9), 0.0, 0.0, true), Some(false));
        // A sprint is legs; Kerosene's noclip along the street (10 m/s) is not.
        assert_eq!(off_ground(Some(1.0), 7.5, 0.0, false), Some(false));
        assert_eq!(off_ground(Some(1.0), 10.0, 0.0, false), Some(true));
        assert_eq!(off_ground(Some(1.0), 8.6, 0.0, false), Some(false));
        assert_eq!(off_ground(Some(1.0), 8.6, 0.0, true), Some(true));
        assert_eq!(off_ground(Some(1.0), 8.0, 0.0, true), Some(false));
        // A peer already off the ground stays off it while it comes down.
        assert_eq!(off_ground(Some(40.0), 6.0, 6.0, true), Some(true));
        // Where this game knows no ground, only the speed says anything.
        assert_eq!(off_ground(None, 1.4, 0.0, false), None);
        assert_eq!(off_ground(None, 1.4, 0.0, true), None);
        assert_eq!(off_ground(None, 30.0, 0.0, false), Some(true));
        assert_eq!(off_ground(Some(f32::NAN), 1.4, 0.0, false), None);
        assert_eq!(off_ground(Some(1.0), f32::NAN, f32::NAN, false), Some(false));
    }

    #[test]
    fn what_a_look_shows_must_hold_before_a_peer_leaves_the_ground_or_lands() {
        let start = Instant::now();
        let at = |s: f32| start + Duration::from_secs_f32(s);
        let mut aloft = Aloft::new();
        assert!(!aloft.up());
        // A few looks in the air (a jump, a late packet) change nothing.
        assert_eq!(aloft.look(Some(9.0), 0.0, 10.0, at(0.0)), None);
        assert_eq!(aloft.look(Some(1.0), 0.0, 10.0, at(0.1)), None);
        assert_eq!(aloft.look(Some(9.0), 0.0, 10.0, at(0.2)), None);
        assert_eq!(aloft.look(Some(9.0), 0.0, 10.0, at(0.7)), None);
        assert_eq!(aloft.look(Some(9.0), 0.0, 10.0, at(1.15)), None);
        assert!(!aloft.up());
        // Held for a second: off the ground, said once.
        assert_eq!(aloft.look(Some(9.0), 0.0, 10.0, at(1.25)), Some(true));
        assert!(aloft.up());
        assert_eq!(aloft.look(Some(9.0), 0.0, 10.0, at(1.35)), None);
        // A look that shows nothing starts the wait over.
        assert_eq!(aloft.look(Some(1.0), 0.0, 2.0, at(2.0)), None);
        assert_eq!(aloft.look(None, 0.0, 2.0, at(2.2)), None);
        assert_eq!(aloft.look(Some(1.0), 0.0, 2.0, at(2.35)), None);
        assert_eq!(aloft.look(Some(1.0), 0.0, 2.0, at(2.6)), None);
        assert!(aloft.up());
        assert_eq!(aloft.look(Some(1.0), 0.0, 2.0, at(2.7)), Some(false));
        assert!(!aloft.up());
        // And nothing known keeps a peer what it was, for however long.
        for i in 0..100 {
            assert_eq!(aloft.look(None, 0.0, 2.0, at(3.0 + i as f32)), None);
        }
        assert!(!aloft.up());
    }

    /// A peer at height `z(t)`, `gap(t)` metres over the ground under it and
    /// going `speed(t)` m/s at `t` seconds, sending twenty packets a second
    /// and looked at every `every` seconds for `seconds`: when it was taken
    /// off the ground, and when it landed.
    fn flights(
        z: impl Fn(f32) -> f32,
        gap: impl Fn(f32) -> f32,
        speed: impl Fn(f32) -> f32,
        every: f32,
        seconds: f32,
    ) -> (Vec<f32>, Vec<f32>) {
        let start = Instant::now();
        let mut aloft = Aloft::new();
        let (mut ups, mut downs) = (Vec::new(), Vec::new());
        let mut t = 0.0f32;
        while t < seconds {
            // What the newest packet said: a twentieth of a second old at most.
            let sent = (t * PACKETS).floor() / PACKETS;
            match aloft.look(Some(gap(sent)), speed(sent), z(sent), start + Duration::from_secs_f32(t)) {
                Some(true) => ups.push(t),
                Some(false) => downs.push(t),
                None => {}
            }
            t += every;
        }
        (ups, downs)
    }

    #[test]
    fn a_flight_is_seen_in_a_second_or_so_and_its_landing_within_half_a_second() {
        for every in [0.1, 0.11, 0.037] {
            // Standing a second, straight up at 10 m/s to 31 m (Kerosene's
            // noclip), hanging there, down again at 2 m/s, standing.
            let height = |t: f32| match t {
                t if t < 1.0 => 1.0,
                t if t < 4.0 => 1.0 + 10.0 * (t - 1.0),
                t if t < 8.0 => 31.0,
                t if t < 23.0 => 31.0 - 2.0 * (t - 8.0),
                _ => 1.0,
            };
            let (ups, downs) = flights(height, height, |_| 0.0, every, 30.0);
            assert_eq!((ups.len(), downs.len()), (1, 1), "looked at every {every} s: {ups:?} {downs:?}");
            // Over 3 m at 1.2 s.
            assert!((2.2..=2.5).contains(&ups[0]), "every {every} s: up at {}", ups[0]);
            // Under 2 m at 22.5 s.
            assert!((22.8..=23.1).contains(&downs[0]), "every {every} s: down at {}", downs[0]);
        }
        // Hanging in the air from the first look on (a player met in flight).
        let (ups, downs) = flights(|_| 12.0, |_| 12.0, |_| 0.0, 0.1, 5.0);
        assert_eq!((ups.len(), downs.len()), (1, 0));
        assert!(ups[0] <= 1.15, "up at {}", ups[0]);
        // Along the street at noclip's 10 m/s, a metre over it; then stopped.
        let fast = |t: f32| if (1.0..6.0).contains(&t) { 10.0 } else { 0.0 };
        let (ups, downs) = flights(|_| 1.0, |_| 1.0, fast, 0.1, 10.0);
        assert_eq!((ups.len(), downs.len()), (1, 1));
        assert!((2.0..=2.2).contains(&ups[0]) && (6.3..=6.5).contains(&downs[0]), "{ups:?} {downs:?}");
    }

    #[test]
    fn a_fall_or_a_jump_is_not_a_flight() {
        let g = 9.81f32;
        for every in [0.1, 0.11, 0.037] {
            for roof in [3.0f32, 5.0, 10.0, 30.0, 80.0] {
                // Off the edge of a roof at one second: before that the ground
                // under the peer is the roof, after it the street.
                let z = |t: f32| if t < 1.0 { 1.0 + roof } else { (1.0 + roof - 0.5 * g * (t - 1.0) * (t - 1.0)).max(1.0) };
                let gap = |t: f32| if t < 1.0 { 1.0 } else { z(t) };
                let (ups, downs) = flights(z, gap, |_| 0.0, every, 12.0);
                assert!(ups.is_empty() && downs.is_empty(), "a {roof} m fall looked at every {every} s: {ups:?}");
                // The same with a jump off it: up first, then down.
                let z = |t: f32| {
                    if t < 1.0 { 1.0 + roof } else { (1.0 + roof + 4.4 * (t - 1.0) - 0.5 * g * (t - 1.0) * (t - 1.0)).max(1.0) }
                };
                let gap = |t: f32| if t < 1.0 { 1.0 } else { z(t) };
                let (ups, downs) = flights(z, gap, |_| 0.0, every, 12.0);
                assert!(ups.is_empty() && downs.is_empty(), "a jump off {roof} m looked at every {every} s: {ups:?}");
            }
            // A jump on the spot.
            let z = |t: f32| if t < 1.0 { 1.0 } else { 1.0 + (4.4 * (t - 1.0) - 0.5 * g * (t - 1.0) * (t - 1.0)).max(0.0) };
            let (ups, _) = flights(z, z, |_| 0.0, every, 5.0);
            assert!(ups.is_empty());
        }
        // But a peer that stops falling half way down is in the air.
        let hangs = |t: f32| (41.0 - 0.5 * g * t * t).max(20.0);
        let (ups, downs) = flights(hangs, hangs, |_| 0.0, 0.1, 8.0);
        assert_eq!((ups.len(), downs.len()), (1, 0), "{ups:?}");
        assert!((3.0..=3.4).contains(&ups[0]), "up at {}", ups[0]);
    }

    #[test]
    fn the_grounds_reading_is_used_once_it_fits_a_ped_standing_on_it() {
        // A player walking a street that is not quite level, a metre over it.
        let mut gauge = Gauge::new();
        let mut said = Vec::new();
        for i in 0..GAUGE_GOOD {
            assert!(!gauge.trusted());
            let ground = 3.0 + 0.01 * i as f32;
            said.extend(gauge.sample(ground + 1.0, Some(ground)));
        }
        assert!(gauge.trusted());
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("is used") && said[0].contains("1.00 m"), "{}", said[0]);
        // Once used it stays so, and says no more.
        assert_eq!(gauge.sample(40.0, Some(0.0)), None);
        assert_eq!(gauge.sample(40.0, None), None);
        assert!(gauge.trusted());
    }

    #[test]
    fn a_reading_that_is_not_the_ground_is_never_used() {
        // The same value wherever the player stands (a cell the game did not
        // write): it fits where the street happens to be a metre under that
        // value, and is not the ground.
        let mut gauge = Gauge::new();
        for i in 0..200 {
            let z = 1.0 + (i % 3) as f32 * 0.01;
            gauge.sample(z, Some(0.0));
        }
        assert!(!gauge.trusted());
        // Nothing found, or a ground far from the player's feet.
        let mut gauge = Gauge::new();
        let mut said = Vec::new();
        for i in 0..200 {
            let z = 20.0 + i as f32 * 0.1;
            said.extend(gauge.sample(z, if i % 2 == 0 { None } else { Some(0.5 + i as f32 * 0.01) }));
        }
        assert!(!gauge.trusted());
        // The log is told once that it is not used.
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("not used yet"), "{}", said[0]);
        // A few readings that do not fit (a jump, a kerb) do not stop the rest.
        let mut gauge = Gauge::new();
        for i in 0..20 {
            let ground = 5.0 + 0.02 * i as f32;
            let z = if i % 4 == 0 { ground + 9.0 } else { ground + 1.0 };
            gauge.sample(z, Some(ground));
        }
        assert!(gauge.trusted());
    }
}
