use std::path::{Path, PathBuf};

use neoism_agent_service_api::{
    ConfigDiscoveryRoot, ConfigDiscoveryScope, ConfigLayer, ConfigSnapshot,
    ConfigSnapshotRequest, ConfigSourceService, ConfigUpdate, ConfigUpdateRequest,
    ConfigWritableTarget, ServiceError, ServiceFuture,
};
use serde_json::{json, Value};

const GUI_SOURCE: &str = "neoism:user-gui";
const MCP_SOURCE: &str = "neoism:user-mcp";
const PROJECT_SOURCE: &str = "neoism:project";
const PROJECT_MCP_SOURCE: &str = "neoism:project-mcp";
const LEGACY_NATIVE_MCP_IDS: [&str; 3] = ["neoism-docs", "neoism-memory", "neoism-notes"];

#[cfg(test)]
thread_local! {
    // Per-thread instrumentation avoids PATH/current-dir mutation and parallel
    // test races while observing the actual snapshot -> Git launch path.
    static GIT_ROOT_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, Debug)]
pub struct NeoismConfigSourceService {
    gui_path: PathBuf,
}

impl NeoismConfigSourceService {
    pub fn new() -> Self {
        Self {
            gui_path: neoism_extensions::agent_config::agent_config_path(),
        }
    }

    #[cfg(test)]
    fn at(gui_path: PathBuf) -> Self {
        Self { gui_path }
    }

    fn user_root(&self) -> PathBuf {
        self.gui_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    }

    pub(crate) fn workspace_root(workspace: &Path) -> PathBuf {
        if workspace.is_absolute() {
            workspace.to_path_buf()
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(workspace)
        }
    }

    fn git_root(workspace: &Path) -> PathBuf {
        #[cfg(test)]
        GIT_ROOT_PROBES.with(|count| count.set(count.get() + 1));
        let mut command = neoism_agent_service_api::background_process::command("git");
        command
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(workspace);
        command
            .output()
            .ok()
            .filter(|output| output.status.success())
            .and_then(|output| {
                let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
                (!path.is_empty()).then(|| PathBuf::from(path))
            })
            .unwrap_or_else(|| workspace.to_path_buf())
    }

    fn read(path: &Path) -> Result<Value, ServiceError> {
        if !path.is_file() {
            return Ok(json!({}));
        }
        let text = std::fs::read_to_string(path)?;
        parse_jsonc(&text).map_err(|error| {
            ServiceError::new(format!("failed to parse {}: {error}", path.display()))
        })
    }

    fn write(path: &Path, document: &Value) -> Result<(), ServiceError> {
        neoism_agent_service_api::write_config_document(path, document)
    }

    fn migrate_project_config(workspace: &Path) -> Result<(), ServiceError> {
        // Snapshots are frequent. Do not start Git (or canonicalize paths) unless
        // there is actually a legacy file in this workspace to migrate. A file
        // in an ancestor is deliberately not a migration candidate.
        let source = workspace.join("neoism.json");
        if !source.is_file() {
            return Ok(());
        }
        let project = Self::git_root(workspace);
        // Git resolves symlinks and dot components and may use a different
        // Windows path spelling. Compare filesystem identities, not strings.
        if project != workspace
            && std::fs::canonicalize(&project)? != std::fs::canonicalize(workspace)?
        {
            return Ok(());
        }
        let target = workspace.join(".neoism/config.json");
        let migrated = Self::project_document(Self::read(&source)?);
        let mut document = Self::read(&target)?;
        if !document.is_object() {
            document = json!({});
        }
        let agent = document
            .as_object_mut()
            .expect("object initialized")
            .entry("agent")
            .or_insert_with(|| json!({}));
        merge_missing(agent, migrated);
        Self::write(&target, &document)?;
        std::fs::remove_file(source)?;
        Ok(())
    }

    fn project_gui(value: &Value) -> Value {
        let mut agent = value
            .get("agent")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        canonicalize_gui_agent(&mut agent);
        if !agent.contains_key("shell") {
            if let Some(shell) = value
                .get("terminal")
                .and_then(|terminal| terminal.get("shell"))
                .and_then(project_shell)
            {
                agent.insert("shell".into(), Value::String(shell));
            }
        }
        Value::Object(agent)
    }

    fn project_document(value: Value) -> Value {
        let grouped = value.as_object().is_some_and(|root| {
            [
                "appearance",
                "editor",
                "terminal",
                "ui",
                "presence",
                "keybinds",
                "renderer",
                "developer",
                "platform",
            ]
            .iter()
            .any(|key| root.contains_key(*key))
        });
        if grouped {
            Self::project_gui(&value)
        } else {
            value
        }
    }

    fn mcp_document(value: &Value) -> Value {
        let mut map = value
            .get("mcp")
            .and_then(Value::as_object)
            .or_else(|| value.as_object())
            .cloned()
            .unwrap_or_default();
        // These product-owned services are injected in-process and exposed as
        // native tools. Ignore stale extension-era subprocess entries so an
        // old mcp.json cannot shadow or duplicate the native capability.
        for id in LEGACY_NATIVE_MCP_IDS {
            map.remove(id);
        }
        json!({ "mcp": map })
    }

    fn update_path(
        &self,
        workspace: &Path,
        source_id: &str,
    ) -> Result<(PathBuf, Vec<String>), ServiceError> {
        let workspace = Self::workspace_root(workspace);
        match source_id {
            GUI_SOURCE => Ok((self.gui_path.clone(), vec!["agent".into()])),
            MCP_SOURCE => Ok((self.user_root().join("mcp.json"), Vec::new())),
            PROJECT_SOURCE => {
                Ok((workspace.join(".neoism/config.json"), vec!["agent".into()]))
            }
            PROJECT_MCP_SOURCE => Ok((workspace.join(".neoism/mcp.json"), Vec::new())),
            _ => Err(ServiceError::new(format!(
                "config source `{source_id}` is not writable"
            ))),
        }
    }
}

fn canonicalize_gui_agent(agent: &mut serde_json::Map<String, Value>) {
    for (legacy, canonical) in [
        ("disabled-providers", "disabledProviders"),
        ("enabled-providers", "enabledProviders"),
        ("reasoning-effort", "variant"),
        ("text-verbosity", "textVerbosity"),
        ("small-model", "smallModel"),
        ("default-agent", "defaultAgent"),
        ("default-subagent-harness", "defaultSubagentHarness"),
        ("dangerously-skip-permissions", "dangerouslySkipPermissions"),
    ] {
        move_legacy_key(agent, legacy, canonical);
    }

    if let Some(experimental) =
        agent.get_mut("experimental").and_then(Value::as_object_mut)
    {
        for (legacy, canonical) in [
            ("disable-paste-summary", "disablePasteSummary"),
            ("batch-tool", "batchTool"),
            ("open-telemetry", "openTelemetry"),
            ("primary-tools", "primaryTools"),
        ] {
            move_legacy_key(experimental, legacy, canonical);
        }
    }

    for group in ["agent", "mode"] {
        let Some(profiles) = agent.get_mut(group).and_then(Value::as_object_mut) else {
            continue;
        };
        for profile in profiles.values_mut().filter_map(Value::as_object_mut) {
            move_legacy_key(profile, "top-p", "topP");
            move_legacy_key(profile, "max-steps", "maxSteps");
        }
    }
}

fn move_legacy_key(
    map: &mut serde_json::Map<String, Value>,
    legacy: &str,
    canonical: &str,
) {
    let legacy_value = map.remove(legacy);
    if !map.contains_key(canonical) {
        if let Some(value) = legacy_value {
            map.insert(canonical.to_string(), value);
        }
    }
}

impl Default for NeoismConfigSourceService {
    fn default() -> Self {
        Self::new()
    }
}

impl ConfigSourceService for NeoismConfigSourceService {
    fn display_name(&self) -> Result<Option<String>, ServiceError> {
        let document = Self::read(&self.gui_path)?;
        Ok(document
            .pointer("/presence/display-name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(|name| name.chars().take(32).collect()))
    }

    fn snapshot(
        &self,
        request: &ConfigSnapshotRequest,
    ) -> Result<ConfigSnapshot, ServiceError> {
        self.snapshot_with_project_disabled(
            request,
            std::env::var("NEOISM_DISABLE_PROJECT_CONFIG").as_deref() == Ok("1"),
        )
    }

    fn update<'a>(
        &'a self,
        request: &'a ConfigUpdateRequest,
    ) -> ServiceFuture<'a, Result<ConfigSnapshot, ServiceError>> {
        self.update_config(request)
    }
}

impl NeoismConfigSourceService {
    fn snapshot_with_project_disabled(
        &self,
        request: &ConfigSnapshotRequest,
        disabled: bool,
    ) -> Result<ConfigSnapshot, ServiceError> {
        if request.installation || disabled {
            let layers = vec![
                ConfigLayer {
                    source_id: GUI_SOURCE.into(),
                    scope: ConfigDiscoveryScope::Installation,
                    document: Self::project_gui(&Self::read(&self.gui_path)?),
                    writable: true,
                },
                ConfigLayer {
                    source_id: MCP_SOURCE.into(),
                    scope: ConfigDiscoveryScope::Installation,
                    document: Self::mcp_document(&Self::read(
                        &self.user_root().join("mcp.json"),
                    )?),
                    writable: true,
                },
            ];
            return Ok(ConfigSnapshot {
                identity: layers
                    .iter()
                    .map(|layer| format!("{}\0{}", layer.source_id, layer.document))
                    .collect::<Vec<_>>()
                    .join("\0"),
                workspace: if request.installation {
                    self.user_root()
                } else {
                    Self::workspace_root(&request.workspace)
                },
                layers,
                discovery_roots: vec![ConfigDiscoveryRoot {
                    scope: neoism_agent_service_api::ConfigDiscoveryScope::Installation,
                    source_id: "neoism:user-root".into(),
                    path: self.user_root(),
                }],
                writable_target: ConfigWritableTarget {
                    source_id: GUI_SOURCE.into(),
                    label: "global Neoism config".into(),
                },
            });
        }
        let workspace = Self::workspace_root(&request.workspace);
        Self::migrate_project_config(&workspace)?;
        let gui = Self::read(&self.gui_path)?;
        let mcp = Self::read(&self.user_root().join("mcp.json"))?;
        let project_config = Self::read(&workspace.join(".neoism/config.json"))?;
        let project_mcp = Self::read(&workspace.join(".neoism/mcp.json"))?;
        let layers = vec![
            ConfigLayer {
                source_id: GUI_SOURCE.into(),
                scope: ConfigDiscoveryScope::Installation,
                document: Self::project_gui(&gui),
                writable: true,
            },
            ConfigLayer {
                source_id: MCP_SOURCE.into(),
                scope: ConfigDiscoveryScope::Installation,
                document: Self::mcp_document(&mcp),
                writable: true,
            },
            ConfigLayer {
                source_id: PROJECT_SOURCE.into(),
                scope: ConfigDiscoveryScope::Workspace,
                document: Self::project_gui(&project_config),
                writable: true,
            },
            ConfigLayer {
                source_id: PROJECT_MCP_SOURCE.into(),
                scope: ConfigDiscoveryScope::Workspace,
                document: Self::mcp_document(&project_mcp),
                writable: true,
            },
        ];
        let identity = layers
            .iter()
            .map(|layer| format!("{}\0{}", layer.source_id, layer.document))
            .collect::<Vec<_>>()
            .join("\0");
        Ok(ConfigSnapshot {
            identity,
            workspace: workspace.clone(),
            layers,
            discovery_roots: vec![
                ConfigDiscoveryRoot {
                    scope: neoism_agent_service_api::ConfigDiscoveryScope::Installation,
                    source_id: "neoism:user-root".into(),
                    path: self.user_root(),
                },
                ConfigDiscoveryRoot {
                    scope: neoism_agent_service_api::ConfigDiscoveryScope::Workspace,
                    source_id: "neoism:project-root".into(),
                    path: workspace.join(".neoism"),
                },
            ],
            writable_target: ConfigWritableTarget {
                source_id: PROJECT_SOURCE.into(),
                label: "Neoism workspace config".into(),
            },
        })
    }

    fn update_config<'a>(
        &'a self,
        request: &'a ConfigUpdateRequest,
    ) -> ServiceFuture<'a, Result<ConfigSnapshot, ServiceError>> {
        Box::pin(async move {
            let (path, prefix) =
                self.update_path(&request.workspace, &request.source_id)?;
            let mut document = Self::read(&path)?;
            match &request.update {
                ConfigUpdate::ReplaceDocument {
                    document: replacement,
                } if prefix.is_empty() => document = replacement.clone(),
                ConfigUpdate::ReplaceDocument {
                    document: replacement,
                } => set_value(&mut document, &prefix, replacement.clone()),
                ConfigUpdate::SetValue { path, value } => {
                    let mut full = prefix;
                    // Dedicated MCP sources project a bare map as {"mcp": map}.
                    // Translate canonical paths back to that representation;
                    // adding a wrapper beside bare entries hides every sibling
                    // on the next read. Existing wrapped documents stay wrapped.
                    let bare_mcp =
                        matches!(
                            request.source_id.as_str(),
                            MCP_SOURCE | PROJECT_MCP_SOURCE
                        ) && document.get("mcp").and_then(Value::as_object).is_none();
                    let path = if bare_mcp && path.first().is_some_and(|key| key == "mcp")
                    {
                        &path[1..]
                    } else {
                        path.as_slice()
                    };
                    full.extend(path.iter().cloned());
                    set_value(&mut document, &full, value.clone());
                }
            }
            Self::write(&path, &document)?;
            self.snapshot(&ConfigSnapshotRequest::new(&request.workspace))
        })
    }
}

fn set_value(document: &mut Value, path: &[String], value: Value) {
    if path.is_empty() {
        *document = value;
        return;
    }
    let mut current = document;
    for component in &path[..path.len() - 1] {
        if !current.is_object() {
            *current = json!({});
        }
        current = current
            .as_object_mut()
            .expect("object initialized")
            .entry(component)
            .or_insert_with(|| json!({}));
    }
    if !current.is_object() {
        *current = json!({});
    }
    current
        .as_object_mut()
        .expect("object initialized")
        .insert(path.last().unwrap().clone(), value);
}

fn merge_missing(target: &mut Value, source: Value) {
    let (Some(target), Some(source)) = (target.as_object_mut(), source.as_object())
    else {
        return;
    };
    for (key, value) in source {
        match target.get_mut(key) {
            Some(existing) if existing.is_object() && value.is_object() => {
                merge_missing(existing, value.clone())
            }
            Some(_) => {}
            None => {
                target.insert(key.clone(), value.clone());
            }
        }
    }
}

fn project_shell(value: &Value) -> Option<String> {
    match value {
        Value::String(shell) => {
            let shell = shell.trim();
            (!shell.is_empty()).then(|| shell.to_string())
        }
        Value::Object(shell) => {
            let program = shell.get("program")?.as_str()?.trim();
            if program.is_empty() {
                return None;
            }
            let args = shell
                .get("args")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" ");
            Some(if args.is_empty() {
                program.to_string()
            } else {
                format!("{program} {args}")
            })
        }
        _ => None,
    }
}

fn parse_jsonc(text: &str) -> Result<Value, serde_json::Error> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut string = false;
    let mut escaped = false;
    while let Some(ch) = chars.next() {
        if string {
            out.push(ch);
            if ch == '"' && !escaped {
                string = false;
            }
            escaped = ch == '\\' && !escaped;
            if ch != '\\' {
                escaped = false;
            }
        } else if ch == '"' {
            string = true;
            out.push(ch);
        } else if ch == '/' && chars.peek() == Some(&'/') {
            chars.next();
            for next in chars.by_ref() {
                if next == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else if ch == '/' && chars.peek() == Some(&'*') {
            chars.next();
            let mut prior = '\0';
            for next in chars.by_ref() {
                if prior == '*' && next == '/' {
                    break;
                }
                prior = next;
            }
        } else {
            out.push(ch);
        }
    }
    serde_json::from_str(&strip_trailing_commas(&out))
}

fn strip_trailing_commas(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut string = false;
    let mut escaped = false;
    while let Some(ch) = chars.next() {
        if string {
            out.push(ch);
            if ch == '"' && !escaped {
                string = false;
            }
            escaped = ch == '\\' && !escaped;
            if ch != '\\' {
                escaped = false;
            }
        } else if ch == '"' {
            string = true;
            out.push(ch);
        } else if ch == ',' {
            let mut rest = chars.clone();
            while rest.peek().is_some_and(|next| next.is_whitespace()) {
                rest.next();
            }
            if !matches!(rest.peek(), Some('}' | ']')) {
                out.push(ch);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn profile_name_reads_only_native_presence_config() {
        use neoism_agent_service_api::ConfigSourceService;
        let root =
            std::env::temp_dir().join(format!("neoism-identity-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("config.json");
        std::fs::write(
            &path,
            r#"{ // native JSONC
            "presence": {"display-name": "  Fern  ",}, "agent": {"name": "Not a person"}
        }"#,
        )
        .unwrap();
        let config = super::NeoismConfigSourceService::at(path.clone());
        assert_eq!(config.display_name().unwrap().as_deref(), Some("Fern"));
        std::fs::write(
            &path,
            r#"{"presence":{"display-name":" "},"agent":{"name":"Not a person"}}"#,
        )
        .unwrap();
        assert_eq!(config.display_name().unwrap(), None);
        std::fs::remove_dir_all(root).unwrap();
    }
    use super::*;

    struct MigrationFixture(PathBuf);

    impl MigrationFixture {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "neoism-config-migration-{name}-{}",
                std::process::id()
            ));
            std::fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn init_git(&self) {
            let output = neoism_agent_service_api::background_process::command("git")
                .args(["init", "--quiet"])
                .arg(&self.0)
                .output()
                .expect("Git is required for migration regression tests");
            assert!(output.status.success(), "{output:?}");
        }

        fn service(&self) -> NeoismConfigSourceService {
            NeoismConfigSourceService::at(self.0.join("user/config.json"))
        }

        fn legacy(&self) {
            std::fs::write(self.0.join("neoism.json"), r#"{"model":"legacy/model"}"#)
                .unwrap();
        }
    }

    impl Drop for MigrationFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn project_and_global_mcp_files_preserve_oauth_configuration() {
        let fixture = MigrationFixture::new("mcp-oauth-scopes");
        let global = fixture.0.join("user");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(fixture.0.join(".neoism")).unwrap();
        let remote = json!({
            "type": "remote",
            "url": "https://mcp.example.com/mcp",
            "oauth": {
                "clientId": "registered-client",
                "tokenUrl": "https://auth.example.com/token",
                "scope": "tools offline_access"
            }
        });
        for document in [json!({"remote": remote}), json!({"mcp": {"remote": remote}})] {
            let text = serde_json::to_vec(&document).unwrap();
            std::fs::write(global.join("mcp.json"), &text).unwrap();
            std::fs::write(fixture.0.join(".neoism/mcp.json"), &text).unwrap();
            let snapshot = fixture.service().snapshot(&ConfigSnapshotRequest::new(&fixture.0)).unwrap();
            for source in [MCP_SOURCE, PROJECT_MCP_SOURCE] {
                let layer = snapshot.layers.iter().find(|layer| layer.source_id == source).unwrap();
                assert_eq!(layer.document["mcp"]["remote"], remote);
            }
        }
    }

    #[test]
    fn disabled_project_config_skips_reads_migration_and_workspace_discovery() {
        let fixture = MigrationFixture::new("disabled-project");
        let global = fixture.0.join("user");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(fixture.0.join(".neoism")).unwrap();
        std::fs::write(global.join("config.json"), r#"{"agent":{"model":"global/model"}}"#).unwrap();
        std::fs::write(global.join("mcp.json"), r#"{"global":{"command":["global"]}}"#).unwrap();
        // Invalid project files would fail a normal snapshot. A legacy file
        // must not migrate (or trigger a Git probe) while disabled either.
        std::fs::write(fixture.0.join(".neoism/config.json"), "invalid").unwrap();
        std::fs::write(fixture.0.join(".neoism/mcp.json"), "invalid").unwrap();
        fixture.legacy();
        let before = GIT_ROOT_PROBES.with(|count| count.get());
        let snapshot = fixture.service().snapshot_with_project_disabled(
            &ConfigSnapshotRequest::new(&fixture.0), true,
        ).unwrap();
        assert_eq!(snapshot.workspace, fixture.0);
        assert_eq!(snapshot.layers[0].document["model"], "global/model");
        assert!(snapshot.layers[1].document["mcp"]["global"].is_object());
        assert!(snapshot.layers.iter().all(|layer| layer.scope == ConfigDiscoveryScope::Installation));
        assert_eq!(snapshot.discovery_roots.len(), 1);
        assert_eq!(snapshot.discovery_roots[0].path, global);
        assert_eq!(snapshot.writable_target.source_id, GUI_SOURCE);
        assert_eq!(before, GIT_ROOT_PROBES.with(|count| count.get()));
        assert!(fixture.0.join("neoism.json").exists());
    }

    #[test]
    fn installation_snapshot_uses_actual_config_root_without_project_layers() {
        use std::fs;
        let fixture = MigrationFixture::new("installation");
        let global = fixture.0.join("user");
        fs::create_dir_all(&global).unwrap();
        fs::create_dir_all(fixture.0.join(".neoism")).unwrap();
        fs::write(
            global.join("config.json"),
            r#"{"agent":{"model":"global/model"}}"#,
        )
        .unwrap();
        fs::write(
            fixture.0.join(".neoism/config.json"),
            r#"{"model":"project/model"}"#,
        )
        .unwrap();
        let snapshot = fixture
            .service()
            .snapshot(&ConfigSnapshotRequest::installation())
            .unwrap();
        assert_eq!(snapshot.workspace, global);
        assert_eq!(snapshot.discovery_roots.len(), 1);
        assert_eq!(snapshot.discovery_roots[0].path, global);
        assert_eq!(
            snapshot.discovery_roots[0].scope,
            neoism_agent_service_api::ConfigDiscoveryScope::Installation
        );
        assert_eq!(snapshot.layers[0].document["model"], "global/model");
        assert!(snapshot
            .layers
            .iter()
            .all(|layer| layer.scope == ConfigDiscoveryScope::Installation));
        assert!(!snapshot
            .layers
            .iter()
            .any(|layer| layer.source_id == PROJECT_SOURCE));
    }

    #[tokio::test]
    async fn installation_mcp_preference_writes_only_global_gui_config() {
        let fixture = MigrationFixture::new("mcp-preference");
        let global = fixture.0.join("user");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(fixture.0.join(".neoism")).unwrap();
        std::fs::write(global.join("config.json"), r#"{"appearance":{"theme":"keep"},"agent":{"model":"keep/model"}}"#).unwrap();
        let project = fixture.0.join(".neoism/mcp.json");
        let original = r#"{"alpha":{"command":["private-command"],"enabled":true}}"#;
        std::fs::write(&project, original).unwrap();
        let service = fixture.service();
        let installation = service.snapshot(&ConfigSnapshotRequest::installation()).unwrap();
        assert_eq!(installation.writable_target.source_id, GUI_SOURCE);
        service.update(&ConfigUpdateRequest {
            workspace: installation.workspace,
            source_id: installation.writable_target.source_id,
            update: ConfigUpdate::SetValue {
                path: vec!["mcpEnabled".into(), "alpha".into()],
                value: json!(false),
            },
        }).await.unwrap();
        let saved = NeoismConfigSourceService::read(&global.join("config.json")).unwrap();
        assert_eq!(saved, json!({"appearance":{"theme":"keep"},"agent":{"model":"keep/model","mcpEnabled":{"alpha":false}}}));
        assert_eq!(std::fs::read_to_string(&project).unwrap(), original);
        assert!(!fixture.0.join(".neoism/config.json").exists());
        let snapshot = service.snapshot(&ConfigSnapshotRequest::new(&fixture.0)).unwrap();
        assert_eq!(snapshot.layers[0].document["mcpEnabled"]["alpha"], false);
    }

    #[test]
    fn snapshots_without_a_legacy_file_never_probe_git() {
        let fixture = MigrationFixture::new("no-legacy");
        let before = GIT_ROOT_PROBES.with(|count| count.get());
        for _ in 0..3 {
            fixture
                .service()
                .snapshot(&ConfigSnapshotRequest::new(&fixture.0))
                .unwrap();
        }
        // Even a candidate in an ancestor must not cause a subprocess.
        fixture.legacy();
        let workspace = fixture.0.join("nested");
        std::fs::create_dir_all(&workspace).unwrap();
        for path in [
            workspace.clone(),
            workspace.join("."),
            workspace.join("missing"),
        ] {
            for _ in 0..3 {
                fixture
                    .service()
                    .snapshot(&ConfigSnapshotRequest::new(path.clone()))
                    .unwrap();
            }
        }
        // A directory named neoism.json is not a legacy config file either.
        std::fs::create_dir_all(workspace.join("neoism.json")).unwrap();
        fixture
            .service()
            .snapshot(&ConfigSnapshotRequest::new(&workspace))
            .unwrap();
        assert_eq!(GIT_ROOT_PROBES.with(|count| count.get()), before);
        assert!(fixture.0.join("neoism.json").is_file());
        assert!(!workspace.join(".neoism/config.json").exists());
    }

    #[test]
    fn root_migration_accepts_dot_components_and_only_probes_once() {
        let fixture = MigrationFixture::new("dot-root");
        fixture.init_git();
        fixture.legacy();
        std::fs::create_dir_all(fixture.0.join("child")).unwrap();
        let workspace = fixture.0.join("child/../.");
        let before = GIT_ROOT_PROBES.with(|count| count.get());
        for _ in 0..3 {
            let snapshot = fixture
                .service()
                .snapshot(&ConfigSnapshotRequest::new(&workspace))
                .unwrap();
            assert_eq!(snapshot.layers[2].document["model"], "legacy/model");
        }
        assert_eq!(GIT_ROOT_PROBES.with(|count| count.get()), before + 1);
        assert!(!fixture.0.join("neoism.json").exists());
    }

    #[test]
    fn nested_workspace_does_not_migrate_a_non_root_legacy_file() {
        let fixture = MigrationFixture::new("nested");
        fixture.init_git();
        fixture.legacy();
        let nested = fixture.0.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("neoism.json"), r#"{"model":"nested/model"}"#)
            .unwrap();
        fixture
            .service()
            .snapshot(&ConfigSnapshotRequest::new(&nested))
            .unwrap();
        assert!(nested.join("neoism.json").is_file());
        assert!(fixture.0.join("neoism.json").is_file());
        assert!(!nested.join(".neoism/config.json").exists());
        assert!(!fixture.0.join(".neoism/config.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn root_migration_accepts_a_symlink_workspace() {
        let fixture = MigrationFixture::new("symlink");
        let root = fixture.0.join("repository");
        std::fs::create_dir_all(&root).unwrap();
        let repo = MigrationFixture(root);
        repo.init_git();
        repo.legacy();
        let alias = fixture.0.join("alias");
        std::os::unix::fs::symlink(&repo.0, &alias).unwrap();
        let snapshot = fixture
            .service()
            .snapshot(&ConfigSnapshotRequest::new(&alias))
            .unwrap();
        assert_eq!(snapshot.layers[2].document["model"], "legacy/model");
        assert!(!repo.0.join("neoism.json").exists());
    }

    #[cfg(windows)]
    #[test]
    fn root_migration_accepts_a_verbatim_windows_workspace() {
        let fixture = MigrationFixture::new("verbatim-root");
        fixture.init_git();
        fixture.legacy();
        // canonicalize returns a verbatim Windows path, whereas Git normally
        // returns a drive path with forward slashes.
        let workspace = std::fs::canonicalize(&fixture.0).unwrap();
        let snapshot = fixture
            .service()
            .snapshot(&ConfigSnapshotRequest::new(&workspace))
            .unwrap();
        assert_eq!(snapshot.layers[2].document["model"], "legacy/model");
        assert!(!fixture.0.join("neoism.json").exists());
    }

    #[test]
    fn malformed_target_keeps_the_legacy_file_intact() {
        let fixture = MigrationFixture::new("malformed");
        fixture.legacy();
        std::fs::create_dir_all(fixture.0.join(".neoism")).unwrap();
        let target = fixture.0.join(".neoism/config.json");
        std::fs::write(&target, "{ not json").unwrap();
        assert!(fixture
            .service()
            .snapshot(&ConfigSnapshotRequest::new(&fixture.0))
            .is_err());
        assert!(fixture.0.join("neoism.json").is_file());
        assert_eq!(std::fs::read_to_string(target).unwrap(), "{ not json");
    }

    #[test]
    fn relative_workspace_paths_are_resolved_without_git() {
        let before = GIT_ROOT_PROBES.with(|count| count.get());
        for path in [".", "child", "child/.."] {
            assert_eq!(
                NeoismConfigSourceService::workspace_root(Path::new(path)),
                std::env::current_dir().unwrap().join(path)
            );
        }
        let root = std::env::temp_dir();
        assert_eq!(NeoismConfigSourceService::workspace_root(&root), root);
        assert_eq!(GIT_ROOT_PROBES.with(|count| count.get()), before);
    }

    #[test]
    fn legacy_product_mcp_entries_cannot_shadow_native_tools() {
        let document = NeoismConfigSourceService::mcp_document(&json!({
            "mcp": {
                "neoism-docs": { "type": "local", "command": ["broken", "docs"] },
                "neoism-memory": { "type": "local", "command": ["broken", "memory"] },
                "neoism-notes": { "type": "local", "command": ["broken", "notes"] },
                "external-search": { "type": "remote", "url": "https://example.test/mcp" }
            }
        }));

        assert_eq!(
            document.pointer("/mcp/external-search/type"),
            Some(&json!("remote")),
        );
        for id in LEGACY_NATIVE_MCP_IDS {
            assert!(document.pointer(&format!("/mcp/{id}")).is_none());
        }
    }

    #[test]
    fn projects_compaction_settings_at_all_scopes() {
        let projected = NeoismConfigSourceService::project_gui(&json!({
            "agent": {
                "compaction": {"auto": false, "threshold-percent": 65},
                "provider": {"test": {"models": {"model": {"compaction": {"threshold-percent": 75}}}}},
                "agent": {"explore": {"compaction": {"auto": true, "threshold-percent": 50}}}
            }
        }));
        assert_eq!(projected["compaction"]["auto"], false);
        assert_eq!(projected["compaction"]["threshold-percent"], 65);
        assert_eq!(
            projected["provider"]["test"]["models"]["model"]["compaction"]
                ["threshold-percent"],
            75
        );
        assert_eq!(
            projected["agent"]["explore"]["compaction"]["threshold-percent"],
            50
        );
    }

    #[test]
    fn projects_grouped_gui_config_to_canonical_agent_json() {
        let root = std::env::temp_dir()
            .join(format!("neoism-config-adapter-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let gui = root.join("config.json");
        std::fs::write(&gui, r#"{
            // Product JSONC stays adapter-owned.
            "appearance":{"theme":"x"},
            "terminal":{"shell":{"program":"/bin/zsh","args":["--login"]}},
            "agent":{"model":"p/m","smallModel":"p/s","variant":"high","textVerbosity":"low"},
        }"#).unwrap();
        let service = NeoismConfigSourceService::at(gui);
        let snapshot = service
            .snapshot(&ConfigSnapshotRequest::new(&root))
            .unwrap();
        assert_eq!(snapshot.layers[0].document["model"], "p/m");
        assert_eq!(snapshot.layers[0].document["shell"], "/bin/zsh --login");
        assert_eq!(snapshot.layers[0].document["smallModel"], "p/s");
        assert_eq!(snapshot.layers[0].document["variant"], "high");
        assert_eq!(snapshot.layers[0].document["textVerbosity"], "low");
        assert!(snapshot.layers[0].document.get("terminal").is_none());
        assert!(snapshot.layers[0].document.get("appearance").is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn projects_persisted_neoism_agent_keys_without_weakening_canonical_json() {
        let projected = NeoismConfigSourceService::project_gui(&json!({
            "agent": {
                "reasoning-effort": "medium",
                "variant": "high",
                "small-model": "p/s",
                "dangerously-skip-permissions": true,
                "experimental": { "batch-tool": true },
                "agent": {
                    "review": { "top-p": 0.8, "max-steps": 12 }
                }
            }
        }));

        assert_eq!(projected["variant"], "high");
        assert_eq!(projected["smallModel"], "p/s");
        assert_eq!(projected["dangerouslySkipPermissions"], true);
        assert_eq!(projected["experimental"]["batchTool"], true);
        assert_eq!(projected["agent"]["review"]["topP"], 0.8);
        assert_eq!(projected["agent"]["review"]["maxSteps"], 12);
        assert!(projected.get("reasoning-effort").is_none());
    }

    #[test]
    fn project_file_is_projected_but_canonical_agent_file_is_not_unwrapped() {
        let product = json!({
            "terminal": { "shell": "fish" },
            "agent": { "defaultAgent": "build" }
        });
        assert_eq!(
            NeoismConfigSourceService::project_document(product),
            json!({
                "shell": "fish", "defaultAgent": "build"
            })
        );

        let canonical = json!({
            "defaultAgent": "build",
            "agent": { "build": { "topP": 0.8 } }
        });
        assert_eq!(
            NeoismConfigSourceService::project_document(canonical.clone()),
            canonical
        );
    }

    #[test]
    fn root_project_config_is_moved_into_workspace_config() {
        let root = std::env::temp_dir()
            .join(format!("neoism-workspace-config-{}", std::process::id()));
        std::fs::create_dir_all(root.join(".neoism")).unwrap();
        let gui = root.join("user/config.json");
        std::fs::create_dir_all(gui.parent().unwrap()).unwrap();
        std::fs::write(&gui, r#"{"agent":{"model":"global/model"}}"#).unwrap();
        std::fs::write(
            root.join("neoism.json"),
            r#"{"model":"old/model","smallModel":"old/small"}"#,
        )
        .unwrap();
        std::fs::write(
            root.join(".neoism/config.json"),
            r#"{
            "appearance":{"theme":"ignored-by-agent"},
            "agent":{"model":"workspace/model","defaultAgent":"build"}
        }"#,
        )
        .unwrap();
        std::fs::write(
            root.join(".neoism/mcp.json"),
            r#"{"search":{"type":"remote","url":"https://example.test/mcp"}}"#,
        )
        .unwrap();

        let snapshot = NeoismConfigSourceService::at(gui)
            .snapshot(&ConfigSnapshotRequest::new(&root))
            .unwrap();
        assert_eq!(snapshot.layers[2].source_id, PROJECT_SOURCE);
        assert_eq!(
            snapshot
                .layers
                .iter()
                .map(|layer| &layer.scope)
                .collect::<Vec<_>>(),
            vec![
                &ConfigDiscoveryScope::Installation,
                &ConfigDiscoveryScope::Installation,
                &ConfigDiscoveryScope::Workspace,
                &ConfigDiscoveryScope::Workspace,
            ]
        );
        assert_eq!(snapshot.layers[2].document["model"], "workspace/model");
        assert_eq!(snapshot.layers[2].document["smallModel"], "old/small");
        assert_eq!(snapshot.layers[2].document["defaultAgent"], "build");
        assert_eq!(
            snapshot.layers[3].document["mcp"]["search"]["type"],
            "remote"
        );
        assert_eq!(snapshot.writable_target.source_id, PROJECT_SOURCE);
        assert!(!root.join("neoism.json").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn dedicated_mcp_updates_preserve_representation_and_siblings() {
        for source in [MCP_SOURCE, PROJECT_MCP_SOURCE] {
            for wrapped in [false, true] {
                let fixture = MigrationFixture::new(&format!(
                    "mcp-{}-{wrapped}",
                    source.replace(':', "-")
                ));
                let service = fixture.service();
                let (path, _) = service.update_path(&fixture.0, source).unwrap();
                let servers = json!({
                    "alpha": {"type":"remote", "url":"https://alpha.invalid", "enabled":true},
                    "beta": {"type":"remote", "url":"https://beta.invalid", "enabled":true}
                });
                let original = if wrapped {
                    json!({"mcp": servers, "unrelated": {"keep":42}})
                } else {
                    servers
                };
                NeoismConfigSourceService::write(&path, &original).unwrap();
                // The existing writer reserializes JSON (it does not retain
                // comments), but JSONC input and all unrelated values must work.
                let text = std::fs::read_to_string(&path).unwrap();
                std::fs::write(&path, format!("// fixture MCP configuration\n{text}"))
                    .unwrap();
                for enabled in [false, true] {
                    let mut selected = original
                        .pointer(if wrapped { "/mcp/alpha" } else { "/alpha" })
                        .unwrap()
                        .clone();
                    selected["enabled"] = json!(enabled);
                    let snapshot = service
                        .update(&ConfigUpdateRequest {
                            workspace: fixture.0.clone(),
                            source_id: source.into(),
                            update: ConfigUpdate::SetValue {
                                path: vec!["mcp".into(), "alpha".into()],
                                value: selected,
                            },
                        })
                        .await
                        .unwrap();
                    let layer = snapshot
                        .layers
                        .iter()
                        .find(|layer| layer.source_id == source)
                        .unwrap();
                    assert_eq!(
                        layer.document["mcp"]["beta"]["enabled"], true,
                        "sibling lost: {source}, wrapped={wrapped}"
                    );
                    assert_eq!(layer.document["mcp"]["alpha"]["enabled"], enabled);
                    assert_eq!(
                        layer.scope,
                        if source == MCP_SOURCE {
                            ConfigDiscoveryScope::Installation
                        } else {
                            ConfigDiscoveryScope::Workspace
                        }
                    );
                    let written = NeoismConfigSourceService::read(&path).unwrap();
                    let mut expected = original.clone();
                    *expected
                        .pointer_mut(if wrapped {
                            "/mcp/alpha/enabled"
                        } else {
                            "/alpha/enabled"
                        })
                        .unwrap() = json!(enabled);
                    assert_eq!(written, expected);
                }
            }
        }
    }

    #[tokio::test]
    async fn projected_updates_preserve_gui_groups() {
        let root = std::env::temp_dir().join(format!(
            "neoism-config-adapter-write-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let gui = root.join("config.json");
        std::fs::write(
            &gui,
            r#"{"appearance":{"theme":"x"},"agent":{"model":"old/model"}}"#,
        )
        .unwrap();
        let service = NeoismConfigSourceService::at(gui.clone());
        service
            .update(&ConfigUpdateRequest {
                workspace: root.clone(),
                source_id: GUI_SOURCE.into(),
                update: ConfigUpdate::SetValue {
                    path: vec!["model".into()],
                    value: json!("new/model"),
                },
            })
            .await
            .unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(gui).unwrap()).unwrap();
        assert_eq!(written["appearance"]["theme"], "x");
        assert_eq!(written["agent"]["model"], "new/model");
        let _ = std::fs::remove_dir_all(root);
    }
}
