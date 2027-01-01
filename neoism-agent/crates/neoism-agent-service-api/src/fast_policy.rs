//! Fail-closed WebSocket policy for temporary Fast Servers.
//! This scopes file/control APIs, NOT shell/agent execution. Fast collaborators
//! are trusted to run code with the host user's privileges.
use crate::service_envelope::ServiceClientMessage;
use neoism_protocol::{
    editor::EditorClientMessage, files::FilesClientMessage,
    workspace::WorkspaceClientMessage,
};
use serde_json::Value;
use std::path::{Component, Path};

/// Validate and reserialize a service envelope. Unknown/administrative planes
/// and raw legacy PTY frames are rejected. Hello credentials are replaced only
/// AFTER the ingress authenticated the upgrade with its separate guest secret.
pub fn filter_frame(
    text: &str,
    root: &Path,
    daemon_token: &str,
) -> Result<String, String> {
    if text.len() > 4 * 1024 * 1024 {
        return Err("Fast Server frame too large".into());
    }
    let mut envelope: ServiceClientMessage =
        serde_json::from_str(text).map_err(|_| "Invalid Fast Server service frame")?;
    match &mut envelope {
        ServiceClientMessage::Workspace { message, .. } => {
            use WorkspaceClientMessage::*;
            match message {
                Hello { token, .. } => *token = Some(daemon_token.to_owned()),
                ListProjectRoots
                | SwitchProjectRoot { .. }
                | GetProjectRootInfo { .. }
                | ListSessions
                | SwitchSession { .. }
                | NewSession { .. }
                | CloseSession { .. }
                | GetSessionState { .. }
                | SetCwd { .. }
                | RenameSession { .. }
                | BindEditorSurface { .. }
                | ListEditorSurfaces
                | CloseEditorSurface { .. }
                | ListWindows
                | PaneLayoutOp { .. }
                | PublishPaneLayout { .. }
                | Ping { .. }
                | RequestFullSnapshot { .. }
                | GetWorkplacePreferences { .. }
                | SetWorkplacePreferences { .. }
                | ListHosts
                | ListHostWorkspaces { .. }
                | ListWorkspaceTabs { .. }
                | RequestHostWorkspaceTree
                | ResolveInitialWorkspace { .. }
                | SwitchHostWorkspace { .. }
                | SubscribeWorkspace { .. }
                | UnsubscribeWorkspace { .. }
                | PublishWorkspaceTabs { .. } => {}
                _ => {
                    return Err(
                        "Workspace administration is not available on Fast Servers"
                            .into(),
                    )
                }
            }
        }
        ServiceClientMessage::Files {
            message,
            workspace_root,
            ..
        } => {
            if matches!(
                message,
                FilesClientMessage::ListBrowserLocations
                    | FilesClientMessage::BrowserListDir { .. }
                    | FilesClientMessage::BrowserStat { .. }
                    | FilesClientMessage::BrowserReadFile { .. }
                    | FilesClientMessage::ReadShellHistory { .. }
            ) {
                return Err(
                    "Host browser/history is not available on Fast Servers".into()
                );
            }
            scope_root(workspace_root, root)?;
            if let FilesClientMessage::CreateFile { dir, name }
            | FilesClientMessage::CreateDir { dir, name } = message
            {
                // Wire names are basenames, never paths (reject both platform
                // separators even on Unix). Check the actual destination too:
                // create/write may follow an already-existing leaf symlink.
                let mut components = Path::new(name).components();
                if name.contains(['/', '\\'])
                    || !matches!(components.next(), Some(Component::Normal(_)))
                    || components.next().is_some()
                {
                    return Err(
                        "Fast Server creation requires one normal filename component"
                            .into(),
                    );
                }
                let destination = Path::new(dir).join(name);
                check_path(
                    destination.to_str().ok_or("Invalid Fast Server filename")?,
                    root,
                )?;
            }
        }
        ServiceClientMessage::Database { workspace_root, message, .. } => {
            scope_root(workspace_root, root)?;
            check_path(message.path(), root)?;
            // Row records may legitimately contain columns named path/cwd/to.
            // They are bound SQL data, not host paths; do not run the generic
            // recursive field-name scanner over them.
            return serde_json::to_string(&envelope).map_err(|e| e.to_string());
        }
        ServiceClientMessage::Git { workspace_root, .. }
        | ServiceClientMessage::Search { workspace_root, .. } => {
            scope_root(workspace_root, root)?
        }
        ServiceClientMessage::Editor {
            message,
            workspace_root,
            ..
        } => {
            if matches!(message, EditorClientMessage::PluginResource { .. }) {
                return Err("Plugin resources are not available on Fast Servers".into());
            }
            scope_root(workspace_root, root)?;
        }
        ServiceClientMessage::Pty { message, .. } => {
            if let neoism_protocol::pty::ClientMessage::CreatePty { cwd, .. } = message {
                if cwd.is_none() {
                    *cwd = Some(root.to_string_lossy().into_owned());
                }
            }
        }
        ServiceClientMessage::Crdt { .. }
        | ServiceClientMessage::CursorOverlay { .. }
        | ServiceClientMessage::Diagnostics { .. } => {}
        _ => return Err("This service plane is not available on Fast Servers".into()),
    }
    let value = serde_json::to_value(envelope).map_err(|e| e.to_string())?;
    check_paths(&value, root)?;
    serde_json::to_string(&value).map_err(|e| e.to_string())
}

fn scope_root(supplied: &mut Option<String>, root: &Path) -> Result<(), String> {
    if let Some(path) = supplied.as_deref().filter(|s| !s.is_empty()) {
        if Path::new(path) != root {
            return Err("Fast Server workspace root cannot be changed".into());
        }
    }
    *supplied = Some(root.to_string_lossy().into_owned());
    Ok(())
}

fn check_paths(value: &Value, root: &Path) -> Result<(), String> {
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                if matches!(
                    key.as_str(),
                    "path"
                        | "paths"
                        | "cwd"
                        | "directory"
                        | "dir"
                        | "from"
                        | "to"
                        | "root_dir"
                        | "workspace_root"
                ) {
                    check_path_values(value, root)?;
                } else if key == "buffer_id" {
                    if let Some(path) =
                        value.as_str().and_then(|s| s.strip_prefix("file://"))
                    {
                        check_path(path, root)?;
                    }
                } else {
                    check_paths(value, root)?;
                }
            }
        }
        Value::Array(values) => {
            for value in values {
                check_paths(value, root)?;
            }
        }
        _ => {}
    }
    Ok(())
}
fn check_path_values(value: &Value, root: &Path) -> Result<(), String> {
    match value {
        Value::String(path) => check_path(path, root),
        Value::Array(paths) => {
            for path in paths {
                check_path_values(path, root)?;
            }
            Ok(())
        }
        Value::Null => Ok(()),
        _ => Err("Invalid Fast Server path".into()),
    }
}
fn check_path(path: &str, root: &Path) -> Result<(), String> {
    let path = Path::new(path);
    if path.components().any(|c| {
        matches!(c, Component::ParentDir)
            || matches!(c, Component::Prefix(_)) && !path.is_absolute()
    }) {
        return Err("Fast Server paths may not traverse outside the shared root".into());
    }
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        root.join(path)
    };
    if !absolute.starts_with(root) {
        return Err("Path is outside the Fast Server root".into());
    }
    // Resolve existing ancestors too, so new files cannot be created through
    // a symlink to an unshared directory. Not a sandbox or a defense against
    // hostile collaborators racing symlinks using their trusted shell access.
    let mut ancestor = absolute.as_path();
    loop {
        match std::fs::symlink_metadata(ancestor) {
            Ok(_) => {
                let canonical = canonicalize(ancestor)
                    .map_err(|_| "Unresolvable Fast Server path")?;
                if !canonical.starts_with(root) {
                    return Err("Symlink escapes the Fast Server root".into());
                }
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                ancestor = ancestor.parent().ok_or("Invalid Fast Server path")?;
            }
            Err(_) => return Err("Unresolvable Fast Server path".into()),
        }
    }
    Ok(())
}

fn canonicalize(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
 #[cfg(windows)] { dunce::canonicalize(path) }
 #[cfg(not(windows))] { std::fs::canonicalize(path) }
}
