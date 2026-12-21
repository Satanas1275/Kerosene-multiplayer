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
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::glide::{Glide, shortest_angle};
use crate::entities;
use crate::legs::{self, Pace, Pacer};
use crate::live::Live;
use crate::model;
use crate::net;
use crate::proto::{Gun, Ride, Shot, World};
use crate::share::{Local, Peer, Shared, Status};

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
    fn GetLocalTime(out: *mut LocalTime);
}

/// `SYSTEMTIME`, for the clock the legs test's own log is stamped with.
#[repr(C)]
#[derive(Default)]
#[allow(dead_code)]
struct LocalTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    millis: u16,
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

struct Hook {
    script_register: FnScriptRegister,
    script_unregister: Option<FnScriptUnregister>,
    script_wait: FnScriptWait,
    native_init: FnNativeInit,
    native_exists: Option<unsafe extern "system" fn(u64) -> i32>,
    native_push: FnNativePush,
    native_call: FnNativeCall,
    spawn_ped: FnSpawnPed,
    draw_text: FnDrawText,
    draw_rect: Option<FnDrawRect>,
    notify: Option<FnNotify>,
    log: Option<FnLog>,
    keyboard_register: Option<FnKeyboardRegister>,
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
            native_exists: unsafe { symbol(module, "nativeExists") },
            native_init: unsafe { symbol(module, "nativeInit") }?,
            native_push: unsafe { symbol(module, "nativePush64") }?,
            native_call: unsafe { symbol(module, "nativeCall") }?,
            spawn_ped: unsafe { symbol(module, "spawnPed") }?,
            draw_text: unsafe { symbol(module, "drawText") }?,
            draw_rect: unsafe { symbol(module, "drawRect") },
            notify: unsafe { symbol(module, "showNotification") },
            log: unsafe { symbol(module, "logLine") },
            keyboard_register: unsafe { symbol(module, "keyboardHandlerRegister") },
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

mod wardrobe;

mod id {
    pub const IS_MODEL_A_PED: u64 = 0x292E82253C0F6216;
    pub const PLAYER_PED_ID: u64 = 0x6471_F11F_F69D_8A77;
    pub const GET_ENTITY_COORDS: u64 = 0x6C66_0BB2_5792_A0F9;
    pub const GET_ENTITY_HEADING: u64 = 0x91D0_AAF8_3DCF_226A;
    pub const GET_ENTITY_HEALTH: u64 = 0x158C_3F08_7DC9_7878;
    pub const IS_PED_DEAD_OR_DYING: u64 = 0x7736_AFC7_CCE8_2124;
    /// Places the entity's own origin, not its centre: `SET_ENTITY_COORDS`
    /// lifts a ped by its size, which is what made the puppets hover.
    pub const SET_ENTITY_COORDS_NO_OFFSET: u64 = 0x53E2_5C7A_DC65_CCAE;
    pub const SET_ENTITY_VELOCITY: u64 = 0x9169_2E90_E366_4484;
    /// How fast the engine itself has the entity moving: the number its gait is
    /// blended from.
    pub const SET_ENTITY_HEADING: u64 = 0xBA3B_9AE4_30D4_63F9;
    pub const DOES_ENTITY_EXIST: u64 = 0xD1F0_E988_2BD4_2914;
    pub const SET_ENTITY_VISIBLE: u64 = 0x37B2_7ED0_E86B_4B03;
    pub const SET_ENTITY_CAN_BE_DAMAGED: u64 = 0x46F1_79E0_F2F9_2ADD;
    pub const GET_ENTITY_CAN_BE_DAMAGED: u64 = 0x0D0F_FA02_8A20_618C;
    pub const SET_ENTITY_CAN_BE_DAMAGED_BY_RELATIONSHIP_GROUP: u64 = 0x79B6_1FEA_F10E_504E;
    pub const GET_PED_RELATIONSHIP_GROUP_HASH: u64 = 0x9D26_A0FB_8242_2FB7;
    pub const SET_PED_RELATIONSHIP_GROUP_HASH: u64 = 0x7D62_226D_37F5_8B53;
    pub const SET_PED_RELATIONSHIP_GROUP_DEFAULT_HASH: u64 = 0xAE78_6617_524C_0DF9;
    pub const SET_PED_CONFIG_FLAG: u64 = 0x40BE_3B9C_E6EC_01B3;
    pub const SET_ENTITY_INVINCIBLE: u64 = 0x3BD9_0347_5A3C_78C9;
    pub const DELETE_ENTITY: u64 = 0x42E6_5B68_B32C_7387;
    pub const DELETE_PED: u64 = 0x066C_9A3A_33F1_0EBF;
    pub const DELETE_VEHICLE: u64 = 0x73B5_8F07_1DF5_6F62;
    pub const IS_ENTITY_A_PED: u64 = 0xD225_B15A_307E_896E;
    pub const GET_PLAYERS_LAST_VEHICLE: u64 = 0xF4F4_E615_D069_188D;
    pub const GET_PED_IN_VEHICLE_SEAT: u64 = 0x8F49_AC99_44BF_22DD;
    pub const SET_PARKED_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME: u64 = 0xC729_E2B5_0120_5689;
    pub const IS_ENTITY_A_VEHICLE: u64 = 0xA033_13B3_3C26_950B;
    pub const IS_PED_A_PLAYER: u64 = 0x7393_4974_EDAC_B3CB;
    pub const GET_ENTITY_MODEL: u64 = 0x6DEF_2C9A_2589_560C;
    /// The game's own list of what is around a ped: they write a pointer to
    /// their managed array into the buffer, not the list itself.
    pub const GET_PED_NEARBY_PEDS: u64 = 0x8173_B594_DC07_0A03;
    pub const GET_PED_NEARBY_VEHICLES: u64 = 0x05DE_F27D_3007_9634;
    /// The nearest ped around a point: the fallback when the game's
    /// own list cannot be read.
    pub const GET_CLOSEST_PED: u64 = 0x5880_7E9B_3CC5_4789;
    pub const DISABLE_AMBIENT_ROAD_POPULATION: u64 = 0x577D_A37A_3923_3D5C;
    pub const ENABLE_AMBIENT_ROAD_POPULATION: u64 = 0x1ADD_715E_436F_420B;
    pub const SET_AMBIENT_VEHICLE_RANGE: u64 = 0xFA3F_F61B_2CBD_A50C;
    pub const SET_AMBIENT_PED_DENSITY: u64 = 0x1DF5_91DA_54F2_AAC0;
    // Per-frame density multipliers: stop calling them and the city comes back.
    pub const SET_PED_DENSITY_MULTIPLIER_THIS_FRAME: u64 = 0x20E1_0293_D13A_DD21;
    pub const SET_SCENARIO_PED_DENSITY_MULTIPLIER_THIS_FRAME: u64 = 0x5E3F_C767_85AA_9EBC;
    pub const SET_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME: u64 = 0x03D8_4ECC_9F9C_8B14;
    pub const SET_RANDOM_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME: u64 = 0x6F1E_15F3_E06E_2BBB;
    pub const SET_ENTITY_AS_MISSION_ENTITY: u64 = 0xF7D1_A791_23E6_3D77;
    // Making a puppet *do* something: the engine only animates what it moves
    // itself, so a replicated ped is tasked to walk and a car is driven.
    pub const TASK_GO_STRAIGHT_TO_COORD: u64 = 0xB0E1_9074_2894_A84B;
    // A double's gait: the walk task again, this time left alive between two
    // placements, and what the engine says the ped is doing with it.
    pub const CLEAR_PED_TASKS: u64 = 0xE950_0D32_1E10_C3ED;
    pub const SET_PED_KEEP_TASK: u64 = 0xF043_FD10_68E2_C789;
    pub const GET_ENTITY_SPEED: u64 = 0x5ACC_207E_0494_5AEF;
    pub const IS_PED_WALKING: u64 = 0xD464_F8E5_21B3_E7B4;
    pub const IS_PED_RUNNING: u64 = 0xE890_D75D_3AD7_9003;
    pub const IS_PED_SPRINTING: u64 = 0xD3F0_3E97_A81B_A832;
    pub const GET_PED_DESIRED_MOVE_BLEND_RATIO: u64 = 0x357A_EC12_7AE8_2B59;
    pub const GET_SCRIPT_TASK_STATUS: u64 = 0x79CD_772A_880E_4147;
    /// `joaat("SCRIPT_TASK_GO_STRAIGHT_TO_COORD")`: the earlier engines name a
    /// script task with the `SCRIPT_` prefix when its status is asked for, and
    /// answer `7` for a name the ped has no task under.  The status asked with
    /// `joaat("TASK_GO_STRAIGHT_TO_COORD")` was therefore `7` whatever the ped
    /// was doing.
    pub const SCRIPT_TASK_WALK_NAME: u64 = 0x7D8F_4411;
    /// `joaat("TASK_GO_STRAIGHT_TO_COORD")`, the name the first measurement
    /// asked by: logged beside the other, so the log settles which one counts.
    pub const TASK_WALK_NAME: u64 = 0x80A9_E7A7;
    /// Forces the locomotion clip itself (`gait=2` and `3`), by the names the
    /// earlier engines use: `joaat("motionstate_walk")` and its siblings.
    /// Unchecked on this build.
    pub const FORCE_PED_MOTION_STATE: u64 = 0xB0A8_F235_0D76_9A2F;
    /// The ground under a point: Kerosene's `groundZ` (teleports, bodyguards,
    /// parked cars).  The legs test lays its lines only on flat ground.
    pub const GET_GROUND_Z_AND_NORMAL_FOR_3D_COORD: u64 = 0x9CE6_1954_D5D6_3565;
    pub const MOTION_WALK: u64 = 0xD827_C3DB;
    pub const MOTION_RUN: u64 = 0xFFF7_E7A4;
    pub const MOTION_SPRINT: u64 = 0xBD88_17DB;
    pub const MOTION_IDLE: u64 = 0x9072_A713;
    // The legs test's probe and the guided ways (`gait=8`, `9`, `10`): the
    // movement orders Kerosene gives in game, with its own arguments, and the
    // ped groups its bodyguards walk in.
    pub const CLEAR_PED_TASKS_IMMEDIATELY: u64 = 0x834C_DF67_555C_B075;
    pub const TASK_GO_TO_COORD_ANY_MEANS: u64 = 0x8705_C177_A43B_B734;
    pub const TASK_WANDER_STANDARD: u64 = 0xD8B0_95E4_4463_1F88;
    pub const TASK_FOLLOW_TO_OFFSET_OF_ENTITY: u64 = 0xCA84_7381_CFB5_1BD1;
    pub const CREATE_GROUP: u64 = 0xF011_E5C2_6FC8_F141;
    pub const REMOVE_GROUP: u64 = 0x8950_8FAC_714D_096F;
    pub const SET_PED_AS_GROUP_LEADER: u64 = 0xAB9A_0431_D587_E69F;
    pub const SET_PED_AS_GROUP_MEMBER: u64 = 0x9A24_CE4A_60CB_7F01;
    pub const REMOVE_PED_FROM_GROUP: u64 = 0x04EB_943D_128B_FF80;
    pub const IS_PED_GROUP_MEMBER: u64 = 0xCB98_EE6E_644F_E1C7;
    pub const SET_PED_CAN_TELEPORT_TO_GROUP_LEADER: u64 = 0x4C0D_B9B8_D1D0_BDBF;
    pub const GET_PED_GROUP_INDEX: u64 = 0x4B18_598A_0E9D_1ECC;
    pub const FREEZE_ENTITY_POSITION: u64 = 0x294E_68AB_8261_0485;
    // What a ped is, for the probe's log: who owns it and what it is doing.
    pub const IS_ENTITY_A_MISSION_ENTITY: u64 = 0xB24B_442E_EC7E_6F09;
    pub const GET_ENTITY_POPULATION_TYPE: u64 = 0x4928_47A4_521D_779D;
    pub const IS_PED_FLEEING: u64 = 0xC7E0_7B7D_4433_1FF4;
    pub const IS_PED_RAGDOLL: u64 = 0xA7E3_A4AA_B81B_1688;
    pub const IS_PED_IN_COMBAT: u64 = 0x9959_D871_B7A6_0E03;
    pub const IS_PED_USING_ANY_SCENARIO: u64 = 0x7F07_AEBC_A854_B5CF;
    pub const IS_PED_HUMAN: u64 = 0x566D_8862_467F_F9E2;
    pub const IS_ENTITY_IN_AIR: u64 = 0xB68D_FF49_7791_C813;
    /// The other orders' status names, both ways, as for the walk order:
    /// `joaat("SCRIPT_TASK_…")` and `joaat("TASK_…")`.
    pub const SCRIPT_TASK_ANY_MEANS_NAME: u64 = 0x9339_9E79;
    pub const TASK_ANY_MEANS_NAME: u64 = 0xF91D_F93B;
    // The push (`gait=12`, `13`): Kerosene's Run Speed force, and what it
    // checks before it pushes (never in the air, where a push adds up).
    pub const APPLY_FORCE_TO_ENTITY: u64 = 0xCCC0_F63B_0EA1_70A2;
    pub const IS_PED_ON_FOOT: u64 = 0x4C80_A64D_FE01_1982;
    pub const IS_PED_FALLING: u64 = 0x0E3B_205C_046D_5EFD;
    pub const IS_PED_JUMPING: u64 = 0xFF5F_4068_3125_43A6;
    pub const IS_PED_CLIMBING: u64 = 0xB740_19DC_AC17_34B0;
    pub const IS_PED_VAULTING: u64 = 0x0A8C_F4A1_EE83_8F2E;
    pub const SCRIPT_TASK_WANDER_NAME: u64 = 0xBBA3_B7CA;
    pub const TASK_WANDER_NAME: u64 = 0xAF59_151A;
    pub const SCRIPT_TASK_FOLLOW_NAME: u64 = 0x3EF8_67F4;
    pub const TASK_FOLLOW_NAME: u64 = 0x2DF5_A6AC;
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
    // Guns: what is in a hand, where a shot goes, and who it hurts.  Each of
    // these is a native Kerosene calls in game (see its `weapons.cpp`).
    /// Writes the weapon in the ped's hands, as a hash, into the pointer given.
    pub const GET_CURRENT_PED_WEAPON: u64 = 0x465F_E2AB_C578_1BB4;
    /// TRUE while the ped is firing: the edge of it is what one round is.
    pub const IS_PED_SHOOTING: u64 = 0x32F8_0E5E_CB9E_97D7;
    /// The weapon's group, as `joaat("GROUP_…")`: which kind of gun it is.
    pub const GET_WEAPONTYPE_GROUP: u64 = 0xAE66_00DA_1235_EB35;
    pub const GET_GAMEPLAY_CAM_COORD: u64 = 0xF467_A691_A6AC_DFDF;
    pub const GET_GAMEPLAY_CAM_ROT: u64 = 0xA7D6_A859_FDAD_2D4A;
    pub const APPLY_DAMAGE_TO_PED: u64 = 0x29C0_E72B_968E_A831;
    pub const IS_WEAPON_VALID: u64 = 0xA30C_CB4C_6C83_8EE9;
    /// Fallback if no gameplay camera is available.
    pub const GET_ENTITY_FORWARD_VECTOR: u64 = 0xA44F_6468_DBED_263F;
    /// A synchronous line probe through the world: where a shot would land.
    pub const START_SHAPE_TEST_LOS: u64 = 0x5CE1_AA79_C886_F927;
    pub const GET_SHAPE_TEST_RESULT: u64 = 0xAEF7_04E2_1217_5383;
    /// One round, fired by this game, between two points and ignoring two
    /// entities the round must not count as a hit.
    pub const SHOOT_BULLET: u64 = 0xF485_D074_1C58_8BD1;
    pub const SET_ENTITY_HEALTH: u64 = 0x7420_54EA_53D8_9812;
    /// Puts a weapon the ped has just been given into its hands.
    pub const SET_CURRENT_PED_WEAPON: u64 = 0xAB68_83F3_5209_6D4D;
    /// The ammo a weapon of this kind feeds on, and filling it.
    pub const GET_PED_AMMO_TYPE: u64 = 0xCD94_608B_8015_2C74;
    pub const SET_PED_AMMO: u64 = 0xEE18_9281_A02E_1E0F;
    /// A weapon as an inventory item: what gives a puppet its gun.
    pub const GIVE_ITEM_TO_PED: u64 = 0xF6B9_0B9A_3B4F_8493;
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
            &[a, b, xy, zw, 0, 0, 0, NO_RADIUS],
        );
        // `SET_ENTITY_VELOCITY` takes a whole vector, which is two cells (x
        // and y in the first, z in the second, as `pack` lays them out): with
        // the z cell missing the engine read whatever the previous native had
        // left and launched the ped, and a third cell is one too many.
        call(hook, id::SET_ENTITY_VELOCITY, &[a, b, 0, 0]);
    }
}

/// Puts a ped on the spot it is drawn at *and* gives it the velocity that spot
/// implies.  A ped placed with its velocity zeroed is a ped the engine reads as
/// standing, so it plays its idle clip while it slides along; the walk task is
/// not enough on its own, because the engine blends the gait from the movement
/// it sees.  Between two placements the engine then moves the ped by that same
/// velocity, which is the motion the following placement repeats.
unsafe fn carry(hook: &Hook, e: Entity, p: [f32; 3], v: [f32; 3]) {
    let [a, b] = e.cells();
    let xy = (p[0].to_bits() as u64) | ((p[1].to_bits() as u64) << 32);
    let zw = p[2].to_bits() as u64;
    let vxy = (v[0].to_bits() as u64) | ((v[1].to_bits() as u64) << 32);
    unsafe {
        call(hook, id::SET_ENTITY_COORDS_NO_OFFSET, &[a, b, xy, zw, 0, 0, 0, NO_RADIUS]);
        call(hook, id::SET_ENTITY_VELOCITY, &[a, b, vxy, v[2].to_bits() as u64]);
    }
}

/// The last cell of `SET_ENTITY_COORDS_NO_OFFSET`: the native takes three flags
/// *and a float* after the position (`Entity, Vector3, BOOL, BOOL, BOOL,
/// float` in ViceHook's `natives.h`), and Kerosene passes `-1.0` there in every
/// call it makes.  With the cell missing the engine read whatever the previous
/// native had pushed.
const NO_RADIUS: u64 = (-1.0f32).to_bits() as u64;

/// [`carry`] for a ped that is walking on a task: the same placement, with the
/// native's first two flags set.  They are the engine's "keep the tasks" and
/// "keep the IK" (the order the earlier engines have, and the values Kerosene's
/// own per-frame placement of a running ped uses: `TRUE, TRUE, FALSE, -1.0`).
/// With them at `0` every placement throws the ped's tasks away, which is why a
/// double that was given a walk *and* placed once per frame never took a step.
unsafe fn carry_walking(hook: &Hook, e: Entity, p: [f32; 3], v: [f32; 3]) {
    let [a, b] = e.cells();
    let xy = (p[0].to_bits() as u64) | ((p[1].to_bits() as u64) << 32);
    let zw = p[2].to_bits() as u64;
    let vxy = (v[0].to_bits() as u64) | ((v[1].to_bits() as u64) << 32);
    unsafe {
        call(hook, id::SET_ENTITY_COORDS_NO_OFFSET, &[a, b, xy, zw, 1, 1, 0, NO_RADIUS]);
        call(hook, id::SET_ENTITY_VELOCITY, &[a, b, vxy, v[2].to_bits() as u64]);
    }
}

/// [`carry_walking`] without the velocity: the placement alone (`gait=5`), for
/// a ped whose own task is what moves it between two frames.
unsafe fn place_walking(hook: &Hook, e: Entity, p: [f32; 3]) {
    let [a, b] = e.cells();
    let xy = (p[0].to_bits() as u64) | ((p[1].to_bits() as u64) << 32);
    let zw = p[2].to_bits() as u64;
    unsafe {
        call(hook, id::SET_ENTITY_COORDS_NO_OFFSET, &[a, b, xy, zw, 1, 1, 0, NO_RADIUS]);
    }
}

/// Ends the ped's tasks, so a peer who stopped is left standing.
unsafe fn clear_tasks(hook: &Hook, ped: Entity) {
    let [a, b] = ped.cells();
    unsafe { call(hook, id::CLEAR_PED_TASKS, &[a, b, 0, 0]) };
}

/// Lets a double keep the task it is given: nothing in the street may replace
/// it, and the engine does not drop it when the script that gave it moves on.
unsafe fn keep_task(hook: &Hook, ped: Entity) {
    let [a, b] = ped.cells();
    unsafe { call(hook, id::SET_PED_KEEP_TASK, &[a, b, 1]) };
}

/// The last two cells of a walk task and its time limit, as each way of giving
/// legs passes them.  The game's own name for the last float is not known; it
/// is the one Kerosene's lab passes `0.0` in and this mod's own street walk
/// (`task_walk`, the walk that plays on the host's pedestrians) `0.5`.  With
/// `0.0` (`gait=7`, the first patches) the task was never seen running on a
/// double in one game: status 7 from the first frame, blend ratio `0.00`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct WalkCells {
    time: u64,
    last: f32,
}

/// The walk order with no time limit (`-1`, never warp), for the probe.
const FOREVER: WalkCells = WalkCells { time: 0xFFFF_FFFF, last: 0.5 };

/// What each `gait` passes: `6` is exactly the street walk's own cells.
fn walk_cells(mode: u8) -> WalkCells {
    match mode {
        6 => WalkCells { time: 3_000, last: 0.5 },
        7 => WalkCells { time: 20_000, last: 0.0 },
        _ => WalkCells { time: 20_000, last: 0.5 },
    }
}

/// The walk a double is given: `TASK_GO_STRAIGHT_TO_COORD`, the move-blend
/// ratio itself (1 walks, 2 runs, 3 sprints), the time limit and the last cell
/// of [`walk_cells`], the rest as both Kerosene's lab and the street walk pass
/// them.
unsafe fn task_stride(hook: &Hook, ped: Entity, to: [f32; 3], blend: f32, cells: WalkCells) {
    let [a, b] = ped.cells();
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
                cells.time,
                0,
                0,
                u64::from(0.5f32.to_bits()),
                u64::from(cells.last.to_bits()),
                0,
            ],
        );
    }
}

/// The walk task's status on `ped` right now, under the name the engine files
/// script tasks by: `0` or `1` is a walk that runs, `7` none.
unsafe fn walk_status(hook: &Hook, ped: Entity) -> u32 {
    let [a, b] = ped.cells();
    unsafe { cell(hook, id::GET_SCRIPT_TASK_STATUS, &[a, b, id::SCRIPT_TASK_WALK_NAME, 0]) as u32 }
}

/// Forces the ped's locomotion state, for `gait=2` and `3`.
unsafe fn force_motion(hook: &Hook, ped: Entity, state: u64) {
    let [a, b] = ped.cells();
    unsafe { call(hook, id::FORCE_PED_MOTION_STATE, &[a, b, state, 0, 0, 0]) };
}

/// What the engine says a double is doing, for the log: its own speed, whether
/// it calls that walking or running, the blend ratio it wants, and the status
/// of the order it is on under the two names an order may be filed by.
unsafe fn gait_report(hook: &Hook, ped: Entity, names: (u64, u64)) -> String {
    let [a, b] = ped.cells();
    unsafe {
        let (speed, mbr, walk, run, sprint) = gait_now(hook, ped);
        let task = cell(hook, id::GET_SCRIPT_TASK_STATUS, &[a, b, names.0, 0]) as u32;
        let plain = cell(hook, id::GET_SCRIPT_TASK_STATUS, &[a, b, names.1, 0]) as u32;
        format!(
            "engine {speed:.2} m/s walk={} run={} sprint={} mbr={mbr:.2} task={task} (plain name {plain})",
            u8::from(walk),
            u8::from(run),
            u8::from(sprint)
        )
    }
}

/// The engine's own speed of a ped, the move-blend ratio it wants, and whether
/// it calls that walking, running or sprinting.
unsafe fn gait_now(hook: &Hook, ped: Entity) -> (f32, f32, bool, bool, bool) {
    let [a, b] = ped.cells();
    unsafe {
        (
            f32::from_bits(cell(hook, id::GET_ENTITY_SPEED, &[a, b]) as u32),
            f32::from_bits(cell(hook, id::GET_PED_DESIRED_MOVE_BLEND_RATIO, &[a, b]) as u32),
            cell(hook, id::IS_PED_WALKING, &[a, b]) & 0xFF != 0,
            cell(hook, id::IS_PED_RUNNING, &[a, b]) & 0xFF != 0,
            cell(hook, id::IS_PED_SPRINTING, &[a, b]) & 0xFF != 0,
        )
    }
}

/// The status of an order on `ped` under its two names.
unsafe fn status_of(hook: &Hook, ped: Entity, names: (u64, u64)) -> (u32, u32) {
    let [a, b] = ped.cells();
    unsafe {
        (
            cell(hook, id::GET_SCRIPT_TASK_STATUS, &[a, b, names.0, 0]) as u32,
            cell(hook, id::GET_SCRIPT_TASK_STATUS, &[a, b, names.1, 0]) as u32,
        )
    }
}

/// The names the order a `gait` gives is filed by: the follow order for the
/// guided ways, the walk order for the rest.
fn status_names(mode: u8) -> (u64, u64) {
    if legs::guided(mode) {
        (id::SCRIPT_TASK_FOLLOW_NAME, id::TASK_FOLLOW_NAME)
    } else {
        (id::SCRIPT_TASK_WALK_NAME, id::TASK_WALK_NAME)
    }
}

/// The names the order a trial of the probe gives is filed by.
fn trial_names(trial: legs::Trial) -> (u64, u64) {
    match trial {
        legs::Trial::Straight
        | legs::Trial::ClearedStraight
        | legs::Trial::StraightForever
        | legs::Trial::Street => {
            (id::SCRIPT_TASK_WALK_NAME, id::TASK_WALK_NAME)
        }
        legs::Trial::AnyMeans => (id::SCRIPT_TASK_ANY_MEANS_NAME, id::TASK_ANY_MEANS_NAME),
        legs::Trial::Wander => (id::SCRIPT_TASK_WANDER_NAME, id::TASK_WANDER_NAME),
        legs::Trial::FollowPlayer => (id::SCRIPT_TASK_FOLLOW_NAME, id::TASK_FOLLOW_NAME),
    }
}

/// Ends every task a ped has at once: what Kerosene does to each bodyguard it
/// spawns before it gives it anything ("a ped created into gunfire is already
/// fleeing by the time we get the handle").
unsafe fn clear_now(hook: &Hook, ped: Entity) {
    let [a, b] = ped.cells();
    unsafe { call(hook, id::CLEAR_PED_TASKS_IMMEDIATELY, &[a, b, 0, 0]) };
}

/// `TASK_GO_TO_COORD_ANY_MEANS`, with the arguments Kerosene's lab gives it
/// (`goto`): no vehicle, no flags, `-1.0` last.
unsafe fn task_any_means(hook: &Hook, ped: Entity, to: [f32; 3], blend: f32) {
    let [a, b] = ped.cells();
    let [xy, z] = pack(to);
    unsafe {
        call(
            hook,
            id::TASK_GO_TO_COORD_ANY_MEANS,
            &[a, b, xy, z, u64::from(blend.to_bits()), 0, 0, 0, 0, u64::from((-1.0f32).to_bits())],
        );
    }
}

/// `TASK_WANDER_STANDARD`, with the arguments Kerosene's lab gives it.
unsafe fn task_wander(hook: &Hook, ped: Entity) {
    let [a, b] = ped.cells();
    unsafe { call(hook, id::TASK_WANDER_STANDARD, &[a, b, u64::from(10.0f32.to_bits()), 10]) };
}

/// `TASK_FOLLOW_TO_OFFSET_OF_ENTITY`, with the arguments Kerosene gives its
/// bodyguards (`engine_vicehook.cpp`, `ped::follow`): `offset` from `leader`
/// in its own frame, at the move-blend ratio `blend`, for as long as it takes
/// (`-1`), stopping within 0.75 m, and following on after it has arrived.
unsafe fn task_follow(hook: &Hook, ped: Entity, leader: Entity, offset: [f32; 3], blend: f32) {
    let [a, b] = ped.cells();
    let [la, lb] = leader.cells();
    let [xy, z] = pack(offset);
    unsafe {
        call(
            hook,
            id::TASK_FOLLOW_TO_OFFSET_OF_ENTITY,
            &[
                a,
                b,
                la,
                lb,
                xy,
                z,
                u64::from(blend.to_bits()),
                u64::from((-1i32) as u32),
                u64::from(0.75f32.to_bits()),
                1,
                0,
                0,
                0,
                0,
            ],
        );
    }
}

/// What a ped is, in a few words, for the probe's log: whether it is a
/// mission entity, its population type, and anything the engine says it is
/// busy with that would come before an order.
unsafe fn ped_state(hook: &Hook, ped: Entity) -> String {
    let [a, b] = ped.cells();
    let flag = |native: u64, rest: &[u64]| -> u8 {
        let mut cells = vec![a, b];
        cells.extend_from_slice(rest);
        u8::from(unsafe { cell(hook, native, &cells) } & 0xFF != 0)
    };
    let pop = unsafe { cell(hook, id::GET_ENTITY_POPULATION_TYPE, &[a, b]) } as u32;
    format!(
        "mission entity={} population 0x{pop:08X} fleeing={} ragdoll={} in combat={} in a scenario={} in the air={} human={}",
        flag(id::IS_ENTITY_A_MISSION_ENTITY, &[]),
        flag(id::IS_PED_FLEEING, &[]),
        flag(id::IS_PED_RAGDOLL, &[]),
        flag(id::IS_PED_IN_COMBAT, &[0, 0]),
        flag(id::IS_PED_USING_ANY_SCENARIO, &[0]),
        flag(id::IS_ENTITY_IN_AIR, &[]),
        flag(id::IS_PED_HUMAN, &[]),
    )
}

// ---- The hidden guide (`gait=8`, `9`, `10`) ----------------------------------
//
// Kerosene's bodyguards walk under larp, where the walk order is refused: they
// are given its follow order after the player and are members of the player's
// ped group.  A double has no player to follow, so it is given one: a ped of
// its own, hidden, frozen and without collision, put a couple of metres ahead
// of where the double is drawn, every frame.  The double follows it on the
// same order (`8`, `9`), or as the leader of a ped group of their own (`10`).

/// The model a guide is made of: a street model, as Kerosene's bodyguards are.
/// Nobody sees it.
const GUIDE_MODEL: &str = "g_m_m_guardia_00";

/// A double's hidden guide.
struct Guide {
    ped: Entity,
    /// The ped group the double is in behind it (`gait=10`).
    group: Option<Entity>,
    /// Where it was last put.
    put: [f32; 3],
    /// The pace the double was last ordered after it at (`8`, `9`), and when.
    pace: Option<Pace>,
    at: Instant,
    /// When the order is next checked to still be on (see [`GUIDE_CHECK`]),
    /// and since when the peer has been moving without a stop.
    check: Instant,
    moving: Option<Instant>,
    /// `gait=12`: how far ahead it goes at each pace (it adapts, see
    /// `legs::lead_step`), the last frame it was led, and since when the
    /// double has stood short of its standing peer's spot.
    leads: [f32; 3],
    last: Option<Instant>,
    still: Option<Instant>,
    /// `gait=14`: the pace the peer was last seen at, and since when.
    steady: Option<(Pace, Instant)>,
    /// `gait=16`: the run or sprint the double was last started into.
    started: Option<Pace>,
}

/// How often a double following its guide is checked to still be walking,
/// while its peer moves: an order the game has dropped is given again.  A peer
/// that has just set off is not checked: its double has not stepped yet.
const GUIDE_CHECK: Duration = Duration::from_secs(3);
const GUIDE_SET_OFF: Duration = Duration::from_secs(1);

/// What makes a guide invisible and keeps it out of the world's way: Kerosene's
/// own way of hiding a ped (`game.cpp`, `hide`), and nothing it could react to.
unsafe fn hide_guide(hook: &Hook, ped: Entity) {
    let [a, b] = ped.cells();
    unsafe {
        call(hook, id::SET_ENTITY_AS_MISSION_ENTITY, &[a, b, 1, 1]);
        call(hook, id::SET_ENTITY_VISIBLE, &[a, b, 0]);
        call(hook, id::SET_ENTITY_COLLISION, &[a, b, 0, 0, 0]);
        call(hook, id::FREEZE_ENTITY_POSITION, &[a, b, 1]);
        call(hook, id::SET_ENTITY_INVINCIBLE, &[a, b, 1]);
        call(hook, id::SET_BLOCKING_OF_NON_TEMPORARY_EVENTS, &[a, b, 1]);
    }
}

/// Puts the guide at `p`, facing `h`.  It is frozen, so nothing but this
/// moves it.
unsafe fn put_guide(hook: &Hook, ped: Entity, p: [f32; 3], h: f32) {
    let [a, b] = ped.cells();
    let [xy, z] = pack(p);
    unsafe {
        call(hook, id::SET_ENTITY_COORDS_NO_OFFSET, &[a, b, xy, z, 0, 0, 0, NO_RADIUS]);
        call(hook, id::SET_ENTITY_HEADING, &[a, b, u64::from(h.to_bits())]);
    }
}

/// A ped group led by `leader` with `member` in it, the way Kerosene's
/// bodyguards join the player's: no teleporting to the leader (the pop that
/// looks like a respawn).  `None` when the game gives no group.
unsafe fn make_group(hook: &Hook, leader: Entity, member: Entity) -> Option<Entity> {
    let group = unsafe { entity_of(hook, id::CREATE_GROUP, &[0]) };
    if !group.valid() {
        return None;
    }
    let [la, lb] = leader.cells();
    let [ma, mb] = member.cells();
    let [ga, gb] = group.cells();
    unsafe {
        call(hook, id::SET_PED_AS_GROUP_LEADER, &[la, lb, ga, gb, 0]);
        call(hook, id::SET_PED_AS_GROUP_MEMBER, &[ma, mb, ga, gb]);
        call(hook, id::SET_PED_CAN_TELEPORT_TO_GROUP_LEADER, &[ma, mb, ga, gb, 0]);
    }
    Some(group)
}

/// Whether `ped` is a member of `group`.
unsafe fn in_group(hook: &Hook, ped: Entity, group: Entity) -> bool {
    let [a, b] = ped.cells();
    let [ga, gb] = group.cells();
    unsafe { cell(hook, id::IS_PED_GROUP_MEMBER, &[a, b, ga, gb, 0]) & 0xFF != 0 }
}

/// How long a double has stood short of its standing peer's spot before it is
/// put on it (`gait=12`).
const STAND_SETTLE: Duration = Duration::from_secs(1);
/// How far a pushed double (`gait=13`) may face away from its way before it is
/// turned: a turn every frame would be a placement every frame.
const HEADING_SLACK: f32 = 0.25;

/// Pushes a double on its own legs towards its spot (`gait=12`, `13`) the way
/// Kerosene's Run Speed pushes the player (`player.cpp`, `runBoost`): a force
/// of type 1 in the ped's own frame, only while it is on foot and on the
/// ground (in the air a push adds up frame after frame: Kerosene saw one fling
/// the player 230 m), and not while it falls, jumps, climbs, vaults or lies in
/// a ragdoll; with `legs`, only while the engine says it walks, runs or
/// sprints, so that a double with no legs is not slid along.  Returns the
/// extra velocity it was given.
unsafe fn push_double(
    hook: &Hook,
    ped: Entity,
    goal: [f32; 3],
    legs: bool,
    way: Option<[f32; 3]>,
    most: f32,
) -> Option<[f32; 2]> {
    let [a, b] = ped.cells();
    let yes = |native: u64| (unsafe { cell(hook, native, &[a, b]) }) & 0xFF != 0;
    if legs && !(yes(id::IS_PED_WALKING) || yes(id::IS_PED_RUNNING) || yes(id::IS_PED_SPRINTING)) {
        return None;
    }
    if !yes(id::IS_PED_ON_FOOT)
        || yes(id::IS_ENTITY_IN_AIR)
        || yes(id::IS_PED_FALLING)
        || yes(id::IS_PED_JUMPING)
        || yes(id::IS_PED_RAGDOLL)
        || yes(id::IS_PED_CLIMBING)
        || yes(id::IS_PED_VAULTING)
    {
        return None;
    }
    let here = unsafe { coords(hook, ped) };
    let h = unsafe { heading(hook, ped) };
    // With the velocity of its spot given, a double not yet up to that speed
    // (a forced gait takes a moment to set off) is pushed up to it as well.
    let (force, dv) = match way {
        Some(v) => {
            let speed = f32::from_bits(unsafe { cell(hook, id::GET_ENTITY_SPEED, &[a, b]) } as u32);
            legs::push_with(here, goal, h, legs::feed(v, speed), most)?
        }
        None => legs::push_with(here, goal, h, [0.0; 2], most)?,
    };
    let [xy, z] = pack([force[0], force[1], 0.0]);
    // Kerosene's call: type 1, no offset, bone 0, direction and force in the
    // ped's own frame, the up vector ignored.
    unsafe { call(hook, id::APPLY_FORCE_TO_ENTITY, &[a, b, 1, xy, z, 0, 0, 0, 1, 1, 1, 0, 1]) };
    Some(dv)
}

/// What one frame asks of a guided double: the way (`gait`), the peer's pace
/// (`None` while it stands), where the double is drawn and which way it
/// faces, the velocity of the path it is drawn on, the push its spot implies
/// this frame (none when the spot held still), and whether that spot moved or
/// the double must be put on it anyway.
#[derive(Debug, Clone, Copy)]
struct Order {
    mode: u8,
    going: Option<Pace>,
    goal: [f32; 3],
    goal_h: f32,
    velocity: [f32; 3],
    push: [f32; 3],
    moved: bool,
    settle: bool,
}

/// One frame of a double walked after a hidden guide (`gait=8`, `9`, `10`):
/// the guide is made when there is none and put ahead of the double, and the
/// double is ordered after it (`8`, `9`) or is in its group (`10`), then held
/// on its path (`8`) or put back when it strays (`9`, `10`).
#[allow(clippy::too_many_arguments)]
unsafe fn guided_frame(
    hook: &Hook,
    spawner: &mut create::Spawner,
    stream: &mut Stream,
    puppet: &mut Puppet,
    name: &str,
    order: Order,
    note: bool,
    now: Instant,
) {
    let Order { mode, going, goal, goal_h, velocity, push, moved, settle } = order;
    let say = |line: &str| if note { legs_note(hook, line) } else { log_line(hook, line) };
    if puppet.guide.is_none() && now >= puppet.guide_retry {
        let key = model::key_of(GUIDE_MODEL).unwrap_or(0);
        if unsafe { stream.ready(hook, key, now) } {
            puppet.guide_retry = now + Duration::from_secs(3);
            match spawner.ped(hook, key, goal, goal_h) {
                Ok(ped) => {
                    unsafe { hide_guide(hook, ped) };
                    let group = if mode == 10 { unsafe { make_group(hook, ped, puppet.entity) } } else { None };
                    say(&match (mode, group) {
                        (10, Some(group)) => format!(
                            "guide for {name}: made and hidden; its group 0x{:X}:{:X} has the double in it: {}",
                            group.a,
                            group.b,
                            u8::from(unsafe { in_group(hook, puppet.entity, group) })
                        ),
                        (10, None) => format!("guide for {name}: made and hidden, but the game gave no group to put the double in"),
                        _ => format!("guide for {name}: made and hidden (frozen, no collision)"),
                    });
                    puppet.guide = Some(Guide {
                        ped,
                        group,
                        put: goal,
                        pace: None,
                        at: now,
                        check: now,
                        moving: None,
                        leads: if matches!(mode, 15 | 16) { legs::LEAD_START_ONE } else { legs::LEAD_START },
                        last: None,
                        still: None,
                        steady: None,
                        started: None,
                    });
                }
                Err(why) => say(&format!("no guide for {name}: {why}")),
            }
        }
    }
    let Some(guide) = puppet.guide.as_mut() else {
        // Until there is a guide the double is carried, as with no legs.
        if settle || moved {
            unsafe {
                carry(hook, puppet.entity, goal, push);
                set_heading(hook, puppet.entity, goal_h);
            }
        }
        puppet.p = goal;
        puppet.h = goal_h;
        return;
    };
    // Aimed along the path, not this frame's push: a frame on which the drawn
    // spot holds still between two packets must not pull the guide back onto
    // the double, or the double arrives and stops mid-stride.
    let spot = match going {
        Some(pace) if matches!(mode, 12 | 14..=16) => {
            legs::guide_spot_at(goal, velocity, true, guide.leads[legs::pace_index(pace)])
        }
        _ => legs::guide_spot(goal, velocity, going.is_some()),
    };
    if settle || flat(spot, guide.put) > 0.02 || (spot[2] - guide.put[2]).abs() > 0.05 {
        unsafe { put_guide(hook, guide.ped, spot, goal_h) };
        guide.put = spot;
    }
    // The follow order: given when the peer first moves, and again when its
    // pace changes.  It is never taken back while the way lasts: a peer who
    // stops has its guide on its spot, and the double stops beside it.  Every
    // few seconds of walking the engine is asked whether the double still
    // walks; one that shows nothing at all has had its order dropped.
    let mut again = false;
    guide.moving = if going.is_some() { Some(guide.moving.unwrap_or(now)) } else { None };
    if mode != 10
        && guide.pace.is_some()
        && guide.moving.is_some_and(|since| {
            // On one order the double is a second or two getting into a run.
            now >= since + if matches!(mode, 15 | 16) { GUIDE_SET_OFF * 3 } else { GUIDE_SET_OFF }
        })
        && now >= guide.at + GUIDE_CHECK
        && now >= guide.check
    {
        guide.check = now + GUIDE_CHECK;
        let (speed, mbr, walk, run, sprint) = unsafe { gait_now(hook, puppet.entity) };
        // Not the speed: a double held on its path is pushed along it, and
        // reads as moving whether or not its legs do.
        again = !(walk || run || sprint) && mbr < 0.1;
        if again {
            say(&format!("order to {name} gait={mode} again: the engine reports no walk ({speed:.2} m/s, move blend {mbr:.2})"));
        }
    }
    // `14`: a peer setting off is seen walking, then running, then sprinting
    // within half a second, and an order for each would start the double
    // three times over; its pace is waited on until it has held a moment.
    let steady = match (mode, going) {
        (14, Some(pace)) => {
            let since = match guide.steady {
                Some((seen, since)) if seen == pace => since,
                _ => now,
            };
            guide.steady = Some((pace, since));
            again || now >= since + Duration::from_secs_f32(legs::STEADY)
        }
        (14, None) => {
            guide.steady = None;
            true
        }
        _ => true,
    };
    if mode != 10
        && steady
        && let Some(pace) = going
        // `15`: one order for good, at a sprint; how far ahead its guide goes
        // sets the double's gait, and no change of pace starts it again.
        && (again || if matches!(mode, 15 | 16) { guide.pace.is_none() } else { guide.pace != Some(pace) })
        && now >= guide.at + STRIDE_PAUSE
    {
        unsafe {
            if guide.pace.is_none() {
                keep_task(hook, puppet.entity);
            }
            task_follow(
                hook,
                puppet.entity,
                guide.ped,
                [0.0; 3],
                if matches!(mode, 15 | 16) { Pace::Sprint.blend() } else { pace.blend() },
            );
        }
        if note {
            let (script, plain) = unsafe { status_of(hook, puppet.entity, status_names(mode)) };
            legs_note(
                hook,
                &format!("order to {name} gait={mode} {pace:?} (follow its guide): status {script}/{plain} at once"),
            );
        }
        guide.pace = Some(pace);
        guide.at = now;
    }
    // A double in a group follows its leader with no order; one whose group
    // the game would not make is carried, as with no legs.
    let following = guide.group.is_some() || guide.pace.is_some();
    unsafe {
        if !following {
            // Not ordered yet (the peer has not moved): carried, as with no legs.
            if settle || moved {
                carry(hook, puppet.entity, goal, push);
                set_heading(hook, puppet.entity, goal_h);
            }
        } else if mode == 8 {
            // Held on its path every frame, its order kept: the order plays
            // the gait, the placement keeps the spot.
            carry_walking(hook, puppet.entity, goal, push);
            set_heading(hook, puppet.entity, goal_h);
        } else if matches!(mode, 12 | 14..=16) {
            // On its own legs and never put on its spot while it walks (that
            // stops them): pushed towards it instead, and its guide's lead
            // grows while it keeps needing a push forwards.
            let dt = guide.last.map_or(0.0, |last| now.saturating_duration_since(last).as_secs_f32());
            guide.last = Some(now);
            let here = coords(hook, puppet.entity);
            let off = apart(here, goal);
            puppet.pushed = None;
            let (far, stand_gap) = if matches!(mode, 14..=16) {
                (legs::PUSH_FAR_LOOSE, legs::STAND_GAP_LOOSE)
            } else {
                (legs::PUSH_FAR, legs::STAND_GAP)
            };
            if going.is_none() || going == Some(Pace::Walk) {
                guide.started = None;
            }
            if settle || off > far {
                carry_walking(hook, puppet.entity, goal, push);
                set_heading(hook, puppet.entity, goal_h);
                guide.still = None;
            } else if let Some(pace) = going {
                guide.still = None;
                // `14`: pushed only once its legs have brought it most of
                // the way up to its peer's speed, and never by more than a
                // share of its own speed: a harder push is a slide.
                let own = f32::from_bits(cell(hook, id::GET_ENTITY_SPEED, &puppet.entity.cells()) as u32);
                let pace_of_spot = (velocity[0] * velocity[0] + velocity[1] * velocity[1]).sqrt();
                if matches!(mode, 14..=16) {
                    // `16`: put into its run or sprint once as it sets off,
                    // where the order alone takes a second or two; its legs
                    // carry it from there, and nothing pushes it.
                    if mode == 16
                        && pace != Pace::Walk
                        && guide.started != Some(pace)
                        && guide.pace.is_some()
                    {
                        if own < legs::GENTLE_FROM * pace_of_spot {
                            force_motion(hook, puppet.entity, motion_of(pace));
                        }
                        guide.started = Some(pace);
                    }
                    if let Some(most) = legs::gentle(own, pace_of_spot) {
                        puppet.pushed = push_double(hook, puppet.entity, goal, true, None, most);
                    }
                    if let Some(dv) = puppet.pushed {
                        let i = legs::pace_index(pace);
                        guide.leads[i] = legs::lead_step(guide.leads[i], dv, velocity, dt);
                    }
                } else if let Some(dv) = push_double(hook, puppet.entity, goal, true, None, legs::PUSH_MAX) {
                    let i = legs::pace_index(pace);
                    guide.leads[i] = legs::lead_step(guide.leads[i], dv, velocity, dt);
                    puppet.pushed = Some(dv);
                }
            } else {
                // The peer stands, and its guide stands on its spot: the
                // double walks there and stops.  One that has stopped short
                // of it is put on it (nothing moves to be stopped).
                let speed = f32::from_bits(cell(hook, id::GET_ENTITY_SPEED, &puppet.entity.cells()) as u32);
                if off > stand_gap && speed < 0.2 {
                    let since = *guide.still.get_or_insert(now);
                    if now.duration_since(since) >= STAND_SETTLE {
                        carry(hook, puppet.entity, goal, [0.0; 3]);
                        set_heading(hook, puppet.entity, goal_h);
                        guide.still = None;
                    }
                } else {
                    guide.still = None;
                }
            }
        } else if settle || apart(coords(hook, puppet.entity), goal) > legs::GUIDE_GAP {
            carry_walking(hook, puppet.entity, goal, push);
            set_heading(hook, puppet.entity, goal_h);
        }
    }
    puppet.p = goal;
    puppet.h = goal_h;
}

/// The measurement, in the legs test's log once a second while a peer moves:
/// `walk=1` (or `run=1`, `sprint=1`) is a double on its own legs, `walk=0
/// run=0 sprint=0` one that is only carried; `off` is how far the ped is from
/// where it is drawn, and a guided double says how far it is from its guide.
#[allow(clippy::too_many_arguments)]
unsafe fn gait_note(
    hook: &Hook,
    puppet: &mut Puppet,
    name: &str,
    asked: u8,
    mode: u8,
    going: Option<Pace>,
    goal: [f32; 3],
    cfg: &Config,
    now: Instant,
) {
    if cfg.legs_test == 0 || now < puppet.note_at {
        return;
    }
    let Some(pace) = going else { return };
    puppet.note_at = now + Duration::from_secs(1);
    let here = unsafe { coords(hook, puppet.entity) };
    let report = unsafe { gait_report(hook, puppet.entity, status_names(mode)) };
    let guide = match &puppet.guide {
        _ if !legs::guided(mode) => String::new(),
        None => ", no guide yet".to_string(),
        Some(guide) => match guide.group {
            Some(group) => format!(
                ", {:.1} m from its guide, in its group: {}",
                flat(here, guide.put),
                u8::from(unsafe { in_group(hook, puppet.entity, group) })
            ),
            None => format!(", {:.1} m from its guide", flat(here, guide.put)),
        },
    };
    // A pushed double says its guide's lead at this pace and its push.
    let lead = match &puppet.guide {
        Some(guide) if matches!(mode, 12 | 14..=16) => format!(", lead {:.1} m", guide.leads[legs::pace_index(pace)]),
        _ => String::new(),
    };
    let pushed = match puppet.pushed {
        _ if !legs::pushed(mode) => String::new(),
        Some(dv) => format!(", pushed {:.2} m/s", (dv[0] * dv[0] + dv[1] * dv[1]).sqrt()),
        None => ", not pushed".to_string(),
    };
    // The automatic way says which way it has the double on: `11>8`.
    let gait = if asked == legs::AUTO { format!("{asked}>{mode}") } else { mode.to_string() };
    legs_note(
        hook,
        &format!(
            "double {name} gait={gait} {pace:?} peer {:.2} m/s, {:.2} m off{guide}{lead}{pushed}: {report}",
            puppet.pacer.speed(),
            apart(here, goal)
        ),
    );
}

/// How often a peer is looked at for being off the ground, and how often the
/// local player's ground is read while that reading is being checked.
const ALOFT_EVERY: Duration = Duration::from_millis(100);
const GAUGE_EVERY: Duration = Duration::from_millis(500);
/// How many times in how long the log is told that one peer left the ground
/// or landed: a flight is two lines, a peer hopping from roof to roof for
/// minutes is not a line for every hop.
const ALOFT_LINES: u8 = 6;
const ALOFT_WINDOW: Duration = Duration::from_secs(10);

/// The watch on whether a double's peer, last heard at `at`, is on the ground
/// (see `legs::Aloft`): whether it is off it, and whether it landed on this
/// frame.  A peer that leaves the ground takes its double off its legs: the
/// order the double was on goes, and what its way kept of that order, so the
/// way starts afresh when the peer lands.
#[allow(clippy::too_many_arguments)]
unsafe fn aloft_frame(
    hook: &Hook,
    puppet: &mut Puppet,
    name: &str,
    at: [f32; 3],
    mode: u8,
    going: Option<Pace>,
    checked: bool,
    now: Instant,
) -> (bool, bool) {
    if now < puppet.aloft_at {
        return (puppet.aloft.up(), false);
    }
    puppet.aloft_at = now + ALOFT_EVERY;
    let gap = unsafe { over_ground(hook, at, checked) };
    // A peer whose packets no longer move it stands, however fast it went.
    let speed = if going.is_some() { puppet.pacer.speed() } else { 0.0 };
    let Some(up) = puppet.aloft.look(gap, speed, at[2], now) else {
        return (puppet.aloft.up(), false);
    };
    if up {
        unsafe {
            clear_tasks(hook, puppet.entity);
            if matches!(mode, 2 | 3 | 13 | 16) {
                force_motion(hook, puppet.entity, id::MOTION_IDLE);
            }
        }
        puppet.stride = None;
        puppet.pushed = None;
        if let Some(guide) = puppet.guide.as_mut() {
            guide.pace = None;
            guide.moving = None;
            guide.steady = None;
            guide.started = None;
            guide.still = None;
            guide.last = None;
        }
    }
    if now >= puppet.aloft_said + ALOFT_WINDOW {
        puppet.aloft_said = now;
        puppet.aloft_lines = 0;
    }
    if puppet.aloft_lines < ALOFT_LINES {
        let reading = match gap {
            Some(gap) if gap.is_finite() => format!("{gap:.1} m over the ground"),
            Some(_) => "no floor under it".to_string(),
            None => "no ground known under it".to_string(),
        };
        let unsaid = match puppet.aloft_unsaid {
            0 => String::new(),
            n => format!(" ({n} changes were not said)"),
        };
        log_line(
            hook,
            &if up {
                format!("{name} is off the ground ({reading}, {speed:.1} m/s): its double is placed where it is{unsaid}")
            } else {
                format!("{name} is back on the ground ({reading}, {speed:.1} m/s): its double is on its legs again{unsaid}")
            },
        );
        puppet.aloft_lines += 1;
        puppet.aloft_unsaid = 0;
    } else {
        puppet.aloft_unsaid += 1;
    }
    (up, !up)
}

/// The rung of the automatic way's ladder the last double had to go down
/// to: where a new double starts, since a way this game refused once it
/// refuses again.
static AUTO_RUNG: AtomicUsize = AtomicUsize::new(0);

/// The automatic way's watch over one double (`gait=11`): whether the way it
/// is on shows a walk while its peer moves, and the next way down when it
/// does not (see `legs::Auto`).
unsafe fn auto_frame(hook: &Hook, puppet: &mut Puppet, name: &str, mode: u8, going: Option<Pace>, note: bool, now: Instant) {
    if puppet.auto.settled() {
        return;
    }
    // A double in the air or off its feet shows no walk whatever it was
    // ordered, which says nothing about the way it is on.
    let [a, b] = puppet.entity.cells();
    let afoot = unsafe { cell(hook, id::IS_PED_ON_FOOT, &[a, b]) } & 0xFF != 0
        && unsafe { cell(hook, id::IS_ENTITY_IN_AIR, &[a, b]) } & 0xFF == 0;
    if !afoot {
        puppet.auto.pause(now);
        return;
    }
    let ordered = if legs::guided(mode) {
        puppet.guide.as_ref().is_some_and(|guide| guide.group.is_some() || guide.pace.is_some())
    } else {
        puppet.stride.is_some()
    };
    // What the engine reports is read only while it can decide something.
    let legs_now = ordered && going.is_some() && {
        let (_, mbr, walk, run, sprint) = unsafe { gait_now(hook, puppet.entity) };
        walk || run || sprint || mbr >= 0.5
    };
    let say = |line: &str| if note { legs_note(hook, line) } else { log_line(hook, line) };
    match puppet.auto.judge(ordered, going.is_some(), legs_now, now) {
        legs::Turn::Wait => {}
        legs::Turn::Keep(kept) => say(&format!(
            "automatic: gait={kept} gives {name} legs here, and is kept ({})",
            legs::way_name(kept)
        )),
        legs::Turn::Next { from, to } => {
            AUTO_RUNG.fetch_max(puppet.auto.rung(), Ordering::Relaxed);
            say(&format!(
                "automatic: gait={from} gave {name} no legs in {:.1} s of walking; now gait={to} ({})",
                legs::JUDGE,
                legs::way_name(to)
            ));
        }
    }
}

/// Takes a double's guide away, and the group they were in.
unsafe fn drop_guide(hook: &Hook, double: Entity, guide: Option<Guide>) {
    let Some(guide) = guide else { return };
    unsafe {
        if let Some(group) = guide.group {
            if double.valid() {
                call(hook, id::REMOVE_PED_FROM_GROUP, &double.cells());
            }
            call(hook, id::REMOVE_GROUP, &group.cells());
        }
        delete(hook, guide.ped);
    }
}

unsafe fn set_heading(hook: &Hook, e: Entity, h: f32) {
    let [a, b] = e.cells();
    unsafe { call(hook, id::SET_ENTITY_HEADING, &[a, b, h.to_bits() as u64]) };
}

unsafe fn show_ped(hook: &Hook, e: Entity) {
    unsafe { show_copy(hook, e, true) }
}

unsafe fn show_copy(hook: &Hook, e: Entity, invincible: bool) {
    let [a, b] = e.cells();
    unsafe {
        // The game's own async create leaves a new ped invisible, and a
        // mission entity is not cleared away by the world's cleanup.
        call(hook, id::SET_ENTITY_AS_MISSION_ENTITY, &[a, b, 1, 1]);
        call(hook, id::SET_ENTITY_VISIBLE, &[a, b, 1]);
        call(hook, id::SET_ENTITY_INVINCIBLE, &[a, b, invincible as u64]);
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
    // The native takes three flags after the ped; passing two left the third
    // reading whatever the previous call had pushed.
    unsafe { cell(hook, id::IS_PED_IN_ANY_VEHICLE, &[a, b, 0, 0, 0]) & 0xFF != 0 }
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
unsafe fn ride_of(hook: &Hook, car: Entity, puppets: &HashMap<String, Puppet>) -> Option<Ride> {
    use std::hash::{BuildHasher, RandomState};
    use std::sync::OnceLock;
    static IDS: OnceLock<RandomState> = OnceLock::new();
    let m = unsafe { cell(hook, id::GET_ENTITY_MODEL, &car.cells()) };
    if m == 0 {
        return None;
    }
    // A replica has exactly one owner. Echo its network ID, never its local handle.
    let owner = puppets.values().find(|puppet| puppet.ride == Some(car));
    let id = match owner {
        Some(driver) => driver.ride_id,
        None => IDS.get_or_init(RandomState::new).hash_one(car.cells()).max(1),
    };
    Some(Ride {
        id, passenger: owner.is_some(), m,
        p: unsafe { coords(hook, car) }, h: unsafe { heading(hook, car) },
    })
}

/// Turns a replicated car's engine over, so it idles, revs and sounds like the
/// car it is instead of a parked shape.
unsafe fn start_engine(hook: &Hook, car: Entity) {
    let [v, w] = car.cells();
    unsafe { call(hook, id::SET_VEHICLE_ENGINE_ON, &[v, w, 1, 1, 0]) };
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
unsafe fn scan_managed(hook: &Hook, native: u64, who: Entity, third: Option<u64>) -> Option<Vec<Entity>> {
    /// The game writes this buffer 16 bytes at a time.
    #[repr(align(16))]
    struct Aligned([u64; 8]);
    let mut buf = Aligned([0u64; 8]);
    let at = buf.0.as_mut_ptr() as u64;
    let [a, b] = who.cells();
    match third {
        Some(arg) => unsafe { call(hook, native, &[a, b, at, arg]) },
        None => unsafe { call(hook, native, &[a, b, at]) },
    };
    let array = buf.0[0];
    if array == 0 || !unsafe { readable(array, 0x30) } {
        return None;
    }
    let count = unsafe { rd64(array + 16) };
    if count > 512 {
        return None;
    }
    if count == 0 {
        return Some(Vec::new());
    }
    if !unsafe { readable(array + 0x28, count as usize * 16) } {
        return None;
    }
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        let a = unsafe { rd64(array + 0x28 + i * 16) };
        let b = unsafe { rd64(array + 0x28 + i * 16 + 8) };
        let e = Entity { a, b };
        if e.valid() {
            out.push(e);
        }
    }
    Some(out)
}

/// The nearest peds the game knows around `at`, sampled on a ring: what the
/// scan falls back to when the managed list cannot be read at all.  An empty
/// list is an answer; a list that is not there is not, which is the difference
/// this exists for.
unsafe fn closest_peds(hook: &Hook, at: [f32; 3], radius: f32, out: &mut Vec<Entity>) {
    let r = radius * 0.6;
    for i in -1..8 {
        let mut p = at;
        if i >= 0 {
            let a = i as f32 * 0.785_398_2;
            p[0] += r * a.cos();
            p[1] += r * a.sin();
        }
        let [xy, z] = pack(p);
        let mut found = [0u64; 2];
        let ok = unsafe {
            cell(
                hook,
                id::GET_CLOSEST_PED,
                &[
                    xy,
                    z,
                    u64::from((radius * 0.5).to_bits()),
                    1,
                    1,
                    found.as_mut_ptr() as u64,
                    0,
                    0,
                    0,
                    0,
                ],
            )
        };
        let e = Entity { a: found[0], b: found[1] };
        if ok & 0xFF != 0 && e.valid() && !out.contains(&e) {
            out.push(e);
        }
    }
}

/// Use only the managed vehicle list and the cars the nearby peds
/// actually occupy. The closest-vehicle native faulted on a live street.
unsafe fn street_entities(hook: &Hook, ped: Entity) -> Vec<Entity> {
    let mut cars = unsafe { scan_managed(hook, id::GET_PED_NEARBY_VEHICLES, ped, None) }
        .unwrap_or_default();
    let people = unsafe { scan_managed(hook, id::GET_PED_NEARBY_PEDS, ped, Some(u64::MAX)) }
        .unwrap_or_default();
    for &person in &people {
        if unsafe { exists(hook, person) }
            && unsafe { cell(hook, id::IS_ENTITY_A_PED, &person.cells()) } & 0xff != 0
            && let Some(car) = unsafe { vehicle_in(hook, person) }
            && !cars.contains(&car)
        {
            cars.push(car);
        }
    }
    cars.extend(people);
    cars
}

/// What one entity is, as it goes on the wire: its model, where it is, what it
/// has in its hands and how much health it has left.  A vehicle has neither of
/// the last two.
unsafe fn seen_of(hook: &Hook, e: Entity, vehicle: bool) -> entities::Seen {
    let model = unsafe { cell(hook, id::GET_ENTITY_MODEL, &e.cells()) };
    let (w, hp) = if vehicle {
        (0, 0)
    } else {
        (unsafe { weapon_of(hook, e) }, unsafe { health(hook, e) })
    };
    entities::Seen {
        m: model,
        p: unsafe { coords(hook, e) },
        h: unsafe { heading(hook, e) },
        k: if vehicle { entities::VEHICLE } else { entities::PED },
        w,
        hp,
    }
}

/// The peds and vehicles around `ped`, nearest first, within `cfg.ent_radius`.
/// Other players' peds are left out: they are drawn as their own puppets, and
/// so is the car the local player is in -- it is not the world's to hand out.
unsafe fn nearby(hook: &Hook, ped: Entity, cfg: &Config, skip: &[Entity]) -> Vec<entities::Seen> {
    let mut out = Vec::with_capacity(MAX_REMOTE);
    let here = unsafe { coords(hook, ped) };
    let own = unsafe { vehicle_in(hook, ped) };
    let radius = cfg.ent_radius.clamp(20.0, 300.0);
    let mut found = unsafe { scan_managed(hook, id::GET_PED_NEARBY_PEDS, ped, Some(u64::MAX)) }
        .unwrap_or_else(|| {
            let mut list = Vec::new();
            unsafe { closest_peds(hook, here, radius, &mut list) };
            list
        });
    if let Some(cars) = unsafe { scan_managed(hook, id::GET_PED_NEARBY_VEHICLES, ped, None) } {
        found.extend(cars);
    }
    let mut taken: Vec<Entity> = Vec::new();
    for e in found {
        if out.len() >= MAX_REMOTE {
            break;
        }
        if e == ped || Some(e) == own || taken.contains(&e) || !unsafe { exists(hook, e) } {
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
        let seen = unsafe { seen_of(hook, e, a_vehicle) };
        if seen.m == 0 || apart(here, seen.p) > radius {
            continue;
        }
        taken.push(e);
        out.push(seen);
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

/// At most one ambient entity per sweep, with deferred verification.
const SWEEP_EVERY: Duration = Duration::from_millis(100);
const DELETE_GRACE: Duration = Duration::from_millis(500);

/// How often the log says what the sweeps found.
const SWEEP_NOTE: Duration = Duration::from_secs(10);
/// How many cars the player has driven are remembered as the player's own.
const MINE_MOST: usize = 8;
/// A client's own managed nearby lists follow the player across the map.
/// ent_radius limits the host's snapshots only.
fn ambient_candidate(kind: u32, at: [f32; 3], here: [f32; 3]) -> bool {
    RANDOM_POPULATION.contains(&kind) && apart(here, at) <= 300.0
}

/// Type 6 occurs on the client's street alongside the lower ambient types.
/// Keep 7 (missions), 8 and unknown types out of the removal set.
const RANDOM_POPULATION: std::ops::RangeInclusive<u32> = 1..=6;

#[derive(Default)]
struct Sweep {
    removed: [usize; 2],
    failed: usize,
    pending: Option<(Entity, usize)>,
    kinds: [u32; 2],
}

unsafe fn protected_occupant(hook: &Hook, car: Entity, player: Entity, keep: &[Entity]) -> bool {
    let [a, b] = car.cells();
    for seat in -1i32..=2 {
        let p = unsafe { entity_of(hook, id::GET_PED_IN_VEHICLE_SEAT, &[a, b, seat as u64]) };
        if !p.valid() || !unsafe { exists(hook, p) } {
            continue;
        }
        let kind = unsafe { cell(hook, id::GET_ENTITY_POPULATION_TYPE, &p.cells()) } as u32;
        if p == player || keep.contains(&p) || !RANDOM_POPULATION.contains(&kind)
            || unsafe { cell(hook, id::IS_PED_A_PLAYER, &p.cells()) } & 0xff != 0
        {
            return true;
        }
    }
    false
}

/// Only remove local ambient actors. A single deletion per scan avoids
/// reusing a list after changing it. Never take a protected car or passenger.
unsafe fn sweep_city(hook: &Hook, ped: Entity, keep: &[Entity]) -> Sweep {
    let mut stats = Sweep::default();
    if !ped.valid() {
        return stats;
    }
    let here = unsafe { coords(hook, ped) };
    let own = unsafe { vehicle_in(hook, ped) };
    let last = unsafe { entity_of(hook, id::GET_PLAYERS_LAST_VEHICLE, &[]) };
    let found = unsafe { street_entities(hook, ped) };
    let mut seen: Vec<Entity> = Vec::new();
    for e in found {
        if e == ped || e == last || Some(e) == own || keep.contains(&e) || seen.contains(&e) || !unsafe { exists(hook, e) } {
            continue;
        }
        seen.push(e);
        let cells = e.cells();
        let a_ped = unsafe { cell(hook, id::IS_ENTITY_A_PED, &cells) } & 0xFF != 0;
        let a_vehicle = unsafe { cell(hook, id::IS_ENTITY_A_VEHICLE, &cells) } & 0xFF != 0;
        if !a_ped && !a_vehicle {
            continue;
        }
        if a_ped && unsafe { cell(hook, id::IS_PED_A_PLAYER, &cells) } & 0xFF != 0 {
            continue;
        }
        // Treat occupied vehicles as a unit. Never remove a passenger
        // independently from a car that might be protected.
        if a_ped && unsafe { vehicle_in(hook, e) }.is_some() {
            continue;
        }
        let at = unsafe { coords(hook, e) };
        let kind = unsafe { cell(hook, id::GET_ENTITY_POPULATION_TYPE, &cells) } as u32;
        let index = usize::from(a_vehicle);
        stats.kinds[index] |= 1 << kind.min(31);
        if !ambient_candidate(kind, at, here) {
            continue;
        }
        if a_vehicle && unsafe { protected_occupant(hook, e, ped, keep) } {
            continue;
        }
        // A delete can be queued. Never issue a second delete on a handle
        // still in use by the game. Check it on the next sweep instead.
        let mut reference = e;
        unsafe {
            call(hook, id::SET_ENTITY_AS_MISSION_ENTITY, &[cells[0], cells[1], 1, 1]);
            let native = if a_ped { id::DELETE_PED } else { id::DELETE_VEHICLE };
            call(hook, native, &[&mut reference as *mut Entity as u64]);
        }
        stats.pending = Some((e, index));
        break;
    }
    stats
}

/// Holds the game's own pedestrians and traffic at zero for this frame, so a
/// client draws the host's street instead of a second copy of its own.  The
/// natives are per-frame: stop calling them and the city comes back on its own.
unsafe fn quiet_city(hook: &Hook) {
    let zero = u64::from(0.0f32.to_bits());
    unsafe {
        call(hook, id::SET_AMBIENT_PED_DENSITY, &[zero]);
        if hook.native_exists.is_some_and(|has| has(id::SET_AMBIENT_VEHICLE_RANGE) != 0) {
            call(hook, id::SET_AMBIENT_VEHICLE_RANGE, &[zero]);
        }
        call(hook, id::SET_PED_DENSITY_MULTIPLIER_THIS_FRAME, &[zero]);
        call(hook, id::SET_SCENARIO_PED_DENSITY_MULTIPLIER_THIS_FRAME, &[zero]);
        call(hook, id::SET_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME, &[zero]);
        call(hook, id::SET_RANDOM_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME, &[zero]);
        call(hook, id::SET_PARKED_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME, &[zero]);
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
    type FnGameBase = unsafe extern "system" fn() -> *mut c_void;

    /// The game's image base, through ViceHook's own `getGameBase`: the game is
    /// not this process's main module, so the module list cannot find it.
    /// 0 when the export is not there.
    pub(super) unsafe fn game_base() -> u64 {
        let name: Vec<u16> = "ViceHook.dll".encode_utf16().chain(Some(0)).collect();
        let module = unsafe { GetModuleHandleW(name.as_ptr()) };
        if module.is_null() {
            return 0;
        }
        let Ok(symbol) = CString::new("getGameBase") else {
            return 0;
        };
        let found = unsafe { GetProcAddress(module, symbol.as_ptr() as *const u8) };
        if found.is_null() {
            return 0;
        }
        let ask: FnGameBase = unsafe { std::mem::transmute(found) };
        (unsafe { ask() }) as u64
    }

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

        /// Where the game image is, read from its PE header.  The base is
        /// ViceHook's: this process's main module is the hook host
        /// (`victory.exe`), whose PE stamp is not the game's, so asking the
        /// module list what the main module is points at the wrong image and
        /// every RVA below (and the build gate) would be read there.
        unsafe fn image(&mut self) -> Option<(u64, u64)> {
            if let Some(range) = self.image {
                return Some(range);
            }
            let base = unsafe { game_base() };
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
            let stamp = unsafe { rd32(lo + pe + 8) };
            if stamp != BUILD {
                return Err(format!("this build has no create table ({stamp:08X})"));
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

        /// Puts `item` (a weapon's hash) in `ped`'s inventory: the game's own
        /// item give, which is the one that reaches a story character's ped.
        /// The block and the cells are Kerosene's `giveItemRaw`, and the last
        /// cell is landing 0 -- equip it if there is room on the body.
        pub fn give(&mut self, hook: &Hook, ped: Entity, item: u32) -> Result<(), String> {
            if item == 0 {
                return Err("no weapon to give".into());
            }
            let program = unsafe { self.program() };
            if program == 0 {
                return Err("no script program on any TLS slot".into());
            }
            let token = unsafe { self.token_for(program, VEHICLE_TASK) };
            if token == 0 {
                return Err("this script program has no task type".into());
            }
            let [a, b] = ped.cells();
            // Kerosene's cells, in its order: the two zero qwords at the head
            // of the block, the item, its count (1, `-1` in the high half), the
            // reason the game's scripts use, then the landing.
            let cells = [
                a,
                b,
                0,
                0,
                u64::from(item),
                1 | (0xFFFF_FFFFu64 << 32),
                0xE4DF_46D5u64 << 32,
                1,
                0,
                u64::from(token),
            ];
            unsafe { (hook.native_init)(id::GIVE_ITEM_TO_PED) };
            for cell in cells {
                unsafe { (hook.native_push)(cell) };
            }
            let ret = unsafe { (hook.native_call)() };
            let task = if ret.is_null() { 0 } else { unsafe { *ret } };
            unsafe { self.settle(hook, task, "item give") }
        }

        /// Holds a task, waits for the game to have finished it, and lets it go:
        /// the same dance as a create, without an entity to read out.
        unsafe fn settle(&mut self, hook: &Hook, task: u64, what: &str) -> Result<(), String> {
            if task == 0 || !unsafe { readable(task, 0x40) } {
                return Err(format!("the {what} returned no task"));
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
                return Err(format!("the {what} could not be held"));
            }
            for _ in 0..MAX_FRAMES {
                let at = unsafe { self.resolve(handle) };
                if at != 0 && unsafe { readable(at, 0x40) } {
                    let status = (unsafe { rd64(at + 16) } >> 16) & 0xFF;
                    if status >= 5 {
                        unsafe { unpin(holder.as_mut_ptr(), std::ptr::null_mut()) };
                        return if status == 5 {
                            Ok(())
                        } else {
                            Err(format!("the {what} failed (status {status})"))
                        };
                    }
                }
                unsafe { (hook.script_wait)(0) };
            }
            Err(format!("the {what} was still running"))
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

// ---- Guns, rounds and what they take off -----------------------------------
//
// A shot is the one thing in this mod that cannot wait for the state packet: a
// burst is faster than ten packets a second, and a bullet that arrives with the
// next packet lands where the player was, not where they are.  So a round is an
// event of its own, sent the moment the trigger goes down, carrying the line the
// shooter's own game would trace. Each receiver checks the first collision
// against its own world before applying player damage or firing a projectile.

/// The shortest gap between two rounds of one trigger hold: with `IS_PED_SHOOTING`
/// held down for a whole burst, this is what keeps one round from being sent
/// once a frame instead of once a shot.
const SHOT_GAP: Duration = Duration::from_millis(55);

/// How many of the other players' rounds are fired per pass, so a lobby whose
/// packets arrived all at once cannot stall the frame.
const MAX_REPLAY: usize = 24;

/// How fast a replicated round flies, in metres per second.  The game's own
/// bullets are faster than a frame, and this is the speed its scripts pass.
const BULLET_SPEED: f32 = 300.0;

/// What one round takes off when the game says nothing about its group.
const DEFAULT_DAMAGE: i32 = 22;

/// One round's damage, by the group the game itself puts the weapon in
/// (`GET_WEAPONTYPE_GROUP` answers `joaat("GROUP_…")`, Kerosene checked it in
/// game).  A shotgun is on the high side because one event is one blast; the
/// melee groups fire nothing at all.
const WEAPON_GROUPS: [(&str, i32); 11] = [
    ("GROUP_PISTOL", 18),
    ("GROUP_REVOLVER", 32),
    ("GROUP_SMG", 14),
    ("GROUP_RIFLE", 24),
    ("GROUP_REPEATER", 34),
    ("GROUP_MG", 20),
    ("GROUP_SHOTGUN", 55),
    ("GROUP_SNIPER", 80),
    ("GROUP_HEAVY", 90),
    ("GROUP_THROWN", 60),
    ("GROUP_MELEE", 0),
];

/// The game's 32-bit name hash: what a weapon's group is stored as.
fn joaat(name: &str) -> u32 {
    let mut hash = 0u32;
    for byte in name.bytes() {
        hash = hash.wrapping_add(u32::from(byte.to_ascii_lowercase()));
        hash = hash.wrapping_add(hash << 10);
        hash ^= hash >> 6;
    }
    hash = hash.wrapping_add(hash << 3);
    hash ^= hash >> 11;
    hash.wrapping_add(hash << 15)
}

/// A Vector3 as the natives take it: x and y in one cell, z in the next.
fn pack(p: [f32; 3]) -> [u64; 2] {
    [
        u64::from(p[0].to_bits()) | (u64::from(p[1].to_bits()) << 32),
        u64::from(p[2].to_bits()),
    ]
}

fn unpack(cells: [u64; 2]) -> [f32; 3] {
    [
        f32::from_bits(cells[0] as u32),
        f32::from_bits((cells[0] >> 32) as u32),
        f32::from_bits(cells[1] as u32),
    ]
}

#[repr(C, align(16))]
#[derive(Default)]
struct NativeOut([u64; 2]);

/// The weapon in a ped's hands, as a hash (`0` when bare-handed).
unsafe fn weapon_of(hook: &Hook, ped: Entity) -> u32 {
    let [a, b] = ped.cells();
    let mut out = NativeOut::default();
    let at = out.0.as_mut_ptr() as u64;
    unsafe { call(hook, id::GET_CURRENT_PED_WEAPON, &[a, b, at, 0, 0]) };
    out.0[0] as u32
}

/// The gun a player has in hand and whether they are firing it, as the state
/// packet carries them.
unsafe fn gun_of(hook: &Hook, ped: Entity) -> Gun {
    let [a, b] = ped.cells();
    let shooting = unsafe { cell(hook, id::IS_PED_SHOOTING, &[a, b]) } & 0xFF != 0;
    Gun { w: unsafe { weapon_of(hook, ped) }, sg: shooting }
}

/// Fallback for non-gameplay cameras.
unsafe fn forward(hook: &Hook, e: Entity) -> [f32; 3] {
    let [a, b] = e.cells();
    let ret = unsafe { call(hook, id::GET_ENTITY_FORWARD_VECTOR, &[a, b]) };
    if ret.is_null() {
        return [1.0, 0.0, 0.0];
    }
    unsafe { unpack([*ret, *ret.add(1)]) }
}

/// Where a line from `from` to `to` first hits something, ignoring `ignore`.
unsafe fn probe(hook: &Hook, from: [f32; 3], to: [f32; 3], ignore: Entity) -> Option<[f32; 3]> {
    unsafe { trace(hook, from, to, ignore) }.map(|hit| hit.0)
}

unsafe fn trace(hook: &Hook, from: [f32; 3], to: [f32; 3], ignore: Entity) -> Option<([f32; 3], Entity)> {
    let [fxy, fz] = pack(from);
    let [txy, tz] = pack(to);
    let [ia, ib] = ignore.cells();
    let handle = unsafe {
        cell(
            hook,
            id::START_SHAPE_TEST_LOS,
            &[fxy, fz, txy, tz, (-1i64) as u64, ia, ib, 7],
        )
    };
    if handle == 0 {
        return None;
    }
    let mut hit = NativeOut::default();
    let mut end = NativeOut::default();
    let mut normal = NativeOut::default();
    let mut entity = NativeOut::default();
    let status = unsafe {
        cell(
            hook,
            id::GET_SHAPE_TEST_RESULT,
            &[
                handle,
                hit.0.as_mut_ptr() as u64,
                end.0.as_mut_ptr() as u64,
                normal.0.as_mut_ptr() as u64,
                entity.0.as_mut_ptr() as u64,
                0,
            ],
        )
    };
    // 2 is "complete": 0 is still running, 1 is nothing in the way.
    if status as u32 != 2 || hit.0[0] & 0xFF == 0 {
        return None;
    }
    Some((unpack(end.0), Entity { a: entity.0[0], b: entity.0[1] }))
}

/// What one round of `weapon` takes off, from the game's own weapon group.
unsafe fn damage_of(hook: &Hook, weapon: u32) -> i32 {
    if weapon == 0 {
        return 0;
    }
    let group = unsafe { cell(hook, id::GET_WEAPONTYPE_GROUP, &[u64::from(weapon)]) } as u32;
    damage_in_group(group)
}

/// One round's damage for a weapon group hash.
fn damage_in_group(group: u32) -> i32 {
    for (name, damage) in WEAPON_GROUPS {
        if joaat(name) == group {
            return damage;
        }
    }
    DEFAULT_DAMAGE
}

/// VIctory reports pitch and yaw in radians. Some builds use degrees.
fn camera_direction([pitch, _, yaw]: [f32; 3]) -> [f32; 3] {
    let degrees = pitch.abs() > std::f32::consts::FRAC_PI_2 || yaw.abs() > std::f32::consts::TAU;
    let (pitch, yaw) = if degrees { (pitch.to_radians(), yaw.to_radians()) } else { (pitch, yaw) };
    [-yaw.sin() * pitch.cos(), yaw.cos() * pitch.cos(), pitch.sin()]
}

fn along(p: [f32; 3], dir: [f32; 3], metres: f32) -> [f32; 3] {
    std::array::from_fn(|i| p[i] + dir[i] * metres)
}

unsafe fn camera_ray(hook: &Hook, at: [f32; 3]) -> Option<([f32; 3], [f32; 3])> {
    let read = |id, args: &[u64]| unsafe {
        let ptr = call(hook, id, args);
        if ptr.is_null() { return None; }
        let v = unpack([*ptr, *ptr.add(1)]);
        v.iter().all(|n| n.is_finite()).then_some(v)
    };
    let origin = read(id::GET_GAMEPLAY_CAM_COORD, &[])?;
    if apart(origin, at) > 12.0 { return None; }
    Some((origin, camera_direction(read(id::GET_GAMEPLAY_CAM_ROT, &[2])?)))
}

/// The sight determines the target. On the other machine the physical shot
/// still starts at the shooter, so third-person aiming cannot bypass cover.
unsafe fn aimed_shot(hook: &Hook, ped: Entity, gun: Gun) -> Shot {
    let at = unsafe { coords(hook, ped) };
    let muzzle = [at[0], at[1], at[2] + 0.6];
    let (eye, dir) = unsafe { camera_ray(hook, at) }
        .unwrap_or_else(|| (muzzle, unsafe { forward(hook, ped) }));
    let far = along(eye, dir, 300.0);
    let end = unsafe { probe(hook, eye, far, ped) }.unwrap_or(far);
    Shot::new(gun.w, muzzle, end, unsafe { damage_of(hook, gun.w) })
}

/// End slightly beyond the surface of the shooter's replica so a second
/// collision query can enter its hitbox. The first obstacle still wins.
fn replay_end(shot: Shot, source: [f32; 3]) -> Option<[f32; 3]> {
    let distance = apart(shot.p, shot.o);
    if shot.w == 0 || shot.dm <= 0 || !(0.01..=320.0).contains(&distance)
        || !(0.0..=12.0).contains(&apart(source, shot.o))
    {
        return None;
    }
    let dir = std::array::from_fn(|i| (shot.p[i] - shot.o[i]) / distance);
    Some(along(shot.p, dir, 0.65))
}

/// Fires one round of another player's in this world, ignoring the puppet that
/// stands for them (a bullet must not be stopped by the sender's own double).
unsafe fn shoot_bullet(hook: &Hook, shot: Shot, ignore: Entity) {
    let [oxy, oz] = pack(shot.o);
    let [pxy, pz] = pack(shot.p);
    let [ia, ib] = ignore.cells();
    unsafe {
        call(
            hook,
            id::SHOOT_BULLET,
            &[
                oxy,
                oz,
                pxy,
                pz,
                u64::from(shot.dm as u32),
                0,
                u64::from(shot.w),
                ia,
                ib,
                1,
                u64::from(BULLET_SPEED.to_bits()),
                1,
                ia,
                ib,
                0,
                0,
            ],
        );
    }
}

/// Resolve PvP on the victim's game. One round either hits the local player
/// directly or goes through the normal projectile path, never both.
unsafe fn replay_shots(hook: &Hook, shared: &Shared, puppets: &HashMap<String, Puppet>, me: Entity) {
    let rounds = shared.take_shots();
    if rounds.is_empty() || !me.valid() || !shared.status().connected {
        return;
    }
    let peers = shared.peers();
    for (from, mut shot) in rounds.into_iter().take(MAX_REPLAY) {
        let Some((_, peer)) = peers.iter().find(|(uid, _)| uid == &from) else { continue };
        if !peer.alive || peer.seen.elapsed() > Duration::from_secs(2) { continue; }
        let Some(end) = replay_end(shot, peer.p) else { continue };
        let Some(shooter) = puppets.get(&from).map(|p| p.entity) else { continue };
        if !shooter.valid() || shooter == me || !unsafe { exists(hook, shooter) }
            || unsafe { cell(hook, id::IS_WEAPON_VALID, &[u64::from(shot.w)]) } & 0xff == 0
        {
            continue;
        }
        shot.dm = shot.dm.min(unsafe { damage_of(hook, shot.w) });
        if shot.dm <= 0 { continue; }
        shot.p = end;
        if unsafe { trace(hook, shot.o, end, shooter) }.is_some_and(|(_, hit)| hit == me) {
            let [a, b] = me.cells();
            let [sa, sb] = shooter.cells();
            unsafe {
                call(hook, id::APPLY_DAMAGE_TO_PED, &[a, b, shot.dm as u64, 0, sa, sb, 0, shot.w as u64]);
            }
            log_line(hook, &format!("combat: local hit weapon={:08X} damage={}", shot.w, shot.dm));
        } else {
            unsafe { shoot_bullet(hook, shot, shooter) };
        }
    }
}

/// Gives a puppet the weapon the player it stands for is carrying, and puts it
/// in its hands.  `true` once the game has taken it.
unsafe fn arm_puppet(hook: &Hook, spawner: &mut create::Spawner, ped: Entity, weapon: u32) -> bool {
    if weapon == 0 || !ped.valid() {
        return false;
    }
    if spawner.give(hook, ped, weapon).is_err() {
        return false;
    }
    let [a, b] = ped.cells();
    let ammo = unsafe { cell(hook, id::GET_PED_AMMO_TYPE, &[a, b, u64::from(weapon)]) } as u32;
    if ammo != 0 {
        unsafe { call(hook, id::SET_PED_AMMO, &[a, b, u64::from(ammo), 999, 0]) };
    }
    unsafe { call(hook, id::SET_CURRENT_PED_WEAPON, &[a, b, u64::from(weapon), 1, 0, 0, 0, 0]) };
    true
}

/// Puts a ped's health where the host's game says it is: what makes a copy of
/// the host's ped fall over when the host's does.
unsafe fn set_health(hook: &Hook, e: Entity, hp: i32) {
    let [a, b] = e.cells();
    unsafe {
        call(
            hook,
            id::SET_ENTITY_HEALTH,
            &[a, b, u64::from(hp.max(0) as u32), 0, 0, 0, 0],
        )
    };
}

/// Undo the invincibility used when showing protected copies.
unsafe fn damageable(hook: &Hook, e: Entity) {
    let [a, b] = e.cells();
    unsafe { call(hook, id::SET_ENTITY_INVINCIBLE, &[a, b, 0]) };
}

// The non-police Guardia group measured by Kerosene on build 1.0.2.1
// (research/bodyguards/POLICE.md). Never change the global relationship table.
const REMOTE_SIDE: u32 = 0x2B2C_5C38;

fn pvp_copy(uid: &str, me: Entity, copy: Entity) -> bool {
    me.valid() && copy.valid() && copy != me && !uid.starts_with("legs-test-")
}

/// Player models can inherit the story partner's side and damage protection.
/// Only touch a network puppet, never the player or a story actor. The
/// companion flag is documented in No Restricted Areas, restricted.cpp.
unsafe fn enable_pvp(hook: &Hook, me: Entity, copy: Entity, report: bool) {
    let [a, b] = copy.cells();
    unsafe {
        let local = cell(hook, id::GET_PED_RELATIONSHIP_GROUP_HASH, &me.cells()) as u32;
        let side = if local == REMOTE_SIDE { joaat("CIVMALE") } else { REMOTE_SIDE };
        let old = cell(hook, id::GET_PED_RELATIONSHIP_GROUP_HASH, &[a, b]) as u32;
        if report || old != side {
            call(hook, id::SET_PED_RELATIONSHIP_GROUP_DEFAULT_HASH, &[a, b, side as u64]);
            call(hook, id::SET_PED_RELATIONSHIP_GROUP_HASH, &[a, b, side as u64]);
        }
        let group = entity_of(hook, id::GET_PED_GROUP_INDEX, &me.cells());
        if group.valid() && in_group(hook, copy, group) {
            call(hook, id::REMOVE_PED_FROM_GROUP, &[a, b]);
        }
        call(hook, id::SET_PED_CONFIG_FLAG, &[a, b, 0x1CF, 0]);
        damageable(hook, copy);
        call(hook, id::SET_ENTITY_CAN_BE_DAMAGED, &[a, b, 1]);
        if local != 0 {
            call(hook, id::SET_ENTITY_CAN_BE_DAMAGED_BY_RELATIONSHIP_GROUP, &[a, b, 1, local as u64]);
        }
        if report {
            let new = cell(hook, id::GET_PED_RELATIONSHIP_GROUP_HASH, &[a, b]) as u32;
            let vulnerable = cell(hook, id::GET_ENTITY_CAN_BE_DAMAGED, &[a, b]) & 0xff != 0;
            log_line(hook, &format!("combat: peer side {old:08X}->{new:08X} local={local:08X} damageable={vulnerable}"));
        }
    }
}

/// What this game fires while the trigger is held.
#[derive(Debug)]
struct Gunplay {
    /// When the last round was sent, so a held trigger is not one round a frame.
    last: Instant,
}

impl Gunplay {
    fn new() -> Gunplay {
        Gunplay { last: Instant::now() - SHOT_GAP }
    }

    /// Sends this game's round when the trigger is down, and nothing while it
    /// is not: `IS_PED_SHOOTING` is a state, the round is the edge of it.
    unsafe fn fire(&mut self, hook: &Hook, shared: &Shared, ped: Entity, gun: Gun, now: Instant) {
        if gun.w == 0 || !gun.sg || now.duration_since(self.last) < SHOT_GAP {
            return;
        }
        let status = shared.status();
        if !status.enabled || !status.connected {
            return;
        }
        self.last = now;
        shared.fire(unsafe { aimed_shot(hook, ped, gun) });
    }
}

// ---- The mod's own state ---------------------------------------------------

static HOOK: OnceLock<Hook> = OnceLock::new();
static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();
static CONFIG: OnceLock<Config> = OnceLock::new();
static LIVE: OnceLock<Arc<Live>> = OnceLock::new();
static HUD: AtomicBool = AtomicBool::new(true);

/// The shared state, once `boot` has made it: the addon page reads it.
pub(crate) fn shared() -> Option<&'static Arc<Shared>> {
    SHARED.get()
}

/// The settings as the mod has them now; `None` before the file was read.
pub(crate) fn live_config() -> Option<Config> {
    LIVE.get()
        .map(|live| live.config())
        .or_else(|| CONFIG.get().cloned())
}

pub(crate) fn edit_chat(edit: impl FnOnce(&mut Config)) {
    if let (Some(live), Some(shared)) = (LIVE.get(), shared()) {
        let mut cfg = live.config();
        let before = cfg.chat;
        edit(&mut cfg);
        if cfg.chat != before {
            shared.chat.enable(cfg.chat);
        }
        shared.voice.configure(&cfg);
        live.save(&cfg);
    }
}

/// Whether the status line is on; the addon page's switch mirrors it.
pub(crate) fn hud_shown() -> bool {
    HUD.load(Ordering::Relaxed)
}

/// The key held down to show the player list, as a virtual-key code (`0`: no
/// key).  Set from `players_key` when the mod boots.
static LIST_KEY: AtomicU32 = AtomicU32::new(0);
static LAST_NOTE: Mutex<String> = Mutex::new(String::new());
static LAST_SPAWN: Mutex<String> = Mutex::new(String::new());

// ---- Player locomotion ----------------------------------------------------

/// How far past the peer a double's walk is aimed: it must never arrive, or it
/// stands at the end of a finished task.  Long, too, because a walk of a metre
/// is one the engine does not start.
const STRIDE_AHEAD: f32 = 60.0;
/// A walk is given again when less than this is left of it: a double that
/// reaches the far point stands there with its task finished.
const STRIDE_LEFT: f32 = 24.0;
/// The shortest time between two walk tasks: a task given again restarts the
/// gait, so a double is never re-aimed more often than this.
const STRIDE_PAUSE: Duration = Duration::from_millis(300);
/// A peer who has turned this far (radians) is walking somewhere else.
const STRIDE_TURN: f32 = 0.45;
/// A walk in a straight line is given again well before the task's own time
/// limit (`20_000` ms, the time the earlier engines warp a ped to its target
/// after).
const STRIDE_RENEW: Duration = Duration::from_secs(8);
/// `gait=4`: how far a double on its own legs may stray before it is put back.
const LOOSE_GAP: f32 = 1.0;

/// The locomotion state `gait=2` and `3` force for a pace.
fn motion_of(pace: Pace) -> u64 {
    match pace {
        Pace::Walk => id::MOTION_WALK,
        Pace::Run => id::MOTION_RUN,
        Pace::Sprint => id::MOTION_SPRINT,
    }
}

/// The walk a double was last given: its gait, the way it goes (the angle of
/// its velocity on the ground) and when, so it is given again only for cause.
struct Stride {
    pace: Pace,
    way: f32,
    at: Instant,
    /// The far point it is aimed at.
    to: [f32; 3],
}

fn stride_due(last: Option<&Stride>, pace: Pace, way: f32, goal: [f32; 3], now: Instant) -> bool {
    last.is_none_or(|stride| {
        now >= stride.at + STRIDE_PAUSE
            && (stride.pace != pace
                || shortest_angle(way - stride.way).abs() > STRIDE_TURN
                || now >= stride.at + STRIDE_RENEW
                || flat(goal, stride.to) < STRIDE_LEFT)
    })
}

// ---- The legs test ---------------------------------------------------------
//
// `legs_test=1`: a double of our own, with no lobby and nothing dialled, that
// walks, runs and sprints a line in front of the player while the mod goes
// through every way of giving a double legs (`legs::TOUR`), one lap each.  The
// screen says which way is on; `ViceHook.log` says what the engine made of it.

/// How far the player may go from the line before it is laid again (where they
/// next stand still).
const LEGS_REACH: f32 = 12.0;
/// How far the ground under the lines may be from the ground under the player:
/// the copies are drawn at the player's height, so past it they float (off a
/// deck) or sink (up a slope).
const LEGS_FLAT: f32 = 0.6;
/// How often the ground along the lines is sampled, in metres.
const LEGS_SAMPLE: f32 = 2.0;
/// The far copy's model: a gang member's, the one Kerosene's own bodyguards
/// are made of -- and they follow the player on a movement task.  Beside the
/// near copy (the model other players are drawn with), it tells a model that
/// will not walk from a way of walking it that does not work.
const LEGS_STREET_MODEL: &str = "g_m_m_guardia_00";
/// How long the player must have stood still for a line to be laid, and how
/// many steps they must have taken before the first one.
const LEGS_REST: Duration = Duration::from_millis(1500);
const LEGS_STEPS: u32 = 4;

struct LegsTest {
    line: Option<legs::Anchor>,
    /// The second line, a little further out, for the far copy.
    far: Option<legs::Anchor>,
    /// The probe of the line in use, and when the tour began after it: until
    /// then the copies stand at the ends of their lines.
    probe: Probe,
    tour_from: Option<Instant>,
    /// How many lines have been laid: part of the double's id, so a new line
    /// is a new double and not the old one dragged across the map.
    laid: u32,
    /// When the line in use was laid: the test starts again with each line.
    began: Instant,
    /// Where the player last stood, and since when: a line is laid in front of
    /// a player who is standing, not one running or driving past.
    rest: Option<[f32; 3]>,
    rest_since: Instant,
    /// How many steps the player has been seen to take on foot.  A line waits
    /// for a few: a ped that has only ever stood still is a loading screen.
    steps: u32,
    /// The lap last written to the log.
    lap: Option<u32>,
    /// Why the last spot was refused, while the player still stands on it.
    refused: Option<String>,
}

impl LegsTest {
    fn new(now: Instant) -> LegsTest {
        LegsTest {
            line: None,
            far: None,
            probe: Probe::new(0, now, &legs::SHORT_TRIALS),
            tour_from: None,
            laid: 0,
            began: now,
            rest: None,
            rest_since: now,
            steps: 0,
            lap: None,
            refused: None,
        }
    }

    /// The ids the two test doubles go by among the peers.
    fn uid(&self) -> String {
        format!("legs-test-{}", self.laid)
    }

    fn uid_far(&self) -> String {
        format!("legs-test-{}-b", self.laid)
    }

    /// Where each copy stands while the probe runs (the first packet of its
    /// line), and where its trials send it: `(uid, start, heading, point)`.
    fn copies(&self) -> Vec<(String, [f32; 3], f32, [f32; 3])> {
        let mut out = Vec::new();
        for (uid, anchor, mirror) in [(self.uid(), self.line, false), (self.uid_far(), self.far, true)] {
            let Some(anchor) = anchor else { continue };
            let (start, h, _) = anchor.packet_on(0.0, mirror);
            let s = if mirror { legs::LINE } else { 0.0 };
            let (point, _) = anchor.pose(legs::trial_reach(s), 1.0);
            out.push((uid, start, h, point));
        }
        out
    }
}

// ---- The probe ---------------------------------------------------------------
//
// Before the tour, each of the probe's trials is given to the two copies (the last
// to a pedestrian of the street), which stand at the ends of their lines and
// are not placed while it runs; what the engine made of each is written to the
// legs test's log, one line per ped, and the copies are put back on their
// spots between two trials.

/// How long the probe waits for both copies before it runs with one.
const PROBE_WAIT: Duration = Duration::from_secs(8);
/// How long the copies stand before the first order: a ped is not given an
/// order in the frames it is being made in.
const PROBE_SETTLE: Duration = Duration::from_secs(1);
/// How long it waits for any copy before it gives up and lets the tour run.
const PROBE_GIVE_UP: Duration = Duration::from_secs(25);
/// Where the probe looks for a pedestrian of the street, around the player.
const STREET_REACH: f32 = 60.0;
/// The follow trial's offsets from the player (right, forward), near copy and
/// far copy: behind them, one on each side, as Kerosene lays out its guards.
const FOLLOW_OFFSETS: [[f32; 2]; 2] = [[-1.2, -1.5], [1.2, -1.5]];

/// One ped in a trial.
struct Trialled {
    /// The copy's id among the peers; empty for the street's pedestrian.
    uid: String,
    name: &'static str,
    ped: Entity,
    tally: legs::Tally,
}

struct Probe {
    /// The line it is for (`LegsTest::laid`), and the trials it gives.
    laid: u32,
    trials: &'static [legs::Trial],
    /// When it began waiting for the copies, when they were all there (or
    /// the wait for the second one ran out), and when it began giving orders.
    since: Instant,
    ready: Option<Instant>,
    began: Option<Instant>,
    /// The trial on, by index, and the peds in it.
    on: Option<usize>,
    peds: Vec<Trialled>,
    /// Whether this trial's statuses a second in have been read.
    later: bool,
    done: bool,
}

impl Probe {
    fn new(laid: u32, now: Instant, trials: &'static [legs::Trial]) -> Probe {
        Probe {
            laid,
            trials,
            since: now,
            ready: None,
            began: None,
            on: None,
            peds: Vec::new(),
            later: false,
            done: false,
        }
    }

    /// The trial on and how far into it, for the screen.
    fn showing(&self, now: Instant) -> Option<(usize, f32)> {
        let began = self.began?;
        if self.done {
            return None;
        }
        legs::trial_at(now.duration_since(began).as_secs_f32(), self.trials.len())
    }
}

/// A pedestrian of the street near `p` to give the walk order to: on foot,
/// alive, not a player, not a mission entity (Kerosene's bodyguards and this
/// mod's doubles are), and with flat, open ground [`legs::TRIAL_REACH`] metres
/// away from it in some direction.  The point is the one in front of it if it
/// stands, behind it if it is walking: a walk that turns back is not its own.
unsafe fn street_ped(hook: &Hook, player: Entity, p: [f32; 3], skip: &[Entity]) -> Option<(Entity, [f32; 3])> {
    let mut found = Vec::new();
    match unsafe { scan_managed(hook, id::GET_PED_NEARBY_PEDS, player, Some((-1i64) as u64)) } {
        Some(list) => found.extend(list),
        None => unsafe { closest_peds(hook, p, STREET_REACH, &mut found) },
    }
    let mut best: Option<(f32, Entity, [f32; 3])> = None;
    for e in found {
        if e == player || skip.contains(&e) || !unsafe { exists(hook, e) } {
            continue;
        }
        let cells = e.cells();
        let yes = |native: u64, rest: &[u64]| {
            let mut all = cells.to_vec();
            all.extend_from_slice(rest);
            (unsafe { cell(hook, native, &all) }) & 0xFF != 0
        };
        if !yes(id::IS_ENTITY_A_PED, &[])
            || yes(id::IS_PED_A_PLAYER, &[])
            || !yes(id::IS_PED_HUMAN, &[])
            || yes(id::IS_ENTITY_A_MISSION_ENTITY, &[])
            || unsafe { riding(hook, e) || dead_or_dying(hook, e) }
        {
            continue;
        }
        let at = unsafe { coords(hook, e) };
        let d = flat(at, p);
        if d > STREET_REACH || best.as_ref().is_some_and(|(nearest, _, _)| *nearest <= d) {
            continue;
        }
        let h = unsafe { heading(hook, e) };
        let walking = unsafe { gait_now(hook, e) }.0 > 0.5;
        let Some(under) = (unsafe { ground_z(hook, at) }) else { continue };
        // Back first for a walker, ahead first for one standing; then the sides.
        let ways: [[f32; 2]; 4] = if walking {
            [[0.0, -1.0], [0.0, 1.0], [1.0, 0.0], [-1.0, 0.0]]
        } else {
            [[0.0, 1.0], [0.0, -1.0], [1.0, 0.0], [-1.0, 0.0]]
        };
        for way in ways {
            let to = legs::offset_from(at, h, [way[0] * legs::TRIAL_REACH, way[1] * legs::TRIAL_REACH]);
            let flat_there = unsafe { ground_z(hook, to) }.is_some_and(|z| (z - under).abs() <= LEGS_FLAT);
            if flat_there && unsafe { probe(hook, at, to, e) }.is_none() {
                best = Some((d, e, [to[0], to[1], at[2]]));
                break;
            }
        }
    }
    best.map(|(_, e, to)| (e, to))
}

/// Gives trial `i` to the copies standing at `spots` (uid, ped, start, point)
/// and, for the last, to a pedestrian of the street; returns who is in it.
unsafe fn start_trial(
    hook: &Hook,
    trial: legs::Trial,
    spots: &[(String, Entity, [f32; 3], [f32; 3])],
    player: Entity,
    me: Option<([f32; 3], f32)>,
) -> Vec<Trialled> {
    let names = trial_names(trial);
    let mut peds = Vec::new();
    if trial == legs::Trial::Street {
        let Some((p, _)) = me else { return peds };
        let skip: Vec<Entity> = spots.iter().map(|(_, e, _, _)| *e).collect();
        let Some((ped, to)) = (unsafe { street_ped(hook, player, p, &skip) }) else {
            return peds;
        };
        let start = unsafe { coords(hook, ped) };
        unsafe { task_stride(hook, ped, to, 1.0, FOREVER) };
        let now = unsafe { status_of(hook, ped, names) };
        let state = unsafe { ped_state(hook, ped) };
        peds.push(Trialled {
            uid: String::new(),
            name: "the pedestrian",
            ped,
            tally: legs::Tally::new(start, Some(to), now),
        });
        legs_note(
            hook,
            &format!(
                "probe: the pedestrian is {:.1} m from you and is sent {:.0} m to {:.1},{:.1}: {state}",
                flat(start, p),
                legs::TRIAL_REACH,
                to[0],
                to[1]
            ),
        );
        return peds;
    }
    for (n, (uid, ped, start, point)) in spots.iter().enumerate() {
        let target = match trial {
            legs::Trial::Wander => None,
            legs::Trial::FollowPlayer => me.map(|(p, h)| legs::offset_from(p, h, FOLLOW_OFFSETS[n.min(1)])),
            _ => Some(*point),
        };
        unsafe {
            match trial {
                legs::Trial::Straight => task_stride(hook, *ped, *point, 1.0, walk_cells(1)),
                legs::Trial::ClearedStraight => {
                    clear_now(hook, *ped);
                    task_stride(hook, *ped, *point, 1.0, walk_cells(1));
                }
                legs::Trial::StraightForever => task_stride(hook, *ped, *point, 1.0, FOREVER),
                legs::Trial::AnyMeans => task_any_means(hook, *ped, *point, 1.0),
                legs::Trial::Wander => task_wander(hook, *ped),
                legs::Trial::FollowPlayer => {
                    let o = FOLLOW_OFFSETS[n.min(1)];
                    task_follow(hook, *ped, player, [o[0], o[1], 0.0], 1.0);
                }
                legs::Trial::Street => {}
            }
        }
        let now = unsafe { status_of(hook, *ped, names) };
        peds.push(Trialled {
            uid: uid.clone(),
            name: if is_far_copy(uid) { "the far copy" } else { "the near copy" },
            ped: *ped,
            tally: legs::Tally::new(*start, target, now),
        });
    }
    peds
}

/// Writes down what each ped did in trial `i`, and takes the order back: the
/// copies are put on their spots again, the pedestrian left to the street.
unsafe fn end_trial(
    hook: &Hook,
    (i, of, trial): (usize, usize, legs::Trial),
    peds: &mut Vec<Trialled>,
    spots: &[(String, Entity, [f32; 3], [f32; 3])],
    headings: &[(String, f32)],
) {
    if peds.is_empty() {
        let why = if trial == legs::Trial::Street {
            "no pedestrian of the street near enough, with flat, open ground beside it"
        } else {
            "no copy to give it to"
        };
        legs_note(hook, &format!("probe {} of {of} ({}): skipped, {why}", i + 1, trial.name()));
        return;
    }
    for one in peds.drain(..) {
        legs_note(
            hook,
            &format!(
                "probe {} of {of} ({}), {}: {}",
                i + 1,
                trial.name(),
                one.name,
                one.tally.describe()
            ),
        );
        unsafe {
            clear_tasks(hook, one.ped);
            if one.uid.is_empty() {
                continue;
            }
            if let Some((_, _, start, _)) = spots.iter().find(|(uid, _, _, _)| *uid == one.uid) {
                place(hook, one.ped, *start);
                if let Some((_, h)) = headings.iter().find(|(uid, _)| *uid == one.uid) {
                    set_heading(hook, one.ped, *h);
                }
            }
        }
    }
}

/// One frame of the probe: waits for the copies, gives each trial its turn,
/// samples what the engine reports every frame, and lets the tour begin when
/// the last trial is over (or when the copies never came).
unsafe fn probe_frame(
    hook: &Hook,
    test: &mut LegsTest,
    puppets: &HashMap<String, Puppet>,
    (player, me): (Entity, Option<([f32; 3], f32)>),
    trials: &'static [legs::Trial],
    now: Instant,
) {
    if test.line.is_none() || test.tour_from.is_some() {
        return;
    }
    if test.probe.laid != test.laid || test.probe.trials != trials {
        test.probe = Probe::new(test.laid, now, trials);
    }
    let copies = test.copies();
    let spots: Vec<(String, Entity, [f32; 3], [f32; 3])> = copies
        .iter()
        .filter_map(|(uid, start, _, point)| {
            let ped = puppets.get(uid).map(|puppet| puppet.entity).filter(Entity::valid)?;
            Some((uid.clone(), ped, *start, *point))
        })
        .collect();
    let headings: Vec<(String, f32)> = copies.iter().map(|(uid, _, h, _)| (uid.clone(), *h)).collect();
    let probe = &mut test.probe;
    let Some(began) = probe.began else {
        let waited = now.duration_since(probe.since);
        if probe.ready.is_none() && (spots.len() >= copies.len() || (!spots.is_empty() && waited >= PROBE_WAIT)) {
            probe.ready = Some(now);
        }
        if probe.ready.is_some_and(|ready| now.duration_since(ready) >= PROBE_SETTLE) {
            probe.began = Some(now);
            legs_note(
                hook,
                &format!(
                    "probe begins: {} orders, {:.0} s each, on {} cop{} standing still{}",
                    probe.trials.len(),
                    legs::TRIAL_SECONDS,
                    spots.len(),
                    if spots.len() == 1 { "y" } else { "ies" },
                    if spots.len() < copies.len() { " (the other never came)" } else { "" }
                ),
            );
            let group = unsafe { entity_of(hook, id::GET_PED_GROUP_INDEX, &player.cells()) };
            legs_note(
                hook,
                &format!(
                    "probe: your ped group (Kerosene's bodyguards walk in it): {}",
                    if group.valid() { format!("0x{:X}:{:X}", group.a, group.b) } else { "none".to_string() }
                ),
            );
            for (uid, ped, _, _) in &spots {
                unsafe { keep_task(hook, *ped) };
                let state = unsafe { ped_state(hook, *ped) };
                legs_note(hook, &format!("probe: {} as made: {state}", if is_far_copy(uid) { "the far copy" } else { "the near copy" }));
            }
        } else if probe.ready.is_none() && waited >= PROBE_GIVE_UP {
            legs_note(hook, "probe: no copy came to give the orders to; the tour runs without it");
            probe.done = true;
            test.tour_from = Some(now);
        }
        return;
    };
    let of = probe.trials.len();
    let at = legs::trial_at(now.duration_since(began).as_secs_f32(), of);
    if probe.on != at.map(|(i, _)| i) {
        if let Some(i) = probe.on {
            unsafe { end_trial(hook, (i, of, probe.trials[i]), &mut probe.peds, &spots, &headings) };
        }
        probe.on = at.map(|(i, _)| i);
        probe.later = false;
        match at {
            Some((i, _)) => {
                probe.peds = unsafe { start_trial(hook, probe.trials[i], &spots, player, me) };
            }
            None => {
                legs_note(hook, "probe done: the tour begins");
                probe.done = true;
                test.tour_from = Some(now);
            }
        }
        return;
    }
    let Some((i, t)) = at else { return };
    let names = trial_names(probe.trials[i]);
    let later = !probe.later && t >= 1.0;
    probe.later |= later;
    for one in &mut probe.peds {
        if !unsafe { exists(hook, one.ped) } {
            continue;
        }
        let here = unsafe { coords(hook, one.ped) };
        let (speed, mbr, walk, run, sprint) = unsafe { gait_now(hook, one.ped) };
        one.tally.sample(here, speed, mbr, walk || run || sprint);
        if later {
            one.tally.status_later = Some(unsafe { status_of(hook, one.ped, names) });
        }
    }
}

/// Whether `uid` is the legs test's far copy, made of [`LEGS_STREET_MODEL`].
fn is_far_copy(uid: &str) -> bool {
    uid.starts_with("legs-test-") && uid.ends_with("-b")
}

/// The distance between two points on the ground, heights aside.
fn flat(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

/// The ground under `at`, from just above it: the first surface below (a
/// floor, a deck, the street), not a roof or a tree over it.
unsafe fn ground_z(hook: &Hook, at: [f32; 3]) -> Option<f32> {
    unsafe { ground_from(hook, at, at[2] + HEAD_ROOM) }
}

/// How far over a ped's position the ground under it is asked for from: over
/// its head, under the ceiling of a room.
const HEAD_ROOM: f32 = 1.5;
/// The height Kerosene asks for the ground from (`game.cpp`, `groundZ`, the
/// call it checked in game): over everything, so the answer is the topmost
/// surface of the place.
const SKY: f32 = 1000.0;

/// The first surface under the point `from` metres up over `at`.  The cell is
/// handed over holding no number, so one the game says it filled and did not
/// is no ground either.
unsafe fn ground_from(hook: &Hook, at: [f32; 3], from: f32) -> Option<f32> {
    #[repr(C, align(16))]
    struct Cells([f32; 4]);
    let mut found = Cells([f32::NAN, 0.0, 0.0, 0.0]);
    let mut normal = Cells([0.0; 4]);
    let [xy, z] = pack([at[0], at[1], from]);
    let ok = unsafe {
        cell(
            hook,
            id::GET_GROUND_Z_AND_NORMAL_FOR_3D_COORD,
            &[xy, z, &mut found as *mut Cells as u64, &mut normal as *mut Cells as u64],
        )
    } & 0xFF
        != 0;
    (ok && found.0[0].is_finite()).then_some(found.0[0])
}

/// How far over the ground a peer at `at` is, as far as this game knows: `None`
/// where it has no ground (too far from the player for the street to be
/// there).  Asked from the sky first, as Kerosene asks: with nothing over the
/// peer that is the ground under it.  Under a roof, a bridge or the ground
/// itself the floor is asked for from over the peer's head instead, a reading
/// used only once `checked` (see `legs::Gauge`); with something over a peer
/// and nothing under it there is no floor to walk on, which is as good as
/// the air.
unsafe fn over_ground(hook: &Hook, at: [f32; 3], checked: bool) -> Option<f32> {
    let top = unsafe { ground_from(hook, at, SKY) }?;
    if top <= at[2] + HEAD_ROOM {
        return Some(at[2] - top);
    }
    if !checked {
        return None;
    }
    Some(match unsafe { ground_z(hook, at) } {
        Some(floor) => at[2] - floor,
        None => f32::INFINITY,
    })
}

/// Whether `ped` stands or walks on the ground: on foot, and not in the air,
/// falling, jumping, climbing or lying in a ragdoll.
unsafe fn standing(hook: &Hook, ped: Entity) -> bool {
    let [a, b] = ped.cells();
    let yes = |native: u64| (unsafe { cell(hook, native, &[a, b]) }) & 0xFF != 0;
    yes(id::IS_PED_ON_FOOT)
        && !(yes(id::IS_ENTITY_IN_AIR)
            || yes(id::IS_PED_FALLING)
            || yes(id::IS_PED_JUMPING)
            || yes(id::IS_PED_RAGDOLL)
            || yes(id::IS_PED_CLIMBING))
}

/// Why `lines` are no place for the copies, if they are not: ground that is not
/// within [`LEGS_FLAT`] of the ground under the player at `p`, or something
/// across the way the copies would walk (a wall, a railing, a car), found with
/// the synchronous line probe Kerosene checked in game.  A probe that fails
/// finds nothing, so it can only miss a wall, never refuse open ground.
unsafe fn no_room(hook: &Hook, p: [f32; 3], lines: &[legs::Anchor], me: Entity) -> Option<String> {
    let Some(under) = (unsafe { ground_z(hook, p) }) else {
        return Some("no ground found under you".to_string());
    };
    for line in lines {
        let mut s = 0.0;
        while s <= legs::LINE + 0.01 {
            let (at, _) = line.pose(s, 1.0);
            match unsafe { ground_z(hook, at) } {
                None => return Some("no ground where the copies would walk".to_string()),
                Some(z) if (z - under).abs() > LEGS_FLAT => {
                    return Some(format!(
                        "the ground where the copies would walk is {:.1} m {} you",
                        (z - under).abs(),
                        if z < under { "below" } else { "above" }
                    ));
                }
                Some(_) => {}
            }
            s += LEGS_SAMPLE;
        }
    }
    for line in lines {
        let (from, _) = line.pose(0.0, 1.0);
        let (to, _) = line.pose(legs::LINE, 1.0);
        if unsafe { probe(hook, from, to, me) }.is_some() {
            return Some("something is in the copies' way (a wall, a railing, a car)".to_string());
        }
    }
    None
}

/// The legs test's own log, beside the settings: `ViceHook.log` starts over
/// whenever anything loads ViceHook again (a launcher's check after the game
/// closes does), so what the test measured is kept here as well.
static LEGS_LOG: OnceLock<PathBuf> = OnceLock::new();

/// A line for the legs test: in `ViceHook.log`, and appended to its own log.
fn legs_note(hook: &Hook, line: &str) {
    log_line(hook, line);
    let Some(path) = LEGS_LOG.get() else { return };
    let mut t = LocalTime::default();
    unsafe { GetLocalTime(&mut t) };
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        use std::io::Write;
        let _ = writeln!(
            file,
            "[{:02}:{:02}:{:02}.{:03}] {line}",
            t.hour, t.minute, t.second, t.millis
        );
    }
}

/// One frame of the legs test: lays the line when the player has stood still
/// away from it, puts the test double among `peers`, and says where the test
/// is.  `me` is the local player on foot (position, heading), when there is
/// one.  `None`: no line yet.
#[allow(clippy::too_many_arguments)]
fn legs_step(
    hook: &Hook,
    test: &mut LegsTest,
    ways: &[u8],
    me: Option<([f32; 3], f32)>,
    player: Entity,
    peers: &mut Vec<(String, Peer)>,
    now: Instant,
) -> Option<legs::Step> {
    if let Some((p, h)) = me {
        match test.rest {
            Some(rest) if flat(p, rest) <= 0.75 => {}
            was => {
                // A step is a little way on foot; further in one frame is the
                // game putting the player somewhere, which is not walking.
                if was.is_some_and(|rest| flat(p, rest) < 5.0) {
                    test.steps += 1;
                }
                test.rest = Some(p);
                test.rest_since = now;
            }
        }
        if now.duration_since(test.rest_since) < LEGS_REST {
            // Moving again: a refusal was for the spot just left.
            test.refused = None;
        }
        let away = test.line.as_ref().is_none_or(|line| flat(line.centre(), p) > LEGS_REACH);
        let waiting = test.refused.is_none();
        if away && waiting && test.steps >= LEGS_STEPS && now.duration_since(test.rest_since) >= LEGS_REST {
            let near = legs::Anchor::facing(p, h);
            let far = legs::Anchor::facing_at(p, h, legs::AHEAD + legs::FAR);
            if let Some(why) = unsafe { no_room(hook, p, &[near, far], player) } {
                // Not here: the copies stay where they were (if anywhere) and
                // the screen says why until the player moves on.
                legs_note(hook, &format!("legs test: not here: {why}"));
                test.refused = Some(why);
            } else {
                test.line = Some(near);
                test.far = Some(far);
                test.laid += 1;
                test.began = now;
                test.lap = None;
                // A new line, new copies: the probe runs again before the tour.
                test.probe = Probe::new(test.laid, now, test.probe.trials);
                test.tour_from = None;
                legs_note(
                    hook,
                    &format!(
                        "legs test: line {} laid {:.0} m in front of {:.1},{:.1},{:.1} (heading {:.2})",
                        test.laid,
                        legs::AHEAD,
                        p[0],
                        p[1],
                        p[2],
                        h
                    ),
                );
            }
        }
    }
    let line = test.line.as_ref()?;
    // Until the probe is over the copies stand on the tour's first packet,
    // at the ends of their lines; the tour's clock starts after it.
    let (elapsed, clock) = match test.tour_from {
        Some(from) => (now.duration_since(from).as_secs_f32(), from),
        None => (0.0, test.began),
    };
    let step = test.tour_from.map(|_| legs::tour(elapsed, ways));
    if let Some(step) = step
        && test.lap != Some(step.lap)
    {
        test.lap = Some(step.lap);
        legs_note(
            hook,
            &format!(
                "legs test: way {} of {} begins: gait={} ({})",
                step.way + 1,
                step.of,
                step.mode,
                legs::way_name(step.mode)
            ),
        );
    }
    let copies = [
        (test.uid(), "legs-test-near", Some(*line), false),
        (test.uid_far(), "legs-test-far", test.far, true),
    ];
    for (uid, name, anchor, mirror) in copies {
        let Some(anchor) = anchor else { continue };
        let (p, h, stamp) = anchor.packet_on(elapsed, mirror);
        peers.push((
            uid,
            Peer {
                is_host: false,
                name: name.to_string(),
                p,
                h,
                hp: 200,
                alive: true,
                seen: clock + Duration::from_secs_f32(stamp),
                look: None,
                vehicle: None,
                gun: Gun::default(),
            },
        ));
    }
    step
}

/// What the legs test shows: the tour's way, or the probe's trial, and
/// whether there is a line, copies on it, or a refusal to say why not.
struct Banner<'a> {
    step: Option<legs::Step>,
    trial: Option<(usize, f32)>,
    trials: &'static [legs::Trial],
    laid: bool,
    drawn: bool,
    refused: Option<&'a str>,
}

/// What the legs test says on screen, under the status pill: which way (or
/// which of the probe's orders) is on and for how long, or what it is waiting
/// for.
unsafe fn legs_banner(hook: &Hook, banner: &Banner) {
    let Banner { step, trial, trials, laid, drawn, refused } = *banner;
    let width = 0.52;
    let left = (1.0 - width) * 0.5;
    let top = 0.056;
    let height = 0.088;
    let head = match (step, trial) {
        (Some(step), _) => format!(
            "LEGS TEST   way {} of {}: {}",
            step.way + 1,
            step.of,
            legs::way_name(step.mode)
        ),
        (None, Some((i, _))) => format!(
            "LEGS TEST   order {} of {}: {}",
            i + 1,
            trials.len(),
            trials.get(i).map_or("", |trial| trial.name())
        ),
        (None, None) => "LEGS TEST".to_string(),
    };
    let middle = match (step, trial) {
        _ if !laid => "walk a few steps onto flat, open ground, then stand still for 2 seconds".to_string(),
        _ if !drawn => {
            "the copies are not here yet (Multi\\legs-test.log says why if they never come)".to_string()
        }
        (Some(step), _) => format!(
            "next way in {:.0} s   -   near copy: player model   -   far copy: bodyguard model",
            step.left.ceil()
        ),
        (None, Some((_, t))) => format!(
            "stand still: each copy gets one order - next in {:.0} s   -   then the walking starts",
            (legs::TRIAL_SECONDS - t).ceil().max(1.0)
        ),
        (None, None) => "getting the copies ready".to_string(),
    };
    let (foot, tint) = match refused {
        Some(why) => (format!("not here: {why} - try a flat, open spot"), ink::WARN),
        None if laid => (
            "to move the test: walk 12 m or more away, then stand still for 2 seconds".to_string(),
            ink::MUTED,
        ),
        None => (String::new(), ink::MUTED),
    };
    unsafe {
        rect(hook, left, top, width, height, ink::GLASS);
        rect(hook, left, top, 0.0032, height, ink::WARN);
        text(hook, &head, 0.5, top + 0.009, 0.0175, ink::TEXT, 1);
        text(hook, &middle, 0.5, top + 0.037, 0.0145, ink::DIM, 1);
        text(hook, &foot, 0.5, top + 0.061, 0.0140, tint, 1);
    }
}

/// The driver's seat of a vehicle.
const DRIVER_SEAT: i32 = -1;
/// The ped a replicated car is driven by: an ambient one, so a street full of
/// the host's traffic does not fill up with protagonists.
const DRIVER_MODEL: &str = "g_m_m_guardia_00";

/// A single creation attempt per street pass, shared by peds, cars and
/// drivers. An unloaded model never consumes the turn. Deferring a ready
/// model must not trigger the normal multi-second retry delay.
#[derive(Default)]
struct StreetSpawns {
    used: bool,
}

impl StreetSpawns {
    fn permit(&mut self, loaded: bool, retry: &mut Instant, now: Instant, delay: Duration) -> bool {
        if self.used {
            return false;
        }
        *retry = now + delay;
        self.used = loaded;
        loaded
    }
}

/// The seated driver is visual only. The host supplies the car's path.
unsafe fn seat_driver(
    hook: &Hook,
    stream: &mut Stream,
    spawner: &mut create::Spawner,
    remote: &mut Remote,
    cfg: &Config,
    now: Instant,
    budget: &mut StreetSpawns,
) {
    if !cfg.drivers || now < remote.driver_retry {
        return;
    }
    if budget.used {
        remote.next_check = now;
        return;
    }
    remote.driver_retry = now + Duration::from_secs(3);
    let [a, b] = remote.entity.cells();
    let occupant = unsafe { entity_of(hook, id::GET_PED_IN_VEHICLE_SEAT, &[a,b,DRIVER_SEAT as u64]) };
    if occupant.valid() && Some(occupant) != remote.driver {
        return;
    }
    if let Some(driver) = remote.driver {
        if unsafe { exists(hook, driver) } {
            if unsafe { vehicle_in(hook, driver) } != Some(remote.entity) {
                unsafe { sit_in(hook, driver, remote.entity, DRIVER_SEAT) };
            }
            return;
        }
        remote.driver = None;
    }
    let Ok(key) = model::key_of(DRIVER_MODEL) else { return };
    if !unsafe { stream.ready(hook, key, now) } {
        return;
    }
    budget.used = true;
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

/// The player's stride keeps the gait alive. Position and velocity still
/// stop at the host endpoint, even during a late packet or a blocked path.
unsafe fn draw_street(hook: &Hook, remote: &mut Remote, cfg: &Config, now: Instant) {
    let (p, h, v) = remote.glide.street_pose(now);
    let entity = remote.entity;
    let pace = remote.pacer.pace(now).filter(|_| {
        remote.seen.k == entities::PED && cfg.peds_walk && remote.glide.speed() > 0.0
    });
    unsafe {
        if let Some(pace) = pace
            && let Some(to) = remote.glide.carrot(STRIDE_AHEAD)
        {
            let velocity = remote.glide.velocity();
            let way = velocity[1].atan2(velocity[0]);
            if stride_due(remote.stride.as_ref(), pace, way, p, now) {
                if remote.stride.is_none() {
                    keep_task(hook, entity);
                }
                task_stride(hook, entity, to, pace.blend(), walk_cells(1));
                remote.stride = Some(Stride { pace, way, at: now, to });
            }
            carry_walking(hook, entity, p, v);
            force_motion(hook, entity, motion_of(pace));
        } else {
            if remote.stride.take().is_some() {
                clear_tasks(hook, entity);
                force_motion(hook, entity, id::MOTION_IDLE);
            }
            carry(hook, entity, p, v);
        }
        set_heading(hook, entity, h);
    }
    remote.moving = remote.stride.is_some() || v != [0.0; 3]
        || shortest_angle(h - remote.seen.h).abs() > 0.001;
}

/// How hard a peer's car is pulled onto the packets' position each second, and
/// how far ahead of the last packet the car is aimed.  The pull is near-total
/// and the aim is short, so the car is drawn where the packets put it, between
/// two of them, instead of four times a second.
const RIDE_EASE: f32 = 16.0;
const RIDE_LOOK: f32 = 0.25;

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
) -> bool {
    // FALSE while the car's model is not in memory: the caller then draws the
    // player on foot, because a double left frozen beside a car that never
    // streamed is worse than one walking where the packets put them.
    debug_assert!(!ride.passenger);
    if puppet.ride_model != 0 && (puppet.ride_model != ride.m || puppet.ride_id != ride.id) {
        // Another car: the old one is not this player's any more.
        if let Some(car) = puppet.ride.take() {
            unsafe { delete(hook, car) };
        }
    }
    puppet.ride_model = ride.m;
    puppet.ride_id = ride.id;
    // The game forgets what it streams out: a car that is gone is made again.
    if let Some(car) = puppet.ride
        && !unsafe { exists(hook, car) }
    {
        puppet.ride = None;
    }
    if puppet.ride.is_none() {
        if !unsafe { stream.ready(hook, ride.m, now) } {
            spawn_note(
                hook,
                &format!(
                    "peer's car 0x{:016X} is not streamed: drawing the player on foot",
                    ride.m
                ),
            );
            return false;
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
            Err(why) => {
                spawn_note(hook, &format!("peer's car 0x{:016X}: {why}", ride.m));
                return false;
            }
        }
        return puppet.ride.is_some();
    }
    let Some(car) = puppet.ride else { return false };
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
    let before = puppet.p;
    let before_h = puppet.h;
    for i in 0..3 {
        let goal = puppet.to[i] + puppet.vel[i] * ahead;
        puppet.p[i] += (goal - puppet.p[i]) * k;
    }
    puppet.h = (puppet.h + shortest_angle(puppet.to_h - puppet.h) * k)
        .rem_euclid(std::f32::consts::TAU);
    unsafe {
        // A car standing still is left alone: the packets say it has not moved,
        // so there is nothing to place.
        if apart(before, puppet.p) > 0.001 || shortest_angle(puppet.h - before_h).abs() > 0.001 {
            place(hook, car, puppet.p);
            set_heading(hook, car, puppet.h);
        }
        // A crash can throw the driver out; put it back now and then, or the car
        // drives on with nobody in it.
        if now >= puppet.seat_at {
            puppet.seat_at = now + Duration::from_millis(500);
            if !riding(hook, puppet.entity) {
                sit_in(hook, puppet.entity, car, DRIVER_SEAT);
            }
        }
    }
    true
}

/// A remote player drawn in this world.
struct Puppet {
    requested_model: u64,
    valid_model: bool,
    drawn_model: u64,
    outfit: Option<crate::appearance::Outfit>,
    dress_at: Instant,
    dress_tries: u8,
    dress_cursor: usize,
    entity: Entity,
    p: [f32; 3],
    h: f32,
    retry: Instant,
    /// The weapon this puppet has been given, and when to try again if the
    /// game would not take it.
    gun: u32,
    gun_at: Instant,
    /// The two packets the puppet is drawn between.
    glide: Glide,
    /// The walk this double is on, when `gait` asks for one.
    stride: Option<Stride>,
    /// How fast the peer is going and on which gait, read off every packet it
    /// sends, and the packet last read.
    pacer: Pacer,
    heard: Instant,
    /// The way of giving it legs (`gait`) that was last applied.
    mode: u8,
    /// When what the engine says the double is doing is next written down.
    note_at: Instant,
    /// Borrowed passenger car. Never move or delete it on behalf of this ped.
    borrowed: Option<Entity>,
    passenger_seat: i32,
    ride_id: u64,
    /// Only the driver owns a replica.
    ride: Option<Entity>,
    /// The model that car was made of, so a different car replaces it.
    ride_model: u64,
    /// Where the last packet put the car, which way, and when it arrived: the
    /// gap between two packets is what says how fast it is going.
    to: [f32; 3],
    to_h: f32,
    seen_at: Instant,
    vel: [f32; 3],
    /// The last packet's position and heading on foot, so a packet that repeats
    /// the previous one costs no native call at all.
    last_p: [f32; 3],
    last_h: f32,
    /// When the puppet's entity is checked to still exist.
    checked: Instant,
    /// When the ped riding in a car is checked to still be in it.
    seat_at: Instant,
    /// The hidden guide it follows (`gait=8`, `9`, `10`), and when to try
    /// making one again if the game would not.
    guide: Option<Guide>,
    guide_retry: Instant,
    /// Which way the automatic way (`gait=11`) has this double on.
    auto: legs::Auto,
    /// The extra velocity this frame's push gave it (`gait=12`, `13`).
    pushed: Option<[f32; 2]>,
    /// Whether its peer is off the ground (see `legs::Aloft`) and when that
    /// is next looked at; since when the log's lines about it are counted,
    /// how many it has had since, and how many changes it was not told of.
    aloft: legs::Aloft,
    aloft_at: Instant,
    aloft_said: Instant,
    aloft_lines: u8,
    aloft_unsaid: u32,
}

/// A puppet drawn for one of the host's own peds or vehicles: what it looked
/// like in the last packet, and where it is drawn.
struct Remote {
    entity: Entity,
    glide: Glide,
    pacer: legs::Pacer,
    stride: Option<Stride>,
    moving: bool,
    seen: entities::Seen,
    retry: Instant,
    /// The weapon this copy has been given, when to try again, and the health
    /// of the host's own ped that was last put on it.
    gun: u32,
    gun_at: Instant,
    hp: i32,
    /// The ped seated in a replicated car, when one was made.
    driver: Option<Entity>,
    /// When to try seating a driver again.
    driver_retry: Instant,
    /// Apply new snapshots even when the last segment has ended.
    fresh: bool,
    /// When the entity is looked at even without a new packet.
    next_check: Instant,
}

/// Takes a client's copy of one of the host's entities away: the car and the
/// ped sitting in it.
unsafe fn retire(hook: &Hook, remote: &mut Remote, occupied: Option<Entity>) {
    unsafe {
        if Some(remote.entity) != occupied {
            delete(hook, remote.entity);
        }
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
    // Some(false) means the runtime only supports the density fallback.
    road_block: Option<bool>,
    tracker: entities::Tracker,
    puppets: HashMap<usize, Remote>,
    stream: Stream,
    /// When the host last said what it has.
    heard: Option<Instant>,
    /// When we last read our own neighbourhood.
    next_read: Instant,
    /// A client: when its own street is next swept; what the sweeps took and
    /// which population types they saw since the log last said so, when that
    /// was, and what it said.
    next_sweep: Instant,
    verify_by: Instant,
    sweep_stats: Sweep,
    deferred: Vec<Entity>,
    noted: Instant,
    swept: String,
    /// The cars the local player has driven, newest last: the player's own,
    /// which no sweep takes.
    mine: Vec<Entity>,
    /// The check of the game's reading of the ground just under a ped (see
    /// `legs::Gauge`), and when the local player's ground is next read for it.
    gauge: legs::Gauge,
    gauge_at: Instant,
}

impl Neighbourhood {
    fn new() -> Neighbourhood {
        Neighbourhood {
            road_block: None,
            tracker: entities::Tracker::new(),
            puppets: HashMap::new(),
            stream: Stream::default(),
            heard: None,
            next_read: Instant::now(),
            next_sweep: Instant::now(),
            verify_by: Instant::now(),
            sweep_stats: Sweep::default(),
            deferred: Vec::new(),
            noted: Instant::now(),
            swept: String::new(),
            mine: Vec::new(),
            gauge: legs::Gauge::new(),
            gauge_at: Instant::now(),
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
        let list = unsafe { nearby(hook, ped, cfg, skip) };
        // One line, and only when the count changes: whether the host's own
        // street is being read at all is the first thing to look at in the log.
        let peds = list.iter().filter(|s| s.k == entities::PED).count();
        ent_line(
            hook,
            &format!(
                "entities: the host has {} ({} peds, {} cars)",
                list.len(),
                peds,
                list.len() - peds
            ),
        );
        shared.set_local_remotes(Some(list));
    }

    /// A client's own street, swept of the game's random peds and traffic
    /// throughout a joined session, including packet gaps.
    unsafe fn sweep(&mut self, hook: &Hook, shared: &Shared, ped: Entity, occupied: Option<Entity>, made: &[Entity], now: Instant) {
        // A car the player has driven is the player's, in it or out of it,
        // in a lobby or before one: a stolen car is still the street's by its
        // population type, and would go the moment the player stepped out.
        if let Some(car) = occupied
            && !self.mine.contains(&car)
        {
            self.mine.push(car);
            if self.mine.len() > MINE_MOST {
                self.mine.remove(0);
            }
        }
        if self.road_block.is_none() || now < self.next_sweep || !shared.is_client() {
            return;
        }
        self.next_sweep = now + SWEEP_EVERY;
        if let Some((entity, index)) = self.sweep_stats.pending.take() {
            if unsafe { exists(hook, entity) } {
                if now < self.verify_by {
                    self.sweep_stats.pending = Some((entity, index));
                    return;
                }
                self.sweep_stats.failed += 1;
                self.deferred.push(entity);
                self.next_sweep = now + Duration::from_secs(2);
                log_line(hook, "entities: deletion still pending, backing off for 2s");
                return;
            }
            self.sweep_stats.removed[index] += 1;
        }
        self.mine.retain(|car| unsafe { exists(hook, *car) });
        // The host's street as drawn here is ours to keep too.
        let mut keep: Vec<Entity> = made.to_vec();
        keep.extend(self.mine.iter().copied());
        self.deferred.retain(|e| unsafe { exists(hook, *e) });
        keep.extend(self.deferred.iter().copied());
        for remote in self.puppets.values() {
            keep.push(remote.entity);
            keep.extend(remote.driver);
        }
        let pass = unsafe { sweep_city(hook, ped, &keep) };
        if pass.pending.is_some() {
            self.verify_by = now + DELETE_GRACE;
        }
        let stats = &mut self.sweep_stats;
        for i in 0..2 {
            stats.kinds[i] |= pass.kinds[i];
        }
        stats.pending = pass.pending;
        if now.saturating_duration_since(self.noted) >= SWEEP_NOTE {
            let kinds = |mask: u32| (0..32).filter(|i| mask & (1u32 << i) != 0).collect::<Vec<_>>();
            let line = format!(
                "entities: own street removed peds={} cars={} unconfirmed={} in {}s; types peds={:?} cars={:?}",
                stats.removed[0], stats.removed[1], stats.failed, SWEEP_NOTE.as_secs(),
                kinds(stats.kinds[0]), kinds(stats.kinds[1])
            );
            if self.swept != line || stats.removed != [0, 0] {
                log_line(hook, &line);
                self.swept = line;
            }
            *stats = Sweep { pending: stats.pending, ..Sweep::default() };
            self.noted = now;
        }
    }

    /// The client's half: the host's peds and vehicles, spawned and moved.
    unsafe fn follow(
        &mut self,
        hook: &Hook,
        spawner: &mut create::Spawner,
        shared: &Shared,
        cfg: &Config,
        occupied: Option<Entity>,
        now: Instant,
    ) {
        let packet = if cfg.entities { shared.client_street_after(self.heard) } else { None };
        // Street snapshots expire independently of population ownership.
        // Never repopulate during a loading screen or a silent host phase.
        if shared.suppress_population(cfg.entities, cfg.local_population) {
            if self.road_block.is_none() {
                let supported = hook.native_exists.is_some_and(|has| unsafe {
                    has(id::DISABLE_AMBIENT_ROAD_POPULATION) != 0
                        && has(id::ENABLE_AMBIENT_ROAD_POPULATION) != 0
                });
                if supported {
                    unsafe { call(hook, id::DISABLE_AMBIENT_ROAD_POPULATION, &[1, 1]) };
                }
                self.road_block = Some(supported);
                log_line(hook, &format!("entities: suppressing local population, road block={supported}"));
            }
            unsafe { quiet_city(hook) };
        } else if let Some(blocked) = self.road_block.take() {
            if blocked {
                unsafe { call(hook, id::ENABLE_AMBIENT_ROAD_POPULATION, &[]) };
            }
            self.sweep_stats = Sweep::default();
            self.deferred.clear();
            self.next_sweep = now;
            log_line(hook, "entities: released local population");
        }
        match packet {
            Some((list, stamp)) => {
                self.heard = Some(stamp);
                let drawing = self.puppets.values().filter(|r| r.entity.valid()).count();
                ent_line(
                    hook,
                    &format!(
                        "entities: got {} from the host, {} drawn",
                        list.len(),
                        drawing
                    ),
                );
                for change in self.tracker.step(&list) {
                    match change {
                        entities::Change::Born(at) => {
                            let Some(slot) = self.tracker.slot(at) else { continue };
                            let mut glide = Glide::new(slot.seen.p, slot.seen.h, stamp);
                            glide.packet(slot.seen.p, slot.seen.h, stamp);
                            let mut pacer = legs::Pacer::new();
                            pacer.heard(slot.seen.p, stamp);
                            self.puppets.insert(
                                at,
                                Remote {
                                    entity: Entity::default(),
                                    glide,
                                    pacer,
                                    stride: None,
                                    moving: false,
                                    seen: slot.seen,
                                    retry: now,
                                    gun: 0,
                                    gun_at: now,
                                    hp: 0,
                                    driver: None,
                                    driver_retry: now,
                                    fresh: true,
                                    next_check: now,
                                },
                            );
                        }
                        entities::Change::Moved(at) => {
                            let Some(slot) = self.tracker.slot(at) else { continue };
                            if let Some(remote) = self.puppets.get_mut(&at) {
                                let limit = if slot.seen.k == entities::VEHICLE { 60.0 } else { 12.0 };
                                remote.glide.street_packet(slot.seen.p, slot.seen.h, stamp, limit);
                                remote.pacer.heard(slot.seen.p, stamp);
                                remote.seen = slot.seen;
                                remote.fresh = true;
                            }
                        }
                        entities::Change::Died(at) => {
                            if let Some(mut remote) = self.puppets.remove(&at) {
                                unsafe { retire(hook, &mut remote, occupied) };
                            }
                        }
                    }
                }
            }
            None => {
                // No new packet this frame. Keep interpolating until timeout or departure.
                let stale = self.heard.map(|at| now.duration_since(at) > HEARD_EVERY).unwrap_or(false);
                let left = self.heard.is_some() && (!cfg.entities || !shared.is_client());
                if stale || left {
                    self.heard = None;
                    for change in self.tracker.clear() {
                        if let entities::Change::Died(at) = change
                            && let Some(mut remote) = self.puppets.remove(&at)
                        {
                            unsafe { retire(hook, &mut remote, occupied) };
                        }
                    }
                }
            }
        }
        // The two halves of this need different fields of `self`, and so does
        // the spawner: borrow them apart instead of through `self`.
        let stream = &mut self.stream;
        let puppets = &mut self.puppets;
        // One weapon given per pass: a give waits on the game for a few frames,
        // and a street of armed peds must not hold the fiber for seconds.
        let mut arming = 0u32;
        let mut budget = StreetSpawns::default();
        for remote in puppets.values_mut() {
            if !remote.entity.valid() {
                if now < remote.retry || budget.used {
                    continue;
                }
                let model = remote.seen.model();
                let loaded = unsafe { stream.ready(hook, model, now) };
                if !budget.permit(loaded, &mut remote.retry, now, Duration::from_secs(2)) {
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
                                // A copy of the host's ped is meant to be hurt
                                // and to fall where the host's does.
                                if remote.seen.hp > 0 {
                                    damageable(hook, entity);
                                    set_health(hook, entity, remote.seen.hp);
                                    remote.hp = remote.seen.hp;
                                }
                            }
                        }
                        remote.entity = entity;
                        remote.driver = None;
                        remote.stride = None;
                        remote.fresh = true;
                        remote.next_check = now;
                    }
                    Err(why) => spawn_note(hook, &format!("entity 0x{model:016X}: {why}")),
                }
                continue;
            }
            // A player taking the wheel overrides the ambient street copy.
            if Some(remote.entity) == occupied {
                continue;
            }
            let check = std::mem::take(&mut remote.fresh) || now >= remote.next_check;
            if !check && !remote.moving {
                continue;
            }
            if !unsafe { exists(hook, remote.entity) } {
                remote.entity = Entity::default();
                if let Some(driver) = remote.driver.take() {
                    unsafe { delete(hook, driver) };
                }
                continue;
            }
            unsafe { draw_street(hook, remote, cfg, now) };
            if !check {
                continue;
            }
            remote.next_check = now + Duration::from_millis(500);
            if remote.seen.k == entities::VEHICLE {
                unsafe { seat_driver(hook, stream, spawner, remote, cfg, now, &mut budget) };
            } else {
                // What the host's ped has left, and what it is carrying: the
                // health is what makes a body fall here too, the weapon is
                // what is pointed at the street.
                if remote.seen.hp > 0 && remote.seen.hp != remote.hp {
                    remote.hp = remote.seen.hp;
                    unsafe { set_health(hook, remote.entity, remote.hp) };
                }
                if remote.seen.w != remote.gun && arming < 1 && now >= remote.gun_at {
                    arming += 1;
                    remote.gun_at = now + Duration::from_secs(6);
                    if unsafe { arm_puppet(hook, spawner, remote.entity, remote.seen.w) } {
                        remote.gun = remote.seen.w;
                    }
                }
            }
        }
    }
}

/// The models the peers are drawn with: the configured one first, so a server
/// keeps the look it was given, then the game's protagonist (Jason or Lucia)
/// and an ambient ped, so a name the game never loads still leaves something on
/// screen.
/// The models a puppet may be made of, in the order they are tried: the
/// configured one, then two ambient pedestrians taken from Kerosene's own code
/// (so the build has them), then the protagonist, so a typo in `settings.ini`
/// still leaves the other players something to see.
fn model_names(configured: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for name in [
        configured,
        "player_story000_00",
        "g_m_m_guardia_00",
        "a_m_y_beach_01",
    ] {
        if model::key_of(name).is_ok() && !names.iter().any(|n: &String| n == name) {
            names.push(name.to_string());
        }
    }
    names
}

fn model_candidates(configured: &str) -> Vec<u64> {
    model_names(configured)
        .iter()
        .filter_map(|name| model::key_of(name).ok())
        .collect()
}

/// The ped model, asked for once a second until the game reports it streamed
/// in. A name the game never loads is dropped for the next candidate, so a
/// typo in `settings.ini` does not leave the lobby pedless.
/// How long one model gets to stream in before the next candidate is tried: a
/// story character's model is heavy, so this is generous.
const WAIT_FOR_MODEL: Duration = Duration::from_secs(20);

struct Models {
    keys: Vec<u64>,
    names: Vec<String>,
    at: usize,
    ready: bool,
    next_request: Instant,
    next_switch: Instant,
}

impl Models {
    fn new(keys: Vec<u64>, names: Vec<String>, now: Instant) -> Models {
        Models {
            keys,
            names,
            at: 0,
            ready: false,
            next_request: now,
            next_switch: now + WAIT_FOR_MODEL,
        }
    }

    fn key(&self) -> u64 {
        self.keys.get(self.at).copied().unwrap_or(0)
    }

    /// The name of the candidate at `at`, for the log.
    fn name(&self) -> &str {
        self.names.get(self.at).map(String::as_str).unwrap_or("?")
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
            return Some(format!("ped model {} (0x{key:016X}) ready", self.name()));
        }
        if now >= self.next_switch && self.at + 1 < self.keys.len() {
            let missed = self.name().to_string();
            self.at += 1;
            self.next_switch = now + WAIT_FOR_MODEL;
            self.next_request = now;
            return Some(format!(
                "model {missed} (0x{key:016X}) did not load; trying {} (0x{:016X})",
                self.name(),
                self.key()
            ));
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
        let refused_name = self.name().to_string();
        self.at += 1;
        self.ready = false;
        self.next_request = now;
        self.next_switch = now + WAIT_FOR_MODEL;
        Some(format!(
            "model {refused_name} (0x{refused:016X}) was refused; trying {} (0x{:016X})",
            self.name(),
            self.key()
        ))
    }
}

/// One line per distinct state of the copied world, not one a second: the log
/// says how much the host hands out and how much arrives.
static LAST_ENT: Mutex<String> = Mutex::new(String::new());

fn ent_line(hook: &Hook, note: &str) {
    if let Ok(mut last) = LAST_ENT.lock() {
        if *last == note {
            return;
        }
        *last = note.to_string();
    }
    log_line(hook, note);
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
    log_line(hook, &format!("legs: gait={} legs_test={}", cfg.gait, cfg.legs_test));
    if cfg.legs_test != 0
        && let Some((settings, _)) = config_files(module)
        && let Some(folder) = settings.parent()
    {
        let _ = LEGS_LOG.set(folder.join("legs-test.log"));
        let mut t = LocalTime::default();
        unsafe { GetLocalTime(&mut t) };
        legs_note(
            hook,
            &format!(
                "---- legs test, {}-{:02}-{:02}: Kerosene Multi {}, gait={} legs_test={}",
                t.year,
                t.month,
                t.day,
                crate::VERSION,
                cfg.gait,
                cfg.legs_test
            ),
        );
    }

    let shared = Arc::new(Shared::new());
    shared.update(|s| s.enabled = cfg.enabled);
    let _ = SHARED.set(Arc::clone(&shared));

    let log: net::Log = Arc::new(move |line: &str| {
        if let Some(hook) = HOOK.get() {
            log_line(hook, line);
        }
    });

    // The settings file is re-read while the game runs (the Addons page and a
    // hand edit both change it), and what the mod does is written back once a
    // second for anything outside the game to read.
    let live = Arc::new(match config_files(module) {
        Some((settings, status)) => Live::new(settings, status, cfg.clone()),
        // No folder to read or write: the settings stay the ones from startup.
        None => Live::new(PathBuf::new(), PathBuf::new(), cfg.clone()),
    });
    let _ = LIVE.set(Arc::clone(&live));
    shared.voice.configure(&cfg);
    let audio = shared.clone();
    let _ = std::thread::Builder::new().name("multi-voice".into()).stack_size(8 * 1024 * 1024)
        .spawn(move || crate::voice::run(audio));
    let presence = shared.clone();
    let switches = live.clone();
    let _ = std::thread::Builder::new().name("multi-discord".into()).spawn(move || {
        crate::discord::run(|| {
            let state = presence.status();
            (state.enabled && state.connected && switches.config().discord_rpc).then(|| crate::discord::Lobby {
                host: state.role == "host",
                public: !state.room.is_empty(),
                count: state.lobby_size(|| presence.peers().len()),
            })
        })
    });
    let published = Arc::clone(&live);
    let watched = Arc::clone(&shared);
    let _ = std::thread::Builder::new()
        .name("multi-live".into())
        .spawn(move || loop {
            if published.reload() {
                watched.voice.configure(&published.config());
            }
            published.publish(&watched.status(), watched.peers().len());
            std::thread::park_timeout(Duration::from_secs(1));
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
    const VK_F8: u32 = 0x77;
    if !crate::addon::widgets::native() && key == VK_F8 && was_down == 0 && up_now != 0 {
        toggle_status();
    }
}

/// How often a lobby's log says what the mod's own pass costs.
const LOAD_EVERY: Duration = Duration::from_secs(10);

/// What the mod's own pass costs the game: how many passes a second, how long
/// one takes and the longest of them.  A stutter that is the mod's shows here;
/// one that is the game's own (or the emulator's) does not.
struct Load {
    since: Instant,
    passes: u32,
    total: Duration,
    worst: Duration,
}

impl Load {
    fn new(now: Instant) -> Load {
        Load { since: now, passes: 0, total: Duration::ZERO, worst: Duration::ZERO }
    }

    /// Counts one pass that took `spent`; every [`LOAD_EVERY`] it returns the
    /// line for the log and starts over.
    fn add(&mut self, spent: Duration, now: Instant) -> Option<String> {
        self.passes += 1;
        self.total += spent;
        self.worst = self.worst.max(spent);
        let over = now.saturating_duration_since(self.since);
        if over < LOAD_EVERY {
            return None;
        }
        let line = format!(
            "load: {:.0} passes a second, {:.2} ms each, the longest {:.1} ms",
            self.passes as f32 / over.as_secs_f32(),
            self.total.as_secs_f32() * 1000.0 / self.passes as f32,
            self.worst.as_secs_f32() * 1000.0
        );
        *self = Load::new(now);
        Some(line)
    }
}

/// The script fiber: never returns, gives the frame back every pass.
unsafe extern "system" fn script_main() {
    let Some(hook) = HOOK.get() else { return };
    let Some(shared) = SHARED.get() else { return };
    let cfg = CONFIG.get().cloned().unwrap_or_default();
    let mut models = Models::new(
        model_candidates(&cfg.ped_model),
        model_names(&cfg.ped_model),
        Instant::now(),
    );
    let mut spawner = create::Spawner::new();
    log_line(
        hook,
        &format!("fallback ped: {} (0x{:016X})", cfg.ped_model, models.key()),
    );

    let mut puppets: HashMap<String, Puppet> = HashMap::new();
    let mut applied = Applied::new();
    let mut wardrobe = unsafe { wardrobe::Wardrobe::new(hook, Instant::now()) };
    let mut check_at = Instant::now();
    let mut neighbourhood = Neighbourhood::new();
    let mut made = Vec::new();
    let mut combat = Gunplay::new();
    let mut legs_test = LegsTest::new(Instant::now());
    let mut load = Load::new(Instant::now());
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
                &mut wardrobe,
                &mut neighbourhood,
                &mut made,
                &mut combat,
                &mut legs_test,
                dt,
                now,
            )
        };
        if now >= check_at {
            check_at = now + Duration::from_secs(1);
            let report = if shared.status().role == "host" {
                unsafe { solo_report(hook, shared, &puppets, &mut wardrobe) }
            } else {
                None
            };
            shared.update(|status| status.solo_check = report.map(|line| (now, line)));
        }
        // Said only in a lobby: alone there is nothing of ours to weigh.
        if let Some(line) = load.add(now.elapsed(), Instant::now())
            && shared.status().connected
        {
            log_line(hook, &line);
        }
        unsafe { (hook.script_wait)(0) };
    }
}

/// Read back the live bot after movement and seating. This is local to the
/// host. A missing model, unreadable outfit or unmatched car is not a pass.
unsafe fn solo_report(
    hook: &Hook,
    shared: &Shared,
    puppets: &HashMap<String, Puppet>,
    wardrobe: &mut wardrobe::Wardrobe,
) -> Option<String> {
    let peers = shared.peers();
    let mut bots = peers.iter().filter(|(_, p)| p.name == "sync-bot"
        && p.seen.elapsed() < Duration::from_secs(2));
    let (uid, peer) = bots.next()?;
    if bots.next().is_some() {
        return Some("ambiguous bot name".into());
    }
    let puppet = puppets.get(uid)?;
    let bot = puppet.entity;
    if !bot.valid() || !unsafe { exists(hook, bot) } {
        return Some("waiting for bot model or vehicle".into());
    }
    let actual = unsafe { cell(hook, id::GET_ENTITY_MODEL, &bot.cells()) };
    let expected = peer.look.map_or(0, |look| look.model);
    let clothes = match peer.look.and_then(|look| look.outfit) {
        None => "not requested".into(),
        Some(want) => match unsafe { wardrobe.read(hook, bot) } {
            Some((worn, _)) => {
                let (matched, total, extra) = want.coverage(&worn);
                format!("{matched}/{total} extra={extra}")
            }
            None => "unavailable".into(),
        },
    };
    let seated = unsafe { vehicle_in(hook, bot) };
    let seat = match peer.vehicle {
        Some(ride) if ride.passenger => {
            let player = unsafe { entity_of(hook, id::PLAYER_PED_ID, &[]) };
            let own = player.valid().then(|| unsafe { vehicle_in(hook, player) }).flatten();
            if own.is_some() && seated == own && puppet.borrowed == own && puppet.ride.is_none() {
                "same-car"
            } else {
                "passenger-mismatch"
            }
        }
        Some(_) => "driving",
        None if seated.is_none() => "on-foot",
        None => "still-in-car",
    };
    Some(format!(
        "model={actual:016X} expected={expected:016X} clothes={clothes} seat={seat} bot_replica={}",
        puppet.ride.is_some()
    ))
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
    wardrobe: &mut wardrobe::Wardrobe,
    neighbourhood: &mut Neighbourhood,
    made: &mut Vec<Entity>,
    combat: &mut Gunplay,
    legs_test: &mut LegsTest,
    dt: f32,
    now: Instant,
) {
    // The local player, which only we are authoritative on.
    let ped = unsafe { entity_of(hook, id::PLAYER_PED_ID, &[]) };
    let look = unsafe { wardrobe.capture(hook, shared.connected_since(), ped, now) };
    let mut gun = Gun::default();
    // The same player, when alive and on foot: who the legs test is laid for.
    let mut on_foot = None;
    let mut local_car = None;
    let mut occupied = None;
    if ped.valid() {
        let p = unsafe { coords(hook, ped) };
        let h = unsafe { heading(hook, ped) };
        let hp = unsafe { health(hook, ped) };
        let dead = unsafe { dead_or_dying(hook, ped) };
        occupied = unsafe { vehicle_in(hook, ped) };
        local_car = occupied.and_then(|car| {
            unsafe { ride_of(hook, car, puppets) }.map(|ride| (ride, car))
        });
        let vehicle = local_car.map(|(ride, _)| ride);
        gun = unsafe { gun_of(hook, ped) };
        if vehicle.is_none() && !dead {
            on_foot = Some((p, h));
        }
        shared.set_local(Some(Local {
            p,
            h,
            hp,
            alive: !dead && hp > 0,
            at: now,
            look,
            vehicle,
            gun,
        }));
        // What this game has: the host sends it, the clients copy it.
        shared.set_local_world(Some(unsafe { world_of(hook, ped) }));
    } else {
        shared.set_local(None);
        shared.set_local_world(None);
    }
    unsafe { follow(hook, shared, ped, applied, now) };
    // The local player's round, and the other players' rounds fired here.
    if ped.valid() {
        unsafe { combat.fire(hook, shared, ped, gun, now) };
    }
    // The puppets this mod drew are ours, not the world's to read back.
    made.clear();
    made.extend(puppets
        .values()
        .flat_map(|puppet| {
            [
                puppet.entity,
                puppet.ride.unwrap_or_default(),
                puppet.guide.as_ref().map(|guide| guide.ped).unwrap_or_default(),
            ]
        }));
    // The world's peds and vehicles: ours out when we are the host, the host's
    // in when we are a client.
    unsafe { neighbourhood.publish(hook, shared, ped, cfg, now, made) };
    unsafe { neighbourhood.follow(hook, spawner, shared, cfg, occupied, now) };
    unsafe { neighbourhood.sweep(hook, shared, ped, occupied, made, now) };

    if let Some(note) = unsafe { models.poll(hook, now) } {
        log_line(hook, &note);
    }
    let ready = models.ready();
    // The reading of the ground just under a ped is tried on the local player,
    // who stands on it, before it says anything of another (`legs::Gauge`).
    if cfg.in_air
        && !puppets.is_empty()
        && !neighbourhood.gauge.trusted()
        && now >= neighbourhood.gauge_at
        && let Some((p, _)) = on_foot
    {
        neighbourhood.gauge_at = now + GAUGE_EVERY;
        if unsafe { standing(hook, ped) }
            && let Some(line) = neighbourhood.gauge.sample(p[2], unsafe { ground_z(hook, p) })
        {
            // And what the same place reads asked from the sky, the way a
            // player in the open is looked at: for whoever reads the log.
            let sky = match unsafe { ground_from(hook, p, SKY) } {
                Some(top) => format!("the topmost surface is {:.2} m under you", p[2] - top),
                None => "nothing is found".to_string(),
            };
            log_line(hook, &format!("{line}; asked from the sky, {sky}"));
        }
    }

    let mut peers = shared.peers();
    // The local owner decides death. Retire the visual copy until
    // the owner reports a respawn, using the same cleanup as a departure.
    peers.retain(|(_, peer)| peer.alive);
    // How the doubles are given legs: what the settings say, or, in the legs
    // test, whichever way the test is on -- with a double of its own to watch.
    let mut mode = cfg.gait;
    let mut legs_at = None;
    if cfg.legs_test != 0 {
        legs_at = legs_step(hook, legs_test, legs::ways(cfg.legs_test), on_foot, ped, &mut peers, now);
        if let Some(step) = legs_at {
            mode = step.mode;
        }
    }
    // Until its probe is over, the legs test's copies are the probe's.
    let probing = cfg.legs_test != 0 && legs_test.line.is_some() && legs_test.tour_from.is_none();
    for (uid, peer) in &peers {
        // Resolve only a current driver's actual vehicle. If the driver packet
        // or model is late, wait instead of spawning a second car or walking
        // the passenger through the driver's position.
        let passenger = peer.vehicle.filter(|ride| ride.passenger);
        let target = passenger.and_then(|rider| {
            local_car.filter(|(ride, _)| ride.carries(rider)).map(|(_, car)| car)
                .or_else(|| peers.iter().find_map(|(driver, state)| {
                    let ride = state.vehicle?;
                    if !ride.carries(rider) {
                        return None;
                    }
                    let owner = puppets.get(driver)?;
                    (owner.ride_id == ride.id && owner.ride_model == ride.m).then_some(owner.ride)?
                }))
        });
        let puppet = puppets.entry(uid.clone()).or_insert(Puppet {
            requested_model: 0,
            valid_model: false,
            drawn_model: 0,
            outfit: None,
            dress_at: now,
            dress_tries: 0,
            dress_cursor: 0,
            entity: Entity::default(),
            p: peer.p,
            h: peer.h,
            retry: now,
            gun: 0,
            gun_at: now,
            glide: Glide::new(peer.p, peer.h, now),
            stride: None,
            pacer: Pacer::new(),
            heard: peer.seen,
            mode,
            note_at: now,
            ride: None,
            ride_model: 0,
            ride_id: 0,
            borrowed: None,
            passenger_seat: 0,
            to: peer.p,
            to_h: peer.h,
            seen_at: now,
            vel: [0.0; 3],
            last_p: peer.p,
            last_h: peer.h,
            checked: now,
            seat_at: now,
            guide: None,
            guide_retry: now,
            auto: legs::Auto::new(AUTO_RUNG.load(Ordering::Relaxed)),
            pushed: None,
            aloft: legs::Aloft::new(),
            aloft_at: now,
            aloft_said: now,
            aloft_lines: 0,
            aloft_unsaid: 0,
        });
        if passenger.is_some() && let Some(car) = puppet.ride.take() {
            unsafe { delete(hook, car) };
            puppet.ride_model = 0;
        }
        let waiting = passenger.is_some() && target.is_none();
        if puppet.borrowed != target || (waiting && puppet.entity.valid()) {
            // Recreate just the double on exit. Moving a seated ped can move
            // the entire borrowed car, including the local player.
            if puppet.borrowed.is_some() || waiting {
                unsafe {
                    drop_guide(hook, puppet.entity, puppet.guide.take());
                    delete(hook, puppet.entity);
                }
                puppet.entity = Entity::default();
                puppet.gun = 0;
                puppet.retry = now;
            }
            puppet.borrowed = target;
            puppet.seat_at = now;
            puppet.passenger_seat = 0;
        }
        if waiting {
            continue;
        }
        let far_copy = is_far_copy(uid);
        let requested = peer.look.map_or(0, |look| look.model);
        if puppet.requested_model != requested {
            puppet.requested_model = requested;
            puppet.valid_model = requested != 0
                && unsafe { cell(hook, id::IS_MODEL_A_PED, &[requested]) } & 0xff != 0;
        }
        let (key, streamed) = if far_copy {
            let key = model::key_of(LEGS_STREET_MODEL).unwrap_or(0);
            (key, unsafe { neighbourhood.stream.ready(hook, key, now) })
        } else if puppet.valid_model && unsafe { neighbourhood.stream.ready(hook, requested, now) } {
            (requested, true)
        } else {
            // Keep the existing double while the new model streams.
            (models.key(), ready)
        };
        let swap = puppet.entity.valid() && puppet.drawn_model != key && streamed
            && (!puppet.valid_model || key == requested);
        if swap {
            unsafe {
                drop_guide(hook, puppet.entity, puppet.guide.take());
                delete(hook, puppet.entity);
            }
            puppet.entity = Entity::default();
            puppet.retry = now;
            puppet.seat_at = now;
        }
        if !puppet.entity.valid() {
            unsafe { drop_guide(hook, puppet.entity, puppet.guide.take()) };
            if streamed && now >= puppet.retry {
                puppet.retry = now + Duration::from_secs(3);
                match spawner.ped(hook, key, peer.p, peer.h) {
                    Ok(entity) => {
                        unsafe {
                            let target = pvp_copy(uid, ped, entity);
                            show_copy(hook, entity, !target);
                            give_body(hook, entity);
                            give_gait(hook, entity);
                            if target {
                                enable_pvp(hook, ped, entity, true);
                            }
                        }
                        puppet.entity = entity;
                        puppet.drawn_model = key;
                        puppet.gun = 0;
                        puppet.gun_at = now;
                        puppet.outfit = None;
                        puppet.dress_at = now + Duration::from_millis(400);
                        puppet.dress_tries = 0;
                        puppet.p = peer.p;
                        puppet.h = peer.h;
                        puppet.glide = Glide::new(peer.p, peer.h, now);
                        puppet.stride = None;
                        let line = format!(
                            "remote ped for {} (0x{:016X}) at {:.1},{:.1},{:.1}",
                            peer.name, key, peer.p[0], peer.p[1], peer.p[2]
                        );
                        if uid.starts_with("legs-test-") {
                            legs_note(hook, &line);
                        } else {
                            log_line(hook, &line);
                        }
                    }
                    Err(why) => {
                        if uid.starts_with("legs-test-") {
                            legs_note(hook, &format!("no ped for {}: {why}", peer.name));
                        }
                        spawn_note(hook, &format!("ped for {}: {why}", peer.name));
                        // The far copy's model is not the one other players
                        // are drawn with: its refusal says nothing about that.
                        if key == requested && key != models.key() {
                            puppet.valid_model = false;
                        } else if !far_copy
                            && let Some(note) = models.refused(now)
                        {
                            log_line(hook, &note);
                        }
                    }
                }
            }
            // Seat a newly spawned occupant before the next physics step.
            if (target.is_none() && puppet.ride.is_none()) || !puppet.entity.valid() {
                continue;
            }
            puppet.seat_at = now;
        }
        // One packet is one thing to copy: between two of them the puppet walks,
        // or the car drives, on its own, so nothing is touched.
        let fresh = puppet.last_p != peer.p || puppet.last_h != peer.h;
        if fresh {
            puppet.last_p = peer.p;
            puppet.last_h = peer.h;
            // A new position starts a new segment: the one being walked is over
            // here, and the frame sits at the head of the next.
            puppet.glide.packet(peer.p, peer.h, now);
        }
        // Moving every frame must not postpone the periodic protection check.
        let periodic = now >= puppet.checked;
        if fresh || periodic {
            if !unsafe { exists(hook, puppet.entity) } {
                if let Some(car) = puppet.ride.take() {
                    unsafe { delete(hook, car) };
                }
                unsafe { drop_guide(hook, Entity::default(), puppet.guide.take()) };
                puppet.entity = Entity::default();
                continue;
            }
        }
        if periodic {
            puppet.checked = now + Duration::from_secs(1);
            if pvp_copy(uid, ped, puppet.entity) {
                // A local impact can kill a visual copy before its owner's
                // state arrives. Keep the vehicle, replace just that ped.
                if unsafe { dead_or_dying(hook, puppet.entity) } {
                    unsafe {
                        drop_guide(hook, puppet.entity, puppet.guide.take());
                        delete(hook, puppet.entity);
                    }
                    puppet.entity = Entity::default();
                    puppet.retry = now;
                    puppet.seat_at = now;
                    continue;
                }
                unsafe {
                    enable_pvp(hook, ped, puppet.entity, false);
                    if peer.hp > 0 && health(hook, puppet.entity) != peer.hp {
                        set_health(hook, puppet.entity, peer.hp.clamp(1, 1000));
                    }
                }
            }
        }
        if probing && uid.starts_with("legs-test-") {
            // The probe gives the copies their orders, and nothing else moves
            // them until it is over.
            continue;
        }
        if requested != 0 && puppet.drawn_model == requested
            && let Some(outfit) = peer.look.and_then(|look| look.outfit)
        {
            if puppet.outfit != Some(outfit) {
                puppet.outfit = Some(outfit);
                puppet.dress_cursor = 0;
                puppet.dress_tries = 0;
                puppet.dress_at = now + Duration::from_millis(350);
            }
            if now >= puppet.dress_at {
                let done = unsafe {
                    wardrobe.dress(hook, puppet.entity, outfit, &mut puppet.dress_cursor)
                };
                puppet.dress_tries = puppet.dress_tries.saturating_add(1);
                puppet.dress_at = now + if done || puppet.dress_tries >= 12 {
                    Duration::from_secs(5)
                } else {
                    Duration::from_millis(300)
                };
            }
        }
        // The gun this player is carrying, in the puppet's hands: what is
        // pointed at you across the street is what their game says is there.
        if peer.gun.w != puppet.gun && now >= puppet.gun_at {
            puppet.gun_at = now + Duration::from_secs(4);
            if unsafe { arm_puppet(hook, spawner, puppet.entity, peer.gun.w) } {
                puppet.gun = peer.gun.w;
                log_line(
                    hook,
                    &format!("{} carries 0x{:08X}", peer.name, peer.gun.w),
                );
            }
        }
        if let Some(car) = target {
            puppet.stride = None;
            unsafe { drop_guide(hook, puppet.entity, puppet.guide.take()) };
            if now >= puppet.seat_at {
                puppet.seat_at = now + Duration::from_millis(500);
                if unsafe { exists(hook, car) && vehicle_in(hook, puppet.entity) != Some(car) } {
                    // Try the front passenger seat first, then the back if occupied.
                    unsafe { sit_in(hook, puppet.entity, car, puppet.passenger_seat) };
                    puppet.passenger_seat = (puppet.passenger_seat + 1) % 3;
                }
            }
            continue;
        }
        if let Some(ride) = peer.vehicle {
            // This player is in a car: the car is what moves and the puppet
            // rides in it, so the other side sees a car drive up rather than
            // a pedestrian running after one.
            if ride.m != 0 && puppet.ride_model != ride.m {
                log_line(
                    hook,
                    &format!("{} is in a car 0x{:016X}", peer.name, ride.m),
                );
            }
            let along = unsafe {
                ride_along(hook, &mut neighbourhood.stream, spawner, puppet, ride, dt, now)
            };
            if along {
                // Seated: whatever walk it was on ended at the door, and the
                // guide it followed is no use in a car.
                puppet.stride = None;
                unsafe { drop_guide(hook, puppet.entity, puppet.guide.take()) };
                continue;
            }
            // The car's model never streamed (a peer's game may name one this
            // build does not have): fall through and draw them on foot.
            if let Some(car) = puppet.ride.take() {
                unsafe { delete(hook, car) };
            }
            puppet.ride_model = 0;
            puppet.glide = Glide::new(peer.p, peer.h, now);
        }
        if let Some(car) = puppet.ride.take() {
            // Out of the car: it is not ours any more, and the ped is back on
            // its own feet wherever the packet says.
            unsafe { delete(hook, car) };
            puppet.ride_model = 0;
            puppet.glide = Glide::new(peer.p, peer.h, now);
        }
        // Between two packets the puppet walks the segment they describe, one
        // frame at a time: no placement is left to a whole packet's worth of
        // ground, so a peer who walks is drawn walking instead of jumping five
        // metres every time a packet lands.  Tasking the ped was tried and is
        // what read as a teleport: the engine's task starts after the packet's
        // position is already stale, and a task that never finishes is only
        // corrected by a placement -- which is a jump.
        let (goal, goal_h) = puppet.glide.sample(now);
        // One placement per frame, on the segment the last two packets
        // describe: that is what reads as a walk instead of a jump, and it
        // stays.  What it lacked is legs.  The two earlier attempts at a walk
        // task each failed for a reason of their own, and neither was the
        // task: the first aimed it 25 m ahead and then placed the ped every
        // frame with the placement's "keep tasks" flag at 0, which threw the
        // task away again in the same frame; the second left the ped alone but
        // aimed the task one metre ahead four times a second, a walk too short
        // to start, and read its status under a name the engine does not file
        // it by (see `SCRIPT_TASK_WALK_NAME`), so `7` said nothing.  Here the
        // task is the long one, given once and re-aimed only when the peer
        // turns or changes pace, and the placement keeps it (`carry_walking`):
        // the task plays the gait, the placement keeps the spot.
        if peer.seen != puppet.heard {
            // A packet landed, whether or not it moved the peer.  The glide is
            // only shown the ones that did, so it never learns of a stop: its
            // last segment stays a walking one.  The pacer is shown them all.
            puppet.heard = peer.seen;
            puppet.pacer.heard(peer.p, peer.seen);
        }
        let going = puppet.pacer.pace(now);
        let velocity = puppet.glide.velocity();
        // The automatic way (`gait=11`, in the settings or the legs test's
        // tour) puts each double on the way it has found for it.
        let asked = mode;
        let mode = if asked == legs::AUTO { puppet.auto.mode() } else { asked };
        // Set when the ped must be put on its spot whether or not that spot
        // has moved: its legs may have carried it off.
        let mut settle = false;
        if puppet.mode != mode {
            // Another way of giving a double legs (the legs test moves on):
            // what the last one left on the ped goes first, its guide too.
            unsafe {
                clear_tasks(hook, puppet.entity);
                if matches!(puppet.mode, 2 | 3 | 13 | 16) {
                    force_motion(hook, puppet.entity, id::MOTION_IDLE);
                }
                drop_guide(hook, puppet.entity, puppet.guide.take());
            }
            puppet.stride = None;
            puppet.mode = mode;
            settle = true;
        }
        let moved =
            apart(puppet.p, goal) > 0.001 || shortest_angle(goal_h - puppet.h).abs() > 0.001;
        // A spot that has stopped moving is a peer standing (or a late
        // packet): no push along a way nobody is going any more.
        let push = if moved { velocity } else { [0.0; 3] };
        // A peer off the ground (flying in Kerosene's noclip, on a ladder,
        // swimming, or where this game has no floor) cannot be walked after:
        // its double is placed where its packets say on every frame, moved or
        // not, as a double with no legs is (and so that one hanging in the air
        // does not drop), and is back on its legs when the peer lands.  A
        // peer that falls is left alone: its double falls after it.
        let flying = cfg.in_air && {
            let (up, landed) = unsafe {
                aloft_frame(hook, puppet, &peer.name, peer.p, mode, going, neighbourhood.gauge.trusted(), now)
            };
            settle |= landed;
            up
        };
        if flying {
            unsafe {
                carry(hook, puppet.entity, goal, push);
                set_heading(hook, puppet.entity, goal_h);
            }
            puppet.p = goal;
            puppet.h = goal_h;
        } else if legs::guided(mode) {
            unsafe {
                guided_frame(
                    hook,
                    spawner,
                    &mut neighbourhood.stream,
                    puppet,
                    &peer.name,
                    Order { mode, going, goal, goal_h, velocity, push, moved, settle },
                    cfg.legs_test != 0,
                    now,
                )
            };
        } else {
            match going.filter(|_| mode != 0) {
                Some(pace) => {
                    let way = velocity[1].atan2(velocity[0]);
                    let due = stride_due(puppet.stride.as_ref(), pace, way, goal, now);
                    if due && let Some(ahead) = puppet.glide.carrot(STRIDE_AHEAD) {
                        unsafe {
                            if puppet.stride.is_none() {
                                keep_task(hook, puppet.entity);
                            }
                            if !matches!(mode, 3 | 13) {
                                let cells = walk_cells(mode);
                                task_stride(hook, puppet.entity, ahead, pace.blend(), cells);
                                if cfg.legs_test != 0 {
                                    // Whether the engine took it at all, in the
                                    // very frame it was given.
                                    let status = walk_status(hook, puppet.entity);
                                    legs_note(
                                        hook,
                                        &format!(
                                            "order to {} gait={mode} {pace:?} (time {}, last cell {:.1}): status {status} at once",
                                            peer.name, cells.time, cells.last
                                        ),
                                    );
                                }
                            }
                            if matches!(mode, 2 | 3 | 13) {
                                force_motion(hook, puppet.entity, motion_of(pace));
                            }
                        }
                        puppet.stride = Some(Stride { pace, way, at: now, to: ahead });
                    }
                }
                None => {
                    if puppet.stride.take().is_some() {
                        unsafe {
                            clear_tasks(hook, puppet.entity);
                            if matches!(mode, 2 | 3 | 13) {
                                force_motion(hook, puppet.entity, id::MOTION_IDLE);
                            }
                        }
                        settle = true;
                    }
                }
            }
            if puppet.stride.is_some() && mode == 13 {
                // Forced into its gait every frame and pushed onto its spot,
                // never put on it while it moves (that stops the legs): turned
                // only when it faces well away from its way.
                let here = unsafe { coords(hook, puppet.entity) };
                puppet.pushed = None;
                unsafe {
                    if let Some(stride) = &puppet.stride {
                        force_motion(hook, puppet.entity, motion_of(stride.pace));
                    }
                    if settle || apart(here, goal) > legs::PUSH_FAR {
                        carry_walking(hook, puppet.entity, goal, push);
                        set_heading(hook, puppet.entity, goal_h);
                    } else {
                        if shortest_angle(goal_h - heading(hook, puppet.entity)).abs() > HEADING_SLACK {
                            set_heading(hook, puppet.entity, goal_h);
                        }
                        puppet.pushed = push_double(hook, puppet.entity, goal, false, Some(push), legs::PUSH_MAX_FED);
                    }
                }
                puppet.p = goal;
                puppet.h = goal_h;
            } else if puppet.stride.is_some() && mode == 4 {
                // On its own legs, and left to them: the engine moves the ped, and
                // it is put back only when it has strayed.
                let here = unsafe { coords(hook, puppet.entity) };
                if apart(here, goal) > LOOSE_GAP {
                    unsafe {
                        carry_walking(hook, puppet.entity, goal, push);
                        set_heading(hook, puppet.entity, goal_h);
                    }
                }
                puppet.p = goal;
                puppet.h = goal_h;
            } else if puppet.stride.is_some() {
                // Walking on its task and held on the segment, every frame, moved
                // or not: a double whose peer has just stopped steps on the spot
                // for a moment instead of walking off towards the far point.
                puppet.p = goal;
                puppet.h = goal_h;
                unsafe {
                    if mode == 5 {
                        place_walking(hook, puppet.entity, goal);
                    } else {
                        carry_walking(hook, puppet.entity, goal, push);
                    }
                    set_heading(hook, puppet.entity, goal_h);
                    if mode == 3 {
                        // With no task to keep the state up, it is asked for on
                        // every frame (without a reset, so the clip runs on).
                        if let Some(stride) = &puppet.stride {
                            force_motion(hook, puppet.entity, motion_of(stride.pace));
                        }
                    }
                }
            } else if settle || moved {
                puppet.p = goal;
                puppet.h = goal_h;
                unsafe {
                    carry(hook, puppet.entity, goal, push);
                    set_heading(hook, puppet.entity, goal_h);
                }
            }
        }
        if asked == legs::AUTO {
            // Judged only where the player can see it walk.
            let near = unsafe { coords(hook, ped) }
                .iter()
                .zip(unsafe { coords(hook, puppet.entity) })
                .map(|(a, b)| (a - b) * (a - b))
                .sum::<f32>()
                < legs::JUDGE_REACH * legs::JUDGE_REACH;
            // A double far from the player is not animated at all.  (In a
            // lobby a way that walks was given up for a peer who was only
            // ever moving a long way off.)
            // Nor is one that is placed for a peer off the ground.
            if near && !flying {
                unsafe { auto_frame(hook, puppet, &peer.name, mode, going, cfg.legs_test != 0, now) };
            } else {
                puppet.auto.pause(now);
            }
        }
        unsafe { gait_note(hook, puppet, &peer.name, asked, mode, going, goal, cfg, now) };
    }
    if cfg.legs_test != 0 {
        unsafe { probe_frame(hook, legs_test, puppets, (ped, on_foot), legs::trials(cfg.legs_test), now) };
        let drawn = [legs_test.uid(), legs_test.uid_far()]
            .iter()
            .any(|uid| puppets.get(uid).is_some_and(|puppet| puppet.entity.valid()));
        let banner = Banner {
            step: legs_at,
            trial: legs_test.probe.showing(now),
            trials: legs_test.probe.trials,
            laid: legs_test.line.is_some(),
            drawn,
            refused: legs_test.refused.as_deref(),
        };
        unsafe { legs_banner(hook, &banner) };
    }

    puppets.retain(|uid, puppet| {
        if peers.iter().any(|(peer_uid, _)| peer_uid == uid) {
            return true;
        }
        unsafe {
            drop_guide(hook, puppet.entity, puppet.guide.take());
            delete(hook, puppet.entity);
            if let Some(car) = puppet.ride {
                delete(hook, car);
            }
        }
        false
    });

    unsafe { replay_shots(hook, shared, puppets, ped) };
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
/// The overlay's palette.  ViceHook takes colours as `0xRRGGBBAA` -- red in
/// the top byte, alpha in the bottom -- so every box this mod draws is one of
/// these, and none of them is written the other way round.
pub(crate) mod ink {
    pub const GLASS: u32 = 0x080B12CC;
    /// Hairlines, and the row under the cursor.
    pub const LINE: u32 = 0xFFFFFF18;
    /// The house blue, for names, headings and the selected row's bar.
    pub const ACCENT: u32 = 0x4C9DFFFF;
    pub const TEXT: u32 = 0xE9EEF7FF;
    pub const DIM: u32 = 0x98A2B4FF;
    pub const MUTED: u32 = 0x5E6980FF;
    pub const OK: u32 = 0x54D68AFF;
    pub const WARN: u32 = 0xFFB65CFF;
    pub const BAD: u32 = 0xFF6E6EFF;
}

pub(crate) fn changed_note(note: &str) -> Option<String> {
    let mut last = LAST_NOTE.lock().ok()?;
    if *last == note {
        return None;
    }
    note.clone_into(&mut last);
    (!note.is_empty()).then(|| note.to_owned())
}

pub(crate) fn capacity() -> u32 {
    CONFIG.get().map_or(8, |cfg| cfg.max_players)
}

pub(crate) fn toggle_status() {
    HUD.fetch_xor(true, Ordering::Relaxed);
}

unsafe fn hud(hook: &Hook, shared: &Shared) {
    if crate::addon::widgets::native() {
        return;
    }
    let status = shared.status();
    if status.connected {
        if let Some(line) = shared.voice.indicator() {
            unsafe {
                rect(hook, 0.018, 0.678, 0.31, 0.032, ink::GLASS);
                text(hook, &line, 0.027, 0.685, 0.016, ink::OK, 0);
            }
        }
        let draft = shared.chat.draft();
        if let Some(line) = &draft {
            let tail: String = line.chars().skip(line.chars().count().saturating_sub(42)).collect();
            unsafe {
                rect(hook, 0.018, 0.718, 0.43, 0.056, ink::GLASS);
                text(hook, &format!("> {tail}_"), 0.027, 0.725, 0.016, ink::TEXT, 0);
                text(hook, &format!("ENTER  send     ESC  cancel     {}/120", line.chars().count()),
                    0.027, 0.748, 0.014, ink::ACCENT, 0);
            }
        }
        let expanded = draft.is_some() || crate::addon::input::expanded()
            .unwrap_or_else(|| unsafe { GetAsyncKeyState(0x75) } as u16 & 0x8000 != 0);
        let lines = shared.chat.lines(expanded);
        if !lines.is_empty() {
            let height = lines.len() as f32 * 0.024 + 0.016;
            unsafe {
                rect(hook, 0.018, 0.67 - height, 0.43, height, ink::GLASS);
                rect(hook, 0.018, 0.67 - height, 0.002, height, ink::ACCENT);
                for (i, line) in lines.iter().enumerate() {
                    text(hook, line, 0.027, 0.678 - height + i as f32 * 0.024, 0.016, ink::TEXT, 0);
                }
            }
        }
    }
    if !crate::addon::ui_notes()
        && let Some(notify) = hook.notify
        && let Some(note) = changed_note(&status.note)
        && let Ok(text) = CString::new(note.replace('\0', ""))
    {
        unsafe { notify(text.as_ptr().cast()) };
    }
    if !HUD.load(Ordering::Relaxed) {
        return;
    }
    let peers = shared.remote_labels(&status);
    let max = CONFIG.get().map(|c| c.max_players).unwrap_or(0);
    let players = status.lobby_size(|| peers.len());

    // The status is one pill at the top centre: a bar of the state's colour,
    // the mod's name, then what the lobby is -- and, on the right and dimmed,
    // the node it is on.  The pill is the same size every frame, so a digit
    // changing never moves it and the line inside it never jumps.
    let (edge, detail, tint) = status_parts(&status, players, max);
    let left = (1.0 - STATUS_WIDTH) * 0.5;
    let top = 0.010;
    unsafe {
        rect(hook, left, top, STATUS_WIDTH, STATUS_HEIGHT, ink::GLASS);
        rect(hook, left, top, 0.0032, STATUS_HEIGHT, edge);
        rect(hook, left, top + STATUS_HEIGHT - 0.0012, STATUS_WIDTH, 0.0012, ink::LINE);
        let y = top + (STATUS_HEIGHT - STATUS_SIZE) * 0.5;
        text(hook, "MULTI", left + 0.016, y, STATUS_SIZE, ink::ACCENT, 0);
        text(hook, &detail, left + 0.080, y, STATUS_SIZE, tint, 0);
        if status.connected && !status.node.is_empty() {
            text(
                hook,
                &short_node(&status.node),
                left + STATUS_WIDTH - 0.014,
                y,
                STATUS_SIZE - 0.002,
                ink::MUTED,
                2,
            );
        }
    }

    if !list_held() {
        return;
    }

    // Held down: who is in the lobby, right under the pill, and gone the moment
    // the key is let go.  The same width as the pill, so the two read as one
    // block and neither moves under the other.
    let mut names: Vec<(&str, bool)> = Vec::with_capacity(players);
    names.push(("you", true));
    names.extend(peers.iter().map(|(_, name)| (name.as_str(), false)));
    let top = top + STATUS_HEIGHT + 0.006;
    let height = LIST_HEAD + names.len() as f32 * LIST_LINE + 0.006;
    unsafe {
        rect(hook, left, top, LIST_WIDTH, height, ink::GLASS);
        rect(hook, left, top, LIST_WIDTH, 0.0014, ink::ACCENT);
        text(
            hook,
            if status.connected { "IN LOBBY" } else { "NO LOBBY" },
            left + 0.016,
            top + 0.005,
            LIST_SIZE,
            ink::MUTED,
            0,
        );
        if status.connected {
            let count = if max == 0 {
                players.to_string()
            } else {
                format!("{players}/{max}")
            };
            text(
                hook,
                &count,
                left + LIST_WIDTH - 0.014,
                top + 0.005,
                LIST_SIZE,
                ink::MUTED,
                2,
            );
        }
        for (i, (name, you)) in names.iter().enumerate() {
            let y = top + LIST_HEAD + i as f32 * LIST_LINE;
            rect(
                hook,
                left + 0.016,
                y + 0.006,
                0.006,
                0.006,
                if *you { ink::ACCENT } else { ink::OK },
            );
            text(
                hook,
                name,
                left + 0.030,
                y + 0.001,
                LIST_SIZE,
                if *you { ink::TEXT } else { ink::DIM },
                0,
            );
            if *you && !status.role.is_empty() {
                text(
                    hook,
                    &status.role,
                    left + LIST_WIDTH - 0.014,
                    y + 0.001,
                    LIST_SIZE - 0.002,
                    ink::MUTED,
                    2,
                );
            }
        }
    }
}

/// The status pill's font size, the fixed box around it, and the player list
/// under it.
const STATUS_SIZE: f32 = 0.0165;
const STATUS_HEIGHT: f32 = 0.038;
const STATUS_WIDTH: f32 = 0.52;
const LIST_SIZE: f32 = 0.016;
const LIST_LINE: f32 = 0.024;
const LIST_HEAD: f32 = 0.026;
const LIST_WIDTH: f32 = 0.52;

/// Names the service accepts: 2 to 20 of `A-Z a-z 0-9 _ . -`.
pub(crate) fn valid_name(name: &str) -> bool {
    let len = name.chars().count();
    (2..=20).contains(&len)
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// The status line on or off, and remembered in the settings file.
pub(crate) fn set_ui(shared: &Shared, shown: bool) {
    HUD.store(shown, Ordering::Relaxed);
    if let Some(live) = LIVE.get() {
        let mut cfg = live.config();
        cfg.hud = shown;
        live.save(&cfg);
    }
    shared.update(|s| {
        s.note = if shown { "Multi: UI shown" } else { "Multi: status hidden" }.into()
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

/// What the status pill says, and in which colour: the bar's colour, the line
/// itself, and its tint.
pub(crate) fn status_parts(status: &Status, players: usize, max: u32) -> (u32, String, u32) {
    if !status.enabled {
        return (ink::MUTED, "off    Addons > Kerosene Multi".into(), ink::DIM);
    }
    if !status.connected {
        return if status.error.is_empty() {
            (ink::WARN, "connecting...".into(), ink::WARN)
        } else {
            (ink::BAD, clip(&status.error, 40), ink::BAD)
        };
    }
    if let Some(warning) = status.node_warning() {
        return (ink::WARN, warning, ink::WARN);
    }
    let mut parts: Vec<String> = Vec::new();
    if !status.code.is_empty() {
        parts.push(status.code.clone());
    } else if !status.room.is_empty() {
        let title = status.controls.as_ref().map(|c| &c.title).filter(|t| !t.is_empty());
        parts.push(title.map_or_else(|| short_id(&status.room), |t| clip(t, 12)));
    } else if status.controls.is_some() {
        parts.push("private".into());
    }
    parts.push(if max == 0 {
        players.to_string()
    } else {
        format!("{players}/{max}")
    });
    if !status.role.is_empty() {
        parts.push(status.role.clone());
    }
    let edge = if status.role == "host" { ink::ACCENT } else { ink::OK };
    (edge, parts.join("   /   "), ink::TEXT)
}

/// A public lobby's id without its prefix, cut to what fits.
fn short_id(room: &str) -> String {
    room.split_once("::").map_or(room, |(_, id)| id).chars().take(8).collect()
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

/// A filled box; skipped when it would be invisible.  `rgba` is ViceHook's
/// `0xRRGGBBAA`, and a zero alpha is what the overlay itself skips.
unsafe fn rect(hook: &Hook, x: f32, y: f32, w: f32, h: f32, rgba: u32) {
    if rgba & 0xFF == 0 || w <= 0.0 || h <= 0.0 {
        return;
    }
    if let Some(rect) = hook.draw_rect {
        unsafe { rect(x, y, w, h, rgba) };
    }
}

/// A line of text, in `rgba`, aligned by the overlay's own `align` (`0` left,
/// `1` centre, `2` right) so a right-aligned value lands where it is put
/// rather than where an estimate of its width says.
unsafe fn text(hook: &Hook, line: &str, x: f32, y: f32, size: f32, rgba: u32, align: i32) {
    if rgba & 0xFF == 0 || line.is_empty() || size <= 0.0 {
        return;
    }
    if let Ok(text) = CString::new(line.replace('\0', "")) {
        unsafe { (hook.draw_text)(text.as_ptr() as *const u8, x, y, size, rgba, align) };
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
    #[test]
    fn street_bursts_are_spread_across_passes_without_delaying_ready_models() {
        let start = Instant::now();
        let delay = Duration::from_secs(2);
        let mut retries = [start; 25];
        for frame in 0..24 {
            let now = start + Duration::from_millis(frame * 16);
            let mut budget = StreetSpawns::default();
            let mut granted = Vec::new();
            for (i, retry) in retries.iter_mut().enumerate() {
                if now >= *retry && budget.permit(i != 0, retry, now, delay) {
                    granted.push(i);
                }
            }
            assert_eq!(granted, [frame as usize + 1]);
        }
        assert_eq!(retries[0], start + delay);
    }

    #[test]
    fn notifications_only_repeat_after_a_change() {
        super::changed_note("");
        assert_eq!(super::changed_note("Ready").as_deref(), Some("Ready"));
        assert_eq!(super::changed_note("Ready"), None);
        assert_eq!(super::changed_note(""), None);
        assert_eq!(super::changed_note("Ready").as_deref(), Some("Ready"));
        super::changed_note("");
    }

    use super::*;

    #[test]
    fn street_and_player_strides_survive_jitter_but_turn_and_change_pace() {
        let start = Instant::now();
        let stride = Stride { pace: Pace::Walk, way: 0.0, at: start, to: [60., 0., 0.] };
        let due = |pace, way, delay| stride_due(Some(&stride), pace, way, [0.; 3], start + delay);
        assert!(!due(Pace::Walk, 0.01, STRIDE_PAUSE));
        assert!(!due(Pace::Walk, 3.0, Duration::from_millis(50)));
        assert!(due(Pace::Walk, 3.0, STRIDE_PAUSE));
        assert!(due(Pace::Run, 0.0, STRIDE_PAUSE));
    }

    #[test]
    fn cleanup_follows_the_client_even_far_from_the_host() {
        let player = [2000.0, -3000.0, 0.0];
        let nearby = [2090.0, -3000.0, 0.0];
        for kind in 1..=6 {
            assert!(ambient_candidate(kind, nearby, player));
        }
        for kind in [0, 7, 8, 99] {
            assert!(!ambient_candidate(kind, nearby, player));
        }
        assert!(!ambient_candidate(4, [f32::NAN; 3], player));
        assert!(!ambient_candidate(6, [0.0; 3], player));
    }

    #[test]
    fn the_load_is_said_every_ten_seconds_and_starts_over() {
        let start = Instant::now();
        let mut load = Load::new(start);
        let mut said = Vec::new();
        // Thirty passes a second for twenty seconds: 2 ms each, one of 40 ms.
        for i in 1..=600u32 {
            let spent = Duration::from_millis(if i == 100 { 40 } else { 2 });
            if let Some(line) = load.add(spent, start + Duration::from_millis(u64::from(i) * 1000 / 30)) {
                said.push(line);
            }
        }
        assert_eq!(said.len(), 2, "{said:?}");
        assert_eq!(said[0], "load: 30 passes a second, 2.13 ms each, the longest 40.0 ms");
        assert_eq!(said[1], "load: 30 passes a second, 2.00 ms each, the longest 2.0 ms");
    }

    #[test]
    fn a_vector_packs_into_two_cells_and_back() {
        for p in [[0.0, 0.0, 0.0], [1.5, -2.25, 3.75], [-90.5, 12.0, 0.125]] {
            assert_eq!(unpack(pack(p)), p);
        }
    }

    #[test]
    fn a_weapon_group_is_the_games_own_hash() {
        // The game's hash for WEAPON_PISTOL, as GTA V's own tables give it.
        assert_eq!(joaat("WEAPON_PISTOL"), 0x1B06_D571);
        assert_eq!(joaat("weapon_pistol"), 0x1B06_D571); // names are hashed lower-case
        assert_ne!(joaat("GROUP_PISTOL"), joaat("GROUP_RIFLE"));
    }

    #[test]
    fn an_orders_status_is_asked_for_under_the_names_it_is_filed_by() {
        for (name, script, plain) in [
            ("GO_STRAIGHT_TO_COORD", id::SCRIPT_TASK_WALK_NAME, id::TASK_WALK_NAME),
            ("GO_TO_COORD_ANY_MEANS", id::SCRIPT_TASK_ANY_MEANS_NAME, id::TASK_ANY_MEANS_NAME),
            ("WANDER_STANDARD", id::SCRIPT_TASK_WANDER_NAME, id::TASK_WANDER_NAME),
            ("FOLLOW_TO_OFFSET_OF_ENTITY", id::SCRIPT_TASK_FOLLOW_NAME, id::TASK_FOLLOW_NAME),
        ] {
            assert_eq!(u64::from(joaat(&format!("SCRIPT_TASK_{name}"))), script, "{name}");
            assert_eq!(u64::from(joaat(&format!("TASK_{name}"))), plain, "{name}");
        }
        // Each order the probe gives reads its status under its own names.
        for trial in legs::ALL_TRIALS {
            let (script, plain) = trial_names(trial);
            assert_ne!(script, plain);
        }
        assert_eq!(trial_names(legs::Trial::FollowPlayer), (id::SCRIPT_TASK_FOLLOW_NAME, id::TASK_FOLLOW_NAME));
        assert_eq!(trial_names(legs::Trial::Street), (id::SCRIPT_TASK_WALK_NAME, id::TASK_WALK_NAME));
        assert_eq!(status_names(9), (id::SCRIPT_TASK_FOLLOW_NAME, id::TASK_FOLLOW_NAME));
        assert_eq!(status_names(1), (id::SCRIPT_TASK_WALK_NAME, id::TASK_WALK_NAME));
    }

    #[test]
    fn pvp_only_targets_valid_network_doubles() {
        let me = Entity { a: 1, b: 2 };
        let copy = Entity { a: 3, b: 4 };
        assert!(pvp_copy("world-bot", me, copy));
        assert!(!pvp_copy("legs-test-near", me, copy));
        assert!(!pvp_copy("peer", me, me));
        assert!(!pvp_copy("peer", Entity::default(), copy));
        assert!(!pvp_copy("peer", me, Entity::default()));
    }

    #[test]
    fn crosshair_tracks_pitch_and_yaw_independently_of_the_body() {
        let dir = camera_direction([0.5, 0.0, std::f32::consts::FRAC_PI_2]);
        assert!(dir[0] < -0.87 && dir[1].abs() < 0.001 && dir[2] > 0.47);
        assert!(camera_direction([0., 0., 90.])[0] < -0.99);
    }

    #[test]
    fn replay_crosses_the_surface_and_rejects_bad_rays() {
        let shot = Shot::new(1, [0., 0., 1.], [0., 10., 1.], 18);
        assert_eq!(replay_end(shot, [0.; 3]), Some([0., 10.65, 1.]));
        assert!(replay_end(shot, [100.; 3]).is_none());
        for p in [shot.o, [f32::NAN; 3], [500.; 3]] {
            assert!(replay_end(Shot { p, ..shot }, [0.; 3]).is_none());
        }
    }

    #[test]
    fn one_round_hurts_by_the_kind_of_gun() {
        assert_eq!(damage_in_group(joaat("GROUP_PISTOL")), 18);
        assert_eq!(damage_in_group(joaat("GROUP_SNIPER")), 80);
        assert_eq!(damage_in_group(joaat("GROUP_MELEE")), 0); // nothing to fire
        assert_eq!(damage_in_group(0xDEAD_BEEF), DEFAULT_DAMAGE);
        // A shotgun's one event stands for the whole blast.
        assert!(damage_in_group(joaat("GROUP_SHOTGUN")) > damage_in_group(joaat("GROUP_SMG")));
    }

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
        assert!(rising.len() > 2); // the protagonist first, then ambient peds
        let ambient = model_candidates("a_m_y_beach_01");
        assert_eq!(ambient.first().copied(), Some(model::key("a_m_y_beach_01")));
        assert!(ambient.contains(&model::key("player_story000_00")));
        assert!(!model_candidates("").is_empty());
        // The log names the model it is on, so a test in game can tell which
        // one the game actually streamed.
        assert_eq!(
            model_names("a_m_y_beach_01").first().map(String::as_str),
            Some("a_m_y_beach_01")
        );
    }

    #[test]
    fn a_late_model_is_not_reported_ready() {
        let models = Models::new(
            model_candidates("player_story000_00"),
            model_names("player_story000_00"),
            Instant::now(),
        );
        assert!(!models.ready());
        assert_eq!(models.key(), model::key("player_story000_00"));
    }
}
