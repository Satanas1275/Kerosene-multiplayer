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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::live::Live;
use crate::model;
use crate::net;
use crate::share::{Local, Shared};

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

mod id {
    pub const PLAYER_PED_ID: u64 = 0x6471_F11F_F69D_8A77;
    pub const GET_ENTITY_COORDS: u64 = 0x6C66_0BB2_5792_A0F9;
    pub const GET_ENTITY_HEADING: u64 = 0x91D0_AAF8_3DCF_226A;
    pub const GET_ENTITY_HEALTH: u64 = 0x158C_3F08_7DC9_7878;
    pub const IS_PED_DEAD_OR_DYING: u64 = 0x7736_AFC7_CCE8_2124;
    pub const SET_ENTITY_COORDS: u64 = 0xF9F5_FD94_F97B_C258;
    pub const SET_ENTITY_HEADING: u64 = 0xBA3B_9AE4_30D4_63F9;
    pub const DOES_ENTITY_EXIST: u64 = 0xD1F0_E988_2BD4_2914;
    pub const SET_ENTITY_VISIBLE: u64 = 0x37B2_7ED0_E86B_4B03;
    pub const SET_ENTITY_INVINCIBLE: u64 = 0x3BD9_0347_5A3C_78C9;
    pub const DELETE_PED: u64 = 0x066C_9A3A_33F1_0EBF;
    pub const SET_ENTITY_AS_MISSION_ENTITY: u64 = 0xF7D1_A791_23E6_3D77;
    pub const REQUEST_MODEL: u64 = 0x9DB9_03CF_05D7_01C5;
    pub const HAS_MODEL_LOADED: u64 = 0x622A_2E49_ED7C_4747;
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

unsafe fn teleport(hook: &Hook, e: Entity, p: [f32; 3]) {
    let [a, b] = e.cells();
    let xy = (p[0].to_bits() as u64) | ((p[1].to_bits() as u64) << 32);
    let zw = p[2].to_bits() as u64;
    unsafe {
        call(
            hook,
            id::SET_ENTITY_COORDS,
            &[a, b, xy, zw, 0, 0, 0, 0, (-1.0f32).to_bits() as u64],
        );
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

unsafe fn delete_ped(hook: &Hook, e: Entity) {
    if !e.valid() {
        return;
    }
    let mut reference = e;
    unsafe {
        call(hook, id::DELETE_PED, &[&mut reference as *mut Entity as u64]);
    }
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
    /// The ped create-task type and the game's async ped create native.
    const PED_TASK: u64 = 0x50C4_00F3_3D4A_0D55;
    const CREATE_PED: u64 = 0x84FA_C91E_D5FE_7B56;
    /// A create still running after this is left held, never released.
    const MAX_FRAMES: u32 = 300;

    type FnStrong = unsafe extern "system" fn(*mut u64, *mut c_void);

    /// Where the game image is, which TLS slot its script program lives on and
    /// the create-task token: learned once, then reused for every spawn.
    pub struct Spawner {
        image: Option<(u64, u64)>,
        slot: i32,
        token: Option<(u64, u32)>,
    }

    impl Default for Spawner {
        fn default() -> Spawner {
            Spawner::new()
        }
    }

    impl Spawner {
        pub fn new() -> Spawner {
            Spawner { image: None, slot: -1, token: None }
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
}

// ---- The mod's own state ---------------------------------------------------

static HOOK: OnceLock<Hook> = OnceLock::new();
static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();
static CONFIG: OnceLock<Config> = OnceLock::new();
static HUD: AtomicBool = AtomicBool::new(true);
static LAST_NOTE: Mutex<String> = Mutex::new(String::new());
static LAST_SPAWN: Mutex<String> = Mutex::new(String::new());

/// A remote player drawn in this world.
struct Puppet {
    entity: Entity,
    p: [f32; 3],
    h: f32,
    retry: Instant,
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

/// F8 shows and hides the status line.
unsafe extern "system" fn on_key(key: u32, _repeats: u16, _scan: u8, _extended: i32, _alt: i32, was_down: i32, up_now: i32) {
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
    let mut last = Instant::now();
    loop {
        let now = Instant::now();
        let dt = now.duration_since(last).as_secs_f32().min(0.25);
        last = now;
        unsafe { tick(hook, shared, &mut models, &mut spawner, &mut puppets, dt, now) };
        unsafe { (hook.script_wait)(0) };
    }
}

unsafe fn tick(
    hook: &Hook,
    shared: &Shared,
    models: &mut Models,
    spawner: &mut create::Spawner,
    puppets: &mut HashMap<String, Puppet>,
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
        shared.set_local(Some(Local { p, h, hp, alive: !dead && hp > 0, at: now }));
    } else {
        shared.set_local(None);
    }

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
        });
        if !puppet.entity.valid() {
            if ready && now >= puppet.retry {
                puppet.retry = now + Duration::from_secs(3);
                match spawner.ped(hook, models.key(), peer.p, peer.h) {
                    Ok(entity) => {
                        unsafe { show_ped(hook, entity) };
                        puppet.entity = entity;
                        puppet.p = peer.p;
                        puppet.h = peer.h;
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
            puppet.entity = Entity::default();
            continue;
        }
        // The packets come at `sync_hz`; easing hides the gaps.
        let k = (dt * 12.0).min(1.0);
        for i in 0..3 {
            puppet.p[i] += (peer.p[i] - puppet.p[i]) * k;
        }
        let delta = shortest_angle(peer.h - puppet.h);
        puppet.h = (puppet.h + delta * k).rem_euclid(std::f32::consts::TAU);
        unsafe {
            teleport(hook, puppet.entity, puppet.p);
            set_heading(hook, puppet.entity, puppet.h);
        }
    }

    puppets.retain(|uid, puppet| {
        if peers.iter().any(|(peer_uid, _)| peer_uid == uid) {
            return true;
        }
        unsafe { delete_ped(hook, puppet.entity) };
        false
    });

    unsafe { hud(hook, shared) };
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
    if !HUD.load(Ordering::Relaxed) {
        return;
    }

    let mut lines: Vec<String> = Vec::new();
    if !status.enabled {
        lines.push("Multi: off (Kerosene > Multiplayer)".into());
    } else if status.connected {
        let code = if status.code.is_empty() { String::new() } else { format!("  {}", status.code) };
        lines.push(format!("Multi{code}  {} ms", status.ping_ms));
        let peers = shared.peers();
        let mut names: Vec<String> = peers.iter().map(|(_, p)| p.name.clone()).collect();
        names.truncate(6);
        if names.is_empty() {
            lines.push(format!("alone on {}", status.node));
        } else {
            lines.push(format!("you + {}: {}", names.len(), names.join(", ")));
        }
    } else if status.error.is_empty() {
        lines.push("Multi: connecting...".into());
    } else {
        lines.push(format!("Multi: {}", status.error));
    }
    if lines.is_empty() {
        return;
    }

    let size = 0.019;
    let width = lines
        .iter()
        .map(|line| line.chars().count() as f32 * size * 0.5)
        .fold(0.0f32, f32::max)
        + 0.02;
    let height = lines.len() as f32 * size * 1.35 + 0.014;
    if let Some(rect) = hook.draw_rect {
        unsafe { rect(0.008, 0.008, width.max(0.18), height, 0x0000_00A0) };
    }
    for (i, line) in lines.iter().enumerate() {
        if let Ok(text) = CString::new(line.replace('\0', "")) {
            unsafe {
                (hook.draw_text)(text.as_ptr() as *const u8, 0.014, 0.012 + i as f32 * size * 1.35, size, 0xFFFF_FFFF, 0);
            }
        }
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
