//! In-process subscription transport for a daemon hosting its own agent server.
//! Only the router is shared. Each reader still gets its own authenticated
//! session/family filter and atomic baseline on the server's ordered event bus.

use axum::{body::Body, http::Request, Router};
use futures::StreamExt;
use std::{collections::BTreeMap, net::SocketAddr, sync::Mutex};
use tokio::sync::watch;
use tower::ServiceExt;

static LISTENERS: Mutex<BTreeMap<SocketAddr, (Router, watch::Receiver<()>)>> =
    Mutex::new(BTreeMap::new());

pub(crate) struct Registration(SocketAddr, watch::Sender<()>);

pub(crate) fn register(addr: SocketAddr, router: &Router) -> Option<Registration> {
    if !addr.ip().is_loopback() { return None; }
    let (close, closed) = watch::channel(());
    LISTENERS.lock().unwrap().insert(addr, (router.clone(), closed));
    Some(Registration(addr, close))
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut all = LISTENERS.lock().unwrap();
        if all.get(&self.0).is_some_and(|(_, rx)| rx.same_channel(&self.1.subscribe())) {
            all.remove(&self.0);
        }
        // Dropping the only sender ends all streams for this generation, even
        // if a listener supervisor is cancelled and never reaches shutdown.
    }
}

/// Return `None` for external listeners. Never retry a local denial over TCP.
pub async fn local_event_response(request: &reqwest::Request) -> Option<reqwest::Response> {
    let url = request.url();
    if request.method() != reqwest::Method::GET || url.scheme() != "http"
        || !url.username().is_empty() || url.password().is_some() || url.fragment().is_some()
        || !matches!(url.path(), "/v2/events" | "/v2/session-catalog/events") {
        return None;
    }
    let host = url.host_str()?;
    let ip = match host {
        "127.0.0.1" | "localhost" => std::net::Ipv4Addr::LOCALHOST.into(),
        "[::1]" => std::net::Ipv6Addr::LOCALHOST.into(),
        _ => return None,
    };
    let addr = SocketAddr::new(ip, url.port_or_known_default()?);
    let (router, mut closed) = LISTENERS.lock().unwrap().get(&addr)?.clone();
    let uri = url.as_str().parse::<axum::http::Uri>().ok()?;
    let mut req = Request::get(uri.path_and_query()?.as_str()).body(Body::empty()).ok()?;
    *req.headers_mut() = request.headers().clone();
    req.headers_mut().insert(axum::http::header::HOST, uri.authority()?.as_str().parse().ok()?);
    let response = tokio::select! {
        biased;
        _ = closed.changed() => return Some(axum::http::Response::builder().status(503).body(reqwest::Body::default()).ok()?.into()),
        Ok(response) = router.oneshot(req) => response,
    };
    Some(response.map(|body| reqwest::Body::wrap_stream(
        body.into_data_stream().take_until(async move { let _ = closed.changed().await; }),
    )).into())
}