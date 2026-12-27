//! Client only. Paired devices are remembered by chat-first pairing, not the
//! desktop server registry. Temporary Fast Join credentials stay in memory.
use super::{Connected, HANDSHAKE, Operation, Selection, ServerEntry, SystemEntry, Target, join_fast};
use std::sync::Mutex;

const DESKTOP_ONLY: &str = "Server management and SSH require the desktop app";
static JOINS: Mutex<Vec<Selection>> = Mutex::new(Vec::new());

fn joins() -> std::sync::MutexGuard<'static, Vec<Selection>> {
    JOINS.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn list() -> Vec<ServerEntry> {
    joins().iter().map(|s| ServerEntry {
        id: s.id.clone(), name: s.name.clone(), address: s.endpoint.clone(),
        temporary: true, hosted: false, online: None,
    }).collect()
}

pub fn run(operation: Operation) -> Result<Selection, String> {
    let Operation::JoinFast { address, name, password } = operation else { return Err(DESKTOP_ONLY.into()) };
    let selection = join_fast(address, name, password)?;
    joins().push(selection.clone());
    Ok(selection)
}

pub fn resolve(id: &str) -> Result<Selection, String> {
    joins().iter().find(|s| s.id == id).cloned().ok_or_else(|| "Unknown server".into())
}

pub fn remove(id: &str) -> Result<(), String> {
    let mut entries = joins();
    let index = entries.iter().position(|s| s.id == id).ok_or("Unknown server")?;
    entries.remove(index);
    Ok(())
}

pub fn shutdown() { joins().clear(); }
pub fn invite(_: &str) -> Result<String, String> { Err(DESKTOP_ONLY.into()) }
pub fn systems() -> Vec<SystemEntry> { Vec::new() }
pub fn add_system(_: &str, _: &str) -> Result<SystemEntry, String> { Err(DESKTOP_ONLY.into()) }
pub fn remove_system(_: &str) -> Result<(), String> { Err(DESKTOP_ONLY.into()) }
pub fn set_system_enabled(_: &str, _: bool) -> Result<(), String> { Err(DESKTOP_ONLY.into()) }

pub fn dial(selection: Selection) -> Result<Connected, String> {
    if selection.is_local() || selection.hosted || selection.system.is_some() || selection.endpoint.is_empty() {
        return Err("Select a paired remote workspace".into());
    }
    let target = Target { url: selection.endpoint.clone(), auth_token: selection.auth_token.clone(), pairing_token: selection.pairing_token.clone() };
    crate::daemon::probe(&target, HANDSHAKE)?;
    Ok(Connected { selection, target: Some(target), workspace: None, tunnel: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_only() {
        assert!(dial(Selection::local()).is_err());
        assert!(dial(Selection { system: Some("box".into()), ..Default::default() }).is_err());
        assert!(run(Operation::HostFast { directory: "/".into(), name: String::new(), password: "pw".into() }).is_err());
        let joined = run(Operation::JoinFast {
            address: format!("https://example.invalid/#neoism-fast={}", "a".repeat(64)),
            name: String::new(), password: String::new(),
        }).unwrap();
        assert_eq!(joined.endpoint, "wss://example.invalid/session");
        assert_eq!(joined.auth_token, Some("a".repeat(64)));
        remove(&joined.id).unwrap();
        assert!(resolve(&joined.id).is_err());
    }
}