use axum::extract::{Path, Query, State};
use axum::{Extension, Json};
use neoism_agent_core::{event_type, EventPayload, QuestionRequestInfo};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::ApiError;
use crate::state::AppState;
use crate::{permission_grants, permission_request_allowed};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct PermissionReplyRequest {
    pub(crate) reply: Option<String>,
    pub(crate) response: Option<String>,
    pub(crate) message: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct QuestionReplyRequest {
    pub(crate) answers: Vec<Vec<String>>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InteractionListQuery {
    pub(crate) session_id: Option<String>,
}

pub(crate) async fn permission_list(
    State(state): State<AppState>,
    Query(query): Query<InteractionListQuery>,
    claims: Option<Extension<crate::caller::CallerClaims>>,
) -> Json<Vec<Value>> {
    let requests = state
        .inner
        .permissions
        .read()
        .await
        .values()
        .filter(|request| {
            query
                .session_id
                .as_ref()
                .is_none_or(|id| &request.session_id == id)
        })
        .cloned()
        .collect::<Vec<_>>();
    let allowed_sessions = allowed_sessions(
        &state,
        claims.as_ref().map(|Extension(claims)| claims),
        requests.iter().map(|request| request.session_id.as_str()),
    )
    .await;
    let mut enriched = Vec::with_capacity(requests.len());
    for request in requests {
        if allowed_sessions
            .as_ref()
            .is_some_and(|ids| !ids.contains(&request.session_id))
        {
            continue;
        }
        enriched.push(
            crate::permission_runtime::permission_request_payload(&state, &request).await,
        );
    }
    Json(enriched)
}

pub(crate) async fn permission_reply(
    State(state): State<AppState>,
    Path(request_id): Path<String>,
    Json(reply): Json<PermissionReplyRequest>,
) -> Result<Json<bool>, ApiError> {
    let reply_kind = reply
        .reply
        .clone()
        .or_else(|| reply.response.clone())
        .unwrap_or_else(|| "once".to_string());
    let pending = state
        .inner
        .permission_waiters
        .write()
        .await
        .remove(&request_id);
    let removed = state.inner.permissions.write().await.remove(&request_id);
    let durable_resolved = state
        .inner
        .store
        .resolve_interaction(&request_id, &reply_kind, json!(reply))
        .await?;
    if !durable_resolved && pending.is_none() && removed.is_none() {
        return Ok(Json(true));
    }
    let mut publish = Vec::new();
    let mut sends = Vec::new();

    if let Some(pending) = pending {
        if pending.sender.is_closed()
            || pending
                .cancel
                .as_ref()
                .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::SeqCst))
        {
            state.publish(EventPayload::new(event_type::PERMISSION_REPLIED,
                json!({"sessionID": pending.request.session_id, "requestID": request_id, "reply": "reject"})));
            return Ok(Json(true));
        }
        publish.push((pending.request.clone(), reply_kind.clone()));
        match reply_kind.as_str() {
            "reject" => {
                sends.push((
                    pending.sender,
                    Err(reply
                        .message
                        .clone()
                        .unwrap_or_else(|| "Permission rejected".to_string())),
                ));
                let same_session = {
                    let waiters = state.inner.permission_waiters.read().await;
                    waiters
                        .iter()
                        .filter(|(_, item)| {
                            item.request.session_id == pending.request.session_id
                        })
                        .map(|(id, _)| id.clone())
                        .collect::<Vec<_>>()
                };
                for id in same_session {
                    if let Some(item) =
                        state.inner.permission_waiters.write().await.remove(&id)
                    {
                        state.inner.permissions.write().await.remove(&id);
                        publish.push((item.request.clone(), "reject".to_string()));
                        sends.push((item.sender, Err("Permission rejected".to_string())));
                    }
                }
            }
            "always" => {
                let grants = permission_grants(&pending.request, true);
                let (tenant_id, project_id) = state
                    .inner
                    .store
                    .get_session(&pending.request.session_id)
                    .await?
                    .map(|session| {
                        (
                            crate::caller::session_tenant(&session).to_string(),
                            session.project_id,
                        )
                    })
                    .unwrap_or_else(|| ("local".to_string(), "global".to_string()));
                let approval_scope = (tenant_id.clone(), project_id.clone());
                let approvals = {
                    let mut approval_map = state.inner.permission_approvals.write().await;
                    if pending.sender.is_closed()
                        || pending.cancel.as_ref().is_some_and(|flag| {
                            flag.load(std::sync::atomic::Ordering::SeqCst)
                        })
                    {
                        return Ok(Json(true));
                    }
                    let approvals = approval_map.entry(approval_scope).or_default();
                    approvals.extend(grants.clone());
                    approvals.clone()
                };
                state
                    .inner
                    .store
                    .save_permission_approvals(&tenant_id, &project_id, &approvals)
                    .await?;
                sends.push((pending.sender, Ok(grants)));
                let same_session = {
                    let waiters = state.inner.permission_waiters.read().await;
                    waiters
                        .iter()
                        .filter(|(_, item)| {
                            item.request.session_id == pending.request.session_id
                        })
                        .filter(|(_, item)| {
                            permission_request_allowed(&item.request, &approvals)
                        })
                        .map(|(id, _)| id.clone())
                        .collect::<Vec<_>>()
                };
                for id in same_session {
                    if let Some(item) =
                        state.inner.permission_waiters.write().await.remove(&id)
                    {
                        state.inner.permissions.write().await.remove(&id);
                        publish.push((item.request.clone(), "always".to_string()));
                        sends.push((item.sender, Ok(Vec::new())));
                    }
                }
            }
            _ => {
                sends.push((
                    pending.sender,
                    Ok(permission_grants(&pending.request, false)),
                ));
            }
        }
    }

    let published_specific = !publish.is_empty();
    for (request, reply_kind) in publish {
        let mut payload =
            crate::permission_runtime::permission_request_payload(&state, &request).await;
        payload["requestID"] = json!(request.id);
        payload["reply"] = json!(reply_kind);
        state.publish(EventPayload::new(event_type::PERMISSION_REPLIED, payload));
    }
    if !published_specific {
        if let Some(request) = removed.as_ref() {
            let mut payload =
                crate::permission_runtime::permission_request_payload(&state, request)
                    .await;
            payload["requestID"] = json!(request_id);
            payload["reply"] = json!(reply);
            state.publish(EventPayload::new(event_type::PERMISSION_REPLIED, payload));
        } else {
            state.publish(EventPayload::new(
                event_type::PERMISSION_REPLIED,
                json!({ "requestID": request_id, "reply": reply }),
            ));
        }
    }
    for (sender, result) in sends {
        let _ = sender.send(result);
    }
    Ok(Json(true))
}

pub(crate) async fn question_list(
    State(state): State<AppState>,
    Query(query): Query<InteractionListQuery>,
    claims: Option<Extension<crate::caller::CallerClaims>>,
) -> Json<Vec<QuestionRequestInfo>> {
    let mut requests = state
        .inner
        .questions
        .read()
        .await
        .values()
        .filter(|request| {
            query
                .session_id
                .as_ref()
                .is_none_or(|id| &request.session_id == id)
        })
        .cloned()
        .collect::<Vec<_>>();
    let allowed_sessions = allowed_sessions(
        &state,
        claims.as_ref().map(|Extension(claims)| claims),
        requests.iter().map(|request| request.session_id.as_str()),
    )
    .await;
    if let Some(ids) = allowed_sessions {
        requests.retain(|request| ids.contains(&request.session_id));
    }
    Json(requests)
}

async fn allowed_sessions<'a>(
    state: &AppState,
    claims: Option<&crate::caller::CallerClaims>,
    session_ids: impl IntoIterator<Item = &'a str>,
) -> Option<std::collections::HashSet<String>> {
    let claims = claims?;
    // Only canonical sessions represented in the pending snapshot are relevant.
    // In particular, an empty snapshot must not read any session history.
    let session_ids = session_ids
        .into_iter()
        .collect::<std::collections::HashSet<_>>();
    let mut allowed = std::collections::HashSet::new();
    for session_id in session_ids {
        match state.inner.store.get_session(session_id).await {
            Ok(Some(session)) if crate::caller::allows_session(claims, &session) => {
                allowed.insert(session_id.to_string());
            }
            Err(error) => {
                tracing::warn!(session_id, %error, "failed to authorize pending interaction session");
            }
            _ => {}
        }
    }
    // Only absent claims mean unfiltered local access. Missing or unreadable
    // sessions with claims must remain excluded, never fall back to local access.
    Some(allowed)
}

pub(crate) async fn question_reply(
    State(state): State<AppState>,
    Path(request_id): Path<String>,
    Json(reply): Json<QuestionReplyRequest>,
) -> Result<Json<bool>, ApiError> {
    // The durable compare-and-set chooses the winner before any live waiter is
    // consumed. A failed commit must leave the question answerable.
    if !state.inner.store.resolve_interaction(&request_id, "answered", json!(reply)).await? {
        return Ok(Json(true));
    }
    let removed = state.inner.questions.write().await.remove(&request_id);
    let pending = state
        .inner
        .question_waiters
        .write()
        .await
        .remove(&request_id);
    if let Some(pending) = pending {
        let _ = pending.sender.send(Ok(reply.answers.clone()));
    }
    state.publish(EventPayload::new(
        event_type::QUESTION_REPLIED,
        json!({ "sessionId": removed.as_ref().map(|request| &request.session_id),
            "requestID": request_id, "reply": reply, "info": removed }),
    ));
    Ok(Json(true))
}

pub(crate) async fn question_reject(
    State(state): State<AppState>,
    Path(request_id): Path<String>,
) -> Result<Json<bool>, ApiError> {
    if !state.inner.store.resolve_interaction(&request_id, "rejected", json!({ "rejected": true })).await? {
        return Ok(Json(true));
    }
    let removed = state.inner.questions.write().await.remove(&request_id);
    let pending = state
        .inner
        .question_waiters
        .write()
        .await
        .remove(&request_id);
    if let Some(pending) = pending {
        let _ = pending
            .sender
            .send(Err("question request was rejected".to_string()));
    }
    state.publish(EventPayload::new(
        event_type::QUESTION_REJECTED,
        json!({ "sessionId": removed.as_ref().map(|request| &request.session_id),
            "requestID": request_id, "info": removed }),
    ));
    Ok(Json(true))
}

pub(crate) async fn cancel_session_interactions(state: &AppState, session_id: &str) {
    if let Err(error) = state
        .inner
        .store
        .cancel_session_interactions(session_id)
        .await
    {
        tracing::warn!(session_id, %error, "failed to persist interaction cancellation");
    }

    let permission_ids = state
        .inner
        .permissions
        .read()
        .await
        .iter()
        .filter(|(_, request)| request.session_id == session_id)
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    for id in permission_ids {
        let request = state.inner.permissions.write().await.remove(&id);
        if let Some(waiter) = state.inner.permission_waiters.write().await.remove(&id) {
            let _ = waiter.sender.send(Err("Session cancelled".to_string()));
        }
        state.publish(EventPayload::new(
            event_type::PERMISSION_REPLIED,
            json!({ "requestID": id, "reply": "cancelled", "info": request }),
        ));
    }

    let question_ids = state
        .inner
        .questions
        .read()
        .await
        .iter()
        .filter(|(_, request)| request.session_id == session_id)
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    for id in question_ids {
        let request = state.inner.questions.write().await.remove(&id);
        if let Some(waiter) = state.inner.question_waiters.write().await.remove(&id) {
            let _ = waiter.sender.send(Err("Session cancelled".to_string()));
        }
        state.publish(EventPayload::new(
            event_type::QUESTION_REJECTED,
            json!({ "sessionId": session_id,
                "requestID": id, "reason": "cancelled", "info": request }),
        ));
    }
}
