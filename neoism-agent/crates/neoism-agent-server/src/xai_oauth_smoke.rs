use super::{definitions, ToolOwner::*};
use futures::StreamExt;
use neoism_agent_builtins::{
    auth_store::AuthStore, provider::ProviderRegistry, provider_error::ProviderError,
};
use neoism_agent_core::{
    AuthInfo, ProviderGenerationRequest, ProviderMessage, ProviderRole, ProviderStreamEvent::*,
};
use serde_json::json;

#[tokio::test]
#[ignore = "uses live xAI OAuth quota; requires separate explicit opt-in"]
async fn live_xai_oauth_grok_47_hello() {
    assert!(
        std::env::var("NEOISM_LIVE_XAI_HELLO").as_deref() == Ok("1"),
        "live xAI verification not authorized"
    );
    let store = AuthStore::from_env();
    assert!(
        matches!(store.get("xai").await, Ok(Some(AuthInfo::OAuth { .. }))),
        "default xAI connection must be OAuth"
    );

    // No workspace, session history, user plugins, or execution loop. Only schemas
    // cross the provider boundary. Pin the production host and default effort.
    let mut request: ProviderGenerationRequest = serde_json::from_value(json!({
        "providerId": "xai", "modelId": "grok-4.7", "messages": [],
        "api": {"id": "grok-4.7", "url": "https://api.x.ai/v1", "npm": "@ai-sdk/xai"}
    }))
    .unwrap();
    request.messages.push(ProviderMessage::text(ProviderRole::User, "hello"));
    request.tools = [Workspace, Documentation, Memory, Skills, Lsp, Subagents, Goals, Artifacts, Interactions]
        .into_iter()
        .flat_map(definitions)
        .map(|tool| tool.item())
        .filter(|tool| crate::tool_allowed_for_model(&tool.id, "grok-4.7", None))
        .filter(|tool| !matches!(tool.id.as_str(), "generate_image" | "generate_video"))
        .collect();
    request.tools.sort_by(|a, b| a.id.cmp(&b.id));
    assert!(request.tools.iter().any(|tool| tool.id == "compose"));
    let registry = ProviderRegistry::from_env(store);
    tokio::time::timeout(std::time::Duration::from_secs(90), async {
        let mut stream = registry.stream(request).await.unwrap_or_else(|_| panic!("xAI setup failed"));
        let mut reply = String::new();
        let mut ended = false;
        let mut finished = false;
        while let Some(event) = stream.events.next().await {
            assert!(!finished, "unexpected event after finish");
            match event.unwrap_or_else(|error| {
                if let Some(http) = error.downcast_ref::<ProviderError>() {
                    if http.provider == "xAI" && http.body.is_none() {
                        panic!("{http}");
                    }
                }
                panic!("xAI stream failed")
            }) {
                TextDelta { delta, .. } => reply.push_str(&delta),
                TextEnd { .. } => ended = true,
                ToolInputStart { .. } | ToolCall { .. } => panic!("tool requested, not executed"),
                Finish { finish, .. } => {
                    assert!(matches!(finish.as_deref(), Some("stop" | "completed")));
                    finished = true;
                }
                _ => {}
            }
        }
        assert!(ended && finished && !reply.trim().is_empty(), "missing visible text or completion");
        println!("xAI returned {} visible characters and completed", reply.trim().chars().count());
    })
    .await
    .expect("xAI hello timed out");
}