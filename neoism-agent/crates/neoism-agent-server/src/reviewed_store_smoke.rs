//! Explicit example only. Uses an actual AppState, including its prompt coordinator,
//! Turso store, effective configuration and workspace generation. No HTTP agent routes.
use super::*;
use super::local::{LocalIntentCommand as CommandKind, LocalIntentOutcome as Outcome, OperatorReview};
use crate::state::SessionRun;
use futures::future::BoxFuture;
use neoism_agent_composition::{
    start_durable, DurableOutcome, Limits, ToolDescriptor, ToolHost,
};
use neoism_agent_core::{Id, IdKind, PromptRequest};
use std::{
    fs,
    path::PathBuf,
    process::Stdio,
    sync::{atomic::AtomicBool, Arc},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
};

const RAW: &str =
    r#"{"name":"metadata","inputSchema":{"type":"object","additionalProperties":false}}"#;
struct Empty;
impl ToolHost for Empty {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        vec![]
    }
    fn call(
        &self,
        _: String,
        _: Value,
        _: Arc<AtomicBool>,
    ) -> BoxFuture<'static, Result<Value, String>> {
        panic!("empty catalog dispatched")
    }
}

async fn tls(root: &Path) -> Result<reqwest::Certificate> {
    // A fresh CA and distinct server leaf, SAN-checked normally by rustls.
    fs::write(root.join("leaf.ext"), "basicConstraints=critical,CA:FALSE\nsubjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n")?;
    for args in [
        "req -x509 -newkey rsa:2048 -nodes -keyout ca.key -out ca.pem -days 1 -subj /CN=ReviewedFixtureCA -addext basicConstraints=critical,CA:TRUE",
        "req -new -newkey rsa:2048 -nodes -keyout leaf.key -out leaf.csr -subj /CN=localhost",
        "x509 -req -in leaf.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 1 -extfile leaf.ext -out leaf.pem",
    ] {
        let out = Command::new("openssl").current_dir(root).args(args.split_whitespace()).output().await?;
        ensure!(out.status.success(), "fixture certificate generation failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    Ok(reqwest::Certificate::from_pem(&fs::read(
        root.join("ca.pem"),
    )?)?)
}

async fn provider(root: &Path, port: u16) -> Result<(Child, u16)> {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tools/detached-admission-smoke/persistent_smoke.py");
    let mut child = Command::new("python3")
        .arg("-B")
        .arg(script)
        .arg("--serve-tls")
        .arg(root)
        .arg(port.to_string())
        .arg("allowed")
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = child.stdout.take().context("fixture stdout")?;
    let line = tokio::time::timeout(
        Duration::from_secs(10),
        BufReader::new(stdout).lines().next_line(),
    )
    .await??;
    Ok((child, line.context("provider did not start")?.parse()?))
}

async fn turn(state: &AppState, session: &SessionInfo, run: &str) -> Result<()> {
    let id = session.id.as_str();
    let request: PromptRequest =
        serde_json::from_value(json!({"messageId":Id::ascending(IdKind::Message),
        "parts":[{"type":"text","text":"interactive smoke turn"}]}))?;
    state.claim_prompt_run(id, run, &request).await?;
    state
        .inner
        .session_coordinator
        .try_start_prompt_run(
            id,
            SessionRun {
                id: run.into(),
                started_at: crate::now_millis(),
                cancel: Arc::new(AtomicBool::new(false)),
            },
            request.message_id.map(|m| m.to_string()),
        )
        .await
        .map_err(|_| anyhow::anyhow!("fixture run is already active"))
}

/// No parameters: this entry cannot be aimed at a caller-selected provider or database.
pub async fn run_reviewed_store_smoke() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let workspace = root.join("workspace");
    fs::create_dir(&workspace)?;
    let directory = workspace.to_str().context("fixture path is not UTF-8")?;
    let cert = tls(&root).await?;
    let (mut child, port) = provider(&root, 0).await?;
    let endpoint = format!("https://127.0.0.1:{port}/mcp");
    let config = json!({"mcp":{"fixture_server":{"type":"remote","enabled":true,"oauth":false,"url":endpoint}}});
    let services = || {
        crate::standard_services().with_config(Arc::new(
            neoism_agent_service_api::StandardConfigSourceService::new(
                root.join("config"),
            )
            .with_memory_layer("fixture", config.clone()),
        ))
    };
    let rule = |permission: &str, pattern: &str| PermissionRule {
        permission: permission.into(),
        pattern: pattern.into(),
        action: PermissionAction::Allow,
    };
    let rules = vec![
        rule("compose", "*"),
        rule("compose_background", "local_interactive"),
        rule("compose_background", OPT_IN),
        rule("mcp", &tool_runtime_id("fixture_server", "metadata")),
    ];
    let model = UserModel {
        provider_id: "fixture".into(),
        model_id: "model".into(),
        connection_id: None,
        variant: None,
    };
    let mut session: SessionInfo = serde_json::from_value(
        json!({"id":neoism_agent_core::new_session_id(),"slug":"fixture", "title":"fixture",
        "projectId":"global","directory":directory,"version":"1","time":{"created":1,"updated":1},"model":crate::model_ref_from_user_model(&model),"permission":rules}),
    )?;
    let pin = ProviderPin {
        provider_id: "fixture-only".into(),
        revision: "1".into(),
    };
    let review = Review {
        server: "fixture_server",
        tool: "metadata",
        endpoint: &endpoint,
        provider: &pin,
        definition_sha256: Sha256::digest(RAW).into(),
    };
    let db = root.join("server.db");
    let operator = OperatorReview::parse(&json!({"session":session.id,"directory":directory,
        "server":review.server,"tool":review.tool,"endpoint":endpoint,"provider":pin,
        "definitionSha256":review.definition_sha256}).to_string())?;
    let state = AppState::open_database_with_services(&db, services()).await?;
    state.inner.store.insert_session(&session).await?;
    let generation = state
        .try_plugin_snapshot_for_tenant("local", directory)
        .await
        .map_err(anyhow::Error::msg)?;
    let capture = || {
        Authority::capture(
            &state,
            &session,
            directory,
            &rules,
            &model,
            generation.clone(),
            &review,
        )
    };
    turn(&state, &session, "origin").await?;
    let limits = Limits::default();
    let paused = start_durable(
        "const n=42; suspend(); return n;",
        Arc::new(Empty),
        limits.clone(),
        Arc::new(AtomicBool::new(false)),
    )
    .await;
    let DurableOutcome::Suspended(bytes) = paused else {
        anyhow::bail!("fixture did not suspend")
    };
    let audit = root.join("methods");
    let authority = capture()?;
    // Provision the reviewed scope out of band. The provider must never learn
    // policy from a lookup or submission; its ledger also retains accepted scope.
    fs::write(
        root.join("review.json"),
        serde_json::to_vec(&authority.binding)?,
    )?;
    drop(authority);
    let Outcome::Saved(immediate) = operator.run(&state, "origin", &rules, &model, CommandKind::Save(bytes.clone()), &limits).await? else { anyhow::bail!("not saved") };
    let Outcome::Saved(id) = operator.run(&state, "origin", &rules, &model, CommandKind::Save(bytes), &limits).await? else { anyhow::bail!("not saved") };
    ensure!(
        capture()?
            .prepare(&state, "origin")
            .await?
            .save_reviewed(&state, &rules, &model, vec![0], &limits)
            .await
            .is_err(),
        "invalid checkpoint accepted"
    );
    ensure!(
        state
            .inner
            .session_coordinator
            .finish_run(session.id.as_str(), "origin")
            .await
    );
    turn(&state, &session, "claim").await?;
    ensure!(matches!(
        capture()?
            .prepare(&state, "claim")
            .await?
            .recover(&state, &rules, &model, &id, &limits)
            .await?,
        Recovery::Unsent
    ));
    ensure!(
        !audit.exists(),
        "provider contacted before valid pending claim"
    );
    crate::mcp::SMOKE_TRUST
        .scope((endpoint.clone(), cert.clone()), async {
            fs::write(root.join("reply-on-submit"), b"")?;
            ensure!(matches!(operator.run(&state, "claim", &rules, &model, CommandKind::FirstSubmit(&immediate), &limits).await?, Outcome::Taken(v) if v == json!({"content":[]})));
            fs::remove_file(root.join("reply-on-submit"))?;
            ensure!(matches!(operator.run(&state, "claim", &rules, &model, CommandKind::FirstSubmit(&id), &limits).await?, Outcome::Uncertain));
            ensure!(
                capture()?
                    .prepare(&state, "claim")
                    .await?
                    .associate_reviewed(&state, &rules, &model, &id, &limits)
                    .await
                    .is_err(),
                "double claim"
            );
            Ok::<_, anyhow::Error>(())
        })
        .await?;
    ensure!(
        tokio::time::timeout(TIMEOUT, child.wait()).await??.code() == Some(23),
        "provider did not commit and exit"
    );
    ensure!(
        state
            .inner
            .session_coordinator
            .finish_run(session.id.as_str(), "claim")
            .await
    );
    drop(generation); // Shutdown drains live workspace generation leases.
    state.shutdown().await?;
    drop(state);
    let (mut restarted, bound) = provider(&root, port).await?;
    ensure!(bound == port);
    let state = AppState::open_database_with_services(&db, services()).await?;
    session = state
        .inner
        .store
        .get_session(session.id.as_str())
        .await?
        .context("session lost")?;
    turn(&state, &session, "recover").await?;
    let generation = state
        .try_plugin_snapshot_for_tenant("local", directory)
        .await
        .map_err(anyhow::Error::msg)?;
    let capture = || {
        Authority::capture(
            &state,
            &session,
            directory,
            &rules,
            &model,
            generation.clone(),
            &review,
        )
    };
    crate::mcp::SMOKE_TRUST
        .scope((endpoint.clone(), cert), async {
            let prepared = capture()?.prepare(&state, "recover").await?;
            let mut revoked = session.clone();
            revoked.permission = Some(vec![]);
            state.inner.store.update_session(&revoked).await?;
            let before = fs::read(&audit)?;
            ensure!(prepared
                .recover(&state, &rules, &model, &id, &limits)
                .await
                .is_err());
            ensure!(
                before == fs::read(&audit)?,
                "revoked local grant contacted provider"
            );
            state.inner.store.update_session(&session).await?;
            let mut revoked = capture()?.binding;
            revoked.authority_sha256[0] ^= 1;
            fs::write(root.join("review.json"), serde_json::to_vec(&revoked)?)?;
            ensure!(matches!(
                prepared
                    .recover(&state, &rules, &model, &id, &limits)
                    .await?,
                Recovery::Uncertain
            ));
            fs::write(root.join("review.json"), serde_json::to_vec(&capture()?.binding)?)?;
            ensure!(matches!(operator.run(&state, "recover", &rules, &model, CommandKind::TakeResult(&id), &limits).await?, Outcome::Taken(v) if v == json!({"content":[]})));
            for used in [&id, &immediate] {
                ensure!(operator.run(&state, "recover", &rules, &model, CommandKind::TakeResult(used), &limits).await.is_err());
                ensure!(operator.run(&state, "recover", &rules, &model, CommandKind::FirstSubmit(used), &limits).await.is_err());
            }
            Ok::<_, anyhow::Error>(())
        })
        .await?;
    let methods = fs::read_to_string(audit)?;
    let operations: Vec<_> = methods
        .lines()
        .filter(|m| {
            !matches!(
                *m,
                "initialize"
                    | "notifications/initialized"
                    | "tools/list"
                    | "io.neoism.fixture-intent.v1/describe"
            )
        })
        .collect();
    ensure!(
        operations
            == [
                "io.neoism.fixture-intent.v1/submit",
                "io.neoism.fixture-intent.v1/submit",
                "io.neoism.fixture-intent.v1/lookup",
                "io.neoism.fixture-intent.v1/lookup"
            ],
        "unexpected provider operations: {operations:?}"
    );
    restarted.kill().await?;
    state.inner.store.finish_run("recover", "completed", None).await?;
    ensure!(state.inner.session_coordinator.finish_run(session.id.as_str(), "recover").await);
    drop(generation);
    state.shutdown().await?;
    println!("reviewed SessionStore HTTPS smoke passed: immediate and lost reply; one submit per intent; store reopen and provider restart; local and provider revocation; one result take per intent");
    Ok(())
}