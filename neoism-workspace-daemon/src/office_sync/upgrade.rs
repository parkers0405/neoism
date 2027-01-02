//! Replication-only desktop transports. Neither accepts a chat or handoff frame.
use super::*;
use crate::office_sync;
use std::sync::{LazyLock, Weak};

// Hold no credential open. Offline reads consult the same live registry as
// upgrades, including revocation and root validation after daemon restarts.
type Registry = (Weak<Mutex<Credentials>>, PathBuf);
static HOST: LazyLock<Mutex<Option<Registry>>> = LazyLock::new(Default::default);

pub(super) fn register(state: &MobileState) {
    *HOST.lock() = Some((Arc::downgrade(&state.credentials), state.workspace_root.clone()));
}

fn directory(file_scope: Option<FileScope>, root: &FsPath) -> Option<PathBuf> {
    let scope = match file_scope {
        Some(s) => s,
        None => FileScope::workspace_default(root)?,
    };
    let original = scope.path().to_owned();
    let scope = scope.validate()?;
    (scope.path() == original).then(|| PathBuf::from(original))
}

pub(crate) fn personal() -> Vec<(String, PathBuf)> {
    grants().into_iter().filter_map(|(id, path, grant)| grant.is_none().then_some((id, path))).collect()
}

pub(crate) fn grants() -> Vec<(String, PathBuf, Option<String>)> {
    let Some((weak, root)) = HOST.lock().clone() else { return vec![] };
    let Some(registry) = weak.upgrade() else { return vec![] };
    let grants: Vec<_> = registry.lock().devices.iter()
        .filter(|(_, d)| d.alive.is_some() && (!d.workspace || d.file_scope.is_some()))
        .map(|(hash, d)| (office_sync::peer_digest(hash), d.file_scope.clone(), d.workspace)).collect();
    grants.into_iter().filter_map(|(id, scope, workspace)| {
        let path = directory(scope, &root)?;
        let grant = workspace.then(|| format!("{:x}", Sha256::digest(path.to_string_lossy().as_bytes())));
        Some((id, path, grant))
    }).collect()
}

pub(super) async fn dispatch(
    State(state): State<MobileState>, source: Option<ConnectInfo<SocketAddr>>, uri: Uri, headers: HeaderMap, ws: WebSocketUpgrade,
) -> Result<Response, StatusCode> {
    let protocol = headers.get(header::SEC_WEBSOCKET_PROTOCOL);
    if !protocol.is_some_and(|p| p.as_bytes().starts_with(b"neoism.office-sync.")) {
        return upgrade(State(state), uri, headers, ws).await;
    }
    if uri.query().is_some() || !protocol.is_some_and(|p| p == office_sync::PROTOCOL) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let ip = source.ok_or(StatusCode::FORBIDDEN)?.0.ip();
    replication(state, ip, headers, ws, false).await
}

pub(super) async fn replication(
    state: MobileState, ip: std::net::IpAddr, headers: HeaderMap, ws: WebSocketUpgrade, workspace: bool,
) -> Result<Response, StatusCode> {
    let protocol = if workspace { office_sync::WORKSPACE_PROTOCOL } else { office_sync::PROTOCOL };
    let mut requested = headers.get_all(header::SEC_WEBSOCKET_PROTOCOL).iter();
    if !requested.next().is_some_and(|v| v == protocol) || requested.next().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let token = extract_bearer(&headers).ok_or(StatusCode::UNAUTHORIZED)?;
    let AuthenticatedDevice { mut alive, file_scope, .. } = state.credentials.lock().authenticate(&token)
        .filter(|d| d.workspace == workspace).ok_or(StatusCode::UNAUTHORIZED)?;
    let peer = office_sync::peer(&token);
    let v2 = workspace || headers.get(office_sync::VERSION).is_some_and(|v| v == "2");
    let permit = state.sessions.try_acquire_owned().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let root = state.workspace_root;
    let scope = tokio::task::spawn_blocking(move || {
        if !office_sync::enabled() || (workspace && file_scope.is_none()) { return None; }
        directory(file_scope, &root)
    }).await.ok().flatten().ok_or(StatusCode::FORBIDDEN)?;
    if !office_sync::desktop(ip).await { return Err(StatusCode::FORBIDDEN); }
    let mut response = ws.protocols([protocol]).max_message_size(office_sync::LIMIT)
        .max_frame_size(office_sync::LIMIT).on_upgrade(move |socket| async move {
            let _permit = permit;
            tokio::select! {
                biased;
                _ = alive.changed() => {},
                _ = office_sync::serve(socket, peer, scope, v2, workspace, ip) => {},
            }
        });
    if v2 && !workspace { response.headers_mut().insert(office_sync::VERSION, axum::http::HeaderValue::from_static("2")); }
    Ok(response)
}