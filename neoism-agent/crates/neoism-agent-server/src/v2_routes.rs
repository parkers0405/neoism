use std::collections::{BTreeMap, HashSet};
use std::convert::Infallible;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::Extension;
use axum::Json;
use futures_core::Stream;
use neoism_agent_core::{
    ApiMeta, CapabilityInfo, EventEnvelope, EventSubject, MessageId, MessageWithParts,
    Page, PageCursor, PluginManifestInfo, PromptPart, PromptRequest, SessionInfo,
    SessionRuntimeSnapshot, UserModel, API_VERSION, PLUGIN_API_VERSION,
};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::broadcast;

use crate::error::ApiError;
use crate::session_message_routes::{message_list, MessageListQuery};
use crate::session_queue::{
    publish_prompt_queue_changed,
    publish_prompt_queue_status,
};
use crate::state::AppState;
use crate::{
    ensure_session, filter_sessions, resolve_directory, InstanceQuery, SessionListQuery,
};

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct V2EventQuery {
    pub since: Option<u64>,
    pub limit: Option<usize>,
    pub tail: Option<bool>,
    pub session_id: Option<String>,
}

pub(crate) async fn v2_meta(
    State(state): State<AppState>,
    Query(query): Query<InstanceQuery>,
    headers: HeaderMap,
) -> Json<ApiMeta> {
    let directory = resolve_directory(query.directory, &headers);
    let snapshot = state.plugin_snapshot(&directory).await;
    Json(ApiMeta {
        api_version: API_VERSION.to_string(),
        server_version: env!("CARGO_PKG_VERSION").to_string(),
        plugin_api_version: PLUGIN_API_VERSION.to_string(),
        event_schema_version: "1.0.0".to_string(),
        part_schema_version: "1.0.0".to_string(),
        generation: snapshot.generation,
    })
}

pub(crate) async fn v2_capabilities(
    State(state): State<AppState>,
    Query(query): Query<crate::workflow::WorkflowQuery>,
    claims: Option<Extension<crate::caller::CallerClaims>>,
    headers: HeaderMap,
) -> Result<Json<Vec<CapabilityInfo>>, ApiError> {
    let directory = match query.scope {
        crate::workflow::WorkflowScope::Installation => {
            crate::workflow::installation_context(state.services())?
        }
        crate::workflow::WorkflowScope::Workspace => {
            resolve_directory(query.directory, &headers)
        }
    };
    let snapshot = state.plugin_snapshot(&directory).await;
    let mut capabilities = crate::plugins::capabilities(snapshot.as_ref());
    capabilities.push(CapabilityInfo {
        id: "neoism.providers.manage".into(),
        version: "1.0.0".into(),
        enabled: !claims.as_ref().is_some_and(|Extension(c)| {
            c.hosted
                && !(state.services().workspace_worker.is_some()
                    && c.resolved.as_ref().is_some_and(|resolved| {
                        resolved
                            .scopes
                            .iter()
                            .any(|scope| scope == "workspace:admin")
                    }))
                && !c.workspace_id.as_deref().is_some_and(|workspace_id| {
                    c.tenant_id == format!("workspace:{workspace_id}")
                })
        }),
        disableable: false,
        source: "server".into(),
        plugin_id: None,
        api_prefix: None,
        reason: None,
    });
    capabilities.push(CapabilityInfo {
        id: "neoism.resources.installation".into(),
        version: "1.0.0".into(),
        enabled: true,
        disableable: false,
        source: "server".into(),
        plugin_id: None,
        api_prefix: None,
        reason: None,
    });
    capabilities.push(CapabilityInfo {
        id: "neoism.identity".into(),
        version: "1.0.0".into(),
        enabled: !claims.as_ref().is_some_and(|Extension(c)| c.hosted),
        disableable: false,
        source: "server".into(),
        plugin_id: None,
        api_prefix: Some("/v2/identity".into()),
        reason: None,
    });
    let execution = claims
        .as_ref()
        .map(|Extension(claims)| claims.execution_policy())
        .unwrap_or(neoism_agent_service_api::ExecutionPolicy::NativeLocal);
    capabilities.push(CapabilityInfo {
        id: "neoism.execution.native".into(),
        version: "1.0.0".into(),
        enabled: !state.services().shared_control_plane()
            && state.services().workspace_worker.as_ref().is_none_or(|worker| worker.validate().is_ok())
            && matches!(execution, neoism_agent_service_api::ExecutionPolicy::NativeLocal),
        disableable: false,
        source: "runtime".into(),
        plugin_id: None,
        api_prefix: None,
        reason: Some("Processes execute only in the local runtime or its admitted workspace worker".into()),
    });
    capabilities.push(CapabilityInfo {
        id: "neoism.workspace.worker".into(),
        version: "1.0.0".into(),
        enabled: state.services().workspace_worker.is_some(),
        disableable: false,
        source: "runtime".into(),
        plugin_id: None,
        api_prefix: None,
        reason: Some("One isolated runtime owns one logical workspace".into()),
    });
    capabilities.push(CapabilityInfo {
        id: "neoism.sessions.control".into(),
        version: "1.0.0".into(),
        enabled: true,
        disableable: false,
        source: "server".into(),
        plugin_id: None,
        api_prefix: Some("/v2/sessions/{session_id}/control".into()),
        reason: Some(
            "Tenant-owned sessions support revision-guarded actor control leases".into(),
        ),
    });
    let shared_artifacts = state
        .services()
        .artifacts
        .as_ref()
        .is_some_and(|store| store.shared());
    capabilities.push(CapabilityInfo {
        id: "neoism.artifacts.shared".into(),
        version: "1.0.0".into(),
        enabled: !state.services().shared_control_plane() || shared_artifacts,
        disableable: false,
        source: state
            .services()
            .artifacts
            .as_ref()
            .map(|store| store.backend_name())
            .unwrap_or("local-filesystem")
            .into(),
        plugin_id: None,
        api_prefix: Some("/v2/artifacts".into()),
        reason: Some(
            "Hosted control planes require artifact bytes shared by every replica".into(),
        ),
    });
    capabilities.push(CapabilityInfo {
        id: "neoism.workflows.hosted".into(),
        version: "1.0.0".into(),
        enabled: !state.services().shared_control_plane(),
        disableable: false,
        source: "server".into(),
        plugin_id: Some("dev.neoism.workflows".into()),
        api_prefix: Some("/v2/plugins/dev.neoism.workflows".into()),
        reason: Some("Workflows run inside local runtimes and single-workspace workers, not shared control planes".into()),
    });
    if state.management_enabled() {
        capabilities.push(CapabilityInfo {
            id: crate::management::CAPABILITY.into(),
            version: "1.0.0".into(),
            enabled: true,
            disableable: false,
            source: "server".into(),
            plugin_id: None,
            api_prefix: Some("/v2/management".into()),
            reason: None,
        });
        capabilities.sort_by(|left, right| left.id.cmp(&right.id));
    }
    Ok(Json(capabilities))
}

pub(crate) async fn v2_plugins(
    State(state): State<AppState>,
    Query(query): Query<InstanceQuery>,
    headers: HeaderMap,
) -> Json<Vec<PluginManifestInfo>> {
    let directory = resolve_directory(query.directory, &headers);
    let snapshot = state.plugin_snapshot(&directory).await;
    Json(crate::plugins::manifests_with_packages(
        state.services(),
        &directory,
        snapshot.as_ref(),
    ))
}

pub(crate) async fn v2_plugin_lifecycle(
    State(state): State<AppState>,
    Query(query): Query<InstanceQuery>,
    headers: HeaderMap,
) -> Json<Vec<neoism_agent_plugin_api::PackageLifecycleInfo>> {
    let directory = resolve_directory(query.directory, &headers);
    let snapshot = state.plugin_snapshot(&directory).await;
    let mut lifecycle = crate::plugins::manifests_with_packages(
        state.services(),
        &directory,
        snapshot.as_ref(),
    )
    .into_iter()
    .filter_map(|manifest| {
        manifest
            .config
            .get("agentLifecycleInfo")
            .cloned()
            .and_then(|value| serde_json::from_value(value).ok())
    })
    .collect::<Vec<neoism_agent_plugin_api::PackageLifecycleInfo>>();
    let active_ids = state
        .scoped_plugin_snapshots(&directory)
        .await
        .into_iter()
        .flat_map(|snapshot| snapshot.manifests.clone())
        .filter(|manifest| manifest.active)
        .map(|manifest| manifest.id)
        .collect::<std::collections::BTreeSet<_>>();
    for package in &mut lifecycle {
        if active_ids.contains(&package.package_id) {
            package.state = neoism_agent_plugin_api::PackageLifecycleState::Active;
            package.lease_active = true;
        }
    }
    Json(lifecycle)
}

pub(crate) async fn v2_plugin(
    State(state): State<AppState>,
    Query(query): Query<InstanceQuery>,
    headers: HeaderMap,
    Path(plugin_id): Path<String>,
) -> Result<Json<PluginManifestInfo>, ApiError> {
    let directory = resolve_directory(query.directory, &headers);
    let snapshot = state.plugin_snapshot(&directory).await;
    let manifests = crate::plugins::manifests_with_packages(
        state.services(),
        &directory,
        snapshot.as_ref(),
    );
    manifests
        .into_iter()
        .find(|plugin| plugin.id == plugin_id)
        .map(Json)
        .ok_or_else(|| ApiError::not_found("Plugin not found"))
}

pub(crate) async fn v2_events(
    State(state): State<AppState>,
    claims: Option<Extension<crate::caller::CallerClaims>>,
    headers: HeaderMap,
    Query(query): Query<V2EventQuery>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let header_cursor = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    let explicit_cursor = query.since.or(header_cursor);
    let page_size = query.limit.unwrap_or(1_000).clamp(1, 5_000);
    let session_id = query.session_id;
    let credential_expiry = state.services().workspace_worker.as_ref().and_then(|_| {
        claims
            .as_ref()
            .and_then(|Extension(claims)| claims.resolved.as_ref())
            .and_then(|resolved| resolved.expires_at)
    });
    let system_workflow = claims
        .as_ref()
        .is_some_and(|Extension(c)| c.is_system_workflow());
    let tenant_id = claims.and_then(|Extension(claims)| {
        (claims.hosted || claims.tenant_id != "local").then_some(claims.tenant_id)
    });
    let family_root = match session_id.as_deref() {
        Some(requested) => match state.inner.store.get_session(requested).await {
            Ok(Some(session)) => {
                Some(crate::execution_activity::root_session_id(&state, &session).await)
            }
            _ => Some(requested.to_string()),
        },
        None => None,
    };
    // ONE ordered bus: every event — live token
    // deltas and committed part/message edges alike — is broadcast in publish
    // order by `AppState::publish{,_live,_committed}`. Delivering both kinds
    // from this single subscription is what keeps a committed reasoning/tool
    // part snapshot from ever overtaking (doubled text) or lagging behind
    // (out-of-order timeline rows) the deltas around it. Subscribe BEFORE the
    // catch-up replay so nothing slips between them.
    let (mut receiver, live_messages) = state.subscribe_with_messages();
    let mut session_family = if let Some(root) = family_root.as_deref() {
        Some(session_family_ids(&state, root).await)
    } else {
        None
    };
    // A cursor (`since` / Last-Event-ID) asks for durable catch-up first.
    // A live tail starts with the atomic in-memory baseline; REST supplies
    // completed history, never the missing prefix of an active response.
    let mut replay_from = if explicit_cursor.is_none() && query.tail.unwrap_or(false) {
        None
    } else {
        Some(explicit_cursor.unwrap_or(0))
    };
    // Retention may have pruned rows at or below the floor. Never answer an
    // older cursor with a silently incomplete replay: say so explicitly, then
    // start from the live baseline (tail clients) or the oldest retained row.
    let replay_floor = match state.inner.store.event_replay_floor().await {
        Ok(floor) => floor,
        Err(error) => {
            tracing::warn!(%error, "event replay floor unavailable; assuming full journal");
            0
        }
    };
    let replay_expired = replay_from
        .filter(|cursor| *cursor < replay_floor)
        .map(|requested| replay_expired_event(requested, replay_floor));
    if replay_expired.is_some() {
        replay_from = if query.tail.unwrap_or(false) { None } else { Some(replay_floor) };
    }
    let stream = async_stream::stream! {
        if let Some(expired) = replay_expired {
            yield Ok(v2_sse_event(expired));
        }
        let mut tenant_sessions = std::collections::HashMap::<String, bool>::new();
        let mut admitted_live_messages = Vec::new();
        for event in live_messages {
            if system_workflow && !system_workflow_event(&event) { continue; }
            if admit_tenant_event(
                &state,
                &event,
                tenant_id.as_deref(),
                &mut tenant_sessions,
            )
            .await
            {
                admitted_live_messages.push(event);
            }
        }
        let live_message_ids: HashSet<String> = admitted_live_messages
            .iter()
            .filter(|event| event.kind == neoism_agent_core::event_type::MESSAGE_UPDATED)
            .filter_map(|event| event.properties["info"]["id"].as_str().map(str::to_owned))
            .collect();
        // Events committed while the catch-up replay ran are yielded by the
        // replay AND buffered in the live subscription; remember replayed ids
        // so the buffered copies are skipped instead of duplicated.
        let mut replayed_ids: HashSet<String> = HashSet::new();
        let mut foreign_sessions: HashSet<String> = HashSet::new();
        if let Some(mut cursor) = replay_from {
            loop {
                // Read the global sequence when scoped, then filter in memory.
                // An exact `events.session_id = root` query excludes every
                // child and cannot represent the desktop's one-stream
                // session-family model.
                let replay = match state
                    .inner
                    .store
                    .list_events_after(
                        tenant_id
                            .as_deref()
                            .map(crate::state::TenantQueryScope::Tenant)
                            .unwrap_or(crate::state::TenantQueryScope::LocalAll),
                        cursor as i64,
                        page_size,
                        None,
                    )
                    .await
                {
                    Ok(events) => events,
                    Err(error) => {
                        tracing::warn!(%error, cursor, "event replay failed; closing stream for recovery");
                        return;
                    }
                };
                let replayed = replay.len();
                // Merge current descendants into connection-owned membership.
                // Missing members remain until their authoritative deletion
                // event is replayed: DB deletion can precede durable event
                // persistence.
                let next_family = if let Some(root) = family_root.as_deref() {
                    Some(session_family_ids(&state, root).await)
                } else {
                    None
                };
                if let (Some(family), Some(next)) = (session_family.as_mut(), next_family.as_ref()) {
                    family.extend(next.iter().cloned());
                }
                if session_family.is_none() {
                    session_family = next_family;
                }
                for event in replay {
                    cursor = event.seq.max(0) as u64;
                    if system_workflow && !system_workflow_event(&event.payload) { continue; }
                    // Only the replay TAIL can overlap the live buffer; keep
                    // the set bounded on huge `since=0` catch-ups by shedding
                    // older pages.
                    if replayed_ids.len() >= 16_384 {
                        replayed_ids.clear();
                    }
                    // The atomic live baseline supersedes durable edges for
                    // these unfinished messages. In particular, do not replay
                    // a final edge committed during catch-up and then dedupe
                    // its queued live copy after installing an older baseline.
                    if message_event_id(&event.payload)
                        .is_some_and(|id| live_message_ids.contains(id))
                    {
                        continue;
                    }
                    replayed_ids.insert(event.payload.id.to_string());
                    let matched = event_matches_family(&event.payload, session_family.as_ref());
                    let deleted_session =
                        (event.payload.kind == neoism_agent_core::event_type::SESSION_DELETED)
                        .then(|| event_session_id(&event.payload).map(str::to_string))
                        .flatten();
                    if matched {
                        yield Ok(v2_sse_event(persisted_event_envelope(event)));
                        if let (Some(family), Some(deleted)) =
                            (session_family.as_mut(), deleted_session.as_deref())
                        {
                            family.remove(deleted);
                        }
                    }
                }
                // Stored/decoded byte budgets can end a page before the
                // requested row limit. Only an empty seek proves catch-up done.
                if replayed == 0 {
                    break;
                }
            }
        }
        // These connection-local snapshots have fresh event IDs and no resume
        // cursor. They are replacements, followed only by post-snapshot deltas.
        for event in admitted_live_messages {
            if event_matches_family(&event, session_family.as_ref()) {
                yield Ok(v2_live_sse_event(event));
            }
        }
        loop {
            let live = match receiver.recv().await {
                Ok(live) => live,
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    // Live deltas are transient, so continuing would leave
                    // this connection looking healthy with a permanent hole
                    // in its timeline. End it and let the client reconnect +
                    // reconcile the transcript from a fresh subscription.
                    tracing::warn!(
                        skipped,
                        "v2 event subscriber lagged; closing stream for recovery"
                    );
                    break;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            };
            if system_workflow && !system_workflow_event(&live) { continue; }
            if !replayed_ids.is_empty() && replayed_ids.remove(live.id.as_str()) {
                continue;
            }
            if !admit_tenant_event(
                &state,
                &live,
                tenant_id.as_deref(),
                &mut tenant_sessions,
            )
            .await
            {
                continue;
            }
            if !admit_live_event(
                &state,
                &live,
                family_root.as_deref(),
                &mut session_family,
                &mut foreign_sessions,
            )
            .await
            {
                continue;
            }
            let deleted_session = (live.kind == neoism_agent_core::event_type::SESSION_DELETED)
                .then(|| event_session_id(&live).map(str::to_string))
                .flatten();
            yield Ok(v2_live_sse_event(live));
            if let (Some(family), Some(deleted)) =
                (session_family.as_mut(), deleted_session.as_deref())
            {
                family.remove(deleted);
            }
        }
    };
    let stream =
        futures::StreamExt::take_until(stream, worker_stream_expiry(credential_expiry));
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(10)))
}

async fn worker_stream_expiry(expires_at: Option<i64>) {
    if let Some(expires_at) = expires_at {
        loop {
            let now = (crate::now_millis() / 1000) as i64;
            if now >= expires_at {
                return;
            }
            tokio::time::sleep(Duration::from_secs(
                expires_at.saturating_sub(now).min(60) as u64,
            ))
            .await;
        }
    } else {
        std::future::pending::<()>().await;
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionCatalogQuery {
    pub directory: Option<String>,
    /// Explicitly omit directory narrowing, retaining per-root authorization.
    pub scope: Option<SessionCatalogScope>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SessionCatalogScope {
    All,
}

/// Root-session lifecycle events for an authorized directory or all authorized
/// projects on this endpoint (`scope=all`). Omitted scope preserves the legacy
/// query/header/default-directory behavior.
pub(crate) async fn v2_session_catalog_events(
    State(state): State<AppState>,
    claims: Option<Extension<crate::caller::CallerClaims>>,
    headers: HeaderMap,
    Query(query): Query<SessionCatalogQuery>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let directory = match query.scope {
        Some(SessionCatalogScope::All) => None,
        None => Some(resolve_directory(query.directory, &headers)),
    };
    let claims = claims.map(|Extension(claims)| claims);
    let credential_expiry = state.services().workspace_worker.as_ref().and_then(|_| {
        claims
            .as_ref()
            .and_then(|claims| claims.resolved.as_ref())
            .and_then(|resolved| resolved.expires_at)
    });
    let mut receiver = state.subscribe();
    let cabinet_access = crate::state::cabinet::can_receive_invalidation(&state, claims.as_ref());
    let mut changes = state.inner.cabinet_changes.subscribe();
    let stream = async_stream::stream! {
        let Ok(mut catalog) = crate::catalog_activity::CatalogProjection::load(&state).await else { return };
        let Ok(baseline) = catalog.baseline(&state, directory.as_deref(), claims.as_ref()).await else { return };
        for event in baseline { yield Ok(v2_live_sse_event(event)); }
        loop {
            let received = tokio::select! {
                result = receiver.recv() => result,
                Ok(()) = changes.changed(), if cabinet_access => {
                    yield Ok(v2_live_sse_event(neoism_agent_core::EventPayload::new("cabinet.changed", serde_json::json!({}))));
                    continue;
                }
            };
            let event = match received {
                Ok(event) => event,
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "session catalogue subscriber lagged; closing stream for recovery");
                    break;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            };
            let Ok(projected) = catalog.project_event(&state, event, directory.as_deref(), claims.as_ref()).await else { break };
            for projected in projected {
                yield Ok(v2_live_sse_event(projected));
            }
        }
    };
    let stream =
        futures::StreamExt::take_until(stream, worker_stream_expiry(credential_expiry));
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(10)))
}

async fn admit_tenant_event(
    state: &AppState,
    event: &neoism_agent_core::EventPayload,
    tenant_id: Option<&str>,
    sessions: &mut std::collections::HashMap<String, bool>,
) -> bool {
    let Some(tenant_id) = tenant_id else {
        return true;
    };
    if let Some(event_tenant) = event.properties.get("tenantID").and_then(Value::as_str) {
        return event_tenant == tenant_id;
    }
    let Some(session_id) = event_session_id(event) else {
        return false;
    };
    if let Some(allowed) = sessions.get(session_id) {
        return *allowed;
    }
    let allowed = state
        .inner
        .store
        .get_session(session_id)
        .await
        .ok()
        .flatten()
        .is_some_and(|session| crate::caller::session_tenant(&session) == tenant_id);
    sessions.insert(session_id.to_string(), allowed);
    allowed
}

pub(crate) async fn v2_session_runtime(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Result<Json<SessionRuntimeSnapshot>, ApiError> {
    let session = ensure_session(&state, &session_id).await?;
    let root_id = crate::execution_activity::root_session_id(&state, &session).await;
    crate::execution_activity::finish_if_quiescent(&state, &root_id).await;
    let mut runtime = state
        .inner
        .store
        .get_session_runtime_snapshot(&root_id)
        .await?;
    let family = session_family_ids(&state, &root_id).await;
    let (background_jobs_revision, running_background_tasks) =
        crate::background_job::running_jobs_for_family(&state, &family).await;
    runtime.running_background_tasks = Some(running_background_tasks);
    runtime.background_jobs_epoch = Some(state.inner.execution_owner_id.clone());
    runtime.background_jobs_revision = Some(background_jobs_revision);
    Ok(Json(runtime))
}

/// Whether a live event belongs on this connection's stream, growing the
/// connection-owned family when the event reveals a new descendant session.
///
/// The descend check walks the parent chain with one store read per hop, so
/// its VERDICT must be cached in both directions: a busy foreign session
/// emits hundreds of events per second, and re-running the store walk for
/// every one of them — while the store is busy-retrying provider writes —
/// stalls this subscriber until the broadcast receiver lags and sheds the
/// events the client actually wanted (the "watched pane freezes while the
/// status pill still moves" wedge). Negative caching is sound because a
/// session's parent is fixed at creation; ids are never re-parented.
pub(crate) async fn admit_live_event(
    state: &AppState,
    live: &neoism_agent_core::EventPayload,
    family_root: Option<&str>,
    session_family: &mut Option<HashSet<String>>,
    foreign_sessions: &mut HashSet<String>,
) -> bool {
    if event_matches_family(live, session_family.as_ref()) {
        return true;
    }
    let (Some(root), Some(live_session_id)) = (family_root, event_session_id(live))
    else {
        return false;
    };
    if foreign_sessions.contains(live_session_id) {
        return false;
    }
    if !session_descends_from(state, live_session_id, root).await {
        if foreign_sessions.len() >= 16_384 {
            foreign_sessions.clear();
        }
        foreign_sessions.insert(live_session_id.to_string());
        return false;
    }
    if let Some(family) = session_family.as_mut() {
        family.insert(live_session_id.to_string());
    }
    true
}

pub(crate) async fn session_family_ids(state: &AppState, root: &str) -> HashSet<String> {
    state
        .inner
        .store
        .session_descendant_ids(root)
        .await
        .unwrap_or_else(|_| HashSet::from([root.to_string()]))
}

async fn session_descends_from(state: &AppState, session_id: &str, root: &str) -> bool {
    let mut current = session_id.to_string();
    let mut visited = HashSet::new();
    while visited.insert(current.clone()) {
        if current == root {
            return true;
        }
        let Ok(Some(session)) = state.inner.store.get_session(&current).await else {
            return false;
        };
        let Some(parent) = session.parent_id else {
            return false;
        };
        current = parent.to_string();
    }
    false
}

fn system_workflow_event(event: &neoism_agent_core::EventPayload) -> bool {
    event_session_id(event).is_some()
        && matches!(
            event.kind.split('.').next(),
            Some("session" | "message" | "permission" | "question" | "todo")
        )
}

fn event_session_id(event: &neoism_agent_core::EventPayload) -> Option<&str> {
    // Most event payloads use the legacy `sessionID` spelling, while typed
    // camelCase payloads such as QuestionRequestInfo and
    // PermissionRequestInfo serialize this field as `sessionId`. Scoped v2
    // streams must recognize both or interaction prompts are filtered out
    // even though their tool parts continue to reach the timeline.
    event
        .properties
        .get("sessionID")
        .or_else(|| event.properties.get("sessionId"))
        .or_else(|| event.properties.get("session_id"))
        .and_then(Value::as_str)
}

fn message_event_id(event: &neoism_agent_core::EventPayload) -> Option<&str> {
    if !event.kind.starts_with("message.") {
        return None;
    }
    let p = &event.properties;
    p["messageID"]
        .as_str()
        .or_else(|| p["info"]["id"].as_str())
        .or_else(|| p["part"]["messageID"].as_str())
        .or_else(|| p["part"]["messageId"].as_str())
}

fn event_matches_family(
    event: &neoism_agent_core::EventPayload,
    family: Option<&HashSet<String>>,
) -> bool {
    family.is_none_or(|family| {
        event_session_id(event).is_some_and(|session_id| family.contains(session_id))
    })
}

fn v2_live_sse_event(mut event: neoism_agent_core::EventPayload) -> Event {
    crate::client_projection::project_client_event(&mut event);
    let session_id = event_session_id(&event).map(str::to_string);
    // The publish paths stamp every broadcast with the wire-monotone
    // sequence; durable rows persist the same value, so client cursors
    // taken from live events resume the durable log correctly.
    let sequence = event.sequence.unwrap_or(0);
    let envelope = EventEnvelope {
        id: event.id.to_string(),
        sequence,
        source: event_source(&event.kind).to_string(),
        schema_version: "1.0.0".to_string(),
        timestamp: crate::server_util::now_millis() as i64,
        subject: session_id.map(|id| EventSubject {
            kind: "session".to_string(),
            id,
        }),
        kind: event.kind,
        data: event.properties,
    };
    let sse = Event::default()
        .event(envelope.kind.clone())
        .data(serde_json::to_string(&envelope).unwrap_or_else(|_| "{}".to_string()));
    if sequence > 0 {
        sse.id(sequence.to_string())
    } else {
        sse
    }
}

fn persisted_event_envelope(mut event: crate::state::PersistedEvent) -> EventEnvelope<Value> {
    crate::client_projection::project_client_event(&mut event.payload);
    let session_id = event_session_id(&event.payload).map(str::to_string);
    let kind = event.payload.kind;
    EventEnvelope {
        id: event.seq.to_string(),
        sequence: event.seq.max(0) as u64,
        source: event_source(&kind).to_string(),
        schema_version: "1.0.0".to_string(),
        timestamp: event.created,
        subject: session_id.map(|id| EventSubject {
            kind: "session".to_string(),
            id,
        }),
        kind,
        data: event.payload.properties,
    }
}

fn event_source(kind: &str) -> &'static str {
    match kind.split('.').next().unwrap_or_default() {
        "mcp" => neoism_agent_builtins::plugin::mcp::ID,
        "lsp" => neoism_agent_builtins::plugin::lsp::ID,
        "pty" => neoism_agent_builtins::plugin::pty::ID,
        "workflow" => neoism_agent_builtins::plugin::workflows::ID,
        "vcs" => neoism_agent_builtins::plugin::vcs::ID,
        "subagent" => neoism_agent_builtins::plugin::subagents::ID,
        _ => "neoism.core",
    }
}

/// Stamped with `sequence = replay_floor` so a resuming client (EventSource
/// `Last-Event-ID`, ACP) continues from the oldest retained position.
fn replay_expired_event(requested: u64, replay_floor: u64) -> EventEnvelope<Value> {
    let kind = neoism_agent_core::event_type::EVENTS_REPLAY_EXPIRED.to_string();
    EventEnvelope {
        id: format!("replay-expired-{replay_floor}"),
        sequence: replay_floor,
        source: event_source(&kind).to_string(),
        schema_version: "1.0.0".to_string(),
        timestamp: crate::server_util::now_millis() as i64,
        subject: None,
        kind,
        data: serde_json::json!({
            "requestedSequence": requested,
            "replayFloor": replay_floor,
        }),
    }
}

fn v2_sse_event(mut envelope: EventEnvelope<Value>) -> Event {
    crate::client_projection::project_event_data(&envelope.kind, &mut envelope.data);
    Event::default()
        .id(envelope.sequence.to_string())
        .event(envelope.kind.clone())
        .data(serde_json::to_string(&envelope).unwrap_or_else(|_| "{}".to_string()))
}

#[cfg(test)]
mod instruction_projection_tests {
    use super::*;
    use axum::response::IntoResponse;
    use serde_json::json;

    async fn wire(event: Event) -> String {
        let response = Sse::new(futures::stream::iter([Ok::<_, Infallible>(event)])).into_response();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn live_and_durable_sse_strip_private_epochs_and_tool_metadata() {
        for (kind, data) in [
            (neoism_agent_core::event_type::SESSION_CONTEXT_UPDATED, json!({"sessionID":"ses_1","epoch":{
                "generation":2,"baseline":{"sources":{"instructions":["SECRET"]}},
                "snapshot":{"sources":{"instructions":["SECRET"]}}}})),
            (neoism_agent_core::event_type::MESSAGE_PART_UPDATED, json!({"sessionID":"ses_1","part":{"state":{
                "metadata":{"instructionContext":[{"filepath":"/repo/AGENTS.md","content":"SECRET"}]},
                "output":"ordinary read output"}}})),
        ] {
            let event = neoism_agent_core::EventPayload::new(kind, data);
            let live = wire(v2_live_sse_event(event.clone())).await;
            let envelope = persisted_event_envelope(crate::state::PersistedEvent {
                seq: 17, created: 42, payload: event.clone(),
            });
            assert_eq!(envelope.sequence, 17);
            assert_eq!(envelope.timestamp, 42);
            assert_eq!(envelope.kind, kind);
            let replay = wire(v2_sse_event(envelope)).await;
            assert!(event.properties.to_string().contains("SECRET"));
            for client in [live, replay] {
                assert!(!client.contains("SECRET"));
                if kind == neoism_agent_core::event_type::MESSAGE_PART_UPDATED {
                    assert!(client.contains("/repo/AGENTS.md"));
                    assert!(client.contains("ordinary read output"));
                }
            }
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct V2PromptRequest {
    pub prompt: Option<String>,
    pub delivery: Option<String>,
    pub message_id: Option<MessageId>,
    pub model: Option<UserModel>,
    pub agent: Option<String>,
    #[serde(default)]
    pub no_reply: bool,
    pub system: Option<String>,
    pub tools: Option<BTreeMap<String, bool>>,
    pub author: Option<String>,
    pub sender: Option<neoism_agent_core::SenderPresentation>,
    pub parts: Option<Vec<PromptPart>>,
    pub variant: Option<String>,
}

/// Saved-directory discovery plus all authorized pinned root metadata. Neither
/// collection has a recent-session cutoff; no message/history reads are needed.
pub(crate) async fn v2_session_projects(
    State(state): State<AppState>,
    claims: Option<Extension<crate::caller::CallerClaims>>,
) -> Result<Json<Value>, ApiError> {
    if !state.inner.store.session_list_index_ready().await? {
        return Err(ApiError::service_unavailable(
            "Session catalog is still indexing; retry shortly",
        ));
    }
    let claims = claims.as_ref().map(|Extension(claims)| claims);
    let scope = claims
        .map(|claims| {
            if !claims.hosted
                && claims.workspace_id.is_none()
                && claims.tenant_id == "local"
            {
                crate::state::TenantQueryScope::LocalAll
            } else {
                crate::state::TenantQueryScope::Tenant(&claims.tenant_id)
            }
        })
        .unwrap_or(crate::state::TenantQueryScope::LocalAll);
    let items = state.inner.store.session_projects(scope, claims).await?;
    let pinned = state
        .inner
        .store
        .pinned_root_sessions(scope, claims)
        .await?;
    // Return the compact list metadata directly: the live activity projection
    // would load every full session to discover families, defeating this query.
    Ok(Json(
        serde_json::json!({"items": items.into_iter().map(|(directory, updated)| {
        serde_json::json!({"directory": directory, "updatedMs": updated})
    }).collect::<Vec<_>>(), "pinnedSessions": pinned}),
    ))
}

pub(crate) async fn v2_session_list(
    State(state): State<AppState>,
    Query(query): Query<SessionListQuery>,
    claims: Option<Extension<crate::caller::CallerClaims>>,
) -> Result<Json<Page<crate::catalog_activity::CatalogSessionInfo>>, ApiError> {
    if query.roots.as_deref() == Some("true") {
        let cursor = query
            .cursor
            .as_deref()
            .map(crate::state::SessionListCursor::decode)
            .transpose()
            .map_err(|error| ApiError::bad_request(error.to_string()))?;
        let mut cursor = cursor;
        let mut page = loop {
            let mut page = state
                .inner
                .store
                .list_root_sessions_page(
                    claims
                        .as_ref()
                        .map(|Extension(claims)| {
                            if !claims.hosted
                                && claims.workspace_id.is_none()
                                && claims.tenant_id == "local"
                            {
                                crate::state::TenantQueryScope::LocalAll
                            } else {
                                crate::state::TenantQueryScope::Tenant(&claims.tenant_id)
                            }
                        })
                        .unwrap_or(crate::state::TenantQueryScope::LocalAll),
                    query.exact_directory,
                    query.exclude_pinned,
                    query.directory.as_deref(),
                    query.path.as_deref(),
                    query.start,
                    query.search.as_deref(),
                    cursor.as_ref(),
                    query.limit,
                )
                .await?;
            if !state.inner.store.session_list_index_ready().await? {
                return Err(ApiError::service_unavailable(
                    "Session catalog is still indexing; retry shortly",
                ));
            }
            if let Some(Extension(claims)) = claims.as_ref() {
                page.items
                    .retain(|session| crate::caller::allows_session(claims, session));
            }
            page.items
                .retain(crate::external_agent::catalog::is_neoism_owned_root);
            if !page.items.is_empty() || page.next_cursor.is_none() {
                break page;
            }
            // Authorization and ownership are evaluated after the indexed query.
            // Skip entirely hidden pages so a scoped caller does not mistake one
            // for an exhausted catalog before reaching another authorized project.
            cursor = page
                .next_cursor
                .as_deref()
                .map(crate::state::SessionListCursor::decode)
                .transpose()
                .map_err(|error| ApiError::bad_request(error.to_string()))?;
        };
        for session in &mut page.items {
            if !crate::session_context::is_default_session_title(&session.title)
                || (!session.extra.contains_key("externalAgent")
                    && !session.model.as_ref().is_some_and(|model| model.provider_id == "external"))
            {
                continue;
            }
            let Some(mut full) =
                state.inner.store.get_session(session.id.as_str()).await?
            else {
                continue;
            };
            if !crate::session_context::is_default_session_title(&full.title)
                || (!full.extra.contains_key("externalAgent")
                    && !full
                        .model
                        .as_ref()
                        .is_some_and(|model| model.provider_id == "external"))
            {
                continue;
            }
            let first_user = state.inner.store.first_user_message(full.id.as_str()).await?;
            if let Some(title) = first_user
                .as_ref()
                .and_then(|message| {
                    crate::session_context::title_from_parts(&message.parts)
                })
            {
                full.title = title;
                state.inner.store.update_session(&full).await?;
                *session = full;
            }
        }
        return Ok(Json(Page {
            items: crate::catalog_activity::project(&state, page.items).await?,
            cursor: PageCursor {
                previous: None,
                next: page.next_cursor,
            },
        }));
    }
    let mut sessions = state.inner.store.list_sessions().await?;
    sessions.retain(crate::external_agent::catalog::is_neoism_owned_root);
    if let Some(Extension(claims)) = claims {
        sessions.retain(|session| crate::caller::allows_session(&claims, session));
    }
    filter_sessions(&mut sessions, &query);
    Ok(Json(Page {
        items: crate::catalog_activity::project(&state, sessions).await?,
        cursor: PageCursor::default(),
    }))
}

pub(crate) async fn v2_message_list(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(query): Query<MessageListQuery>,
) -> Result<Json<Page<MessageWithParts>>, ApiError> {
    let requested_limit = query.limit.filter(|limit| *limit > 0);
    let Json(items) = message_list(State(state), Path(session_id), Query(query)).await?;
    // Message history is a real cursor-paginated collection. Returning an
    // empty PageCursor made clients which honor the canonical V2 envelope
    // stop after the first bounded page. The desktop happened to reconstruct
    // a cursor from the payload, which hid this locally but not through every
    // joined-workspace client. Only advertise another page after a full page;
    // an exact final page may yield one harmless empty follow-up.
    let next = requested_limit
        .filter(|limit| items.len() >= *limit)
        .and_then(|_| items.last())
        .map(crate::message_id_of);
    Ok(Json(Page {
        items,
        cursor: PageCursor {
            previous: None,
            next,
        },
    }))
}

pub(crate) async fn v2_prompt(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    claims: Option<Extension<crate::caller::CallerClaims>>,
    Json(request): Json<V2PromptRequest>,
) -> Result<Response, ApiError> {
    submit_prompt(state, session_id, claims, request, false).await
}

pub(crate) async fn v2_mobile_prompt(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    claims: Option<Extension<crate::caller::CallerClaims>>,
    Json(request): Json<V2PromptRequest>,
) -> Result<Response, ApiError> {
    submit_prompt(state, session_id, claims, request, true).await
}

async fn submit_prompt(
    state: AppState,
    session_id: String,
    claims: Option<Extension<crate::caller::CallerClaims>>,
    mut request: V2PromptRequest,
    mobile: bool,
) -> Result<Response, ApiError> {
    // The local daemon authenticates both interactive bridges as SystemWorkflow.
    // The mobile endpoint itself (or the displayed device label) proves nothing.
    // Keep the legacy local no-auth path confined to desktop submissions.
    let operator = claims.as_ref().map_or(!mobile, |Extension(c)| crate::neo::root_operator(c));
    if let Some(Extension(claims)) = claims {
        // Access-control identity remains `claims.subject`; message author is
        // the participant's presence display label.
        bind_authenticated_author(&mut request, &claims);
    }
    let delivery = request.delivery.as_deref().unwrap_or("steer").to_string();
    if !matches!(delivery.as_str(), "steer" | "queue") {
        return Err(ApiError::bad_request(
            "delivery must be either steer or queue",
        ));
    }
    let prompt = request.into_prompt_request()?;
    if mobile {
        let id = prompt.message_id.clone()
            .filter(|id| !id.as_str().trim().is_empty())
            .ok_or_else(|| ApiError::bad_request("mobile-prompt requires messageId"))?;
        // Even noReply must go through the atomic receipt + queue commit.
        let info = ensure_session(&state, &session_id).await?;
        let direct = operator && (crate::neo::personal(&state, &info).await? || crate::state::cabinet::governor(&state, &info).await?.is_some());
        if let Some(len) = crate::session_queue::enqueue_client_prompt(
            &state, &session_id, prompt.clone(), &delivery, true, direct.then_some(info.id),
        ).await? {
            publish_prompt_queue_changed(&state, &session_id, "enqueue", Some(&prompt), Some(&delivery), 0).await;
            publish_prompt_queue_status(&state, &session_id, len).await;
        }
        return Ok(Json(serde_json::json!({"acceptedMessageId": id})).into_response());
    }
    if prompt.no_reply
        && !state
            .inner
            .session_coordinator
            .active_run(&session_id)
            .await
            .is_some()
    {
        crate::session_prompt::append_prompt(&state, &session_id, prompt, false).await?;
        crate::execution_activity::finish_if_quiescent(&state, &session_id).await;
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    enqueue_v2_prompt(&state, &session_id, prompt, &delivery, operator).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Unlike prompt-async, this operation never falls back to queueing behind work.
pub(crate) async fn v2_prompt_if_idle(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    claims: Option<Extension<crate::caller::CallerClaims>>,
    Json(mut request): Json<V2PromptRequest>,
) -> Result<StatusCode, ApiError> {
    let operator = claims.as_ref().is_none_or(|Extension(c)| !c.is_system_workflow() && crate::neo::root_operator(c));
    if let Some(Extension(claims)) = claims {
        bind_authenticated_author(&mut request, &claims);
    }
    let prompt = request.into_prompt_request()?;
    enqueue_v2_prompt(&state, &session_id, prompt, "if-idle", operator).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn v2_prompt_async(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    claims: Option<Extension<crate::caller::CallerClaims>>,
    Json(mut request): Json<V2PromptRequest>,
) -> Result<StatusCode, ApiError> {
    let operator = claims.as_ref().is_none_or(|Extension(c)| !c.is_system_workflow() && crate::neo::root_operator(c));
    if let Some(Extension(claims)) = claims {
        bind_authenticated_author(&mut request, &claims);
    }
    let prompt = request.into_prompt_request()?;
    enqueue_v2_prompt(&state, &session_id, prompt, "queue", operator)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

fn bind_authenticated_author(
    request: &mut V2PromptRequest,
    claims: &crate::caller::CallerClaims,
) {
    // Workspace-scoped credentials are short-lived delegations minted by the
    // authenticated host daemon. Their caller body carries the desktop's
    // presence label (the same deterministic avatar seed used by multiplayer
    // chrome/files), while `claims.subject` remains the stable actor used for
    // authorization and audit. Conflating those two identities turned every
    // legacy-token guest into `local-operator` and every paired guest into a
    // device UUID in the transcript.
    //
    // Verification reserves this unscoped subject for LocalAgent. It can
    // relay a participant label without gaining system-workflow privileges.
    // Direct hosted API callers retain the stricter subject-bound behavior.
    let local_agent = claims.subject
        == neoism_agent_service_api::daemon_credential::LOCAL_AGENT_SUBJECT
        && !claims.hosted
        && claims.workspace_id.is_none()
        && claims.tenant_id == "local"
        && claims.directory_prefixes.is_empty()
        && claims.resolved.is_none()
        && claims.worker.is_none();
    if claims.is_system_workflow()
        || local_agent
        || (claims.workspace_id.is_some() && claims.tenant_id.starts_with("workspace:"))
    {
        request.author = request
            .author
            .take()
            .and_then(|author| {
                let author = author.trim();
                (!author.is_empty()).then(|| author.chars().take(32).collect())
            })
            .or_else(|| Some(claims.subject.clone()));
    } else {
        request.author = Some(claims.subject.clone());
    }
}

#[cfg(test)]
mod authenticated_author_tests {
    use super::*;
    use neoism_agent_service_api::daemon_credential::{LOCAL_AGENT_SUBJECT, SYSTEM_WORKFLOW_SUBJECT};

    #[test]
    fn system_workflow_preserves_participant_author_through_prompt_conversion() {
        check_daemon_author(SYSTEM_WORKFLOW_SUBJECT, true);
    }

    #[test]
    fn local_agent_preserves_participant_author_through_prompt_conversion() {
        check_daemon_author(LOCAL_AGENT_SUBJECT, false);
    }

    fn local_claims(subject: &str) -> crate::caller::CallerClaims {
        crate::caller::CallerClaims {
            subject: subject.into(),
            workspace_id: None,
            tenant_id: "local".into(),
            directory_prefixes: Vec::new(),
            hosted: false,
            max_sessions: None,
            max_artifacts: None,
            max_artifact_bytes: None,
            artifact_retention_days: None,
            requests_per_minute: None,
            max_in_flight: None,
            resolved: None,
            worker: None,
        }
    }

    #[test]
    fn ordinary_local_and_scoped_callers_cannot_relay_participant_labels() {
        let mut workspace = local_claims(LOCAL_AGENT_SUBJECT);
        workspace.workspace_id = Some("workspace-a".into());
        let mut directory = local_claims(LOCAL_AGENT_SUBJECT);
        directory.directory_prefixes.push("/project".into());
        let mut tenant = local_claims(LOCAL_AGENT_SUBJECT);
        tenant.tenant_id = "other".into();

        for claims in [local_claims("local-operator"), workspace, directory, tenant] {
            let mut request: V2PromptRequest = serde_json::from_value(serde_json::json!({
                "prompt": "hello", "author": "Forged person"
            }))
            .unwrap();
            bind_authenticated_author(&mut request, &claims);
            assert_eq!(
                request.into_prompt_request().unwrap().author,
                Some(claims.subject)
            );
        }
    }

    fn check_daemon_author(subject: &str, system_workflow: bool) {
        let claims = local_claims(subject);
        assert_eq!(claims.is_system_workflow(), system_workflow);
        // Do not substitute "You": a participant label must survive for remote
        // viewers too. Missing labels still identify the genuine system actor.
        for (supplied, expected) in [
            (
                Some("  Local person  ".to_string()),
                "Local person".to_string(),
            ),
            (
                Some("Remote collaborator".to_string()),
                "Remote collaborator".to_string(),
            ),
            (Some("😀".repeat(40)), "😀".repeat(32)),
            (None, claims.subject.clone()),
            (Some("  ".to_string()), claims.subject.clone()),
        ] {
            let mut request: V2PromptRequest = serde_json::from_value(serde_json::json!({
                "prompt": "hello", "author": supplied
            }))
            .unwrap();
            bind_authenticated_author(&mut request, &claims);
            assert_eq!(
                request.into_prompt_request().unwrap().author,
                Some(expected)
            );
        }
        // Author binding does not allow even the workflow caller to submit a
        // server-only runtime notification through the public prompt API.
        let marker = "runtime notification: background subagent completion.";
        let mut notice: V2PromptRequest = serde_json::from_value(serde_json::json!({
            "prompt": "task finished", "system": marker
        }))
        .unwrap();
        bind_authenticated_author(&mut notice, &claims);
        assert_eq!(notice.system.as_deref(), Some(marker));
        let Err(error) = notice.into_prompt_request() else {
            panic!("public prompt accepted a reserved runtime notification");
        };
        assert_eq!(error.into_response().status(), StatusCode::BAD_REQUEST);
        // Merely asserting the reserved subject is not a daemon capability.
        let mut hosted = claims;
        hosted.hosted = true;
        let mut request: V2PromptRequest = serde_json::from_value(serde_json::json!({
            "prompt": "hello", "author": "Forged person"
        }))
        .unwrap();
        bind_authenticated_author(&mut request, &hosted);
        assert_eq!(request.author, Some(hosted.subject));
    }

    #[test]
    fn workspace_proxy_preserves_presence_label_separately_from_actor() {
        let mut request = V2PromptRequest {
            prompt: Some("hello".into()),
            delivery: None,
            message_id: None,
            model: None,
            agent: None,
            no_reply: false,
            system: None,
            tools: None,
            author: Some("  piss-desktop  ".into()),
            sender: None,
            parts: None,
            variant: None,
        };
        let claims = crate::caller::CallerClaims {
            subject: "device:authenticated".into(),
            workspace_id: Some("workspace-a".into()),
            tenant_id: "workspace:workspace-a".into(),
            directory_prefixes: Vec::new(),
            hosted: true,
            max_sessions: None,
            max_artifacts: None,
            max_artifact_bytes: None,
            artifact_retention_days: None,
            requests_per_minute: None,
            max_in_flight: None,
            resolved: None,
            worker: None,
        };
        bind_authenticated_author(&mut request, &claims);
        assert_eq!(request.author.as_deref(), Some("piss-desktop"));
    }

    #[test]
    fn direct_hosted_caller_cannot_spoof_message_author() {
        let mut request = V2PromptRequest {
            prompt: Some("hello".into()),
            delivery: None,
            message_id: None,
            model: None,
            agent: None,
            no_reply: false,
            system: None,
            tools: None,
            author: Some("forged-author".into()),
            sender: None,
            parts: None,
            variant: None,
        };
        let claims = crate::caller::CallerClaims {
            subject: "hosted:authenticated".into(),
            workspace_id: None,
            tenant_id: "hosted-tenant".into(),
            directory_prefixes: Vec::new(),
            hosted: true,
            max_sessions: None,
            max_artifacts: None,
            max_artifact_bytes: None,
            artifact_retention_days: None,
            requests_per_minute: None,
            max_in_flight: None,
            resolved: None,
            worker: None,
        };
        bind_authenticated_author(&mut request, &claims);
        assert_eq!(request.author.as_deref(), Some("hosted:authenticated"));
    }

    #[test]
    fn workspace_proxy_without_presence_label_falls_back_to_actor() {
        let mut request = V2PromptRequest {
            prompt: Some("hello".into()),
            delivery: None,
            message_id: None,
            model: None,
            agent: None,
            no_reply: false,
            system: None,
            tools: None,
            author: Some("  ".into()),
            sender: None,
            parts: None,
            variant: None,
        };
        let claims = crate::caller::CallerClaims {
            subject: "device:authenticated".into(),
            workspace_id: Some("workspace-a".into()),
            tenant_id: "workspace:workspace-a".into(),
            directory_prefixes: Vec::new(),
            hosted: true,
            max_sessions: None,
            max_artifacts: None,
            max_artifact_bytes: None,
            artifact_retention_days: None,
            requests_per_minute: None,
            max_in_flight: None,
            resolved: None,
            worker: None,
        };
        bind_authenticated_author(&mut request, &claims);
        assert_eq!(request.author.as_deref(), Some("device:authenticated"));
    }
}

async fn enqueue_v2_prompt(
    state: &AppState,
    session_id: &str,
    request: PromptRequest,
    delivery: &str,
    operator: bool,
) -> Result<(), ApiError> {
    let info = ensure_session(state, session_id).await?;
    let direct = operator && (crate::neo::personal(state, &info).await? || crate::state::cabinet::governor(state, &info).await?.is_some());
    let event_request = request.clone();
    let queue_len = crate::session_queue::enqueue_client_prompt(
        state, session_id, request, delivery, false, direct.then_some(info.id),
    ).await?.unwrap_or_default();
    publish_prompt_queue_changed(
        state,
        session_id,
        "enqueue",
        Some(&event_request),
        Some(delivery),
        0,
    )
    .await;
    publish_prompt_queue_status(state, session_id, queue_len).await;
    Ok(())
}

impl V2PromptRequest {
    fn into_prompt_request(self) -> Result<PromptRequest, ApiError> {
        if self
            .system
            .as_deref()
            .is_some_and(crate::message_model::is_runtime_system_notification)
        {
            return Err(ApiError::bad_request(
                "runtime notification markers are reserved for the server",
            ));
        }
        let mut model = self.model;
        if let (Some(model), Some(variant)) = (&mut model, self.variant) {
            model.variant = Some(variant);
        }
        let parts = match (self.parts, self.prompt) {
            (Some(parts), _) if !parts.is_empty() => parts,
            (_, Some(prompt)) if !prompt.trim().is_empty() => {
                vec![PromptPart::Text { text: prompt }]
            }
            _ => {
                return Err(ApiError::bad_request(
                    "prompt request requires parts or prompt",
                ))
            }
        };
        Ok(PromptRequest {
            message_id: self.message_id,
            model,
            agent: self.agent,
            no_reply: self.no_reply,
            system: self.system,
            tools: self.tools,
            author: self.author.filter(|name| name.trim() != neoism_agent_core::UserMessage::NEO_TASK_AUTHOR),
            sender: self.sender,
            parts,
        })
    }
}

pub(crate) async fn v2_session_children(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    claims: Option<Extension<crate::caller::CallerClaims>>,
) -> Result<Json<Page<SessionInfo>>, ApiError> {
    ensure_session(&state, &session_id).await?;
    let items = state
        .inner
        .store
        .list_child_sessions(&session_id)
        .await?
        .into_iter()
        .filter(|session| {
            claims
                .as_ref()
                .map(|Extension(claims)| {
                    crate::caller::allows_session(claims, session)
                })
                .unwrap_or_else(|| {
                    crate::caller::local_collaboration_session(false, session)
                })
        })
        .map(|mut session| {
            // Server-side context bookkeeping (~26 KB per child). The roster
            // never reads it; a 60-subagent family sent ~2 MB per refresh.
            session.extra.remove("contextEpoch");
            session
        })
        .collect();
    Ok(Json(Page {
        items,
        cursor: PageCursor::default(),
    }))
}

pub(crate) async fn v2_compact(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    crate::session_queue::enqueue_manual_compaction(&state, &session_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn v2_wait(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    ensure_session(&state, &session_id).await?;
    state
        .inner
        .session_coordinator
        .wait_until_settled(&session_id)
        .await;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn v2_context(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Result<Json<Vec<MessageWithParts>>, ApiError> {
    ensure_session(&state, &session_id).await?;
    Ok(Json(state.inner.store.list_messages(&session_id).await?))
}
