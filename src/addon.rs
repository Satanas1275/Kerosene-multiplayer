//! Kerosene's Addons page (Kerosene 0.10 and later, addon API 1.1).
//!
//! Kerosene draws the pages, keeps their rows and hands the keys to its own
//! menu: this is the mod's whole menu, with the public lobby list as a page of
//! its own, and it survives a Kerosene update, unlike the page that used to be
//! patched into Kerosene's own source (`src/multi.cpp`, gone in 0.10).
//!
//! Nothing here does the work: every row turns into a [`Command`] on
//! [`crate::share::Shared`], which the network thread applies (and writes back
//! to `Multi/settings.ini`), or reads the state the fiber already keeps.  The
//! callbacks run on Kerosene's UI fiber: they answer at once and never wait.
//!
//! Only the layout below is Kerosene's; the header is
//! `Kerosene/include/kerosene_addon.h` and the field order is that struct's,
//! so it is spelled out in full (a missing field would shift every call after
//! it).

#![allow(dead_code)]

pub(crate) mod input;
mod chat_menu;
mod admin;
pub(crate) mod widgets;

use core::ffi::{CStr, c_char, c_void};
use std::ffi::CString;
use core::mem::{offset_of, size_of};
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU64, Ordering};
use std::time::Instant;

use std::sync::Mutex;

use crate::share::{Command, Room};

/// A page and a row, as Kerosene numbers them.
type Menu = u32;
type Item = u32;

const OK: i32 = 0;
const BAD_ARG: i32 = 2;
const UNSUPPORTED_ABI: i32 = 5;

/// `KeroseneAddonInfoV1`: who this addon is.
#[repr(C)]
pub(crate) struct InfoV1 {
    size: u32,
    abi_major: u32,
    abi_minor: u32,
    flags: u32,
    id: [u8; 65],
    name: [u8; 97],
    version: [u8; 33],
}

type TickFn = unsafe extern "C" fn(*mut c_void, f64);
type ActionFn = unsafe extern "C" fn(*mut c_void);
type ToggleFn = unsafe extern "C" fn(*mut c_void, i32);
type TextFn = unsafe extern "C" fn(*mut c_void, *mut c_char, u32);
type StringFn = unsafe extern "C" fn(*mut c_void, *const c_char);

/// `KeroseneApiV1`: Kerosene's table of calls, in header order up to the last
/// one this addon uses.  `size` says how much of it the running Kerosene has.
#[repr(C)]
pub(crate) struct ApiV1 {
    size: u32,
    abi_major: u32,
    abi_minor: u32,
    init_reason: u32,
    kerosene_major: u32,
    kerosene_minor: u32,
    kerosene_patch: u32,
    game_build: u32,
    kerosene_version: *const c_char,
    context: *mut c_void,

    register_tick: unsafe extern "C" fn(*mut c_void, TickFn, *mut c_void) -> i32,
    unregister_addon: unsafe extern "C" fn(*mut c_void) -> i32,
    post_job: unsafe extern "C" fn(*mut c_void, *const c_char, ActionFn, *mut c_void) -> i32,

    menu_create: unsafe extern "C" fn(*mut c_void, *const c_char) -> Menu,
    menu_set_visible: unsafe extern "C" fn(*mut c_void, Menu, i32) -> i32,
    add_action: unsafe extern "C" fn(
        *mut c_void,
        Menu,
        *const c_char,
        *const c_char,
        ActionFn,
        *mut c_void,
    ) -> Item,
    add_toggle: unsafe extern "C" fn(
        *mut c_void,
        Menu,
        *const c_char,
        *const c_char,
        i32,
        ToggleFn,
        *mut c_void,
    ) -> Item,
    add_int: unsafe extern "C" fn(
        *mut c_void,
        Menu,
        *const c_char,
        *const c_char,
        i32,
        i32,
        i32,
        i32,
        *const c_char,
        ToggleFn,
        *mut c_void,
    ) -> Item,
    add_float: unsafe extern "C" fn(
        *mut c_void,
        Menu,
        *const c_char,
        *const c_char,
        f32,
        f32,
        f32,
        f32,
        *const c_char,
        unsafe extern "C" fn(*mut c_void, f32),
        *mut c_void,
    ) -> Item,
    add_list: unsafe extern "C" fn(
        *mut c_void,
        Menu,
        *const c_char,
        *const c_char,
        *const *const c_char,
        u32,
        i32,
        ToggleFn,
        *mut c_void,
    ) -> Item,
    add_link: unsafe extern "C" fn(*mut c_void, Menu, *const c_char, *const c_char, Menu) -> Item,
    add_info: unsafe extern "C" fn(
        *mut c_void,
        Menu,
        *const c_char,
        *const c_char,
        TextFn,
        *mut c_void,
    ) -> Item,

    item_set_label: unsafe extern "C" fn(*mut c_void, Item, *const c_char) -> i32,
    item_set_badge: unsafe extern "C" fn(*mut c_void, Item, i32) -> i32,
    item_set_toggle: unsafe extern "C" fn(*mut c_void, Item, i32) -> i32,
    item_set_int: unsafe extern "C" fn(*mut c_void, Item, i32) -> i32,
    item_set_float: unsafe extern "C" fn(*mut c_void, Item, f32) -> i32,
    item_set_list: unsafe extern "C" fn(*mut c_void, Item, i32) -> i32,
    item_remove: unsafe extern "C" fn(*mut c_void, Item) -> i32,

    notify: unsafe extern "C" fn(*mut c_void, *const c_char),
    log: unsafe extern "C" fn(*mut c_void, i32, *const c_char),

    subscribe: unsafe extern "C" fn(*mut c_void, u32, ActionFn, *mut c_void) -> i32,
    unsubscribe: unsafe extern "C" fn(*mut c_void, i32) -> i32,
    menu_clear: unsafe extern "C" fn(*mut c_void, Menu) -> i32,
    item_set_visible: unsafe extern "C" fn(*mut c_void, Item, i32) -> i32,
    item_set_description: unsafe extern "C" fn(*mut c_void, Item, *const c_char) -> i32,
    get_data_dir: unsafe extern "C" fn(*mut c_void, *mut c_char, u32) -> i32,
    get_state: unsafe extern "C" fn(*mut c_void) -> u32,
    add_data: unsafe extern "C" fn(*mut c_void, i32, *const c_char, *const c_char, u64) -> i32,
    add_location: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        f32,
        f32,
        f32,
        *const c_char,
        *const c_char,
        *const c_char,
    ) -> i32,
    add_header: unsafe extern "C" fn(*mut c_void, Menu, *const c_char) -> Item,
    add_text_input: unsafe extern "C" fn(
        *mut c_void,
        Menu,
        *const c_char,
        *const c_char,
        *const c_char,
        *const c_char,
        StringFn,
        *mut c_void,
    ) -> Item,
    item_set_text: unsafe extern "C" fn(*mut c_void, Item, *const c_char) -> i32,
    item_set_saved: unsafe extern "C" fn(*mut c_void, Item, i32) -> i32,
}

// 8 numbers, then 36 pointers: what `KeroseneApiV1` is on x86-64.
const _: [(); 8 * 4 + 36 * 8] = [(); size_of::<ApiV1>()];

static API: AtomicPtr<ApiV1> = AtomicPtr::new(core::ptr::null_mut());
static ON: AtomicI32 = AtomicI32::new(0);
static UI_NOTES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub(crate) fn ui_notes() -> bool {
    UI_NOTES.load(Ordering::Acquire)
}

static CHAT_ROW: AtomicI32 = AtomicI32::new(0);
static HUD_ROW: AtomicI32 = AtomicI32::new(0);
/// The values seen last, so a change made elsewhere (a hand-edited
/// `settings.ini`) moves the rows here too.
static SEEN_ON: AtomicI32 = AtomicI32::new(-1);
static SEEN_HUD: AtomicI32 = AtomicI32::new(-1);
static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
static LAST_TICK: AtomicU64 = AtomicU64::new(0);

/// `KEROSENE_STATE_MENU_OPEN`: Kerosene is drawing its menu.
const MENU_OPEN: u32 = 1;

/// How many listed lobbies the list page has a row for.
const LOBBY_ROWS: usize = 10;

/// Those rows, as `kerosene_addon_init` made them; 0 is one that failed.
static ROWS: Mutex<[u32; LOBBY_ROWS]> = Mutex::new([0; LOBBY_ROWS]);

/// The list the rows show, and the labels they were given, so a tick only
/// touches a row that changed.
static LISTED: Mutex<(Vec<Room>, Vec<String>)> = Mutex::new((Vec::new(), Vec::new()));

/// The table once Kerosene has called `kerosene_addon_init`.
fn api() -> Option<&'static ApiV1> {
    let api = API.load(Ordering::SeqCst);
    if api.is_null() {
        None
    } else {
        Some(unsafe { &*api })
    }
}

/// The context every call takes first.
fn ctx(api: &ApiV1) -> *mut c_void {
    api.context
}

// ---- The rows --------------------------------------------------------------

/// The switch: on or off, exactly the overlay's first row.
unsafe extern "C" fn on_toggle(_user: *mut c_void, value: i32) {
    if let Some(shared) = crate::game::shared() {
        shared.ask(Command::Enabled(value != 0));
    }
}

unsafe extern "C" fn on_chat(_user: *mut c_void, value: *const c_char) {
    let line = unsafe { text_of(value) };
    if let Some(api) = api()
        && api.size as usize >= field_end(offset_of!(ApiV1, item_set_text))
    {
        unsafe { (api.item_set_text)(ctx(api), CHAT_ROW.load(Ordering::Relaxed) as Item, c"".as_ptr()) };
    }
    if let Some(shared) = crate::game::shared()
        && let Err(reason) = shared.chat.send(&line)
    {
        unsafe { notify(reason) };
    }
}

/// The name the other players see: 2-20 of `A-Z a-z 0-9 _ . -`.
unsafe extern "C" fn on_name(_user: *mut c_void, value: *const c_char) {
    let name = unsafe { text_of(value) };
    if !crate::game::valid_name(&name) {
        unsafe { notify("Name: 2-20 of A-Z a-z 0-9 _ . -") };
        return;
    }
    if let Some(shared) = crate::game::shared() {
        let s = shared.status();
        if s.connected && s.controls.is_some() && s.code.is_empty() && s.room.is_empty() {
            unsafe { notify("Changing your player name requires rejoining. Ask the host for the private code first.") };
            return;
        }
        shared.ask(Command::Name(name));
    }
}

/// A private lobby's 6-character code: joining it, as the overlay's "join with
/// a code" does.
unsafe extern "C" fn on_code(_user: *mut c_void, value: *const c_char) {
    let code: String = unsafe { text_of(value) }
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_uppercase();
    if code.chars().count() != 6 {
        unsafe { notify("A lobby code is 6 letters or digits") };
        return;
    }
    if let Some(shared) = crate::game::shared() {
        shared.ask(Command::JoinCode(code));
    }
}

static NEXT_TITLE: Mutex<String> = Mutex::new(String::new());
static LEGACY: AtomicBool = AtomicBool::new(false);

fn start_room(shared: &crate::share::Shared, public: bool) {
    let title = NEXT_TITLE.lock().map(|t| t.clone()).unwrap_or_default();
    shared.ask(Command::Create { public, title, legacy: LEGACY.load(Ordering::Relaxed) });
}

unsafe extern "C" fn legacy(_: *mut c_void, value: i32) {
    LEGACY.store(value != 0, Ordering::Relaxed);
}

unsafe extern "C" fn next_title(_: *mut c_void, value: *const c_char) {
    let title = unsafe { text_of(value) };
    if !crate::share::valid_title(&title) {
        unsafe { notify("Lobby name: up to 48 printable characters.") };
    } else if let Ok(mut next) = NEXT_TITLE.lock() {
        *next = title.trim().into();
    }
}

unsafe extern "C" fn create_private(_user: *mut c_void) {
    if let Some(shared) = crate::game::shared() {
        start_room(shared, false);
    }
}

unsafe extern "C" fn create_public(_user: *mut c_void) {
    if let Some(shared) = crate::game::shared() {
        start_room(shared, true);
    }
}

unsafe extern "C" fn leave(_user: *mut c_void) {
    if let Some(shared) = crate::game::shared() {
        shared.ask(Command::Leave);
    }
}

/// Joins the lobby a list row was labelled with: `user` is its index plus one,
/// so no row is handed a null pointer.
unsafe extern "C" fn join_listed(user: *mut c_void) {
    let index = (user as usize).wrapping_sub(1);
    let room = LISTED
        .lock()
        .ok()
        .and_then(|listed| listed.0.get(index).cloned());
    let Some(room) = room else {
        unsafe { notify("That lobby is gone; refresh the list") };
        return;
    };
    if room.full {
        unsafe { notify("That lobby is full") };
        return;
    }
    if let Some(shared) = crate::game::shared() {
        shared.ask(Command::JoinRoom { id: room.id.clone(), node: room.node.clone() });
    }
}

/// Asks the nodes for the list again, now.
unsafe extern "C" fn refresh_list(_user: *mut c_void) {
    if let Some(shared) = crate::game::shared() {
        shared.ask_lobbies();
    }
}

fn menu_open() -> bool {
    api().is_some_and(|api| api.size as usize >= field_end(offset_of!(ApiV1, get_state))
        && unsafe { (api.get_state)(ctx(api)) } & MENU_OPEN != 0)
}

unsafe extern "C" fn on_hud(_user: *mut c_void, value: i32) {
    if let Some(shared) = crate::game::shared() {
        crate::game::set_ui(shared, value != 0);
    }
}

/// What the mod is doing, on the page's right-hand side.
unsafe extern "C" fn state_text(_user: *mut c_void, out: *mut c_char, capacity: u32) {
    let line = state_line();
    unsafe { put(out, capacity, &line) };
}

/// Who is in the lobby, next to it.
unsafe extern "C" fn players_text(_user: *mut c_void, out: *mut c_char, capacity: u32) {
    let line = players_line();
    unsafe { put(out, capacity, &line) }
}

/// What the nodes answered, next to the list page's Refresh row.
unsafe extern "C" fn list_text(_user: *mut c_void, out: *mut c_char, capacity: u32) {
    let line = match crate::game::shared() {
        None => "starting...".to_string(),
        Some(shared) => {
            let rooms = shared.rooms();
            if !rooms.error.is_empty() {
                clip(&format!("error: {}", rooms.error), 72)
            } else if rooms.list.is_empty() {
                "looking for one...".to_string()
            } else {
                let open = rooms.list.iter().filter(|room| !room.full).count();
                format!("{} listed, {} open", rooms.list.len(), open)
            }
        }
    };
    unsafe { put(out, capacity, &line) }
}

/// Moves the switch and the status-line row when something else changed them
/// (`settings.ini` edited by hand), and keeps the public lobby list current.
unsafe extern "C" fn on_tick(_user: *mut c_void, _dt: f64) {
    if let Some(shared) = crate::game::shared() {
        let menu = menu_open();
        let typing = input::tick(&shared.chat, menu);
        input::display_tick(!menu && !typing);
        shared.voice.foreground(!menu && !typing, input::talk());
    }
    let started = START.get_or_init(Instant::now);
    let now = started.elapsed().as_millis() as u64;
    if now.saturating_sub(LAST_TICK.load(Ordering::Relaxed)) < 250 {
        return;
    }
    LAST_TICK.store(now, Ordering::Relaxed);
    let Some(api) = api() else { return };
    let context = ctx(api);

    if let Some(cfg) = crate::game::live_config() {
        set_row(api, context, &SEEN_ON, &ON, if cfg.enabled { 1 } else { 0 });
    }
    // Kerosene UI functions must run on its own fiber.
    if let Some(shared) = crate::game::shared()
        && let Some(note) = crate::game::changed_note(&shared.status().note)
        && unsafe { (api.get_state)(context) } & 2 == 0 // clean recording mode
    {
        unsafe { notify(&note) };
    }
    let hud = if crate::game::hud_shown() { 1 } else { 0 };
    set_row(api, context, &SEEN_HUD, &HUD_ROW, hud);
    refresh_rows(api, context);
}

/// Points a toggle at `value` when it changed since the last look.  Our own
/// click is applied by the network thread and comes back the same, so it only
/// ever costs a redundant `item_set_toggle`.
fn set_row(api: &ApiV1, context: *mut c_void, seen: &AtomicI32, row: &AtomicI32, value: i32) {
    let last = seen.load(Ordering::Relaxed);
    if last == value {
        return;
    }
    seen.store(value, Ordering::Relaxed);
    if last < 0 {
        return; // the first look: the row was created with it
    }
    let item = row.load(Ordering::Relaxed);
    if item > 0 && api.size as usize >= field_end(offset_of!(ApiV1, item_set_toggle)) {
        unsafe { (api.item_set_toggle)(context, item as u32, value) };
    }
}

/// `size` covers the field at `offset` (one pointer).
const fn field_end(offset: usize) -> usize {
    offset + size_of::<*const c_void>()
}

// ---- The exports Kerosene looks for ---------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn kerosene_addon_info(out: *mut InfoV1) -> i32 {
    if out.is_null() {
        return BAD_ARG;
    }
    let info = InfoV1 {
        size: size_of::<InfoV1>() as u32,
        abi_major: 1,
        abi_minor: 1,
        flags: 0,
        id: fixed(b"io.github.satanas1275.kerosenemulti"),
        name: fixed(b"Kerosene Multi"),
        version: fixed(crate::VERSION.as_bytes()),
    };
    unsafe { out.write(info) };
    OK
}

#[unsafe(no_mangle)]
pub extern "C" fn kerosene_addon_init(table: *const ApiV1) -> i32 {
    if table.is_null() {
        return BAD_ARG;
    }
    let api = unsafe { &*table };
    if api.abi_major != 1 {
        return UNSUPPORTED_ABI;
    }
    API.store(table as *mut ApiV1, Ordering::SeqCst);
    let context = ctx(api);

    // The page: the same five things the overlay does, in Kerosene's menu.
    let page = unsafe { (api.menu_create)(context, c"Multiplayer".as_ptr()) };
    if page == 0 {
        return 1;
    }
    let cfg = crate::game::live_config().unwrap_or_default();

    unsafe { (api.add_header)(context, page, c"Lobby".as_ptr()) };
    let on = unsafe {
        (api.add_toggle)(
            context,
            page,
            c"On".as_ptr(),
            c"Send your position to the lobby and draw the other players.".as_ptr(),
            if cfg.enabled { 1 } else { 0 },
            on_toggle,
            core::ptr::null_mut(),
        )
    };
    ON.store(on as i32, Ordering::Relaxed);
    chat_menu::build(api, context, page, &cfg);
    SEEN_ON.store(if cfg.enabled { 1 } else { 0 }, Ordering::Relaxed);

    let _ = unsafe {
        (api.add_text_input)(
            context,
            page,
            c"Name".as_ptr(),
            c"The name the other players see.".as_ptr(),
            c"2-20 of A-Z a-z 0-9 _ . -".as_ptr(),
            cstring(&cfg.name).as_ptr(),
            on_name,
            core::ptr::null_mut(),
        )
    };

    let _ = unsafe {
        (api.add_info)(
            context,
            page,
            c"State".as_ptr(),
            c"What the mod is doing right now.".as_ptr(),
            state_text,
            core::ptr::null_mut(),
        )
    };
    let _ = unsafe {
        (api.add_info)(
            context,
            page,
            c"Players".as_ptr(),
            c"Who the lobby has, right now.".as_ptr(),
            players_text,
            core::ptr::null_mut(),
        )
    };

    let _ = unsafe { (api.add_header)(context, page, c"Lobby actions".as_ptr()) };
    unsafe {
        (api.add_text_input)(context, page, c"New lobby name".as_ptr(),
            c"Optional name for lobbies you create on updated nodes.".as_ptr(),
            c"Up to 48 characters".as_ptr(), c"".as_ptr(), next_title, core::ptr::null_mut());
        (api.add_toggle)(context, page, c"Legacy lobby".as_ptr(),
            c"Allow older Multi versions when creating a lobby. Disables host controls and lobby names.".as_ptr(),
            LEGACY.load(Ordering::Relaxed) as i32, legacy, core::ptr::null_mut());
    }
    let _ = unsafe {
        (api.add_action)(
            context,
            page,
            c"Create a private lobby".as_ptr(),
            c"A 6-character code is made for your friends.".as_ptr(),
            create_private,
            core::ptr::null_mut(),
        )
    };
    let _ = unsafe {
        (api.add_action)(
            context,
            page,
            c"Create a public lobby".as_ptr(),
            c"Listed for everyone, no code.".as_ptr(),
            create_public,
            core::ptr::null_mut(),
        )
    };
    let _ = unsafe {
        (api.add_text_input)(
            context,
            page,
            c"Join with a code".as_ptr(),
            c"Enter the code of a private lobby.".as_ptr(),
            c"6 letters or digits".as_ptr(),
            c"".as_ptr(),
            on_code,
            core::ptr::null_mut(),
        )
    };
    let _ = unsafe {
        (api.add_action)(
            context,
            page,
            c"Leave".as_ptr(),
            c"Leave the lobby and stay out until switched on again.".as_ptr(),
            leave,
            core::ptr::null_mut(),
        )
    };

    admin::build(api, context, page);

    // The public list is a page of its own behind a link: the lobby actions
    // stay one press from the top, and the list can be as long as the nodes
    // make it without pushing them down.
    let lobbies = unsafe { (api.menu_create)(context, c"Public lobbies".as_ptr()) };
    if lobbies != 0 {
        let _ = unsafe {
            (api.add_link)(
                context,
                page,
                c"Public lobbies".as_ptr(),
                c"Join a lobby someone listed.".as_ptr(),
                lobbies,
            )
        };
        let _ = unsafe {
            (api.add_action)(
                context,
                lobbies,
                c"Refresh".as_ptr(),
                c"Ask the nodes for the list again.".as_ptr(),
                refresh_list,
                core::ptr::null_mut(),
            )
        };
        let _ = unsafe {
            (api.add_info)(
                context,
                lobbies,
                c"List".as_ptr(),
                c"What the nodes answered.".as_ptr(),
                list_text,
                core::ptr::null_mut(),
            )
        };
        let mut rows = [0u32; LOBBY_ROWS];
        for (index, slot) in rows.iter_mut().enumerate() {
            // `user` is the row's index plus one, so `join_listed` reads it back.
            *slot = unsafe {
                (api.add_action)(
                    context,
                    lobbies,
                    c"looking for one...".as_ptr(),
                    c"Join this public lobby.".as_ptr(),
                    join_listed,
                    (index + 1) as *mut c_void,
                )
            };
            if *slot != 0 && api.size as usize >= field_end(offset_of!(ApiV1, item_set_visible)) {
                let _ = unsafe { (api.item_set_visible)(context, *slot, 0) };
            }
        }
        if let Ok(mut slots) = ROWS.lock() {
            *slots = rows;
        }
    }

    let _ = unsafe { (api.add_header)(context, page, c"Display".as_ptr()) };
    let hud = unsafe {
        (api.add_toggle)(
            context,
            page,
            c"Status line".as_ptr(),
            c"Toggle lobby status. Move and resize it in Settings > HUD Widgets.".as_ptr(),
            i32::from(crate::game::hud_shown()),
            on_hud,
            core::ptr::null_mut(),
        )
    };
    HUD_ROW.store(hud as i32, Ordering::Relaxed);
    SEEN_HUD.store(if crate::game::hud_shown() { 1 } else { 0 }, Ordering::Relaxed);

    widgets::init();
    if widgets::native() {
        input::display_keys(page, crate::config::key_code(&cfg.players_key));
    }
    let tick = unsafe { (api.register_tick)(context, on_tick, core::ptr::null_mut()) };
    UI_NOTES.store(tick == OK, Ordering::Release);
    OK
}

#[unsafe(no_mangle)]
pub extern "C" fn kerosene_addon_shutdown() {
    API.store(core::ptr::null_mut(), Ordering::SeqCst);
    if let Some(shared) = crate::game::shared() {
        shared.chat.cancel();
        shared.voice.foreground(false, Some(false));
    }
}

// ---- Wording and small conversions ---------------------------------------

/// What the mod is doing, in one short line.
fn state_line() -> String {
    let Some(shared) = crate::game::shared() else {
        return "starting...".into();
    };
    let status = shared.status();
    if !status.enabled {
        return "off".into();
    }
    if !status.error.is_empty() {
        return clip(&format!("error: {}", status.error), 72);
    }
    if !status.connected {
        return "connecting...".into();
    }
    if let Some(warning) = status.node_warning() {
        return warning;
    }
    let place = if !status.code.is_empty() {
        format!("lobby {}", status.code)
    } else if !status.room.is_empty() {
        let title = status.controls.as_ref().map(|c| c.title.as_str()).filter(|t| !t.is_empty());
        format!("public lobby {}", title.unwrap_or(&status.room))
    } else {
        if status.controls.is_some() { "private lobby".into() } else { "in a lobby".into() }
    };
    let role = if status.role == "host" { "host" } else { "client" };
    format!("{place} as {role} - {} player(s), {} ms", status.lobby_size(|| shared.peers().len()), status.ping_ms)
}

/// Who is in the lobby: the other players, then this one.
fn players_line() -> String {
    let Some(shared) = crate::game::shared() else {
        return "-".into();
    };
    let peers = shared.remote_labels(&shared.status());
    if peers.is_empty() {
        return "-".into();
    }
    let names: Vec<&str> = peers.iter().map(|(_, name)| name.as_str()).collect();
    clip(&names.join(", "), 72)
}

/// Points the list's rows at what the nodes answered, and asks for the list
/// while Kerosene's menu is open.
fn refresh_rows(api: &ApiV1, context: *mut c_void) {
    let Some(shared) = crate::game::shared() else { return };
    // The service keeps a list for 30 s; ask while the menu is up, and not
    // while the player is in the game.
    if api.size as usize >= field_end(offset_of!(ApiV1, get_state))
        && unsafe { (api.get_state)(context) } & MENU_OPEN != 0
    {
        shared.ask_lobbies();
        chat_menu::refresh(api, context, shared);
        admin::refresh(api, context, shared);
    }
    let shown: Vec<Room> = shared.rooms().list.into_iter().take(LOBBY_ROWS).collect();
    let labels: Vec<String> = shown.iter().map(room_label).collect();
    let rows = ROWS.lock().map(|rows| *rows).unwrap_or([0; LOBBY_ROWS]);
    let Ok(mut listed) = LISTED.lock() else { return };
    let relabel = listed.1 != labels;
    for (index, item) in rows.iter().enumerate() {
        let item = *item;
        if item == 0 {
            continue;
        }
        if api.size as usize >= field_end(offset_of!(ApiV1, item_set_visible)) {
            let _ = unsafe { (api.item_set_visible)(context, item, i32::from(index < shown.len())) };
        }
        if let Some(room) = shown.get(index) {
            if api.size as usize >= field_end(offset_of!(ApiV1, item_set_description)) {
                let _ = unsafe {
                    (api.item_set_description)(context, item, cstring(&room_desc(room)).as_ptr())
                };
            }
        }
        if relabel {
            if let Some(label) = labels.get(index) {
                let _ = unsafe { (api.item_set_label)(context, item, cstring(label).as_ptr()) };
            }
        }
    }
    listed.0 = shown;
    listed.1 = labels;
}

/// A listed lobby on one row: its id, how full it is, and what it plays.
fn room_label(room: &Room) -> String {
    let id = room.id.split_once("::").map_or(room.id.as_str(), |(_, id)| id);
    let id: String = id.chars().take(8).collect();
    let id = if room.title.is_empty() { id } else { clip(&room.title, 32) };
    let space = if room.max == 0 {
        room.players.to_string()
    } else {
        format!("{}/{}", room.players, room.max)
    };
    let mut label = format!("{id}   {space}   {}", if room.full { "full" } else { "open" });
    if !room.mode.is_empty() {
        label.push_str(&format!("   {}", clip(&room.mode, 8)));
    }
    if !room.class.is_empty() {
        label.push_str("   ");
        label.push_str(&clip(&room.class, 16));
    }
    label
}

/// What the row says once it is picked: who is in it, where, and that picking
/// it leaves whatever lobby the player is in.
fn room_desc(room: &Room) -> String {
    let mut parts = vec![if room.max == 0 {
        format!("{} player(s)", room.players)
    } else {
        format!("{}/{} players", room.players, room.max)
    }];
    if !room.status.is_empty() {
        parts.push(clip(&room.status, 24));
    }
    if !room.region.is_empty() {
        parts.push(clip(&room.region, 12));
    }
    if !room.node.is_empty() {
        parts.push(clip(&room.node, 24));
    }
    let how = if room.full {
        "It is full: no room to join."
    } else {
        "Join it, leaving whatever lobby you are in."
    };
    clip(&format!("{} - {how}", parts.join(" - ")), 160)
}

fn clip(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text.to_string();
    }
    let head: String = text.chars().take(chars.saturating_sub(2)).collect();
    format!("{head}..")
}

/// Writes UTF-8, NUL-terminated, at most `capacity` bytes (Kerosene's limit).
unsafe fn put(out: *mut c_char, capacity: u32, line: &str) {
    if out.is_null() || capacity == 0 {
        return;
    }
    let bytes = line.as_bytes();
    let n = bytes.len().min(capacity as usize - 1);
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), out as *mut u8, n);
        *out.add(n) = 0;
    }
}

/// A corner message, as the overlay's notes are shown.
unsafe fn notify(line: &str) {
    let Some(api) = api() else { return };
    let line = line.replace('\0', "");
    if let Ok(text) = CString::new(line) {
        unsafe { (api.notify)(ctx(api), text.as_ptr()) };
    }
}

/// Reads a string Kerosene passes in.
unsafe fn text_of(value: *const c_char) -> String {
    if value.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(value) }.to_string_lossy().into_owned()
}

/// A NUL-terminated copy for a call, kept alive for the length of the call.
fn cstring(value: &str) -> CString {
    CString::new(value.replace('\0', "")).unwrap_or_default()
}

/// A fixed-size, NUL-terminated C string, cut to what the field holds.
const fn fixed<const N: usize>(text: &[u8]) -> [u8; N] {
    let mut out = [0u8; N];
    let mut i = 0;
    while i < text.len() && i + 1 < N {
        out[i] = text[i];
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_api_layout_stops_where_the_header_does() {
        assert_eq!(size_of::<InfoV1>(), 212);
        assert_eq!(size_of::<ApiV1>(), 320);
        assert_eq!(offset_of!(ApiV1, item_set_text) as usize, 304);
    }

    #[test]
    fn a_long_text_is_cut_and_terminated() {
        let mut buffer = [0x7fu8; 8];
        unsafe { put(buffer.as_mut_ptr() as *mut c_char, 8, "abcdefghij") };
        assert_eq!(&buffer[..7], b"abcdefg");
        assert_eq!(buffer[7], 0);
    }

    #[test]
    fn a_fixed_string_is_terminated_and_cut() {
        let text: [u8; 5] = fixed(b"abcdefgh");
        assert_eq!(&text, b"abcd\0");
    }
}
