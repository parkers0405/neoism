//! Local operator, real workflow routes, no model provider or MCP service.
use anyhow::{ensure, Context, Result};
use axum::{body::{to_bytes, Body}, http::Request};
use neoism_agent_server::{standard_services, EmbeddedAgent, EmbeddedOptions};
use neoism_agent_service_api::{DocumentationPage, DocumentationPageSummary, DocumentationSearchHit, DocumentationService, ServiceError};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, sync::Arc, time::Duration};

struct Docs;
impl DocumentationService for Docs {
    fn list(&self) -> Result<Vec<DocumentationPageSummary>, ServiceError> {
        Ok(vec![DocumentationPageSummary { path: "One.md".into(), title: "One".into() }])
    }
    fn search(&self, _: &str, _: usize) -> Result<Vec<DocumentationSearchHit>, ServiceError> { unreachable!() }
    fn read(&self, _: &str) -> Result<DocumentationPage, ServiceError> { unreachable!() }
}

const SOURCE: &str = "---\nid: probe\nname: Probe\nschedule:\n  frequency: cron\n  cron: '0 * * * *'\naction:\n  kind: compose\n  toolIds: [docs]\n  code: |\n    const s = JSON.parse(describe('neoism.docs').inputSchemaJson);\n    if (s.properties.operation.const !== 'list' || describe('neoism.read') !== null) throw 'bad catalog';\n    return (await tools.neoism.docs({operation:'list'})).documents[0].path;\n---\n";

async fn request(agent: &EmbeddedAgent, dir: &Path, suffix: &str, post: bool, revision: &str) -> Result<(u16, Value)> {
    let req = Request::builder().uri(format!("/v2/plugins/dev.neoism.workflows/probe{suffix}"))
        .method(if post { "POST" } else { "GET" }).header("authorization", "Bearer workflow-fixture")
        .header("x-neoism-directory", dir.to_str().unwrap()).header("if-match", format!("\"{revision}\""))
        .body(Body::empty())?;
    let res = agent.request(req).await?;
    Ok((res.status().as_u16(), serde_json::from_slice(&to_bytes(res.into_body(), 128*1024).await?)?))
}

async fn phase(root: &Path, phase: &str, previous: &str) -> Result<String> {
    let dir = root.join("workspace");
    let path = dir.join(".neoism/workflows/probe.md");
    let revision = || -> Result<String> { Ok(format!("sha256:{:x}", Sha256::digest(fs::read(&path)?))) };
    let options = EmbeddedOptions::new(root.join("state.db"), standard_services().with_documentation(Arc::new(Docs)))
        .with_config(if phase == "deny" { json!({"permission":{"docs":"deny"}}) } else { json!({}) })?;
    let agent = EmbeddedAgent::open(options).await?;
    let scheduled = phase == "allow";
    let (status, run) = request(&agent, &dir, if scheduled { "/activate" } else { "/run" }, true, &revision()?).await?;
    if phase == "review" {
        ensure!(status == 403, "expected operator review: {status} {run}");
        let identity = run["message"].as_str().context("no error message")?.split("approval identity: ").nth(1).context("missing approval identity")?.to_owned();
        agent.close().await?;
        return Ok(identity);
    }
    ensure!(status == 200, "run admission: {status} {run}");
    let get = |id: &str| format!("/runs/{id}");
    let terminal = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let suffix = if scheduled { "/runs".into() } else { get(run["id"].as_str().context("missing run ID")?) };
            let (status, history) = request(&agent, &dir, &suffix, false, &revision()?).await?;
            let item = if scheduled { history["runs"][0].clone() } else { history };
            ensure!(status == 200, "history: {item}");
            if !item["finishedAt"].is_null() { return anyhow::Ok(item); }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }).await??;
    ensure!(terminal["sessionId"].is_null(), "unexpected model session");
    if phase == "allow" {
        ensure!(terminal["trigger"] == "scheduledCompose", "not clock-dispatched: {terminal}");
        ensure!(terminal["composeResult"]["value"] == "One.md", "{terminal}");
    } else {
        ensure!(terminal["status"] == "failed" && terminal["error"].as_str().is_some_and(|s| s.contains("workspace policy")), "{terminal}");
        let (_, saved) = request(&agent, &dir, &get(previous), false, &revision()?).await?;
        ensure!(saved["composeResult"]["value"] == "One.md", "history lost after reopen");
        let original = fs::read_to_string(&path)?;
        fs::write(&path, format!("{original}\n"))?;
        let (status, _) = request(&agent, &dir, "/run", true, &revision()?).await?;
        ensure!(status == 403, "edited workflow retained approval");
        fs::write(&path, original.replace("return (await", "return +* (await"))?;
        let (status, error) = request(&agent, &dir, "/run", true, &revision()?).await?;
        ensure!(status != 200 && error.to_string().contains("Invalid workflow composition"), "bad code reached approval: {status} {error}");
    }
    agent.close().await?;
    Ok(terminal["id"].as_str().context("missing terminal ID")?.to_owned())
}

fn main() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    for key in ["HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME"] { std::env::set_var(key, &root); }
    std::env::set_var("NEOISM_AGENT_TOKEN", "workflow-fixture");
    std::env::set_var("NEOISM_AGENT_DISABLE_MODELS_FETCH", "1");
    std::env::set_var("NEOISM_WORKFLOW_COMPOSE_DOCS_PERMISSION", "allow");
    std::env::remove_var("NEOISM_WORKFLOW_COMPOSE_APPROVALS");
    let workflows = root.join("workspace/.neoism/workflows");
    fs::create_dir_all(&workflows)?;
    let at = (chrono::Utc::now() + chrono::Duration::seconds(8)).to_rfc3339();
    fs::write(workflows.join("probe.md"), SOURCE.replace("frequency: cron\n  cron: '0 * * * *'", &format!("at: '{at}'")))?;
    let run = |p, id: &str| tokio::runtime::Runtime::new()?.block_on(phase(&root, p, id));
    let identity = run("review", "")?;
    std::env::set_var("NEOISM_WORKFLOW_COMPOSE_APPROVALS", identity);
    let id = run("allow", "")?;
    run("deny", &id)?;
    println!("PASS unattended: exact approval, scoped schema, no model session, reopened history, current deny, source revision fence");
    Ok(())
}