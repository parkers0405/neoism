//! Library surface for the neoism workspace daemon.
//!
//! The binary in `main.rs` is a thin wrapper around this crate; the
//! integration tests live alongside it and depend on these modules.

pub mod agent;
pub mod agent_hosting;
pub mod audit;
pub mod auth;
pub mod cloud_auth;
/// Config get/set + read-only extensions inventory for the websocket
/// `Config` envelope (web settings + extensions pages).
pub mod config_surface;
pub mod crdt;
/// Standalone-daemon `NEOISM_DAEMON_TOKEN` bootstrap.
pub mod daemon_token;
pub mod files;
pub mod fs_watch;
pub mod git;
pub mod database;
pub mod pull_request;
pub mod issue;
mod git_blame;
mod git_snapshot;
pub mod handshake;
pub mod hosts;
pub mod language_server;
mod local_service;
mod office_sync;
mod portable_settings;
pub mod pairing;
mod path;
pub mod permissions;
pub mod persistence;
mod plugin_resources;
mod process;
mod project_sync;
mod sync_progress;
pub mod search;
pub mod server;
pub mod sessions;
mod shell_environment;
mod harness_status;
pub mod standalone;
pub mod temporary;
pub mod tailnet;
/// Built web UI served from the daemon HTTP listener.
pub mod web;
/// Windows-only ACL hardening for secret files (unix uses mode bits).
#[cfg(windows)]
pub mod windows_acl;
#[cfg(windows)]
pub(crate) mod windows_process;

#[cfg(windows)]
pub fn hide_std_command(command: &mut std::process::Command) {
    windows_process::hide_std_command(command);
}

#[cfg(windows)]
pub fn hide_tokio_command(command: &mut tokio::process::Command) {
    windows_process::hide_tokio_command(command);
}

#[cfg(windows)]
pub fn detach_std_command(command: &mut std::process::Command) {
    windows_process::detach_std_command(command);
}

pub fn hidden_std_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    #[allow(unused_mut)]
    let mut command = std::process::Command::new(program);
    #[cfg(windows)]
    hide_std_command(&mut command);
    command
}

pub fn hidden_tokio_command(
    program: impl AsRef<std::ffi::OsStr>,
) -> tokio::process::Command {
    #[allow(unused_mut)]
    let mut command = tokio::process::Command::new(program);
    #[cfg(windows)]
    hide_tokio_command(&mut command);
    command
}

pub mod workspace;
pub mod workspace_promote;
pub mod workspace_provision;
pub mod workspace_snapshot;
