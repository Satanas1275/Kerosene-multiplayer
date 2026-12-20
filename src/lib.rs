//! # Kerosene Multi
//!
//! Multiplayer for America on ViceHook: every player runs this mod, is the only
//! authority on their own ped, and the ROCKNITE nodes relay the state packets
//! between the members of a lobby. There is no host and no server of ours.
//!
//! The crate is two halves that never block each other:
//!
//! * [`net`] runs on a thread of its own: node list, WebSocket, lobby, relay,
//!   reconnection. It needs a TLS stack and the system clock, nothing else.
//! * [`game`] runs inside the game's script fiber (ViceHook), reads the local
//!   player, draws the remote ones, and writes what it sees into [`share`].
//!
//! [`netio`] and [`ws`] are the network plumbing (`native-tls` plus a small
//! WebSocket client), [`proto`] is the ROCKNITE protocol, [`config`] the
//! `Multi/settings.ini` file, [`live`] the settings and status files the Addons
//! page shares with the mod, [`entities`] the neighbourhood the host replicates,
//! and [`model`] the game's model keys.

pub mod appearance;
pub mod config;
pub mod chat;
pub mod discord;
pub mod entities;
pub mod glide;
pub mod legs;
pub mod live;
pub mod model;
pub mod net;
pub mod netio;
pub mod proto;
pub mod share;
pub mod ws;
pub mod voice;

#[cfg(windows)]
mod addon;
#[cfg(windows)]
mod game;

/// The version the nodes see in `hello`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(windows)]
#[unsafe(no_mangle)]
pub extern "system" fn DllMain(module: *mut core::ffi::c_void, reason: u32, _reserved: *mut core::ffi::c_void) -> i32 {
    // Nothing is done under the loader lock: the thread does the work, and the
    // fiber is unregistered before this code can be unmapped.
    match reason {
        1 => game::start(module),  // DLL_PROCESS_ATTACH
        0 => game::stop(module),   // DLL_PROCESS_DETACH
        _ => {}
    }
    1
}
