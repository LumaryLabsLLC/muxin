pub mod asleep;
pub mod boxes;
pub mod build;
pub mod child;
pub mod clipboard;
pub mod code;
pub mod command;
pub mod connection;
pub mod discover;
pub mod editor;
pub mod desktop;
pub mod direct;
pub mod link;
#[cfg(test)]
mod link_e2e;
pub mod logs;
pub mod schedules;
pub mod services;
pub mod engine;
pub mod files;
pub mod ipads;
mod kept;
pub mod model;
pub mod order;
pub mod ports;
pub mod procs;
pub mod quiet;
pub mod remote_desktop;
pub mod report;
pub mod sessions;
#[cfg(test)]
mod sleep_e2e;
// Muxin's own ssh client, for an iPad (it can't run the `ssh` program).
#[cfg(any(target_os = "ios", all(test, unix)))]
pub mod ssh;
pub mod tar_filter;
pub mod tailscale;
pub mod usage;
pub mod wake;
pub mod workspaces;

pub use engine::Engine;
