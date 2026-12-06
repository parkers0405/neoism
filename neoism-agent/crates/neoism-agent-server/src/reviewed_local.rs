use super::*;
use neoism_agent_composition::Limits;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct OperatorReview {
    session: String,
    directory: String,
    server: String,
    tool: String,
    endpoint: String,
    provider: ProviderPin,
    definition_sha256: [u8; 32],
}

impl OperatorReview {
    /// Inline launcher-owned data: no path resolution, workspace discovery,
    /// merged config, or network fetch. Absence and malformed opt-in fail shut.
    pub(super) fn from_launcher() -> Result<Self> {
        let raw = std::env::var("NEOISM_LOCAL_REVIEW_V1").context("local review not enabled")?;
        Self::parse(&raw)
    }

    pub(super) fn parse(raw: &str) -> Result<Self> {
        ensure!(raw.len() <= 8192, "local review too large");
        let review: Self = serde_json::from_str(raw).context("invalid local review")?;
        let url = reqwest::Url::parse(&review.endpoint)?;
        ensure!(url.scheme() == "https" && url.host_str() == Some("127.0.0.1"), "local intent requires loopback HTTPS");
        Ok(review)
    }

    pub(super) fn capture(&self, state: &AppState, session: &SessionInfo, directory: &str,
        rules: &[PermissionRule], model: &UserModel, generation: PluginGenerationLease) -> Result<Authority> {
        ensure!(session.id.as_str() == self.session && directory == self.directory
            && crate::caller::session_tenant(session) == "local", "outside local review scope");
        Authority::capture(state, session, directory, rules, model, generation, &Review {
            server: &self.server, tool: &self.tool, endpoint: &self.endpoint, provider: &self.provider,
            definition_sha256: self.definition_sha256,
        })
    }
}

impl Prepared {
    /// Explicit submit, not a recover-or-create API. Only the atomic winner
    /// can supply `first`. After association, every failure is uncertain.
    pub(super) async fn submit_and_take(&self, state: &AppState, rules: &[PermissionRule], model: &UserModel,
        id: &str, limits: &Limits) -> Result<Recovery> {
        let first = self.associate_reviewed(state, rules, model, id, limits).await?;
        let key = first.key();
        let attempt = tokio::time::timeout(TIMEOUT, async {
            let mut remote = DetachedRemote::connect(&self.authority.config, TIMEOUT, self.authority.binding.clone()).await?;
            remote.verify_lookup_protocol().await?;
            ensure!(self.lookup_reviewed(state, rules, model, id, limits).await? == Some(key), "operation scope changed");
            let result = remote.first_submit(first).await?;
            self.take_reviewed(state, rules, model, id, key).await?;
            Ok::<_, anyhow::Error>(result)
        }).await;
        Ok(match attempt { Ok(Ok(result)) => Recovery::Observed(result), _ => Recovery::Uncertain })
    }
}

/// Trusted in-process host commands, deliberately not Deserialize or HTTP tools.
pub enum LocalIntentCommand<'a> {
    Save(Vec<u8>),
    FirstSubmit(&'a str),
    TakeResult(&'a str),
}

pub enum LocalIntentOutcome {
    Saved(String),
    Unsent,
    Uncertain,
    Taken(Value),
}

/// Called only by a trusted local embedder in its interactive turn. `rules`
/// and `model` must be the effective turn inputs, never request-body claims.
/// The launcher selects the only eligible session, directory and provider.
pub async fn local_reviewed_intent(state: &AppState, active: &str, rules: &[PermissionRule], model: &UserModel,
    command: LocalIntentCommand<'_>, limits: &Limits) -> Result<LocalIntentOutcome> {
    OperatorReview::from_launcher()?.run(state, active, rules, model, command, limits).await
}

impl OperatorReview {
    pub(super) async fn run(&self, state: &AppState, active: &str, rules: &[PermissionRule], model: &UserModel,
        command: LocalIntentCommand<'_>, limits: &Limits) -> Result<LocalIntentOutcome> {
        let session = state.inner.store.get_session(&self.session).await?.context("local reviewed session unavailable")?;
        ensure!(crate::caller::session_tenant(&session) == "local" && session.directory == self.directory, "outside local review scope");
        let generation = state.try_plugin_snapshot_for_tenant("local", &self.directory).await.map_err(anyhow::Error::msg)?;
        let prepared = self.capture(state, &session, &self.directory, rules, model, generation)?.prepare(state, active).await?;
        let outcome = match command {
            LocalIntentCommand::Save(snapshot) => return Ok(LocalIntentOutcome::Saved(prepared.save_reviewed(state, rules, model, snapshot, limits).await?)),
            LocalIntentCommand::FirstSubmit(id) => prepared.submit_and_take(state, rules, model, id, limits).await?,
            LocalIntentCommand::TakeResult(id) => prepared.recover(state, rules, model, id, limits).await?,
        };
        Ok(match outcome {
            Recovery::Observed(value) => LocalIntentOutcome::Taken(value),
            Recovery::Unsent => LocalIntentOutcome::Unsent,
            Recovery::Uncertain => LocalIntentOutcome::Uncertain,
        })
    }
}