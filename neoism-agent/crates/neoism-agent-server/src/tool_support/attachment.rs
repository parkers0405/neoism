use std::future::Future;

use anyhow::{ensure, Context};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use super::{ToolContext, ToolExecutionResult, ToolFuture};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Action {
    List {
        #[serde(default)]
        offset: usize,
    },
    Save {
        reference: String,
        #[serde(rename = "filePath")]
        file_path: String,
    },
}

pub(super) fn handler(context: ToolContext, arguments: Value) -> ToolFuture {
    Box::pin(async move {
        let state = context
            .state()
            .context("attachment requires application state")?;
        let sid = context
            .session_id()
            .context("attachment requires a session")?;
        let (title, result) = match serde_json::from_value(arguments)? {
            Action::List { offset } => {
                context.ensure_allowed("read", "session attachments")?;
                let list = crate::attachments::list(state, sid, offset).await?;
                ("Session attachments".into(), list)
            }
            Action::Save {
                reference,
                file_path,
            } => {
                ensure!(!reference.trim().is_empty(), "reference is required");
                let upload = crate::attachments::resolve(state, sid, &reference);
                let saved = save(&context, &file_path, upload).await?;
                (format!("Saved {file_path}"), saved)
            }
        };
        Ok(ToolExecutionResult {
            title,
            output: result.to_string(),
            metadata: Some(result),
        })
    })
}

async fn save(
    context: &ToolContext,
    name: &str,
    upload: impl Future<Output = anyhow::Result<(String, Vec<u8>)>>,
) -> anyhow::Result<Value> {
    // Never canonicalize a prospective leaf: that would follow an existing link.
    // Also exclude Windows streams, path aliases and permission glob characters.
    ensure!(
        !name.is_empty()
            && name.trim() == name
            && !name.ends_with('.')
            && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
            && !name.chars().any(char::is_control),
        "filePath must be a single filename in the workspace root"
    );
    let path = crate::windows_process::canonicalize_path(&context.cwd)?.join(name);
    context.authorize_path(&path)?;
    context.ensure_allowed("read", "session attachments")?;
    context.ensure_allowed("edit", name)?;
    // Poll the session resolver only after both approvals, before creating anything.
    let (mime, bytes) = upload.await?;
    let _lock = context.utilities().file_locks.lock_file(&path).await;
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(&path).await?;
    file.write_all(&bytes).await?;
    file.flush().await?;
    Ok(json!({
        "path": path,
        "mime": mime,
        "bytes": bytes.len(),
        "sha256": format!("{:x}", Sha256::digest(&bytes)),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permission_runtime::PermissionCheckError;
    use std::path::Path;

    const UPLOAD: &[u8] = b"\x89PNG\r\n\x1a\n\0\xffmock\r\n";

    async fn mock_upload() -> anyhow::Result<(String, Vec<u8>)> {
        Ok(("image/png".into(), UPLOAD.to_vec()))
    }

    fn context(root: &Path, read: &str, edit: &str) -> ToolContext {
        ToolContext::new(root).with_permission_rules(crate::permission::from_config_map(
            &[("read".into(), json!(read)), ("edit".into(), json!(edit))].into(),
        ))
    }

    #[tokio::test]
    async fn attachment_save_after_compaction_and_restart() {
        use crate::state::AppState;
        use base64::{engine::general_purpose::STANDARD, Engine};
        use axum::{body::Body, http::Request};
        use tower::ServiceExt;
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("agent.db");
        let state = AppState::open_database(&db).await.unwrap();
        let sid = neoism_agent_core::new_session_id().to_string();
        let session = serde_json::from_value(json!({
            "id":sid,"slug":"attachment-test","projectId":"global","directory":root.path(),
            "title":"Test","version":"test","model":{"providerId":"neoism","id":"stub"},
            "time":{"created":1,"updated":1}
        })).unwrap();
        state.inner.store.insert_session(&session).await.unwrap();
        let mut png = std::io::Cursor::new(Vec::new());
        image_rs::RgbImage::new(7, 5).write_to(&mut png, image_rs::ImageFormat::Png).unwrap();
        let original = png.into_inner();
        let response = crate::app(state.clone()).oneshot(Request::post("/v2/artifacts")
            .header("content-type", "image/png").header("x-neoism-session-id", &sid)
            .header("x-neoism-filename", "same.png").body(Body::from(original.clone())).unwrap()).await.unwrap();
        assert_eq!(response.status(), 201);
        let artifact: neoism_agent_core::ArtifactInfo = serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        let upload = |url: &str| serde_json::from_value(json!({"noReply":true,"parts":[
            {"type":"text","text":"inspect"},{"type":"file","filename":"same.png","mime":"image/png","url":url}
        ]})).unwrap();
        crate::session_prompt::append_prompt(&state, &sid, upload(&artifact.download_url), false).await.unwrap();
        let first = crate::attachments::list(&state, &sid, 0).await.unwrap()["images"][0]["reference"].clone();
        assert!(first.is_string());
        let mut later = std::io::Cursor::new(Vec::new());
        image_rs::RgbImage::new(2, 3).write_to(&mut later, image_rs::ImageFormat::Png).unwrap();
        let later = later.into_inner();
        assert_ne!(original, later);
        let inline = format!("data:image/png;base64,{}", STANDARD.encode(&later));
        crate::session_prompt::append_prompt(&state, &sid, upload(&inline), false).await.unwrap();
        let history = state.inner.store.list_messages(&sid).await.unwrap();
        assert!(!crate::session_context::build_session_summary(&history).contains("base64"));
        crate::session_context::compact_session_context(&state, &sid).await.unwrap();
        drop(state);
        let state = AppState::open_database(&db).await.unwrap();
        let ctx = || context(root.path(), "allow", "allow").with_state(Some(state.clone())).with_session_id(Some(sid.clone()));
        let listed = handler(ctx(), json!({"action":"list"})).await.unwrap();
        assert!(!listed.output.contains("base64"));
        let items = listed.metadata.unwrap();
        assert_eq!(items["images"][1]["reference"], first);
        let second = &items["images"][0]["reference"];
        assert_ne!(&first, second);
        // Exercise the file-to-HTTP handoff without binding a socket or using credentials.
        let receiver = axum::Router::new().route("/upload", axum::routing::post(
            |body: axum::body::Bytes| async move { body },
        ));
        for (key, path, expected) in [(&first,"one.png",original), (second,"two.png",later)] {
            let scoped = ctx().with_session_scope().await.unwrap();
            let saved = handler(scoped, json!({"action":"save","reference":key,"filePath":path})).await.unwrap();
            let data = saved.metadata.unwrap();
            let file = tokio::fs::read(data["path"].as_str().unwrap()).await.unwrap();
            let request = Request::post("/upload").header("content-type", data["mime"].as_str().unwrap())
                .body(Body::from(file)).unwrap();
            let reply = receiver.clone().oneshot(request).await.unwrap();
            assert_eq!(reply.status(), 200);
            assert_eq!(axum::body::to_bytes(reply.into_body(), 4096).await.unwrap(), expected);
        }
        let mut other = session.clone();
        other.id = neoism_agent_core::new_session_id();
        state.inner.store.insert_session(&other).await.unwrap();
        let other_id = other.id.as_str();
        crate::session_prompt::append_prompt(&state, other_id, upload(&artifact.download_url), false).await.unwrap();
        let copied = crate::attachments::list(&state, other_id, 0).await.unwrap();
        let copied_key = copied["images"][0]["reference"].as_str().unwrap();
        for key in [first.as_str().unwrap(), copied_key] {
            assert!(crate::attachments::resolve(&state, other_id, key).await.is_err());
        }
        state.delete_artifact_blob("local", &artifact.id).await.unwrap();
        for key in [first.as_str().unwrap(), "missing", "file:///private/data", "https://invalid.example/"] {
            assert!(handler(ctx(), json!({"action":"save","reference":key,"filePath":"missing.png"})).await.is_err());
        }
        assert!(!root.path().join("missing.png").exists());
    }

    #[tokio::test]
    async fn attachment_save_requires_read_and_edit_before_resolving_upload() {
        let root = tempfile::tempdir().unwrap();
        for (read, edit, permission, ask) in [
            ("deny", "allow", "read", false),
            ("allow", "deny", "edit", false),
            ("ask", "allow", "read", true),
            ("allow", "ask", "edit", true),
        ] {
            let ctx = context(root.path(), read, edit);
            let error = save(&ctx, "original.png", async { panic!("premature lookup") })
                .await
                .unwrap_err();
            let check = error.downcast_ref::<PermissionCheckError>().unwrap();
            let challenge = match check {
                PermissionCheckError::Required(c) if ask => c,
                PermissionCheckError::Denied(c) if !ask => c,
                _ => panic!("unexpected permission error: {check}"),
            };
            assert_eq!(challenge.permission, permission);
            assert!(!root.path().join("original.png").exists());
        }
    }

    #[tokio::test]
    async fn attachment_save_preserves_mock_upload_bytes_and_refuses_overwrite() {
        let root = tempfile::tempdir().unwrap();
        let ctx = context(root.path(), "allow", "allow");
        let path = crate::windows_process::canonicalize_path(root.path())
            .unwrap()
            .join("original.png");
        let saved = save(&ctx, "original.png", mock_upload()).await.unwrap();
        assert_eq!(saved["path"], json!(path));
        assert_eq!(saved["mime"], "image/png");
        assert_eq!(saved["bytes"], UPLOAD.len());
        assert_eq!(saved["sha256"], format!("{:x}", Sha256::digest(UPLOAD)));
        let other = async { Ok(("image/png".into(), vec![0])) };
        assert!(save(&ctx, "original.png", other).await.is_err());
        assert_eq!(std::fs::read(path).unwrap(), UPLOAD);
    }

    #[tokio::test]
    async fn attachment_save_rejects_traversal_and_links() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let ctx = context(&workspace, "allow", "allow");
        let outside = root.path().join("outside.png");
        for name in [
            "../outside.png",
            "..\\outside.png",
            "C:stream",
            "./nested.png",
        ] {
            assert!(save(&ctx, name, mock_upload()).await.is_err());
        }
        assert!(save(&ctx, outside.to_str().unwrap(), mock_upload())
            .await
            .is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, workspace.join("link.png")).unwrap();
            assert!(save(&ctx, "link.png", mock_upload()).await.is_err());
        }
        assert!(!outside.exists());
    }
}
