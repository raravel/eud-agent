//! SC4J game clients (Windows only).
//!
//! A built map runs in clients of SC4J with the SC:R mod for eud-agent, one process per human
//! player. A client opens a control port on this computer: the app advances its game by ticks, runs
//! script code in it and reads its state, events and console. The map tests and the tools `game_*`
//! use clients without a window, the play window of the user is a client with one.

pub mod client;
pub mod control;
pub mod gallery;
pub mod group;
pub mod launch;
pub mod play;
pub mod trace;

/// Runs `work` on the app's async runtime, which also keeps the connections of the clients. Only
/// for threads that may block, such as those of the tools.
pub fn block_on<T>(work: impl std::future::Future<Output = T>) -> T {
    tauri::async_runtime::block_on(work)
}
