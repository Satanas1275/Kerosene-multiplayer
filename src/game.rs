//! The game half: ViceHook's exports, the script fiber, the local ped and the
//! puppets of the other players.
//!
//! Nothing here allocates a hook of its own: ViceHook already runs script
//! fibers, spawns peds and draws an overlay, so the mod calls its exports and
//! stays a guest. Everything the fiber reads goes to [`crate::share`]; the net
//! thread never calls a native.

use std::collections::HashMap;
use std::ffi::{CString, c_void};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::entities;
use crate::live::Live;
use crate::model;
use crate::net;
use crate::proto::{Ride, World};
use crate::share::{Command, Local, Shared, Status};

// ---- Win32 -----------------------------------------------------------------

type Module = *mut c_void;

/// `MEMORY_BASIC_INFORMATION`, for the reads the create path makes into the
/// game's own structures. Only `state` and `protect` are read here; the rest is
/// what `VirtualQuery` fills.
#[repr(C)]
#[allow(dead_code)]
struct MemoryBasicInformation {
    base: *mut c_void,
    allocation_base: *mut c_void,
    allocation_protect: u32,
    partition_id: u16,
    region_size: usize,
    state: u32,
    protect: u32,
    kind: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> Module;
    fn GetProcAddress(module: Module, name: *const u8) -> *mut c_void;
    fn GetModuleFileNameW(module: Module, out: *mut u16, size: u32) -> u32;
    fn VirtualQuery(address: *const c_void, out: *mut MemoryBasicInformation, size: usize) -> usize;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetAsyncKeyState(key: i32) -> i16;
}

// ---- ViceHook's exports ----------------------------------------------------

type ScriptMain = unsafe extern "system" fn();
type FnScriptRegister = unsafe extern "system" fn(Module, ScriptMain);
type FnScriptUnregister = unsafe extern "system" fn(Module);
type FnScriptWait = unsafe extern "system" fn(u32);
type FnNativeInit = unsafe extern "system" fn(u64);
type FnNativePush = unsafe extern "system" fn(u64);
type FnNativeCall = unsafe extern "system" fn() -> *mut u64;
type FnDrawText = unsafe extern "system" fn(*const u8, f32, f32, f32, u32, i32);
type FnDrawRect = unsafe extern "system" fn(f32, f32, f32, f32, u32);
type FnNotify = unsafe extern "system" fn(*const u8);
type FnLog = unsafe extern "system" fn(*const u8);
type FnSpawnPed = unsafe extern "system" fn(u64, Vec3, f32, *mut Entity) -> i32;
type FnKeyboard = unsafe extern "system" fn(u32, u16, u8, i32, i32, i32, i32);
type FnKeyboardRegister = unsafe extern "system" fn(FnKeyboard);
type FnBlockGameInput = unsafe extern "system" fn(u32);

struct Hook {
    script_register: FnScriptRegister,
    script_unregister: Option<FnScriptUnregister>,
    script_wait: FnScriptWait,
    native_init: FnNativeInit,
    native_push: FnNativePush,
    native_call: FnNativeCall,
    spawn_ped: FnSpawnPed,
    draw_text: FnDrawText,
    draw_rect: Option<FnDrawRect>,
    notify: Option<FnNotify>,
    log: Option<FnLog>,
    keyboard_register: Option<FnKeyboardRegister>,
    block_game_input: Option<FnBlockGameInput>,
}

impl Hook {
    /// Finds ViceHook in this process and takes the exports we need. `None`
    /// when the DLL is not loaded or is older than the SDK.
    unsafe fn resolve() -> Option<Hook> {
        let name: Vec<u16> = "ViceHook.dll".encode_utf16().chain(Some(0)).collect();
        let module = unsafe { GetModuleHandleW(name.as_ptr()) };
        if module.is_null() {
            return None;
        }
        unsafe fn symbol<T>(module: Module, name: &str) -> Option<T> {
            let name = CString::new(name).ok()?;
            let found = unsafe { GetProcAddress(module, name.as_ptr() as *const u8) };
            if found.is_null() {
                None
            } else {
                Some(unsafe { std::mem::transmute_copy(&found) })
            }
        }
        Some(Hook {
            script_register: unsafe { symbol(module, "scriptRegister") }?,
            script_unregister: unsafe { symbol(module, "scriptUnregister") },
            script_wait: unsafe { symbol(module, "scriptWait") }?,
            native_init: unsafe { symbol(module, "nativeInit") }?,
            native_push: unsafe { symbol(module, "nativePush64") }?,
            native_call: unsafe { symbol(module, "nativeCall") }?,
            spawn_ped: unsafe { symbol(module, "spawnPed") }?,
            draw_text: unsafe { symbol(module, "drawText") }?,
            draw_rect: unsafe { symbol(module, "drawRect") },
            notify: unsafe { symbol(module, "showNotification") },
            log: unsafe { symbol(module, "logLine") },
            keyboard_register: unsafe { symbol(module, "keyboardHandlerRegister") },
            block_game_input: unsafe { symbol(module, "blockGameInput") },
        })
    }
}

// ---- Value types and natives ----------------------------------------------

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Vec3 {
    x: f32,
    y: f32,
    z: f32,
    w: f32,
}

impl Vec3 {
    fn at(p: [f32; 3]) -> Vec3 {
        Vec3 { x: p[0], y: p[1], z: p[2], w: 0.0 }
    }
}

/// A script entity reference: two cells, all zero when there is none.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Entity {
    a: u64,
    b: u64,
}

impl Entity {
    fn valid(&self) -> bool {
        self.a != 0 || self.b != 0
    }

    fn cells(&self) -> [u64; 2] {
        [self.a, self.b]
    }
}

mod id {
    pub const PLAYER_PED_ID: u64 = 0x6471_F11F_F69D_8A77;
    pub const GET_ENTITY_COORDS: u64 = 0x6C66_0BB2_5792_A0F9;
    pub const GET_ENTITY_HEADING: u64 = 0x91D0_AAF8_3DCF_226A;
    pub const GET_ENTITY_HEALTH: u64 = 0x158C_3F08_7DC9_7878;
    pub const IS_PED_DEAD_OR_DYING: u64 = 0x7736_AFC7_CCE8_2124;
    /// Places the entity's own origin, not its centre: `SET_ENTITY_COORDS`
    /// lifts a ped by its size, which is what made the puppets hover.
    pub const SET_ENTITY_COORDS_NO_OFFSET: u64 = 0x53E2_5C7A_DC65_CCAE;
    pub const SET_ENTITY_VELOCITY: u64 = 0x9169_2E90_E366_4484;
    pub const SET_ENTITY_HEADING: u64 = 0xBA3B_9AE4_30D4_63F9;
    pub const DOES_ENTITY_EXIST: u64 = 0xD1F0_E988_2BD4_2914;
    pub const SET_ENTITY_VISIBLE: u64 = 0x37B2_7ED0_E86B_4B03;
    pub const SET_ENTITY_INVINCIBLE: u64 = 0x3BD9_0347_5A3C_78C9;
    pub const DELETE_ENTITY: u64 = 0x42E6_5B68_B32C_7387;
    pub const IS_ENTITY_A_PED: u64 = 0xD225_B15A_307E_896E;
    pub const IS_ENTITY_A_VEHICLE: u64 = 0xA033_13B3_3C26_950B;
    pub const IS_PED_A_PLAYER: u64 = 0x7393_4974_EDAC_B3CB;
    pub const GET_ENTITY_MODEL: u64 = 0x6DEF_2C9A_2589_560C;
    /// The game's own list of what is around a ped: they write a pointer to
    /// their managed array into the buffer, not the list itself.
    pub const GET_PED_NEARBY_PEDS: u64 = 0x8173_B594_DC07_0A03;
    pub const GET_PED_NEARBY_VEHICLES: u64 = 0x05DE_F27D_3007_9634;
    // Per-frame density multipliers: stop calling them and the city comes back.
    pub const SET_PED_DENSITY_MULTIPLIER_THIS_FRAME: u64 = 0x20E1_0293_D13A_DD21;
    pub const SET_SCENARIO_PED_DENSITY_MULTIPLIER_THIS_FRAME: u64 = 0x5E3F_C767_85AA_9EBC;
    pub const SET_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME: u64 = 0x03D8_4ECC_9F9C_8B14;
    pub const SET_RANDOM_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME: u64 = 0x6F1E_15F3_E06E_2BBB;
    pub const SET_ENTITY_AS_MISSION_ENTITY: u64 = 0xF7D1_A791_23E6_3D77;
    // Making a puppet *do* something: the engine only animates what it moves
    // itself, so a replicated ped is tasked to walk and a car is driven.
    pub const TASK_GO_STRAIGHT_TO_COORD: u64 = 0xB0E1_9074_2894_A84B;
    pub const TASK_VEHICLE_DRIVE_TO_COORD: u64 = 0x9A62_8858_1D5D_55D0;
    pub const SET_PED_INTO_VEHICLE: u64 = 0x61E3_F9C2_08A4_F29D;
    pub const SET_BLOCKING_OF_NON_TEMPORARY_EVENTS: u64 = 0x9268_240B_6075_56B2;
    pub const SET_PED_CAN_PLAY_AMBIENT_ANIMS: u64 = 0x66DA_58F1_9C8C_2ECB;
    pub const SET_ENTITY_COLLISION: u64 = 0xF6BA_C473_0990_7DF6;
    pub const SET_VEHICLE_ENGINE_ON: u64 = 0x3465_D187_49B3_05EB;
    pub const IS_PED_IN_ANY_VEHICLE: u64 = 0xE2DA_35F4_6685_4298;
    /// The vehicle a ped is sitting in (`0` when it is on foot).
    pub const GET_VEHICLE_PED_IS_USING: u64 = 0xE5D1_5782_9F6B_52FE;
    pub const REQUEST_MODEL: u64 = 0x9DB9_03CF_05D7_01C5;
    pub const HAS_MODEL_LOADED: u64 = 0x622A_2E49_ED7C_4747;
    // The world one player owns: the clock, the sky and the police.
    pub const GET_CLOCK_HOURS: u64 = 0x3D4E_6E66_37D3_0DF7;
    pub const GET_CLOCK_MINUTES: u64 = 0x47DC_2440_B1E9_DDCE;
    pub const SET_CLOCK_TIME: u64 = 0x04D2_1127_C5AD_3A60;
    pub const GET_NEXT_WEATHER_TYPE_HASH_NAME: u64 = 0x09D5_557C_AEFD_E2C9;
    pub const SET_WEATHER_TYPE: u64 = 0x01F6_A4A5_A6E8_B0E5;
    pub const GET_PLAYER_WANTED_LEVEL: u64 = 0xF674_0262_543A_CD06;
    pub const CLEAR_PLAYER_WANTED_LEVEL: u64 = 0x6D73_8559_B1B4_6693;
    /// Raises only: the wanted level is cleared before it is set again.
    pub const VI_RAISE_PLAYER_WANTED_LEVEL: u64 = 0x88C9_7E5E_37D8_2C5F;
}

unsafe fn call(hook: &Hook, native: u64, cells: &[u64]) -> *mut u64 {
    unsafe {
        (hook.native_init)(native);
        for cell in cells {
            (hook.native_push)(*cell);
        }
        (hook.native_call)()
    }
}

unsafe fn cell(hook: &Hook, native: u64, cells: &[u64]) -> u64 {
    let ret = unsafe { call(hook, native, cells) };
    if ret.is_null() {
        0
    } else {
        unsafe { *ret }
    }
}

unsafe fn entity_of(hook: &Hook, native: u64, args: &[u64]) -> Entity {
    let ret = unsafe { call(hook, native, args) };
    if ret.is_null() {
        Entity::default()
    } else {
        unsafe { Entity { a: *ret, b: *ret.add(1) } }
    }
}

unsafe fn coords(hook: &Hook, e: Entity) -> [f32; 3] {
    let [a, b] = e.cells();
    let ret = unsafe { call(hook, id::GET_ENTITY_COORDS, &[a, b, 0]) };
    if ret.is_null() {
        return [0.0; 3];
    }
    unsafe {
        let xy = *ret;
        let z = *ret.add(1);
        [
            f32::from_bits(xy as u32),
            f32::from_bits((xy >> 32) as u32),
            f32::from_bits(z as u32),
        ]
    }
}

unsafe fn heading(hook: &Hook, e: Entity) -> f32 {
    let [a, b] = e.cells();
    let bits = unsafe { cell(hook, id::GET_ENTITY_HEADING, &[a, b]) } as u32;
    f32::from_bits(bits)
}

unsafe fn health(hook: &Hook, e: Entity) -> i32 {
    let [a, b] = e.cells();
    unsafe { cell(hook, id::GET_ENTITY_HEALTH, &[a, b]) as u32 as i32 }
}

unsafe fn dead_or_dying(hook: &Hook, e: Entity) -> bool {
    let [a, b] = e.cells();
    unsafe { cell(hook, id::IS_PED_DEAD_OR_DYING, &[a, b, 0]) & 0xFF != 0 }
}

unsafe fn exists(hook: &Hook, e: Entity) -> bool {
    let [a, b] = e.cells();
    unsafe { cell(hook, id::DOES_ENTITY_EXIST, &[a, b]) & 0xFF != 0 }
}

/// Puts a ped exactly where the packet says it is.  `NO_OFFSET` is the native
/// that places the entity's own origin (a ped's feet) instead of its centre,
/// and the velocity is zeroed so gravity and momentum do not fight the packet:
/// with the offset native the ped sat its own height above the ground for ever.
unsafe fn place(hook: &Hook, e: Entity, p: [f32; 3]) {
    let [a, b] = e.cells();
    let xy = (p[0].to_bits() as u64) | ((p[1].to_bits() as u64) << 32);
    let zw = p[2].to_bits() as u64;
    unsafe {
        call(
            hook,
            id::SET_ENTITY_COORDS_NO_OFFSET,
            &[a, b, xy, zw, 0, 0, 0, (-1.0f32).to_bits() as u64],
        );
        call(hook, id::SET_ENTITY_VELOCITY, &[a, b, 0, 0]);
    }
}

unsafe fn set_heading(hook: &Hook, e: Entity, h: f32) {
    let [a, b] = e.cells();
    unsafe { call(hook, id::SET_ENTITY_HEADING, &[a, b, h.to_bits() as u64]) };
}

unsafe fn show_ped(hook: &Hook, e: Entity) {
    let [a, b] = e.cells();
    unsafe {
        // The game's own async create leaves a new ped invisible, and a
        // mission entity is not cleared away by the world's cleanup.
        call(hook, id::SET_ENTITY_AS_MISSION_ENTITY, &[a, b, 1, 1]);
        call(hook, id::SET_ENTITY_VISIBLE, &[a, b, 1]);
        call(hook, id::SET_ENTITY_INVINCIBLE, &[a, b, 1]);
    }
}

/// A ped that walks and a car that drives need the world to hold them: a
/// mission entity with no collision walks through the pavement, and one that
/// nothing is allowed to interrupt stands in the road instead of getting out
/// of a car's way.
unsafe fn give_body(hook: &Hook, e: Entity) {
    let [a, b] = e.cells();
    unsafe {
        call(hook, id::SET_ENTITY_COLLISION, &[a, b, 1, 1, 1]);
        call(hook, id::SET_BLOCKING_OF_NON_TEMPORARY_EVENTS, &[a, b, 1]);
    }
}

/// Lets a replicated ped play the game's own idle and walk animations on top
/// of the task it is given, so it does not stand there like a mannequin.
unsafe fn give_gait(hook: &Hook, ped: Entity) {
    let [a, b] = ped.cells();
    unsafe { call(hook, id::SET_PED_CAN_PLAY_AMBIENT_ANIMS, &[a, b, 1]) };
}

/// Whether `ped` is riding in something.  The host's car carries its own
/// driver, so its passengers must not also be drawn standing in the road.
unsafe fn riding(hook: &Hook, e: Entity) -> bool {
    let [a, b] = e.cells();
    unsafe { cell(hook, id::IS_PED_IN_ANY_VEHICLE, &[a, b, 0, 0]) & 0xFF != 0 }
}

/// Puts `ped` in `seat` of `car`; `-1` is the driver's.
unsafe fn sit_in(hook: &Hook, ped: Entity, car: Entity, seat: i32) {
    let [a, b] = ped.cells();
    let [v, w] = car.cells();
    unsafe { call(hook, id::SET_PED_INTO_VEHICLE, &[a, b, v, w, seat as u64]) };
}

/// The car `ped` is sitting in, if it is sitting in one.
unsafe fn vehicle_in(hook: &Hook, ped: Entity) -> Option<Entity> {
    if !unsafe { riding(hook, ped) } {
        return None;
    }
    let [a, b] = ped.cells();
    let car = unsafe { entity_of(hook, id::GET_VEHICLE_PED_IS_USING, &[a, b, 0]) };
    (car.valid() && car != ped).then_some(car)
}

/// The car this player is sitting in, as it goes on the wire.
unsafe fn ride_of(hook: &Hook, ped: Entity) -> Option<Ride> {
    let car = unsafe { vehicle_in(hook, ped) }?;
    let m = unsafe { cell(hook, id::GET_ENTITY_MODEL, &car.cells()) };
    if m == 0 {
        return None;
    }
    Some(Ride { m, p: unsafe { coords(hook, car) }, h: unsafe { heading(hook, car) } })
}

/// Turns a replicated car's engine over, so it idles, revs and sounds like the
/// car it is instead of a parked shape.
unsafe fn start_engine(hook: &Hook, car: Entity) {
    let [v, w] = car.cells();
    unsafe { call(hook, id::SET_VEHICLE_ENGINE_ON, &[v, w, 1, 1, 0]) };
}

/// `TASK_GO_STRAIGHT_TO_COORD`: the ped walks to the packet's position on its
/// own legs, so its locomotion plays.  The speed is a move-blend ratio, not
/// metres per second: 1 is a walk, 2 a jog, 3 a run.
unsafe fn task_walk(hook: &Hook, ped: Entity, to: [f32; 3], speed: f32) {
    let [a, b] = ped.cells();
    let blend = (speed / 1.4).clamp(0.5, 3.0);
    unsafe {
        call(
            hook,
            id::TASK_GO_STRAIGHT_TO_COORD,
            &[
                a,
                b,
                u64::from(to[0].to_bits()),
                u64::from(to[1].to_bits()),
                u64::from(to[2].to_bits()),
                u64::from(blend.to_bits()),
                3_000, // how long the walk may take, in game time
                0,
                0,
                u64::from(0.5f32.to_bits()),
                u64::from(0.5f32.to_bits()),
                0,
            ],
        );
    }
}

/// What the game's own traffic drives like (`786603`: normal, no shortcuts
/// through walls, obeying the road).
const DRIVING_STYLE: u64 = 786_603;

/// `TASK_VEHICLE_DRIVE_TO_COORD`: the seated driver drives the car to the
/// packet's position, so the wheels, the engine and the suspension are the
/// game's rather than a shape sliding over the tarmac.
unsafe fn task_drive(hook: &Hook, driver: Entity, car: Entity, to: [f32; 3], speed: f32) {
    let [a, b] = driver.cells();
    let [v, w] = car.cells();
    let xy = (to[0].to_bits() as u64) | ((to[1].to_bits() as u64) << 32);
    let zw = u64::from(to[2].to_bits());
    unsafe {
        call(
            hook,
            id::TASK_VEHICLE_DRIVE_TO_COORD,
            &[
                a,
                b,
                v,
                w,
                xy,
                zw,
                u64::from(speed.clamp(1.0, 30.0).to_bits()),
                0,
                0, // this vehicle's own model
                DRIVING_STYLE,
                u64::from(3.0f32.to_bits()), // how close it stops
                u64::from(0.0f32.to_bits()), // no straight-line shortcut
            ],
        );
    }
}

/// Deletes any entity: a ped, a vehicle, what this mod made.
unsafe fn delete(hook: &Hook, e: Entity) {
    if !e.valid() {
        return;
    }
    let mut reference = e;
    unsafe {
        call(hook, id::DELETE_ENTITY, &[&mut reference as *mut Entity as u64]);
    }
}

// ---- Reading the world around us -------------------------------------------
//
// `GET_PED_NEARBY_PEDS` / `_VEHICLES` do not fill the buffer they are given:
// they write a pointer to the game's own managed array in its first cell.
// Kerosene read that layout in game on 2026-12-02 — element count at qword 2,
// then 16-byte entity references from qword 5 — and every reference is checked
// with `DOES_ENTITY_EXIST` before it is used.
unsafe fn scan_managed(hook: &Hook, native: u64, who: Entity, third: Option<u64>) -> Vec<Entity> {
    let mut buf = [0u64; 8];
    let at = buf.as_mut_ptr() as u64;
    let [a, b] = who.cells();
    let mut cells = vec![a, b, at];
    if let Some(arg) = third {
        cells.push(arg);
    }
    unsafe { call(hook, native, &cells) };
    let array = buf[0];
    if array == 0 || !unsafe { readable(array, 0x30) } {
        return Vec::new();
    }
    let count = unsafe { rd64(array + 16) };
    if count == 0 || count > 512 {
        return Vec::new();
    }
    if !unsafe { readable(array + 0x28, count as usize * 16) } {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in 0..count {
        let a = unsafe { rd64(array + 0x28 + i * 16) };
        let b = unsafe { rd64(array + 0x28 + i * 16 + 8) };
        let e = Entity { a, b };
        if e.valid() {
            out.push(e);
        }
    }
    out
}

/// What one entity is, as it goes on the wire.
unsafe fn seen_of(hook: &Hook, e: Entity) -> entities::Seen {
    let model = unsafe { cell(hook, id::GET_ENTITY_MODEL, &e.cells()) };
    entities::Seen {
        m: model,
        p: unsafe { coords(hook, e) },
        h: unsafe { heading(hook, e) },
        k: if unsafe { cell(hook, id::IS_ENTITY_A_VEHICLE, &e.cells()) } & 0xFF != 0 {
            entities::VEHICLE
        } else {
            entities::PED
        },
    }
}

/// The peds and vehicles around `ped`, nearest first, within `cfg.ent_radius`.
/// Other players' peds are left out: they are drawn as their own puppets, and
/// so is the car the local player is in -- it is not the world's to hand out.
unsafe fn nearby(hook: &Hook, ped: Entity, cfg: &Config, skip: &[Entity]) -> Vec<entities::Seen> {
    let mut out: Vec<entities::Seen> = Vec::new();
    let here = unsafe { coords(hook, ped) };
    let own = unsafe { vehicle_in(hook, ped) };
    let radius = cfg.ent_radius.clamp(20.0, 300.0);
    for (native, third) in [
        (id::GET_PED_NEARBY_PEDS, Some((-1i64) as u64)),
        (id::GET_PED_NEARBY_VEHICLES, None),
    ] {
        for e in unsafe { scan_managed(hook, native, ped, third) } {
            if out.len() >= MAX_REMOTE {
                return out;
            }
            if e == ped || Some(e) == own || !unsafe { exists(hook, e) } {
                continue;
            }
            // What this mod made for the other players is not this world's:
            // sending a puppet back would draw a second copy of it over there.
            if skip.contains(&e) {
                continue;
            }
            let a_ped = unsafe { cell(hook, id::IS_ENTITY_A_PED, &e.cells()) } & 0xFF != 0;
            let a_vehicle = unsafe { cell(hook, id::IS_ENTITY_A_VEHICLE, &e.cells()) } & 0xFF != 0;
            if !a_ped && !a_vehicle {
                continue;
            }
            if a_ped && unsafe { cell(hook, id::IS_PED_A_PLAYER, &e.cells()) } & 0xFF != 0 {
                continue;
            }
            // A ped the host's world is driving is drawn by the car around it,
            // not on its own: the car brings its own driver with it.
            if a_ped && unsafe { riding(hook, e) } {
                continue;
            }
            let seen = unsafe { seen_of(hook, e) };
            if seen.m == 0 || apart(here, seen.p) > radius {
                continue;
            }
            out.push(seen);
        }
    }
    out.sort_by(|a, b| {
        apart(here, a.p).total_cmp(&apart(here, b.p))
    });
    out.truncate(MAX_REMOTE);
    out
}

/// The most entities one neighbourhood can carry: the packet has to stay
/// small, and a client has to be able to draw them.
const MAX_REMOTE: usize = 24;

/// Holds the game's own pedestrians and traffic at zero for this frame, so a
/// client draws the host's street instead of a second copy of its own.  The
/// natives are per-frame: stop calling them and the city comes back on its own.
unsafe fn quiet_city(hook: &Hook) {
    let zero = u64::from(0.0f32.to_bits());
    unsafe {
        call(hook, id::SET_PED_DENSITY_MULTIPLIER_THIS_FRAME, &[zero]);
        call(hook, id::SET_SCENARIO_PED_DENSITY_MULTIPLIER_THIS_FRAME, &[zero]);
        call(hook, id::SET_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME, &[zero]);
        call(hook, id::SET_RANDOM_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME, &[zero]);
    }
}

fn apart(a: [f32; 3], b: [f32; 3]) -> f32 {
    let (dx, dy, dz) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
    (dx * dx + dy * dy + dz * dz).sqrt()
}

// ---- The game's own ped create ---------------------------------------------
//
// ViceHook's `spawnPed` finds the calling script program through the game's TLS
// block at gs:[0x58][16]. On this build the game keeps it on another slot, so
// the call comes back FALSE every time (Kerosene ran into the same wall and
// wrote the sequence itself, `src/spawn.cpp`). This is that sequence, for the
// one build ViceHook supports: find the program on any TLS slot, take the ped
// create-task token of its type table, call the game's async create native,
// hold the task, wait for status 5, read the entity out of it and let go.
// Nothing is hooked and nothing is allocated: the mod stays a guest.
mod create {
    use super::*;

    /// The game's PE timestamp: the only build ViceHook supports (1.0.2.1).
    const BUILD: u32 = 1_794_606_036;
    /// The engine's strong-handle helpers (Kerosene's numbers, build 1.0.2.1).
    const PIN_RVA: u64 = 0x381_A110;
    const UNPIN_RVA: u64 = 0x205_D410;
    /// The ped and vehicle create-task types, and the game's async create
    /// natives (Kerosene's `spawn.cpp`, read off build 1.0.2.1).
    const PED_TASK: u64 = 0x50C4_00F3_3D4A_0D55;
    const VEHICLE_TASK: u64 = 0xB160_382E_3F59_FF92;
    const CREATE_PED: u64 = 0x84FA_C91E_D5FE_7B56;
    const CREATE_VEHICLE: u64 = 0xE964_9529_58DE_F7B3;
    /// A create still running after this is left held, never released.
    const MAX_FRAMES: u32 = 300;

    type FnStrong = unsafe extern "system" fn(*mut u64, *mut c_void);

    /// Where the game image is, which TLS slot its script program lives on and
    /// the create-task token: learned once, then reused for every spawn.
    pub struct Spawner {
        image: Option<(u64, u64)>,
        slot: i32,
        token: Option<(u64, u32)>,
        vehicle_token: Option<(u64, u32)>,
    }

    impl Default for Spawner {
        fn default() -> Spawner {
            Spawner::new()
        }
    }

    impl Spawner {
        pub fn new() -> Spawner {
            Spawner { image: None, slot: -1, token: None, vehicle_token: None }
        }

        /// A ped of `key` at `p`: the game's own create path, else ViceHook's.
        pub fn ped(&mut self, hook: &Hook, key: u64, p: [f32; 3], heading: f32) -> Result<Entity, String> {
            match unsafe { self.create(hook, key, p, heading) } {
                Ok(entity) => Ok(entity),
                Err(why) => {
                    let mut entity = Entity::default();
                    let ok = unsafe { (hook.spawn_ped)(key, Vec3::at(p), heading, &mut entity) };
                    if ok != 0 && entity.valid() {
                        Ok(entity)
                    } else {
                        Err(why)
                    }
                }
            }
        }

        unsafe fn create(&mut self, hook: &Hook, key: u64, p: [f32; 3], heading: f32) -> Result<Entity, String> {
            let Some((lo, _)) = (unsafe { self.image() }) else {
                return Err("the game image was not found".into());
            };
            let pe = unsafe { rd32(lo + 0x3C) } as u64;
            let build = unsafe { rd32(lo + pe + 8) };
            if build != BUILD {
                return Err(format!("build {build} has no create table"));
            }
            let program = unsafe { self.program() };
            if program == 0 {
                return Err("no script program on any TLS slot".into());
            }
            let token = unsafe { self.token(program) };
            if token == 0 {
                return Err("this script program has no ped task type".into());
            }
            // The cells the game's own scripts pass (Kerosene's spawn.cpp):
            // model, position (two cells), heading, three flags, -15793149 as a
            // u32, two zero cells, then the type token.
            let mut cells = [0u64; 14];
            cells[0] = key;
            cells[1] = u64::from(p[0].to_bits()) | (u64::from(p[1].to_bits()) << 32);
            cells[2] = u64::from(p[2].to_bits());
            cells[3] = u64::from(heading.to_bits());
            cells[4] = 1;
            cells[6] = 1;
            cells[9] = u64::from((-15_793_149i32) as u32);
            cells[10] = 1;
            cells[13] = u64::from(token);
            unsafe { (hook.native_init)(CREATE_PED) };
            for cell in cells {
                unsafe { (hook.native_push)(cell) };
            }
            let ret = unsafe { (hook.native_call)() };
            let task = if ret.is_null() { 0 } else { unsafe { *ret } };
            unsafe { self.finish(hook, task) }
        }

        /// Holds the task, waits for it to finish and takes the entity out.
        unsafe fn finish(&mut self, hook: &Hook, task: u64) -> Result<Entity, String> {
            if task == 0 || !unsafe { readable(task, 0x40) } {
                return Err("the create native returned no task".into());
            }
            let Some((lo, _)) = (unsafe { self.image() }) else {
                return Err("the game image was not found".into());
            };
            let pin: FnStrong = unsafe { std::mem::transmute(lo + PIN_RVA) };
            let unpin: FnStrong = unsafe { std::mem::transmute(lo + UNPIN_RVA) };
            let mut holder = [0u64; 4];
            unsafe { pin(holder.as_mut_ptr(), task as *mut c_void) };
            let handle = holder[0] as u32;
            if handle == 0 {
                return Err("the task could not be held".into());
            }
            for _ in 0..MAX_FRAMES {
                let at = unsafe { self.resolve(handle) };
                if at != 0
                    && unsafe { readable(at, 0x40) }
                    && (unsafe { rd64(at + 16) } >> 16) & 0xFF == 5
                {
                    let error = unsafe { rd64(at + 32) };
                    let entity = Entity { a: unsafe { rd64(at + 40) }, b: unsafe { rd64(at + 48) } };
                    unsafe { unpin(holder.as_mut_ptr(), std::ptr::null_mut()) };
                    if error != 0 {
                        return Err("the game refused it".into());
                    }
                    return if entity.valid() {
                        Ok(entity)
                    } else {
                        Err("the task finished with no entity".into())
                    };
                }
                unsafe { (hook.script_wait)(0) };
            }
            // Releasing a running task corrupted the heap in ViceHook's tests:
            // leave it held.
            Err(format!("not done after {MAX_FRAMES} frames"))
        }

        /// Where the task's object is now: a strong handle moves with the GC.
        unsafe fn resolve(&mut self, handle: u32) -> u64 {
            if self.slot < 0 {
                return 0;
            }
            let block = unsafe { rd64(teb() + u64::from(self.slot as u32) * 8) };
            if block == 0 {
                return 0;
            }
            let heap = unsafe { rd64(block + 0x1470) };
            if heap == 0 {
                return 0;
            }
            let slots = unsafe { rd64(heap + 0x1610) };
            let stride = unsafe { rd32(heap + 0x161C) } as u64;
            if slots == 0 || stride == 0 {
                return 0;
            }
            let found = unsafe { rd64(slots + u64::from((handle >> 4) & 0xFF_FFFF) * stride) };
            found & 0x00FF_FFFF_FFFF_FFFF
        }

        /// The script program of the calling fiber, on whichever TLS slot it is.
        unsafe fn program(&mut self) -> u64 {
            if self.slot >= 0
                && let Some(program) = unsafe { self.program_via(self.slot) }
            {
                return program;
            }
            for slot in 0..128 {
                if let Some(program) = unsafe { self.program_via(slot) } {
                    self.slot = slot;
                    return program;
                }
            }
            0
        }

        unsafe fn program_via(&mut self, slot: i32) -> Option<u64> {
            let (lo, hi) = (unsafe { self.image() })?;
            let block = unsafe { rd64(teb() + u64::from(slot as u32) * 8) };
            let context = if block == 0 { 0 } else { unsafe { rd64(block + 0x1478) } };
            let vtable = if context == 0 { 0 } else { unsafe { rd64(context) } };
            if vtable < lo || vtable >= hi {
                return None;
            }
            let fourth = unsafe { rd64(vtable + 0x20) };
            if fourth < lo || fourth >= hi {
                return None;
            }
            let ask: unsafe extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(fourth) };
            let program = unsafe { ask(context) };
            if program == 0 {
                return None;
            }
            let count = unsafe { rd32(program + 0x144) };
            if count == 0 || count > 64 || !unsafe { readable(rd64(program + 0x148), 24) } {
                return None;
            }
            Some(program)
        }

        /// The ped create-task token, cached per program: the table is big.
        unsafe fn token(&mut self, program: u64) -> u32 {
            if let Some((cached, token)) = self.token
                && cached == program
            {
                return token;
            }
            let token = unsafe { token_of(program, PED_TASK) };
            if token != 0 {
                self.token = Some((program, token));
            }
            token
        }

        /// Where the game image is, read from the main module's PE header.
        unsafe fn image(&mut self) -> Option<(u64, u64)> {
            if let Some(range) = self.image {
                return Some(range);
            }
            let base = unsafe { GetModuleHandleW(std::ptr::null()) } as u64;
            if base == 0 {
                return None;
            }
            let pe = unsafe { rd32(base + 0x3C) } as u64;
            if pe == 0 {
                return None;
            }
            let size = unsafe { rd32(base + pe + 0x18 + 0x38) } as u64;
            if size == 0 {
                return None;
            }
            let range = (base, base + size);
            self.image = Some(range);
            Some(range)
        }

        /// A vehicle of `key` at `p`, through the game's own async create.
        pub fn vehicle(&mut self, hook: &Hook, key: u64, p: [f32; 3], heading: f32) -> Result<Entity, String> {
            unsafe { self.new_vehicle(hook, key, p, heading) }
        }

        unsafe fn new_vehicle(&mut self, hook: &Hook, key: u64, p: [f32; 3], heading: f32) -> Result<Entity, String> {
            let Some((lo, _)) = (unsafe { self.image() }) else {
                return Err("the game image was not found".into());
            };
            let pe = unsafe { rd32(lo + 0x3C) } as u64;
            if unsafe { rd32(lo + pe + 8) } != BUILD {
                return Err("this build has no create table".into());
            }
            let program = unsafe { self.program() };
            if program == 0 {
                return Err("no script program on any TLS slot".into());
            }
            let token = unsafe { self.token_for(program, VEHICLE_TASK) };
            if token == 0 {
                return Err("this script program has no vehicle task type".into());
            }
            // Kerosene's cells for a vehicle (spawn.cpp): model, two zeros, -1
            // in the high half, position, heading, 0x10100, two zeros, -1.0f
            // in the high half, two zeros, then the type token.
            let mut cells = [0u64; 14];
            cells[0] = key;
            cells[3] = 0xFFFF_FFFF_0000_0000;
            cells[4] = u64::from(p[0].to_bits()) | (u64::from(p[1].to_bits()) << 32);
            cells[5] = u64::from(p[2].to_bits());
            cells[6] = u64::from(heading.to_bits());
            cells[7] = 0x0100_0100;
            cells[10] = 0xBF80_0000_0000_0000;
            cells[13] = u64::from(token);
            unsafe { (hook.native_init)(CREATE_VEHICLE) };
            for cell in cells {
                unsafe { (hook.native_push)(cell) };
            }
            let ret = unsafe { (hook.native_call)() };
            let task = if ret.is_null() { 0 } else { unsafe { *ret } };
            unsafe { self.finish(hook, task) }
        }

        /// The vehicle create-task token, cached per program like the ped one.
        unsafe fn token_for(&mut self, program: u64, hash: u64) -> u32 {
            if hash == PED_TASK {
                return unsafe { self.token(program) };
            }
            if let Some((cached, token)) = self.vehicle_token
                && cached == program
            {
                return token;
            }
            let token = unsafe { token_of(program, hash) };
            if token != 0 {
                self.vehicle_token = Some((program, token));
            }
            token
        }
    }

    /// The create-task token of `hash` in the script program's type table.
    unsafe fn token_of(program: u64, hash: u64) -> u32 {
        let table = unsafe { rd64(program + 0x148) };
        let count = unsafe { rd32(program + 0x144) };
        for index in 0..count.min(64) {
            let entry = table + u64::from(index) * 24;
            if !unsafe { readable(entry, 24) } {
                break;
            }
            let records = unsafe { rd64(rd64(entry) + 0x30) };
            let first = unsafe { rd32(entry + 0x10) };
            let end = unsafe { rd32(entry + 0x14) };
            if records == 0 || end <= first || end - first > 200_000 {
                continue;
            }
            let mut at = first;
            while at < end {
                let n = (end - at).min(1024);
                let block = records + u64::from(at - first) * 136;
                if !unsafe { readable(block, n as usize * 136) } {
                    break;
                }
                for t in 0..n {
                    if unsafe { rd64(block + u64::from(t) * 136 + 0x10) } == hash {
                        return at + t;
                    }
                }
                at += n;
            }
        }
        0
    }

    /// The game's TLS block of this OS thread: fibers move between threads at
    /// WAIT, so it is read every time rather than kept.
    fn teb() -> u64 {
        let block: u64;
        unsafe {
            std::arch::asm!("mov {}, qword ptr gs:[0x58]", out(reg) block, options(nostack, readonly));
        }
        block
    }
}

/// Whether every page of `p..p+n` is committed and readable.
unsafe fn readable(p: u64, n: usize) -> bool {
    const MEM_COMMIT: u32 = 0x1000;
    const PAGE_GUARD: u32 = 0x100;
    const PAGE_NOACCESS: u32 = 0x01;
    /// Every protection that allows a read.
    const READABLE: u32 = 0xEE;
    if p < 0x1_0000 {
        return false;
    }
    let Some(end) = p.checked_add(n as u64) else {
        return false;
    };
    let mut page = p & !0xFFF;
    while page < end {
        let mut info = std::mem::MaybeUninit::<MemoryBasicInformation>::zeroed();
        let got = unsafe { VirtualQuery(page as *const c_void, info.as_mut_ptr(), std::mem::size_of::<MemoryBasicInformation>()) };
        let info = unsafe { info.assume_init() };
        if got == 0
            || info.state != MEM_COMMIT
            || info.protect & (PAGE_GUARD | PAGE_NOACCESS) != 0
            || info.protect & READABLE == 0
        {
            return false;
        }
        page = page.saturating_add(0x1000);
    }
    true
}

unsafe fn rd64(p: u64) -> u64 {
    if unsafe { readable(p, 8) } {
        unsafe { (p as *const u64).read_unaligned() }
    } else {
        0
    }
}

unsafe fn rd32(p: u64) -> u32 {
    if unsafe { readable(p, 4) } {
        unsafe { (p as *const u32).read_unaligned() }
    } else {
        0
    }
}

// ---- The mod's own state ---------------------------------------------------

static HOOK: OnceLock<Hook> = OnceLock::new();
static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();
static CONFIG: OnceLock<Config> = OnceLock::new();
static LIVE: OnceLock<Arc<Live>> = OnceLock::new();
static HUD: AtomicBool = AtomicBool::new(true);

// ---- The menu --------------------------------------------------------------
//
// Key `1` opens the mod's own page: the switch, the name, creating a private or
// a public lobby, joining either kind, and hiding the status line.  Kerosene's
// Multiplayer tab stays what it was; this one just does more, and both can be
// open at once without interfering (they only share the settings file).
//
// While the page is up it keeps the keyboard from the game (ViceHook's
// blockGameInput), so the arrows do not walk the character and Enter does not
// fire.  ViceHook hands the keys to plugins before that screen, which is why
// they are read from its handler and not from GetAsyncKeyState: once input is
// blocked, the system's key state answers "nothing" to everyone but ViceHook.

/// Which page the menu shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Root,
    Public,
}

/// The line being typed into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edit {
    Name,
    Code,
}

/// The menu's own state.  It is only ever touched by the script fiber.
struct Menu {
    open: bool,
    page: Page,
    cursor: usize,
    editing: Option<Edit>,
    /// What is being typed, while `editing` is set.
    text: String,
    /// The name we play under; empty lets the node pick one.
    name: String,
    /// A line the menu says back: a bad code, a lobby that is full.
    note: String,
    /// Last key state, so a key counts once per press and not once per frame.
    keys: [bool; 256],
    /// Whether the keyboard was kept from the game on the last frame: after the
    /// page closes, it stays the page's until the keys it used are let go.
    linger: bool,
}

impl Menu {
    const fn new() -> Menu {
        Menu {
            open: false,
            page: Page::Root,
            cursor: 0,
            editing: None,
            text: String::new(),
            name: String::new(),
            note: String::new(),
            keys: [false; 256],
            linger: false,
        }
    }
}

static MENU: Mutex<Menu> = Mutex::new(Menu::new());

/// The key held down to show the player list, as a virtual-key code (`0`: no
/// key).  Set from `players_key` when the mod boots.
static LIST_KEY: AtomicU32 = AtomicU32::new(0);
static LAST_NOTE: Mutex<String> = Mutex::new(String::new());
static LAST_SPAWN: Mutex<String> = Mutex::new(String::new());

// ---- Making a puppet move itself ------------------------------------------
//
// A puppet that is only placed every packet slides: the model has no gait.  The
// engine animates what it moves itself, so a replicated ped is given a walk task
// to the packet's position and a replicated car is given a driver and a drive
// task -- the packets steer instead of carrying.  Placement is what is left for
// what the game cannot walk its way out of: a teleport, a ped stuck behind a
// wall, a car that ended up where a driver cannot get out of.

/// How far a walking puppet may be from the packet's position before it is put
/// there: past this, walking the error away would take longer than hiding it.
const WALK_RESYNC: f32 = 6.0;
/// How far a packet must have moved before the ped is tasked again: re-tasking
/// every frame would restart the gait every frame.
const WALK_STEP: f32 = 0.45;
/// The shortest time between two walk tasks.
const WALK_COMMAND: Duration = Duration::from_millis(220);
/// How long a ped may make no progress before it is put where it should be.
const WALK_STUCK: Duration = Duration::from_millis(1600);
/// The same, for a car that is no longer on its way.
const DRIVE_RESYNC: f32 = 15.0;
const DRIVE_STEP: f32 = 2.0;
const DRIVE_COMMAND: Duration = Duration::from_millis(400);
const DRIVE_STUCK: Duration = Duration::from_millis(2500);
/// The driver's seat of a vehicle.
const DRIVER_SEAT: i32 = -1;
/// The ped a replicated car is driven by: an ambient one, so a street full of
/// the host's traffic does not fill up with protagonists.
const DRIVER_MODEL: &str = "a_m_y_skater_01";

/// Where a puppet was last told to go, and how that is going.
#[derive(Debug, Clone, Copy)]
struct Walk {
    /// The position of the last task.
    to: [f32; 3],
    /// When that task was given.
    at: Instant,
    /// The smallest gap seen since: a gap that stops shrinking is a ped behind
    /// a wall, or a car against a kerb.
    gap: f32,
    /// When that gap last got smaller.
    since: Instant,
}

impl Walk {
    fn new(p: [f32; 3], now: Instant) -> Walk {
        Walk { to: p, at: now, gap: f32::MAX, since: now }
    }

    /// A new start: the progress tracker begins again from here.
    fn commanded(&mut self, to: [f32; 3], gap: f32, now: Instant) {
        self.to = to;
        self.at = now;
        self.gap = gap;
        self.since = now;
    }
}

/// Walks a ped towards `to`, or puts it there when walking cannot close the gap.
unsafe fn walk_to(
    hook: &Hook,
    ped: Entity,
    to: [f32; 3],
    h: f32,
    walk: &mut Walk,
    speed: f32,
    now: Instant,
) {
    let here = unsafe { coords(hook, ped) };
    let gap = apart(here, to);
    let stuck = gap > 2.0 && now.duration_since(walk.since) > WALK_STUCK;
    if gap > WALK_RESYNC || stuck {
        unsafe {
            place(hook, ped, to);
            set_heading(hook, ped, h);
        }
        walk.commanded(to, gap, now);
        return;
    }
    if gap + 0.25 < walk.gap {
        walk.gap = gap;
        walk.since = now;
    }
    // Close enough to be standing in it: only the facing is left to copy.
    if gap < 1.0 {
        unsafe { set_heading(hook, ped, h) };
        return;
    }
    if apart(walk.to, to) > WALK_STEP && now.duration_since(walk.at) > WALK_COMMAND {
        unsafe { task_walk(hook, ped, to, speed) };
        walk.to = to;
        walk.at = now;
    }
}

/// Seats a driver in a replicated car, once, and lets it drive; a car whose
/// model never streams in, or a lobby with `drivers=0`, keeps being carried.
unsafe fn seat_driver(
    hook: &Hook,
    stream: &mut Stream,
    spawner: &mut create::Spawner,
    remote: &mut Remote,
    cfg: &Config,
    now: Instant,
) {
    if !cfg.drivers || remote.driver.is_some() || now < remote.driver_retry {
        return;
    }
    remote.driver_retry = now + Duration::from_secs(3);
    let Ok(key) = model::key_of(DRIVER_MODEL) else { return };
    if !unsafe { stream.ready(hook, key, now) } {
        return;
    }
    match spawner.ped(hook, key, remote.seen.p, remote.seen.h) {
        Ok(ped) => {
            unsafe {
                show_ped(hook, ped);
                give_body(hook, ped);
                give_gait(hook, ped);
                sit_in(hook, ped, remote.entity, DRIVER_SEAT);
            }
            remote.driver = Some(ped);
            log_line(hook, &format!("driver {DRIVER_MODEL} seated in 0x{key:016X}"));
        }
        Err(why) => spawn_note(hook, &format!("driver {DRIVER_MODEL}: {why}")),
    }
}

/// Drives, or carries, one of the host's cars: the driver follows the packets
/// until the two worlds have drifted further than a car can make up.
unsafe fn drive_to(hook: &Hook, remote: &mut Remote, dt: f32, now: Instant) {
    let car = remote.entity;
    let Some(driver) = remote.driver else {
        // No driver, so nothing animates it: ease it along as before.
        let k = (dt * 12.0).min(1.0);
        for i in 0..3 {
            remote.p[i] += (remote.seen.p[i] - remote.p[i]) * k;
        }
        let delta = shortest_angle(remote.seen.h - remote.h);
        remote.h = (remote.h + delta * k).rem_euclid(std::f32::consts::TAU);
        unsafe {
            place(hook, car, remote.p);
            set_heading(hook, car, remote.h);
        }
        return;
    };
    let here = unsafe { coords(hook, car) };
    let gap = apart(here, remote.seen.p);
    let stuck = gap > 6.0 && now.duration_since(remote.walk.since) > DRIVE_STUCK;
    if gap > DRIVE_RESYNC || stuck {
        unsafe {
            place(hook, car, remote.seen.p);
            set_heading(hook, car, remote.seen.h);
        }
        remote.walk.commanded(remote.seen.p, gap, now);
        return;
    }
    if gap + 0.5 < remote.walk.gap {
        remote.walk.gap = gap;
        remote.walk.since = now;
    }
    if apart(remote.walk.to, remote.seen.p) > DRIVE_STEP
        && now.duration_since(remote.walk.at) > DRIVE_COMMAND
    {
        unsafe { task_drive(hook, driver, car, remote.seen.p, remote.speed) };
        remote.walk.to = remote.seen.p;
        remote.walk.at = now;
    }
}

/// How hard a peer's car is pulled onto the packets' position each second, and
/// how far ahead of the last packet the car is aimed.
const RIDE_EASE: f32 = 10.0;
const RIDE_LOOK: f32 = 0.5;

/// A peer in a car: makes the car once, sits the puppet in it, and drives the
/// car to where the packets say -- aimed at where it is going, not where it
/// was, so four packets a second do not read as four jumps.
unsafe fn ride_along(
    hook: &Hook,
    stream: &mut Stream,
    spawner: &mut create::Spawner,
    puppet: &mut Puppet,
    ride: Ride,
    dt: f32,
    now: Instant,
) {
    if puppet.ride_model != 0 && puppet.ride_model != ride.m {
        // Another car: the old one is not this player's any more.
        if let Some(car) = puppet.ride.take() {
            unsafe { delete(hook, car) };
        }
    }
    puppet.ride_model = ride.m;
    // The game forgets what it streams out: a car that is gone is made again.
    if let Some(car) = puppet.ride
        && !unsafe { exists(hook, car) }
    {
        puppet.ride = None;
    }
    if puppet.ride.is_none() {
        if !unsafe { stream.ready(hook, ride.m, now) } {
            return;
        }
        match spawner.vehicle(hook, ride.m, ride.p, ride.h) {
            Ok(car) => {
                unsafe {
                    show_ped(hook, car);
                    give_body(hook, car);
                    start_engine(hook, car);
                    sit_in(hook, puppet.entity, car, DRIVER_SEAT);
                }
                puppet.ride = Some(car);
                puppet.p = ride.p;
                puppet.h = ride.h;
                puppet.to = ride.p;
                puppet.to_h = ride.h;
                puppet.seen_at = now;
                puppet.vel = [0.0; 3];
                log_line(hook, &format!("peer's car 0x{:016X}", ride.m));
            }
            Err(why) => spawn_note(hook, &format!("peer's car 0x{:016X}: {why}", ride.m)),
        }
        return;
    }
    let Some(car) = puppet.ride else { return };
    if ride.p != puppet.to || ride.h != puppet.to_h {
        // A new packet: where it went, over how long, is how fast it goes.
        let took = now.duration_since(puppet.seen_at).as_secs_f32().max(1.0e-3);
        for i in 0..3 {
            puppet.vel[i] = ((ride.p[i] - puppet.to[i]) / took).clamp(-60.0, 60.0);
        }
        puppet.to = ride.p;
        puppet.to_h = ride.h;
        puppet.seen_at = now;
    }
    let ahead = now.duration_since(puppet.seen_at).as_secs_f32().min(RIDE_LOOK);
    let k = (dt * RIDE_EASE).min(1.0);
    for i in 0..3 {
        let goal = puppet.to[i] + puppet.vel[i] * ahead;
        puppet.p[i] += (goal - puppet.p[i]) * k;
    }
    puppet.h = (puppet.h + shortest_angle(puppet.to_h - puppet.h) * k)
        .rem_euclid(std::f32::consts::TAU);
    unsafe {
        place(hook, car, puppet.p);
        set_heading(hook, car, puppet.h);
        // A crash can throw the driver out; put it back, or the car drives on
        // with nobody in it.
        if !riding(hook, puppet.entity) {
            sit_in(hook, puppet.entity, car, DRIVER_SEAT);
        }
    }
}

/// A remote player drawn in this world.
struct Puppet {
    entity: Entity,
    p: [f32; 3],
    h: f32,
    retry: Instant,
    /// What the puppet was last told to walk towards.
    walk: Walk,
    /// The car this player is sitting in, when one was made for it.
    ride: Option<Entity>,
    /// The model that car was made of, so a different car replaces it.
    ride_model: u64,
    /// Where the last packet put the car, which way, and when it arrived: the
    /// gap between two packets is what says how fast it is going.
    to: [f32; 3],
    to_h: f32,
    seen_at: Instant,
    vel: [f32; 3],
}

/// A puppet drawn for one of the host's own peds or vehicles: what it looked
/// like in the last packet, and where it is drawn.
struct Remote {
    entity: Entity,
    p: [f32; 3],
    h: f32,
    seen: entities::Seen,
    retry: Instant,
    /// The walk or drive task in flight.
    walk: Walk,
    /// The ped seated in a replicated car, when one was made.
    driver: Option<Entity>,
    /// When to try seating a driver again.
    driver_retry: Instant,
    /// How fast the last packet says it was going, in metres per second.
    speed: f32,
}

/// Takes a client's copy of one of the host's entities away: the car and the
/// ped sitting in it.
unsafe fn retire(hook: &Hook, remote: &mut Remote) {
    unsafe {
        delete(hook, remote.entity);
        if let Some(driver) = remote.driver.take() {
            delete(hook, driver);
        }
    }
    remote.entity = Entity::default();
}

/// The models the puppets need in memory, asked for once a second until the
/// game reports them streamed in.
#[derive(Default)]
struct Stream {
    loaded: HashMap<u64, bool>,
    asked: HashMap<u64, Instant>,
}

impl Stream {
    /// Whether `key` is in memory, asking for it when it is not.
    unsafe fn ready(&mut self, hook: &Hook, key: u64, now: Instant) -> bool {
        if key == 0 {
            return false;
        }
        if self.loaded.get(&key).copied().unwrap_or(false) {
            return true;
        }
        let ask = self.asked.entry(key).or_insert(now);
        if now >= *ask {
            *ask = now + Duration::from_secs(1);
            unsafe { call(hook, id::REQUEST_MODEL, &[key, 0]) };
        }
        let loaded = unsafe { cell(hook, id::HAS_MODEL_LOADED, &[key]) } & 0xFF != 0;
        if loaded {
            self.loaded.insert(key, true);
        }
        loaded
    }
}

/// Why the host's neighbourhood stops being copied.
const HEARD_EVERY: Duration = Duration::from_secs(4);

/// The peds and vehicles of the lobby's world.  The host reads what is around
/// it and sends it; a client drops its own and rebuilds the host's.
struct Neighbourhood {
    tracker: entities::Tracker,
    puppets: HashMap<usize, Remote>,
    stream: Stream,
    /// When the host last said what it has.
    heard: Option<Instant>,
    /// When we last read our own neighbourhood.
    next_read: Instant,
}

impl Neighbourhood {
    fn new() -> Neighbourhood {
        Neighbourhood {
            tracker: entities::Tracker::new(),
            puppets: HashMap::new(),
            stream: Stream::default(),
            heard: None,
            next_read: Instant::now(),
        }
    }

    /// The host's half: what is around us, for the clients.
    unsafe fn publish(&mut self, hook: &Hook, shared: &Shared, ped: Entity, cfg: &Config, now: Instant, skip: &[Entity]) {
        if !cfg.entities || now < self.next_read {
            return;
        }
        self.next_read = now + Duration::from_millis(1000 / cfg.ent_hz.clamp(1, 10) as u64);
        if shared.status().role != "host" || !ped.valid() {
            shared.set_local_remotes(None);
            return;
        }
        shared.set_local_remotes(Some(unsafe { nearby(hook, ped, cfg, skip) }));
    }

    /// The client's half: the host's peds and vehicles, spawned and moved.
    unsafe fn follow(
        &mut self,
        hook: &Hook,
        spawner: &mut create::Spawner,
        shared: &Shared,
        cfg: &Config,
        dt: f32,
        now: Instant,
    ) {
        if !cfg.entities {
            return;
        }
        // The client's own city goes quiet only while the host's world is
        // actually coming in: alone, or with the host gone, it is its own again.
        let hearing = self.heard.map(|at| now.duration_since(at) < HEARD_EVERY).unwrap_or(false);
        if !cfg.local_population && hearing {
            unsafe { quiet_city(hook) };
        }
        match shared.remotes() {
            Some(list) => {
                self.heard = Some(now);
                for change in self.tracker.step(&list) {
                    match change {
                        entities::Change::Born(at) => {
                            let Some(slot) = self.tracker.slot(at) else { continue };
                            self.puppets.insert(
                                at,
                                Remote {
                                    entity: Entity::default(),
                                    p: slot.seen.p,
                                    h: slot.seen.h,
                                    seen: slot.seen,
                                    retry: now,
                                    walk: Walk::new(slot.seen.p, now),
                                    driver: None,
                                    driver_retry: now,
                                    speed: 1.0,
                                },
                            );
                        }
                        entities::Change::Moved(at) => {
                            let Some(slot) = self.tracker.slot(at) else { continue };
                            if let Some(remote) = self.puppets.get_mut(&at) {
                                // How fast the host's world has it going, from
                                // the distance between two packets.
                                let gone = apart(remote.seen.p, slot.seen.p);
                                remote.speed =
                                    (gone * cfg.ent_hz.clamp(1, 10) as f32).clamp(1.0, 14.0);
                                remote.seen = slot.seen;
                            }
                        }
                        entities::Change::Died(at) => {
                            if let Some(mut remote) = self.puppets.remove(&at) {
                                unsafe { retire(hook, &mut remote) };
                            }
                        }
                    }
                }
            }
            None => {
                // The host went quiet: take its traffic away rather than leave
                // it standing in our world.
                let stale = self.heard.map(|at| now.duration_since(at) > HEARD_EVERY).unwrap_or(false);
                if stale {
                    self.heard = None;
                    for change in self.tracker.clear() {
                        if let entities::Change::Died(at) = change
                            && let Some(mut remote) = self.puppets.remove(&at)
                        {
                            unsafe { retire(hook, &mut remote) };
                        }
                    }
                }
            }
        }
        // The two halves of this need different fields of `self`, and so does
        // the spawner: borrow them apart instead of through `self`.
        let stream = &mut self.stream;
        let puppets = &mut self.puppets;
        for remote in puppets.values_mut() {
            if !remote.entity.valid() {
                if now < remote.retry {
                    continue;
                }
                remote.retry = now + Duration::from_secs(2);
                let model = remote.seen.model();
                if !unsafe { stream.ready(hook, model, now) } {
                    continue;
                }
                let made = if remote.seen.k == entities::VEHICLE {
                    spawner.vehicle(hook, model, remote.seen.p, remote.seen.h)
                } else {
                    spawner.ped(hook, model, remote.seen.p, remote.seen.h)
                };
                match made {
                    Ok(entity) => {
                        unsafe {
                            show_ped(hook, entity);
                            give_body(hook, entity);
                            if remote.seen.k == entities::VEHICLE {
                                start_engine(hook, entity);
                            } else {
                                give_gait(hook, entity);
                            }
                        }
                        remote.entity = entity;
                        remote.driver = None;
                        remote.walk = Walk::new(remote.seen.p, now);
                    }
                    Err(why) => spawn_note(hook, &format!("entity 0x{model:016X}: {why}")),
                }
                continue;
            }
            if !unsafe { exists(hook, remote.entity) } {
                remote.entity = Entity::default();
                remote.driver = None;
                continue;
            }
            if remote.seen.k == entities::VEHICLE {
                unsafe { seat_driver(hook, stream, spawner, remote, cfg, now) };
                unsafe { drive_to(hook, remote, dt, now) };
            } else {
                unsafe {
                    walk_to(
                        hook,
                        remote.entity,
                        remote.seen.p,
                        remote.seen.h,
                        &mut remote.walk,
                        remote.speed,
                        now,
                    )
                };
            }
        }
    }
}

/// The models the peers are drawn with: the configured one first, so a server
/// keeps the look it was given, then the game's protagonist (Jason or Lucia)
/// and an ambient ped, so a name the game never loads still leaves something on
/// screen.
fn model_candidates(configured: &str) -> Vec<u64> {
    let mut keys: Vec<u64> = Vec::new();
    for name in [configured, "player_story000_00", "a_m_y_skater_01"] {
        if let Ok(key) = model::key_of(name)
            && !keys.contains(&key)
        {
            keys.push(key);
        }
    }
    keys
}

/// The ped model, asked for once a second until the game reports it streamed
/// in. A name the game never loads is dropped for the next candidate, so a
/// typo in `settings.ini` does not leave the lobby pedless.
/// How long one model gets to stream in before the next candidate is tried: a
/// story character's model is heavy, so this is generous.
const WAIT_FOR_MODEL: Duration = Duration::from_secs(20);

struct Models {
    keys: Vec<u64>,
    at: usize,
    ready: bool,
    next_request: Instant,
    next_switch: Instant,
}

impl Models {
    fn new(keys: Vec<u64>, now: Instant) -> Models {
        Models { keys, at: 0, ready: false, next_request: now, next_switch: now + WAIT_FOR_MODEL }
    }

    fn key(&self) -> u64 {
        self.keys.get(self.at).copied().unwrap_or(0)
    }

    fn ready(&self) -> bool {
        self.ready
    }

    /// TRUE once the model is streamed in; a note when that changes.
    unsafe fn poll(&mut self, hook: &Hook, now: Instant) -> Option<String> {
        if self.ready || self.keys.is_empty() {
            return None;
        }
        let key = self.key();
        if now >= self.next_request {
            self.next_request = now + Duration::from_secs(1);
            unsafe { call(hook, id::REQUEST_MODEL, &[key, 0]) };
        }
        let loaded = unsafe { cell(hook, id::HAS_MODEL_LOADED, &[key]) } & 0xFF != 0;
        if loaded {
            self.ready = true;
            return Some(format!("ped model 0x{key:016X} ready"));
        }
        if now >= self.next_switch && self.at + 1 < self.keys.len() {
            self.at += 1;
            self.next_switch = now + WAIT_FOR_MODEL;
            self.next_request = now;
            return Some(format!("model 0x{key:016X} did not load; trying 0x{:016X}", self.key()));
        }
        None
    }

    /// Moves on to the next candidate after the game refused what we made of
    /// this one; a note when it did.
    fn refused(&mut self, now: Instant) -> Option<String> {
        if self.at + 1 >= self.keys.len() {
            return None;
        }
        let refused = self.key();
        self.at += 1;
        self.ready = false;
        self.next_request = now;
        self.next_switch = now + WAIT_FOR_MODEL;
        Some(format!("model 0x{refused:016X} was refused; trying 0x{:016X}", self.key()))
    }
}

/// One line per distinct spawn failure, not one every retry.
fn spawn_note(hook: &Hook, note: &str) {
    if let Ok(mut last) = LAST_SPAWN.lock() {
        if *last == note {
            return;
        }
        *last = note.to_string();
    }
    log_line(hook, &format!("no ped: {note}"));
}

/// Called from `DllMain`: leaves the loader lock at once and sets the mod up
/// on a thread of its own.
pub fn start(module: Module) {
    // A raw handle is not `Send`; the integer is, and it is the same value.
    let handle = module as usize;
    let _ = std::thread::Builder::new()
        .name("multi-boot".into())
        .spawn(move || unsafe { boot(handle as Module) });
}

/// Called from `DllMain` on unload: stop the fiber before the code goes away.
pub fn stop(module: Module) {
    if let Some(hook) = HOOK.get() {
        if let Some(unregister) = hook.script_unregister {
            unsafe { unregister(module) };
        }
    }
}

unsafe fn boot(module: Module) {
    let Some(hook) = (unsafe { Hook::resolve() }) else { return };
    if HOOK.set(hook).is_err() {
        return;
    }
    let hook = HOOK.get().expect("set above");
    let cfg = load_config(module);
    HUD.store(cfg.hud, Ordering::Relaxed);
    LIST_KEY.store(crate::config::key_code(&cfg.players_key), Ordering::Relaxed);
    let _ = CONFIG.set(cfg.clone());

    log_line(hook, &format!("Kerosene Multi {} on {}", crate::VERSION, cfg.game_id));
    log_line(hook, &format!("settings: lobby_code={:?} sync_hz={} model={}", cfg.lobby_code, cfg.sync_hz, cfg.ped_model));

    let shared = Arc::new(Shared::new());
    shared.update(|s| s.enabled = cfg.enabled);
    let _ = SHARED.set(Arc::clone(&shared));

    let log: net::Log = Arc::new(move |line: &str| {
        if let Some(hook) = HOOK.get() {
            log_line(hook, line);
        }
    });

    // The settings file is re-read while the game runs (Kerosene's Multiplayer
    // tab edits it), and what the mod does is written back for that tab once a
    // second -- the two mods share these two files and nothing else.
    let live = Arc::new(match config_files(module) {
        Some((settings, status)) => Live::new(settings, status, cfg.clone()),
        // No folder to read or write: the settings stay the ones from startup.
        None => Live::new(PathBuf::new(), PathBuf::new(), cfg.clone()),
    });
    let _ = LIVE.set(Arc::clone(&live));
    if let Ok(mut menu) = MENU.lock() {
        menu.name = cfg.name.clone();
    }
    let published = Arc::clone(&live);
    let watched = Arc::clone(&shared);
    let _ = std::thread::Builder::new()
        .name("multi-live".into())
        .spawn(move || loop {
            published.reload();
            published.publish(&watched.status(), watched.peers().len());
            std::thread::sleep(Duration::from_millis(1000));
        });

    let _ = std::thread::Builder::new()
        .name("multi-net".into())
        .spawn(move || net::run(shared, live, log));

    if let Some(register) = hook.keyboard_register {
        unsafe { register(on_key) };
    }
    unsafe { (hook.script_register)(module, script_main) };
}

fn log_line(hook: &Hook, line: &str) {
    if let Some(log) = hook.log {
        if let Ok(text) = CString::new(line.replace('\0', "")) {
            unsafe { log(text.as_ptr() as *const u8) };
        }
    }
}

/// Whether the player list's key is down right now.  Asked of the system once
/// a frame rather than through ViceHook's keyboard handler: the list has to go
/// away the moment the key is let go, and a release is exactly what a handler
/// that only reports key-downs never tells us.
fn list_held() -> bool {
    let key = LIST_KEY.load(Ordering::Relaxed);
    key != 0 && (unsafe { GetAsyncKeyState(key as i32) } as u16) & 0x8000 != 0
}

/// F8 shows and hides the status line.
unsafe extern "system" fn on_key(key: u32, _repeats: u16, _scan: u8, _extended: i32, _alt: i32, was_down: i32, up_now: i32) {
    if key < 256 {
        set_down(key, up_now == 0);
    }
    const VK_F8: u32 = 0x77;
    if key == VK_F8 && was_down == 0 && up_now != 0 {
        HUD.fetch_xor(true, Ordering::Relaxed);
    }
}

/// The script fiber: never returns, gives the frame back every pass.
unsafe extern "system" fn script_main() {
    let Some(hook) = HOOK.get() else { return };
    let Some(shared) = SHARED.get() else { return };
    let cfg = CONFIG.get().cloned().unwrap_or_default();
    let mut models = Models::new(model_candidates(&cfg.ped_model), Instant::now());
    let mut spawner = create::Spawner::new();
    log_line(
        hook,
        &format!("remote peds: {} (0x{:016X})", cfg.ped_model, models.key()),
    );

    let mut puppets: HashMap<String, Puppet> = HashMap::new();
    let mut applied = Applied::new();
    let mut neighbourhood = Neighbourhood::new();
    let mut last = Instant::now();
    loop {
        let now = Instant::now();
        let dt = now.duration_since(last).as_secs_f32().min(0.25);
        last = now;
        unsafe {
            tick(
                hook,
                shared,
                &cfg,
                &mut models,
                &mut spawner,
                &mut puppets,
                &mut applied,
                &mut neighbourhood,
                dt,
                now,
            )
        };
        unsafe { (hook.script_wait)(0) };
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn tick(
    hook: &Hook,
    shared: &Shared,
    cfg: &Config,
    models: &mut Models,
    spawner: &mut create::Spawner,
    puppets: &mut HashMap<String, Puppet>,
    applied: &mut Applied,
    neighbourhood: &mut Neighbourhood,
    dt: f32,
    now: Instant,
) {
    // The local player, which only we are authoritative on.
    let ped = unsafe { entity_of(hook, id::PLAYER_PED_ID, &[]) };
    if ped.valid() {
        let p = unsafe { coords(hook, ped) };
        let h = unsafe { heading(hook, ped) };
        let hp = unsafe { health(hook, ped) };
        let dead = unsafe { dead_or_dying(hook, ped) };
        // A player in a car owns that car too: it crosses over with him, and
        // the other side drives it instead of watching a ped chase it.
        let vehicle = unsafe { ride_of(hook, ped) };
        shared.set_local(Some(Local { p, h, hp, alive: !dead && hp > 0, at: now, vehicle }));
        // What this game has: the host sends it, the clients copy it.
        shared.set_local_world(Some(unsafe { world_of(hook, ped) }));
    } else {
        shared.set_local(None);
        shared.set_local_world(None);
    }
    unsafe { follow(hook, shared, ped, applied, now) };
    // The puppets this mod drew are ours, not the world's to read back.
    let made: Vec<Entity> = puppets
        .values()
        .flat_map(|puppet| [puppet.entity, puppet.ride.unwrap_or_default()])
        .collect();
    // The world's peds and vehicles: ours out when we are the host, the host's
    // in when we are a client.
    unsafe { neighbourhood.publish(hook, shared, ped, cfg, now, &made) };
    unsafe { neighbourhood.follow(hook, spawner, shared, cfg, dt, now) };

    if let Some(note) = unsafe { models.poll(hook, now) } {
        log_line(hook, &note);
    }
    let ready = models.ready();

    let peers = shared.peers();
    for (uid, peer) in &peers {
        let puppet = puppets.entry(uid.clone()).or_insert(Puppet {
            entity: Entity::default(),
            p: peer.p,
            h: peer.h,
            retry: now,
            walk: Walk::new(peer.p, now),
            ride: None,
            ride_model: 0,
            to: peer.p,
            to_h: peer.h,
            seen_at: now,
            vel: [0.0; 3],
        });
        if !puppet.entity.valid() {
            if ready && now >= puppet.retry {
                puppet.retry = now + Duration::from_secs(3);
                match spawner.ped(hook, models.key(), peer.p, peer.h) {
                    Ok(entity) => {
                        unsafe {
                            show_ped(hook, entity);
                            give_body(hook, entity);
                            give_gait(hook, entity);
                        }
                        puppet.entity = entity;
                        puppet.p = peer.p;
                        puppet.h = peer.h;
                        puppet.walk = Walk::new(peer.p, now);
                        log_line(
                            hook,
                            &format!(
                                "remote ped for {} (0x{:016X}) at {:.1},{:.1},{:.1}",
                                peer.name,
                                models.key(),
                                peer.p[0],
                                peer.p[1],
                                peer.p[2]
                            ),
                        );
                    }
                    Err(why) => {
                        spawn_note(hook, &format!("ped for {}: {why}", peer.name));
                        if let Some(note) = models.refused(now) {
                            log_line(hook, &note);
                        }
                    }
                }
            }
            continue;
        }
        if !unsafe { exists(hook, puppet.entity) } {
            if let Some(car) = puppet.ride.take() {
                unsafe { delete(hook, car) };
            }
            puppet.entity = Entity::default();
            continue;
        }
        if let Some(ride) = peer.vehicle {
            // This player is in a car: the car is what moves and the puppet
            // rides in it, so the other side sees a car drive up rather than
            // a pedestrian running after one.
            unsafe {
                ride_along(hook, &mut neighbourhood.stream, spawner, puppet, ride, dt, now)
            };
            continue;
        }
        if let Some(car) = puppet.ride.take() {
            // Out of the car: it is not ours any more, and the ped is back on
            // its own feet wherever the packet says.
            unsafe { delete(hook, car) };
            puppet.ride_model = 0;
            puppet.walk = Walk::new(peer.p, now);
        }
        if cfg.peds_walk {
            // A remote player walks too: tasking the puppet is what gives it a
            // gait instead of a shape sliding across the pavement.
            let speed = (apart(puppet.p, peer.p) / dt.max(1.0e-3)).clamp(1.0, 14.0);
            unsafe {
                walk_to(
                    hook,
                    puppet.entity,
                    peer.p,
                    peer.h,
                    &mut puppet.walk,
                    speed,
                    now,
                )
            };
            puppet.p = peer.p;
            puppet.h = peer.h;
        } else {
            // The packets come at `sync_hz`; easing hides the gaps.
            let k = (dt * 12.0).min(1.0);
            for i in 0..3 {
                puppet.p[i] += (peer.p[i] - puppet.p[i]) * k;
            }
            let delta = shortest_angle(peer.h - puppet.h);
            puppet.h = (puppet.h + delta * k).rem_euclid(std::f32::consts::TAU);
            unsafe {
                place(hook, puppet.entity, puppet.p);
                set_heading(hook, puppet.entity, puppet.h);
            }
        }
    }

    puppets.retain(|uid, puppet| {
        if peers.iter().any(|(peer_uid, _)| peer_uid == uid) {
            return true;
        }
        unsafe {
            delete(hook, puppet.entity);
            if let Some(car) = puppet.ride {
                delete(hook, car);
            }
        }
        false
    });

    unsafe { hud(hook, shared) };
}

// ---- The world one player owns ---------------------------------------------
//
// The host's game owns the clock, the sky and the police, and sends them with
// its packets; every other client applies them here (`follow`).  The game then
// spawns its own traffic and its own patrols around each player from the same
// inputs, which is as close to one shared world as a guest script can get: the
// story, the missions and each client's saved progress stay its own.

/// How far the host's clock may drift before a client pulls its own back, in
/// game minutes.  Both sides run the clock themselves.
const CLOCK_SLACK: i32 = 5;
/// How often the wanted level and the weather may be corrected: they rebuild
/// game state, so not every frame.
const WORLD_EVERY: Duration = Duration::from_secs(1);

/// What the host's world last made this client do.
struct Applied {
    weather: u32,
    wanted: i32,
    next: Instant,
}

impl Applied {
    fn new() -> Applied {
        Applied { weather: 0, wanted: -1, next: Instant::now() }
    }
}

/// The world this game has, as the host sends it.
unsafe fn world_of(hook: &Hook, ped: Entity) -> World {
    let hour = unsafe { cell(hook, id::GET_CLOCK_HOURS, &[]) } as u32 as i32;
    let minute = unsafe { cell(hook, id::GET_CLOCK_MINUTES, &[]) } as u32 as i32;
    let weather = unsafe { cell(hook, id::GET_NEXT_WEATHER_TYPE_HASH_NAME, &[]) } as u32;
    let wanted = if ped.valid() {
        let [a, b] = ped.cells();
        (unsafe { cell(hook, id::GET_PLAYER_WANTED_LEVEL, &[a, b]) }) as u32 as i32
    } else {
        0
    };
    World::at(hour, minute, weather, wanted)
}

/// Copies the host's world into this game, when this is a client.  The host
/// itself returns at once: its world is the one being copied.
unsafe fn follow(hook: &Hook, shared: &Shared, ped: Entity, applied: &mut Applied, now: Instant) {
    if shared.status().role != "client" {
        return;
    }
    let Some(world) = shared.world() else { return };
    let here = [
        unsafe { cell(hook, id::GET_CLOCK_HOURS, &[]) } as u32 as i32,
        unsafe { cell(hook, id::GET_CLOCK_MINUTES, &[]) } as u32 as i32,
    ];
    if clock_apart(here, world.tm) > CLOCK_SLACK {
        unsafe {
            call(
                hook,
                id::SET_CLOCK_TIME,
                &[world.tm[0] as u64, world.tm[1] as u64, 0, 0],
            );
        }
    }
    if now < applied.next {
        return;
    }
    applied.next = now + WORLD_EVERY;
    if world.wt != 0 && world.wt != applied.weather {
        unsafe {
            call(
                hook,
                id::SET_WEATHER_TYPE,
                &[u64::from(world.wt), 1, 0, 1, 0, 0, 0],
            );
        }
        applied.weather = world.wt;
    }
    if ped.valid() && world.wl != applied.wanted {
        let [a, b] = ped.cells();
        unsafe {
            call(hook, id::CLEAR_PLAYER_WANTED_LEVEL, &[a, b]);
            if world.wl > 0 {
                call(hook, id::VI_RAISE_PLAYER_WANTED_LEVEL, &[a, b, world.wl as u64]);
            }
        }
        applied.wanted = world.wl;
    }
}

/// Game minutes between two times of day, the short way round.
fn clock_apart(a: [i32; 2], b: [i32; 2]) -> i32 {
    let minutes = |t: [i32; 2]| (t[0].rem_euclid(24) * 60 + t[1].rem_euclid(60)) % 1440;
    let d = (minutes(a) - minutes(b)).rem_euclid(1440);
    d.min(1440 - d)
}

/// The shortest way round from one heading to another, in radians.
fn shortest_angle(delta: f32) -> f32 {
    let tau = std::f32::consts::TAU;
    let mut d = delta.rem_euclid(tau);
    if d > std::f32::consts::PI {
        d -= tau;
    }
    d
}

unsafe fn hud(hook: &Hook, shared: &Shared) {
    let status = shared.status();
    // One notification per status change, not one per frame.
    if !status.note.is_empty() {
        if let Ok(mut last) = LAST_NOTE.lock() {
            if *last != status.note {
                *last = status.note.clone();
                if let Some(notify) = hook.notify {
                    if let Ok(text) = CString::new(status.note.replace('\0', "")) {
                        unsafe { notify(text.as_ptr() as *const u8) };
                    }
                }
            }
        }
    }
    // The menu is the player's own page: it opens even while the status line
    // is hidden, since that is where the line is turned back on.
    unsafe { menu(hook, shared) };

    if !HUD.load(Ordering::Relaxed) {
        return;
    }

    let peers = shared.peers();
    let max = CONFIG.get().map(|c| c.max_players).unwrap_or(0);
    let players = peers.len() + 1;

    // The status is one line at the top centre, in a box of a fixed width: the
    // code, how many are in the lobby, whose it is, and the node they are on.
    // The box used to shrink and grow with the line, which made the whole thing
    // jump whenever a digit changed; it is now the same place and the same size
    // every time, and the line sits centred inside it.
    let line = status_line(&status, players, max);
    let left = (1.0 - STATUS_WIDTH) * 0.5;
    unsafe {
        if let Some(rect) = hook.draw_rect {
            rect(left, 0.008, STATUS_WIDTH, STATUS_HEIGHT, 0x0000_00A0);
        }
        let text = text_width(&line, STATUS_SIZE);
        let x = left + ((STATUS_WIDTH - text) * 0.5).max(0.012);
        draw_text(hook, &line, x, 0.011, STATUS_SIZE);
    }

    if !list_held() {
        return;
    }

    // Held down: who is in the lobby, right under the status, and gone the
    // moment the key is let go.  The same fixed width, so the two read as one
    // block and neither moves under the other.
    let mut lines: Vec<String> = Vec::with_capacity(players + 1);
    lines.push(if status.connected { "players" } else { "not in a lobby" }.into());
    lines.push("you".into());
    lines.extend(peers.iter().map(|(_, peer)| peer.name.clone()));
    let left = (1.0 - LIST_WIDTH) * 0.5;
    let top = 0.008 + STATUS_HEIGHT + 0.004;
    let height = lines.len() as f32 * LIST_LINE + 0.012;
    unsafe {
        if let Some(rect) = hook.draw_rect {
            rect(left, top, LIST_WIDTH, height, 0x0000_00A0);
        }
        for (i, line) in lines.iter().enumerate() {
            draw_text(hook, line, left + 0.012, top + 0.006 + i as f32 * LIST_LINE, LIST_SIZE);
        }
    }
}

/// The status line's font size, and the fixed box around it.
const STATUS_SIZE: f32 = 0.018;
const STATUS_HEIGHT: f32 = 0.034;
const STATUS_WIDTH: f32 = 0.52;
/// The player list's font size, line height and fixed width.
const LIST_SIZE: f32 = 0.017;
const LIST_LINE: f32 = 0.025;
const LIST_WIDTH: f32 = 0.52;

// ---- The menu --------------------------------------------------------------

/// The keys the menu reads, sampled once a frame so a press counts once.
/// `1` is the page key and also a digit: it is listed once, in the header, so
/// the same press is not sampled twice (the second sample would clear it).
const KEYS: [u32; 46] = [
    0x31, 0x1B, 0x0D, 0x26, 0x28, 0x25, 0x27, 0x08, 0x20, 0xBE, 0xBD, // 1 esc enter arrows back space . -
    0x30, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, // 0, 2..9
    0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x4B, 0x4C, 0x4D, // A..M
    0x4E, 0x4F, 0x50, 0x51, 0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, // N..Z
];

/// The keys that close the page or move in it.  Held down after it closes they
/// would land in the game -- the Enter that joined, the arrow that moved -- so
/// the keyboard stays the page's until they are let go.
const NAV_KEYS: [usize; 7] = [0x1B, 0x0D, 0x26, 0x28, 0x25, 0x27, 0x08];

/// `VH_BLOCK_KEYBOARD`: ViceHook keeps the keyboard from the game for this frame.
const VH_BLOCK_KEYBOARD: u32 = 1;

/// The root page's entries, in order.
const ROOT_ITEMS: usize = 8;

/// What ViceHook's keyboard handler last heard, per virtual-key code.  It still
/// fires while input is blocked, which is the point: once a plugin blocks the
/// keyboard, `GetAsyncKeyState` answers "nothing pressed" to every caller but
/// ViceHook itself, this mod included.
static DOWN: Mutex<[bool; 256]> = Mutex::new([false; 256]);

fn set_down(code: u32, down: bool) {
    if let Ok(mut table) = DOWN.lock() {
        table[(code & 0xFF) as usize] = down;
    }
}

/// Is `code` held down right now?  What the handler heard, or the system's own
/// answer where it heard nothing (a ViceHook too old to call it, or a key held
/// from before this mod loaded).
fn key_down(code: u32) -> bool {
    let heard = DOWN.lock().map(|table| table[(code & 0xFF) as usize]).unwrap_or(false);
    heard || (unsafe { GetAsyncKeyState(code as i32) } as u16) & 0x8000 != 0
}

/// One press of a key: `true` on the frame it goes down, not while it is held.
fn pressed(menu: &mut Menu, code: u32, down: bool) -> bool {
    let slot = (code & 0xFF) as usize;
    let was = menu.keys[slot];
    menu.keys[slot] = down;
    down && !was
}

/// A key that types a character, in the field that takes it.
fn typed(code: u32, name: bool) -> Option<char> {
    match code {
        0x30..=0x39 | 0x41..=0x5A => char::from_u32(code),
        0x20 if name => Some(' '),
        0xBE if name => Some('.'),
        0xBD if name => Some('-'),
        _ => None,
    }
}

/// The status line and the menu, drawn once a frame from the fiber.
unsafe fn menu(hook: &Hook, shared: &Shared) {
    let Ok(mut menu) = MENU.lock() else { return };
    let status = shared.status();

    // What the keys are doing this frame, before any of it counts as a press.
    let mut down = [false; 256];
    for code in KEYS {
        down[(code & 0xFF) as usize] = key_down(code);
    }

    // Keep the keyboard from the game while the page is up, and for as long as
    // the keys that closed it are still held.  `1` counts the frame it opens.
    let opening = down[0x31] && !menu.keys[0x31];
    let nav_held = NAV_KEYS.iter().any(|&k| down[k]);
    let blocking = menu.open || opening || (menu.linger && nav_held);
    menu.linger = blocking;
    if blocking {
        if let Some(block) = hook.block_game_input {
            unsafe { block(VH_BLOCK_KEYBOARD) }
        }
    } else {
        // Nothing is blocked, so the system's answer is the truth -- and it is
        // the one that knows about a release while the window was not focused.
        for code in KEYS {
            let real = (unsafe { GetAsyncKeyState(code as i32) } as u16) & 0x8000 != 0;
            set_down(code, real);
            down[(code & 0xFF) as usize] = real;
        }
    }

    let mut hit = [false; 256];
    for code in KEYS {
        hit[(code & 0xFF) as usize] = pressed(&mut menu, code, down[(code & 0xFF) as usize]);
    }

    if !menu.open {
        // Key `1` is the page, from anywhere in the game.
        if hit[0x31] {
            menu.open = true;
            menu.page = Page::Root;
            menu.cursor = 0;
            menu.editing = None;
            menu.text.clear();
            menu.note.clear();
        }
        return;
    }

    if hit[0x1B] {
        // Escape leaves a field first, the page second.
        if menu.editing.take().is_some() {
            menu.text.clear();
        } else {
            menu.open = false;
        }
        return;
    }

    let rooms = shared.rooms();
    if menu.page == Page::Public {
        // The list has a 30 s ttl at the service; ask for it while it is shown.
        shared.ask_lobbies();
    }

    if let Some(field) = menu.editing {
        let mut commit = false;
        for code in KEYS {
            if !hit[(code & 0xFF) as usize] {
                continue;
            }
            match code {
                0x0D => commit = true,
                0x08 => {
                    menu.text.pop();
                }
                _ => {
                    if let Some(c) = typed(code, field == Edit::Name) {
                        let cap = if field == Edit::Name { 20 } else { 6 };
                        if menu.text.chars().count() < cap {
                            menu.text.push(c);
                        }
                    }
                }
            }
        }
        if commit {
            if field == Edit::Name {
                let name: String = menu.text.trim().to_string();
                if name.is_empty() {
                    // An empty name lets the node pick one, which is fine.
                    menu.name.clear();
                    shared.ask(Command::Name(String::new()));
                    menu.editing = None;
                    menu.open = false;
                } else if !valid_name(&name) {
                    global_note(&mut menu, "name: 2-20 of A-Z a-z 0-9 _ . -");
                } else {
                    menu.name = name.clone();
                    shared.ask(Command::Name(name));
                    menu.editing = None;
                    menu.open = false;
                }
            } else {
                let code: String = menu
                    .text
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .map(|c| c.to_ascii_uppercase())
                    .collect();
                if code.len() != 6 {
                    global_note(&mut menu, "a lobby code is 6 letters or digits");
                } else {
                    shared.ask(Command::JoinCode(code));
                    menu.editing = None;
                    menu.open = false;
                }
            }
        }
        draw_menu(hook, &menu, &status, &rooms);
        return;
    }

    // Navigation.
    let items = if menu.page == Page::Root { ROOT_ITEMS } else { rooms.list.len().max(1) };
    if hit[0x26] {
        menu.cursor = (menu.cursor + items - 1) % items;
    }
    if hit[0x28] {
        menu.cursor = (menu.cursor + 1) % items;
    }
    let left_right = i32::from(hit[0x27]) - i32::from(hit[0x25]);

    // Enter acts; on the two switches left and right do the same thing.
    let toggling = matches!(menu.cursor, 0 | 1) && left_right != 0;
    if hit[0x0D] || toggling {
        if menu.page == Page::Public {
            if let Some(room) = rooms.list.get(menu.cursor) {
                if room.full {
                    global_note(&mut menu, "that lobby is full");
                } else {
                    shared.ask(Command::JoinRoom {
                        id: room.id.clone(),
                        node: room.node.clone(),
                    });
                    menu.open = false;
                }
            } else {
                shared.ask(Command::Refresh);
            }
        } else {
            match menu.cursor {
                0 => shared.ask(Command::Enabled(!status.enabled)),
                1 => set_ui(shared, !HUD.load(Ordering::Relaxed)),
                2 => {
                    menu.editing = Some(Edit::Name);
                    // Start from the name we are actually listed under, which
                    // is the node's if it had to make one up.
                    menu.text = if menu.name.is_empty() { status.name.clone() } else { menu.name.clone() };
                }
                3 => {
                    shared.ask(Command::Create { public: false });
                    menu.open = false;
                }
                4 => {
                    shared.ask(Command::Create { public: true });
                    menu.open = false;
                }
                5 => {
                    menu.editing = Some(Edit::Code);
                    menu.text.clear();
                }
                6 => {
                    menu.page = Page::Public;
                    menu.cursor = 0;
                    shared.ask(Command::Refresh);
                }
                7 => {
                    shared.ask(Command::Leave);
                    menu.open = false;
                }
                _ => {}
            }
        }
    }

    draw_menu(hook, &menu, &status, &rooms);
}

/// A fresh note replaces the last one; it fades with the next action.
fn global_note(menu: &mut Menu, note: &str) {
    menu.note = note.to_string();
}

/// Names the service accepts: 2 to 20 of `A-Z a-z 0-9 _ . -`.
fn valid_name(name: &str) -> bool {
    let len = name.chars().count();
    (2..=20).contains(&len)
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// The status line on or off, and remembered in the settings file.
fn set_ui(shared: &Shared, shown: bool) {
    HUD.store(shown, Ordering::Relaxed);
    if let Some(live) = LIVE.get() {
        let mut cfg = live.config();
        cfg.hud = shown;
        live.save(&cfg);
    }
    shared.update(|s| {
        s.note = if shown { "Multi: UI shown" } else { "Multi: UI hidden (1 for the menu)" }.into()
    });
}

/// `text`, cut to what fits on a menu line.
fn clip(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text.to_string();
    }
    let head: String = text.chars().take(chars.saturating_sub(2)).collect();
    format!("{head}..")
}

fn draw_menu(hook: &Hook, menu: &Menu, status: &Status, rooms: &crate::share::Rooms) {
    const WIDTH: f32 = 0.46;
    const LINE: f32 = 0.026;
    const SIZE: f32 = 0.018;
    const TITLE: f32 = 0.022;

    let public = menu.page == Page::Public;
    let mut lines: Vec<(String, bool)> = Vec::new();
    if public {
        lines.push(("public lobbies".into(), false));
        if rooms.list.is_empty() {
            let why = if rooms.error.is_empty() {
                "looking for one...".to_string()
            } else {
                rooms.error.clone()
            };
            lines.push((format!("  {why}"), false));
        }
        for room in &rooms.list {
            let id = room.id.strip_prefix("public::").unwrap_or(&room.id);
            let id: String = id.chars().take(8).collect();
            let space = if room.max == 0 { room.players.to_string() } else { format!("{}/{}", room.players, room.max) };
            let state = if room.full { "full" } else if room.status.is_empty() { "open" } else { &room.status };
            let class = if room.class.is_empty() { "-" } else { &room.class };
            let state = clip(state, 8);
            let class = clip(class, 14);
            let region = clip(&room.region, 8);
            lines.push((format!("  {id}  {class}  {state}  {space}  {region}"), true));
        }
    } else {
        let name = if !status.name.is_empty() {
            status.name.clone()
        } else if menu.name.is_empty() {
            "(the node picks one)".to_string()
        } else {
            menu.name.clone()
        };
        let lobby = if status.connected {
            match (&status.role, !status.code.is_empty()) {
                (role, true) => format!("in {code} as {role}", code = status.code),
                (role, false) if !status.room.is_empty() => format!("in a public lobby as {role}"),
                _ => "connected".to_string(),
            }
        } else if !status.error.is_empty() {
            clip(&status.error, 44)
        } else {
            "not in a lobby".to_string()
        };
        lines.push((format!("Multi: {}", if status.enabled { "on" } else { "off" }), true));
        lines.push((format!("UI: {}", if HUD.load(Ordering::Relaxed) { "shown" } else { "hidden" }), true));
        lines.push((format!("name: {name}"), true));
        lines.push(("create a private lobby".to_string(), true));
        lines.push(("create a public lobby".to_string(), true));
        lines.push(("join with a code".to_string(), true));
        lines.push(("public lobbies".to_string(), true));
        lines.push((if status.connected { "leave".to_string() } else { "stay out".to_string() }, true));
        lines.push((String::new(), false));
        lines.push((format!("state: {lobby}"), false));
    }

    if let Some(field) = menu.editing {
        let title = if field == Edit::Name { "your name" } else { "lobby code" };
        lines.push((String::new(), false));
        lines.push((title.to_string(), false));
        lines.push((format!("  {}_", menu.text), false));
    } else if !menu.note.is_empty() {
        lines.push((String::new(), false));
        lines.push((menu.note.clone(), false));
    }

    let left = (1.0 - WIDTH) * 0.5;
    let top = 0.14;
    let height = 0.014 + LINE * (lines.len() as f32 + 1.0) + 0.01;
    unsafe {
        if let Some(rect) = hook.draw_rect {
            rect(left, top, WIDTH, height, 0xE61010_18);
        }
        draw_text(hook, if public { "MULTI  /  public" } else { "MULTI" }, left + 0.012, top + 0.006, TITLE);
        draw_text(hook, "esc: close", left + WIDTH - 0.085, top + 0.008, SIZE);
        for (i, (line, selectable)) in lines.iter().enumerate() {
            let y = top + 0.038 + i as f32 * LINE;
            if *selectable {
                // The public page has its own header above the rows; the root
                // page's rows start at the top.
                let row = if public { i.saturating_sub(1) } else { i };
                if row == menu.cursor && menu.editing.is_none() {
                    if let Some(rect) = hook.draw_rect {
                        rect(left + 0.004, y - 0.004, WIDTH - 0.008, LINE - 0.002, 0x40FF_FFFF);
                    }
                }
            }
            draw_text(hook, line, left + 0.016, y, SIZE);
        }
        // The footer says what Enter does here.
        let hint = if menu.editing.is_some() {
            "enter: ok   esc: cancel"
        } else if public {
            "enter: join   esc: back"
        } else {
            "up/down  enter  esc"
        };
        draw_text(hook, hint, left + 0.016, top + height - 0.019, SIZE);
    }
}

/// What the top line says: `Multi  ABC234  ·  3/8  ·  host  ·  on node`.
fn status_line(status: &Status, players: usize, max: u32) -> String {
    if !status.enabled {
        return "Multi  off  (press 1)".into();
    }
    if !status.connected {
        return if status.error.is_empty() {
            "Multi  connecting...".into()
        } else {
            format!("Multi  {}", status.error)
        };
    }
    let mut parts: Vec<String> = Vec::new();
    if !status.code.is_empty() {
        parts.push(status.code.clone());
    }
    if max == 0 {
        parts.push(format!("{players}"));
    } else {
        parts.push(format!("{players}/{max}"));
    }
    if !status.role.is_empty() {
        parts.push(status.role.clone());
    }
    if !status.node.is_empty() {
        parts.push(format!("on {}", short_node(&status.node)));
    }
    // Plain ASCII: the hook hands this to the game's own font, and every byte
    // outside it comes out as a box.
    format!("Multi  {}", parts.join("  |  "))
}

/// A node id cut down to what fits on the line.
fn short_node(node: &str) -> String {
    const KEEP: usize = 18;
    if node.chars().count() <= KEEP {
        return node.to_string();
    }
    let head: String = node.chars().take(KEEP - 2).collect();
    format!("{head}..")
}

/// The width `drawText` will use for `text`: an estimate, because the hook
/// draws with the game's own font and tells us nothing back.
fn text_width(text: &str, size: f32) -> f32 {
    text.chars().count() as f32 * size * 0.5
}

unsafe fn draw_text(hook: &Hook, text: &str, x: f32, y: f32, size: f32) {
    if let Ok(text) = CString::new(text.replace('\0', "")) {
        unsafe { (hook.draw_text)(text.as_ptr() as *const u8, x, y, size, 0xFFFF_FFFF, 0) };
    }
}

// ---- Settings --------------------------------------------------------------

/// `Multi/settings.ini` (edited by Kerosene's tab and by hand) and
/// `Multi/status.ini` (written here for that tab), beside the `.asi`.
fn config_files(module: Module) -> Option<(PathBuf, PathBuf)> {
    let folder = module_dir(module)?.join("Multi");
    Some((folder.join("settings.ini"), folder.join("status.ini")))
}

fn load_config(module: Module) -> Config {
    let Some((file, _)) = config_files(module) else { return Config::default() };
    if let Ok(text) = std::fs::read_to_string(&file) {
        return Config::parse(&text);
    }
    if let Some(folder) = file.parent() {
        let _ = std::fs::create_dir_all(folder);
        let _ = std::fs::write(&file, Config::default_text());
    }
    Config::default()
}

fn module_dir(module: Module) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let len = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) };
    if len == 0 || len as usize >= buf.len() {
        return None;
    }
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    PathBuf::from(path).parent().map(|p| p.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_is_compared_the_short_way_round() {
        assert_eq!(clock_apart([12, 0], [12, 0]), 0);
        assert_eq!(clock_apart([12, 4], [12, 0]), 4);
        assert_eq!(clock_apart([23, 58], [0, 2]), 4); // across midnight
        assert_eq!(clock_apart([0, 2], [23, 58]), 4);
        assert_eq!(clock_apart([3, 0], [15, 0]), 720);
    }

    #[test]
    fn headings_turn_the_short_way() {
        let pi = std::f32::consts::PI;
        assert!((shortest_angle(pi / 2.0) - pi / 2.0).abs() < 1e-5);
        assert!((shortest_angle(-pi / 2.0) + pi / 2.0).abs() < 1e-5);
        assert!((shortest_angle(3.0 * pi / 2.0) + pi / 2.0).abs() < 1e-5);
    }

    #[test]
    fn a_vector_takes_two_cells() {
        let v = Vec3::at([1.0, 2.0, 3.0]);
        assert_eq!((v.x, v.y, v.z, v.w), (1.0, 2.0, 3.0, 0.0));
    }

    #[test]
    fn the_configured_model_is_tried_first() {
        let rising = model_candidates("player_story000_00");
        assert_eq!(rising.first().copied(), Some(model::key("player_story000_00")));
        assert_eq!(rising.len(), 2); // the protagonist, then an ambient ped
        let ambient = model_candidates("a_m_y_skater_01");
        assert_eq!(
            ambient,
            vec![model::key("a_m_y_skater_01"), model::key("player_story000_00")]
        );
        assert_eq!(model_candidates("").len(), 2); // an empty name still shows someone
    }

    #[test]
    fn a_late_model_is_not_reported_ready() {
        let models = Models::new(model_candidates("player_story000_00"), Instant::now());
        assert!(!models.ready());
        assert_eq!(models.key(), model::key("player_story000_00"));
    }
}
