use tokio::sync::{Semaphore, SemaphorePermit};

pub(crate) fn loopback_agent(base: &str) -> bool {
    reqwest::Url::parse(base).ok().is_some_and(|url| {
        matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
    })
}

/// Keep admission through body consumption, not just until headers arrive.
pub(super) struct JsonResponse {
    pub(super) response: reqwest::Response,
    pub(super) slot: Option<SemaphorePermit<'static>>,
}

impl JsonResponse {
    pub(super) fn status(&self) -> reqwest::StatusCode {
        self.response.status()
    }

    pub(super) async fn json<T: serde::de::DeserializeOwned>(self) -> reqwest::Result<T> {
        self.response.json().await
    }
}

/// A loopback HTTP/1 connection costs two descriptors when we host both ends.
/// Share budgets across all transports and workspaces, never their responses or
/// credentials. Leave room for live streams, the idle pool and native tools.
pub(crate) async fn local_request_slot(
    base: &str,
    path: &str,
    read: bool,
) -> Option<SemaphorePermit<'static>> {
    static READS: Semaphore = Semaphore::const_new(16);
    static WRITES: Semaphore = Semaphore::const_new(8);
    static CONTROL: Semaphore = Semaphore::const_new(4);
    static ATTACH: Semaphore = Semaphore::const_new(4);

    if !loopback_agent(base) {
        return None;
    }
    let path = path
        .trim_start_matches('/')
        .split('?')
        .next()
        .unwrap_or_default();
    let slots = if read
        && matches!(
            path,
            "v2/health" | "global/health" | "v2/events" | "v2/session-catalog/events"
        ) {
        &ATTACH
    } else if !read && (path.starts_with("v2/interactions/") || path.ends_with("/abort"))
    {
        &CONTROL
    } else if read {
        &READS
    } else {
        &WRITES
    };
    Some(
        slots
            .acquire()
            .await
            .expect("static semaphore never closed"),
    )
}
