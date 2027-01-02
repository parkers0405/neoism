//! The local desktop asks its already-running daemon to enable the phone plane.
use super::*;

#[derive(Clone)]
struct Control {
    local_key: Digest32,
    service: Arc<tokio::sync::Mutex<Service>>,
}

enum Service {
    Configured(MobileState),
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    Automatic(crate::server::AppState, Option<(MobileState, Listener)>),
}

impl Control {
    fn new(service: Service) -> anyhow::Result<Self> {
        let key = std::env::var(crate::daemon_token::DAEMON_TOKEN_ENV)?;
        anyhow::ensure!(!key.trim().is_empty(), "missing local daemon credential");
        Ok(Self { local_key: digest(&key), service: Arc::new(tokio::sync::Mutex::new(service)) })
    }

    fn allowed(&self, peer: Option<ConnectInfo<SocketAddr>>, headers: &HeaderMap) -> bool {
        peer.is_none_or(|ConnectInfo(addr)| addr.ip().is_loopback()) && !headers.contains_key(header::ORIGIN)
            && extract_bearer(headers).is_some_and(|key| bool::from(self.local_key.ct_eq(&digest(&key))))
    }

    async fn ready(&self) -> anyhow::Result<MobileState> {
        match &mut *self.service.lock().await {
            Service::Configured(state) => Ok(state.clone()),
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            Service::Automatic(host, slot) => {
                if let Some((state, _)) = slot { return Ok(state.clone()); }
                let config = provision::provision().await?;
                let (state, listener) = listen(host.clone(), config.addr, config.origin, self.local_key, &config.cert, &config.key, config.ca.as_deref(), true).await?;
                let marker = enabled_file();
                std::fs::create_dir_all(marker.parent().unwrap())?;
                std::fs::write(marker, b"enabled\n")?;
                *slot = Some((state.clone(), listener));
                Ok(state)
            }
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct QuickInviteBody {
    file_scope: Option<FileScope>,
    #[serde(default)]
    workspace: bool,
}

async fn quick_invite(State(control): State<Control>, peer: Option<ConnectInfo<SocketAddr>>, headers: HeaderMap, body: axum::body::Bytes) -> Result<Response, StatusCode> {
    if !control.allowed(peer, &headers) { return Err(StatusCode::FORBIDDEN); }
    let body: QuickInviteBody = if body.is_empty() { QuickInviteBody::default() } else {
        serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?
    };
    let file_scope = if let Some(scope) = body.file_scope {
        Some(tokio::task::spawn_blocking(move || match scope {
            FileScope::Directory { path } => FileScope::workspace_default(FsPath::new(&path)),
            explicit @ FileScope::System { .. } => explicit.validate(),
        }).await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .ok_or(StatusCode::BAD_REQUEST)?)
    } else { None };
    match control.ready().await {
        Ok(state) => mint_invite(&state, "", file_scope, body.workspace).await,
        Err(error) => {
            tracing::warn!(%error, "phone pairing unavailable");
            let hint = if error.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::AddrInUse) {
                "Could not allocate a private phone port. Try again once a local port is available."
            } else {
                "Could not start private phone access. Make sure Tailscale is installed and connected on this computer, then try again."
            };
            Ok((StatusCode::SERVICE_UNAVAILABLE, private_json(serde_json::json!({"error": hint}))).into_response())
        }
    }
}

/// Local projection only. Reading Settings must never provision a listener or
/// expose a credential, root, address or arbitrary claimant text.
async fn link_status(State(control): State<Control>, peer: Option<ConnectInfo<SocketAddr>>, headers: HeaderMap) -> Result<Response, StatusCode> {
    if !control.allowed(peer, &headers) { return Err(StatusCode::FORBIDDEN); }
    let state = match &*control.service.lock().await {
        Service::Configured(state) => Some(state.clone()),
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        Service::Automatic(_, Some((state, _))) => Some(state.clone()),
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        Service::Automatic(_, None) => {
            if tokio::fs::try_exists(enabled_file()).await.unwrap_or(true) { return Err(StatusCode::SERVICE_UNAVAILABLE); }
            None
        }
    };
    let mut incoming = Vec::new();
    if let Some(state) = state {
        for device in state.credentials.lock().devices.values() {
            let Some(alive) = &device.alive else { continue };
            if !device.workspace { continue; }
            let platform = match device.info.device_label.as_str() {
                "Neoism Desktop (macOS)" => Some("macOS"),
                "Neoism Desktop (Windows)" => Some("Windows"),
                "Neoism Desktop (Linux)" => Some("Linux"),
                _ => None,
            };
            incoming.push(serde_json::json!({
                "id": device.info.device_id, "platform": platform, "active": alive.receiver_count() > 0,
            }));
        }
    }
    // Only the initiating side knows the full intersection. Missing, stale
    // and interrupted rounds are not evidence of zero matching checkouts.
    use neoism_protocol::sync_progress::State as Phase;
    let rounds = crate::sync_progress::PROJECTS.read_at(Instant::now());
    let no_matches = !rounds.is_empty() && rounds.iter().all(|r|
        r.state == Phase::Observed && r.progress.matching == Some(0));
    Ok(private_json(serde_json::json!({"incoming_workspaces": incoming, "no_matches": no_matches})))
}

fn routes() -> Router<Control> {
    Router::new().route("/mobile-device/quick-invite", post(quick_invite))
        .route("/mobile-device/link-status", get(link_status)).layer(DefaultBodyLimit::max(4096))
}

pub(super) fn configured(state: MobileState) -> anyhow::Result<Router> {
    Ok(routes().with_state(Control::new(Service::Configured(state))?))
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn enabled_file() -> std::path::PathBuf { crate::auth::data_dir().join("phone-access.enabled") }

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
async fn active(control: Control, peer: Option<ConnectInfo<SocketAddr>>, headers: &HeaderMap) -> Result<MobileState, StatusCode> {
    if !control.allowed(peer, headers) { return Err(StatusCode::FORBIDDEN); }
    match &*control.service.lock().await {
        Service::Automatic(_, Some((state, _))) => Ok(state.clone()),
        _ => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub(super) fn automatic(host: crate::server::AppState) -> anyhow::Result<(Router, Listener)> {
    let control = Control::new(Service::Automatic(host, None))?;
    let restore = control.clone();
    let task = tokio::spawn(async move {
        if !enabled_file().is_file() { return; }
        // The VPN may come up after the daemon during an update or login. A
        // disconnected tailnet must never prevent the main workspace starting.
        loop {
            match restore.ready().await {
                Ok(_) => return,
                Err(error) => tracing::debug!(%error, "waiting to restore private phone access"),
            }
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
    });
    let router = routes().route("/mobile-device/devices", get(|State(c), p: Option<ConnectInfo<SocketAddr>>, h: HeaderMap| async move {
        devices(State(active(c, p, &h).await?), p, h).await
    })).route("/mobile-device/devices/:id", delete(|State(c), p: Option<ConnectInfo<SocketAddr>>, h: HeaderMap, id: Path<Uuid>| async move {
        match active(c, p, &h).await { Ok(state) => revoke(State(state), p, h, id).await, Err(code) => code }
    })).with_state(control);
    Ok((router, Listener(task)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{SinkExt, StreamExt};
    use serde_json::{json, Value};
    use tokio_tungstenite::{connect_async, tungstenite::{client::IntoClientRequest, Message as Frame}};

    #[tokio::test]
    async fn workspace_requires_both_opt_ins_and_revokes_live_and_persistent_access() {
        use super::super::tests::{serve, state};
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("selected");
        fs::create_dir(&folder).unwrap();
        let registry = temp.path().join("registry");
        let mut mobile = state();
        mobile.credentials = Arc::new(Mutex::new(Credentials::open(&registry).unwrap()));
        let control = Control {
            local_key: digest("local"),
            service: Arc::new(tokio::sync::Mutex::new(Service::Configured(mobile.clone()))),
        };
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, "Bearer local".parse().unwrap());
        assert!(!control.allowed(Some(ConnectInfo("192.0.2.1:443".parse().unwrap())), &headers));
        let host = super::super::tests::isolated_host(temp.path());
        let (local, local_task) = serve(routes().with_state(control)).await;
        let (remote, remote_task) = serve(phone_router(mobile.clone()).merge(workspace_router(mobile.clone(), host.clone()))).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let mint = format!("http://{local}/mobile-device/quick-invite");
        let claim = format!("http://{remote}/mobile-device/claim");
        let ws = format!("ws://{remote}/mobile-device/workspace");
        let connect = |token: &str| {
            let mut req = ws.as_str().into_client_request().unwrap();
            req.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
            connect_async(req)
        };
        assert_eq!(http.post(&mint).json(&json!({"workspace":true})).send().await.unwrap().status(), 403);
        let old = {
            let mut creds = mobile.credentials.lock();
            let now = Instant::now();
            let code = creds.mint("", now, None).unwrap();
            creds.claim(&code, "desktop".into(), "", now).unwrap()
        };
        let mut denied = vec![old, "local".into()];
        let mut full = String::new();
        for (grant, request) in [(true, true), (false, true), (true, false)] {
            let mut body = json!({"file_scope":{"kind":"directory","path":folder}});
            if grant { body["workspace"] = json!(true); }
            let invite: Value = http.post(&mint).bearer_auth("local").json(&body).send().await.unwrap()
                .error_for_status().unwrap().json().await.unwrap();
            assert_eq!(invite["workspace_granted"].as_bool(), grant.then_some(true));
            let link = Url::parse(invite["invite"].as_str().unwrap()).unwrap();
            let code = link.query_pairs().find(|(k, _)| k == "code").unwrap().1;
            let mut body = json!({"code":code,"device_label":"Rune desktop"});
            if request { body["workspace"] = json!(true); }
            let reply: Value = http.post(&claim).json(&body).send().await.unwrap()
                .error_for_status().unwrap().json().await.unwrap();
            let token = reply["token"].as_str().unwrap().to_owned();
            if grant && request {
                assert_eq!(reply["workspace_root"], json!(folder.canonicalize().unwrap()));
                full = token;
            } else {
                assert_eq!(reply, json!({"token":token}));
                denied.push(token);
            }
        }
        // Reload after subsequent scoped writes to exercise both persistence paths.
        *mobile.credentials.lock() = Credentials::default();
        *mobile.credentials.lock() = Credentials::open(&registry).unwrap();
        for token in denied { assert!(connect(&token).await.is_err()); }
        assert!(connect_async(ws.as_str()).await.is_err());
        assert!(connect_async(format!("{ws}?token={full}")).await.is_err());
        let (other, other_task) = serve(workspace_router(state(), host)).await;
        let mut req = format!("ws://{other}/mobile-device/workspace").into_client_request().unwrap();
        req.headers_mut().insert("authorization", format!("Bearer {full}").parse().unwrap());
        assert!(connect_async(req).await.is_err());
        other_task.abort();
        let (mut socket, _) = connect(&full).await.unwrap();
        for (id, message) in [(1, json!({"Hello":{}})), (2, json!("ListProjectRoots"))] {
            socket.send(Frame::Text(json!({"Workspace":{"request_id":id,"message":message}}).to_string().into())).await.unwrap();
            let reply = timeout(Duration::from_secs(5), async {
                loop {
                    let frame = socket.next().await.unwrap().unwrap();
                    let reply: Value = serde_json::from_slice(&frame.into_data()).unwrap();
                    if reply["WorkspaceReply"]["request_id"] == id { break reply["WorkspaceReply"]["message"].clone(); }
                }
            }).await.unwrap();
            if id == 1 { assert_eq!(reply["HelloAck"]["accepted"], true); }
            else { assert_eq!(reply["ProjectRootList"]["project_roots"], json!([])); }
        }
        let id = mobile.credentials.lock().devices[&digest(&full)].info.device_id;
        assert!(mobile.credentials.lock().revoke(id).unwrap());
        timeout(Duration::from_secs(3), async {
            while let Some(Ok(frame)) = socket.next().await { if frame.is_close() { break; } }
        }).await.unwrap();
        assert!(connect(&full).await.is_err());
        *mobile.credentials.lock() = Credentials::default();
        assert!(Credentials::open(&registry).unwrap().authenticate(&full).is_none());
        local_task.abort();
        remote_task.abort();
    }

    #[tokio::test]
    async fn scoped_quick_invite_advertises_and_enforces_only_its_root() {
        use super::super::tests::{serve, state};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("shared");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("note.txt"), b"hi").unwrap();
        fs::write(temp.path().join("secret.txt"), b"private").unwrap();

        let mut state = state();
        state.workspace_root = root.clone();
        // A real pre-policy on-disk pair: no scope field and no new claim.
        let registry_root = temp.path().join("registry");
        let mut registry = Credentials::open(&registry_root).unwrap();
        let now = Instant::now();
        let old_code = registry.mint("", now, None).unwrap();
        let old_token = registry.claim(&old_code, "old desktop or iOS".into(), "", now).unwrap();
        drop(registry);
        state.credentials = Arc::new(Mutex::new(Credentials::open(&registry_root).unwrap()));
        #[cfg(unix)]
        std::os::unix::fs::symlink(temp.path().join("secret.txt"), root.join("escape")).unwrap();
        let control = Control { local_key: digest("desktop-secret"), service: Arc::new(tokio::sync::Mutex::new(Service::Configured(state.clone()))) };
        let (local, local_task) = serve(routes().with_state(control).merge(operator_router(state.clone()))).await;
        let (phone, phone_task) = serve(phone_router(state)).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let mint = || http.post(format!("http://{local}/mobile-device/quick-invite")).bearer_auth("desktop-secret");
        for invalid in [
            json!({"kind":"directory","path":"relative"}),
            json!({"kind":"directory","path":root.join("note.txt")}),
            json!({"kind":"system","path":root}),
            json!({"kind":"unknown","path":root}),
        ] {
            assert_eq!(mint().json(&json!({"file_scope": invalid})).send().await.unwrap().status(), 400);
        }
        let scoped_body = json!({"file_scope":{"kind":"directory","path":root}});
        let unscoped = mint().json(&json!({})).send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
        assert_eq!(unscoped["file_scope_granted"], true);
        let scoped = mint().json(&scoped_body).send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
        assert_eq!(scoped["file_scope_granted"], true);
        let link = Url::parse(scoped["invite"].as_str().unwrap()).unwrap();
        let code = link.query_pairs().find(|(key, _)| key == "code").unwrap().1;
        assert!(link.query_pairs().all(|(key, _)| key != "file_scope" && key != "path"));
        let claim = format!("http://{phone}/mobile-device/claim");
        assert_eq!(http.post(&claim).json(&json!({"code":code,"device_label":"phone","file_scope":{"kind":"directory","path":temp.path()}})).send().await.unwrap().status(), 422);
        let reply: Value = http.post(&claim).json(&json!({"code":code,"device_label":"phone"})).send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
        let unscoped_link = Url::parse(unscoped["invite"].as_str().unwrap()).unwrap();
        let unscoped_code = unscoped_link.query_pairs().find(|(key, _)| key == "code").unwrap().1;
        let default_reply: Value = http.post(&claim).json(&json!({"code":unscoped_code,"device_label":"legacy client"})).send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
        let ws = format!("ws://{phone}/mobile-device/session");
        assert!(connect_async(ws.as_str()).await.is_err());
        let (other, other_task) = serve(phone_router(super::super::tests::state())).await;
        let mut unrelated = format!("ws://{other}/mobile-device/session").into_client_request().unwrap();
        unrelated.headers_mut().insert("Authorization", format!("Bearer {old_token}").parse().unwrap());
        assert!(matches!(connect_async(unrelated).await,
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) if response.status() == 401));
        other_task.abort();
        for token in [old_token.as_str(), reply["token"].as_str().unwrap(), default_reply["token"].as_str().unwrap()] {
            let mut request = ws.as_str().into_client_request().unwrap();
            request.headers_mut().insert("Authorization", format!("Bearer {token}").parse().unwrap());
            let (mut socket, _) = connect_async(request).await.unwrap();
            let frame = |value: Value| Frame::Text(value.to_string().into());
            let decode = |value: Frame| serde_json::from_str::<Value>(value.to_text().unwrap()).unwrap();
            socket.send(frame(json!({"Workspace":{"request_id":1,"message":{"Hello":{}}}}))).await.unwrap();
            assert_eq!(decode(socket.next().await.unwrap().unwrap())["WorkspaceReply"]["message"]["HelloAck"]["accepted"], true);
            assert_eq!(decode(socket.next().await.unwrap().unwrap()), json!({"FilesReply":{"request_id":0,"message":{"BrowserLocations":{"locations":[
                {"kind":"workspace","label":"Workspace","path":fs::canonicalize(&root).unwrap()}
            ]}}}}));

            for (id, command, variant) in [
                (2, json!({"ListDir":{"path":""}}), "DirListing"),
                (3, json!({"ReadFile":{"path":"note.txt"}}), "FileContent"),
                (4, json!({"ReadFile":{"path":"secret.txt"}}), "Error"),
                (5, json!({"ReadFile":{"path":"../secret.txt"}}), "Error"),
                (7, json!({"ReadFile":{"path":"escape"}}), "Error"),
                (8, json!({"ReadFile":{"path":temp.path().join("secret.txt")}}), "Error"),
            ] {
                socket.send(frame(json!({"Files":{"request_id":id,"workspace_root":temp.path(),"message":command}}))).await.unwrap();
                let reply = decode(socket.next().await.unwrap().unwrap());
                assert_eq!(reply["FilesReply"]["request_id"], id);
                let payload = &reply["FilesReply"]["message"][variant];
                assert!(payload.is_object(), "unexpected reply: {reply}");
                if id == 2 { assert!(payload["entries"].as_array().unwrap().iter().any(|e| e["name"] == "note.txt")); }
                if id == 3 { assert_eq!(payload["bytes"], json!([104, 105])); }
            }
            for command in [json!({"Delete":{"path":"note.txt"}}), json!({"WriteFile":{"path":"note.txt","bytes":[0]}}), json!({"BrowserReadFile":{"path":root.join("note.txt")}}), json!("ListBrowserLocations")] {
                socket.send(frame(json!({"Files":{"request_id":6,"message":command}}))).await.unwrap();
                let reply = decode(socket.next().await.unwrap().unwrap());
                assert_eq!(reply["FilesReply"]["request_id"], 6);
                assert!(reply["FilesReply"]["message"]["Error"].is_object());
            }
            assert_eq!(fs::read(root.join("note.txt")).unwrap(), b"hi");
            socket.close(None).await.unwrap();
            let _ = timeout(Duration::from_secs(2), socket.next()).await.unwrap();
        }
        local_task.abort();
        phone_task.abort();
    }

    #[tokio::test]
    async fn local_qr_authorizes_one_passwordless_claim_not_a_legacy_invite() {
        use super::super::tests::{serve, state};
        let state = state();
        let control = Control { local_key: digest("desktop-secret"), service: Arc::new(tokio::sync::Mutex::new(Service::Configured(state.clone()))) };
        let (local, _local_task) = serve(routes().with_state(control).merge(operator_router(state.clone()))).await;
        let (phone, _phone_task) = serve(phone_router(state)).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let mint = format!("http://{local}/mobile-device/quick-invite");
        let claim = format!("http://{phone}/mobile-device/claim");
        assert_eq!(http.post(&mint).send().await.unwrap().status(), 403);
        assert_eq!(http.post(&mint).bearer_auth("desktop-secret").header("Origin", "https://example.invalid").send().await.unwrap().status(), 403);
        assert_eq!(http.post(format!("http://{phone}/mobile-device/quick-invite")).send().await.unwrap().status(), 404);
        let qr: Value = http.post(mint).bearer_auth("desktop-secret").send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
        let fields = |qr: Value| Url::parse(qr["invite"].as_str().unwrap()).unwrap().query_pairs().into_owned().collect::<HashMap<_, _>>();
        let quick = fields(qr);
        assert_eq!(quick["v"], "2");
        let body = json!({"code":quick["code"], "device_label":"phone"});
        assert_eq!(http.post(&claim).json(&body).send().await.unwrap().status(), 200);
        assert_eq!(http.post(&claim).json(&body).send().await.unwrap().status(), 401);
        let legacy = http.post(format!("http://{local}/mobile-device/invite")).bearer_auth("operator-test-key").json(&json!({"password":"separate secret"})).send().await.unwrap().json().await.unwrap();
        let body = json!({"code":fields(legacy)["code"], "device_label":"phone"});
        assert_eq!(http.post(&claim).json(&body).send().await.unwrap().status(), 401);
    }
}