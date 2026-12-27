//! Desktop owns hosting, registry and SSH. Both clients can join a remote workspace.
#[cfg(not(target_os = "ios"))]
mod desktop;
#[cfg(not(target_os = "ios"))]
pub use desktop::*;
#[cfg(not(target_os = "ios"))]
use crate::ssh_hosts::DaemonAttach as Tunnel;

#[cfg(target_os = "ios")]
mod ios;
#[cfg(target_os = "ios")]
pub use ios::*;
#[cfg(target_os = "ios")]
use std::convert::Infallible as Tunnel;

pub mod form;
pub mod flow;
mod availability;

use crate::daemon::Target;
use std::time::Duration;

/// How long a selected server gets to finish its handshake (`waitForConnection`).
const HANDSHAKE: Duration = Duration::from_secs(10);

/// A server row (`server.list`).
#[derive(Clone, Debug, PartialEq)]
pub struct ServerEntry {
    pub id: String,
    pub name: String,
    pub address: String,
    pub temporary: bool,
    pub hosted: bool,
    /// Independent service-liveness evidence, not whether a window selected it.
    /// Currently only owned Fast hosts supply this (worker alive, including relay
    /// reconnects); saved servers and guest invites are unobserved, not offline.
    pub online: Option<bool>,
}

/// What to dial (`ServerSelection`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Selection {
    pub id: String,
    pub name: String,
    pub endpoint: String,
    pub pairing_token: Option<String>,
    pub auth_token: Option<String>,
    pub paired_workspace: Option<String>,
    pub temporary: bool,
    pub hosted: bool,
    pub invite: Option<String>,
    /// A saved SSH system to tunnel to first (`ssh.systemId`).
    pub system: Option<String>,
}

impl Selection {
    pub fn local() -> Selection { Selection { id: "local".into(), name: "Local Server".into(), ..Selection::default() } }
    pub fn is_local(&self) -> bool { self.id == "local" }
}

/// The Add / Edit Server form's operation (`serverFormOperation` + the native `work`).
#[derive(Clone, Debug, PartialEq)]
pub enum Operation {
    /// Save (add or update) a server to join.
    Save { id: Option<String>, address: String, name: String, password: String },
    /// Host the project folder on this machine (saved, relaunchable).
    Host { directory: String, name: String, password: String },
    /// Host a Fast Server (OpenTunnel, temporary; password required).
    HostFast { directory: String, name: String, password: String },
    /// Join a Fast Server invite (temporary).
    JoinFast { address: String, name: String, password: String },
}

fn optional(value: &str) -> Option<&str> { Some(value).filter(|v| !v.is_empty()) }

/// A saved SSH system (`ssh.systems.list`).
#[derive(Clone, Debug, PartialEq)]
pub struct SystemEntry {
    pub id: String,
    pub name: String,
    pub target: String,
    pub enabled: bool,
}

/// A verified connection, ready to switch to.
pub struct Connected {
    pub selection: Selection,
    /// `None` dials the local daemon again.
    pub target: Option<Target>,
    /// The workspace to open there: the SSH home workspace (created), else the daemon's choice.
    pub workspace: Option<(String, String)>,
    /// The SSH tunnel; dropping it closes the connection.
    pub tunnel: Option<Tunnel>,
}

fn join_fast(address: String, name: String, password: String) -> Result<Selection, String> {
    let join = crate::fast_servers::normalize_fast_join(address, optional(&password).map(str::to_owned))?;
    if join.token.as_ref().is_none_or(|t| t.trim().is_empty()) {
        return Err("Enter the host's password or an invite containing access".into());
    }
    let id = format!("fast-{}", uuid::Uuid::new_v4());
    Ok(Selection { id, name: optional(&name).map(str::to_owned).unwrap_or(join.name), endpoint: join.endpoint,
        pairing_token: join.token.clone(), auth_token: join.token, temporary: true, ..Selection::default() })
}