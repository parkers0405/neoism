#[cfg(not(windows))]
use std::collections::HashMap;
#[cfg(not(windows))]
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use serde_json::{json, Value};
#[cfg(not(windows))]
use tokio::sync::Mutex;

use super::args::{optional_string, required_string, usize_arg};
use super::paths::{display_path, existing_project_path};
use super::{process, shell_scan, truncate, ToolContext, ToolExecutionResult};

/// One runtime's cached login-shell environment. The single-entry cache is
/// bounded and is invalidated when the resolved shell changes or its TTL
/// expires. Running `$SHELL -lc <cmd>` for every tool call re-sources
/// the entire login profile each time (`path_helper`, Homebrew init,
/// nvm/pyenv/rbenv, oh-my-zsh …) — commonly 0.5–2s of pure startup per
/// command on macOS. Instead we source the profile a single time, cache
/// the resulting environment, and run each command in a NON-login `-c`
/// shell that inherits it: same PATH/tooling, none of the per-command
/// re-sourcing tax.
#[cfg(not(windows))]
const LOGIN_ENV_TTL: Duration = Duration::from_secs(5 * 60);

#[cfg(not(windows))]
struct CachedLoginEnvironment {
    shell: String,
    captured_at: std::time::Instant,
    environment: Arc<HashMap<String, String>>,
}

#[cfg(not(windows))]
#[derive(Default)]
pub(crate) struct LoginShellEnvironment {
    cached: Mutex<Option<CachedLoginEnvironment>>,
}

#[cfg(windows)]
#[derive(Default)]
pub(crate) struct LoginShellEnvironment;

#[cfg(not(windows))]
impl LoginShellEnvironment {
    pub(crate) async fn get(&self, shell: &str) -> Arc<HashMap<String, String>> {
        let mut cached = self.cached.lock().await;
        if let Some(entry) = cached.as_ref() {
            if entry.shell == shell && entry.captured_at.elapsed() < LOGIN_ENV_TTL {
                return entry.environment.clone();
            }
        }
        let environment = Arc::new(capture_login_env(shell.to_string()).await);
        *cached = Some(CachedLoginEnvironment {
            shell: shell.to_string(),
            captured_at: std::time::Instant::now(),
            environment: environment.clone(),
        });
        environment
    }

    #[cfg(test)]
    pub(crate) async fn cache_len(&self) -> usize {
        usize::from(self.cached.lock().await.is_some())
    }
}

#[cfg(not(windows))]
async fn capture_login_env(shell: String) -> HashMap<String, String> {
    let captured = crate::local_process::run(
        crate::local_process::ProcessSpec {
            executable: shell,
            args: vec!["-lc".into(), "env".into()],
            cwd: None,
            env: Default::default(),
            stdin: None,
            timeout_ms: Some(10_000),
        },
        None,
    )
    .await;
    let Ok(output) = captured else {
        return HashMap::new();
    };
    if output.status != 0 || output.truncated {
        return HashMap::new();
    }
    let mut env = parse_env(&String::from_utf8_lossy(&output.stdout));
    // Volatile per-invocation vars must not be pinned to capture time —
    // the real cwd is set via `current_dir`, and the shell manages these.
    for volatile in ["PWD", "OLDPWD", "SHLVL", "_"] {
        env.remove(volatile);
    }
    env
}

#[cfg(not(windows))]
fn parse_env(text: &str) -> HashMap<String, String> {
    let mut env = HashMap::new();
    let mut last_key: Option<String> = None;
    for line in text.split('\n') {
        if let Some(eq) = line.find('=') {
            let key = &line[..eq];
            if is_env_name(key) {
                env.insert(key.to_string(), line[eq + 1..].to_string());
                last_key = Some(key.to_string());
                continue;
            }
        }
        // A line with no leading `KEY=` continues the previous variable's
        // multi-line value — reattach it so such values survive intact.
        if let Some(key) = &last_key {
            if let Some(value) = env.get_mut(key) {
                value.push('\n');
                value.push_str(line);
            }
        }
    }
    env
}

#[cfg(not(windows))]
fn is_env_name(candidate: &str) -> bool {
    let mut bytes = candidate.bytes();
    match bytes.next() {
        Some(byte) if byte == b'_' || byte.is_ascii_alphabetic() => {}
        _ => return false,
    }
    bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
}

pub(super) async fn bash_tool(
    context: ToolContext,
    arguments: Value,
) -> anyhow::Result<ToolExecutionResult> {
    context.assert_native_execution().await?;
    let command = required_string(&arguments, "command")?.to_string();
    let cwd = if let Some(workdir) = optional_string(&arguments, "workdir") {
        existing_project_path(&context, &workdir)?
    } else {
        context.cwd.clone()
    };
    let project_root = crate::windows_process::canonicalize_path(&context.cwd)
        .with_context(|| {
            format!(
                "failed to resolve project directory {}",
                context.cwd.display()
            )
        })?;
    let scan = shell_scan::scan(
        &command,
        &cwd,
        &project_root,
        context.utilities().shell.kind(),
    );
    for dir in &scan.external_dirs {
        context.ensure_explicit_allowed("external_directory", dir)?;
    }
    for pattern in &scan.command_patterns {
        context.ensure_allowed("bash", pattern)?;
    }
    let snapshot_before = crate::snapshot::bash_before(&context.cwd);
    let timeout_ms = usize_arg(&arguments, "timeout").unwrap_or(120_000).max(1) as u64;
    let description =
        optional_string(&arguments, "description").unwrap_or_else(|| command.clone());
    let runtime = &context.utilities().shell;
    let shell = runtime.program().to_string_lossy().into_owned();
    // Non-login `-c` + this runtime's cached login environment: the
    // profile is already resolved, so we skip re-sourcing it per command.
    #[cfg(not(windows))]
    let login_env = tokio::select! {
        env = context.utilities().login_shell_environment.get(&shell) => env,
        _ = process::wait_for_cancel(context.cancel.clone()) => {
            anyhow::bail!("{} command aborted\n(no output)", runtime.display_name());
        }
    };
    let mut env = std::collections::BTreeMap::new();
    #[cfg(not(windows))]
    env.extend(
        login_env
            .iter()
            .map(|(key, value)| (key.clone(), value.clone())),
    );
    env.extend(context.env.clone());
    env.insert("TERM".into(), "xterm-256color".into());
    env.insert("NEOISM_TERMINAL".into(), "1".into());
    // Dispatch authority wins over login-shell caches, inherited process env,
    // project config and concurrent conversations. Never modify global env.
    const HANDOFF: &str = "NEOISM_WAKE_HANDOFF_V1";
    env.insert(HANDOFF.into(), "unavailable".into());
    // This is only a cost filter, not a permission check. Same-user native
    // shell access is trusted. A file guard keeps secrets out of argv, env,
    // tool results and process metadata and unlinks the file on return/cancel.
    let _handoff = if command.contains(" wake pair ") {
        // The native process runner otherwise inherits these. A pairing CLI
        // only needs the session delegation, never server signing authority.
        for name in ["NEOISM_AGENT_TOKEN", "NEOISM_DAEMON_TOKEN", "NEOISM_AGENT_AUTH_CONFIG", "NEOISM_AGENT_SIGNING_KEY", "NEOISM_WAKE_TOKEN"] {
            env.insert(name.into(), String::new());
        }
        if let (Some(state), Some(session)) = (context.state(), context.session_scope.as_ref()) {
            crate::wake_pair::handoff(state, session)?.map(|file| {
                env.insert(HANDOFF.into(), file.path().to_string_lossy().into_owned());
                file
            })
        } else { None }
    } else { None };
    let spec = crate::local_process::ProcessSpec {
        executable: shell.clone(),
        args: runtime.command_args(&command, false),
        cwd: Some(cwd.clone()),
        env,
        stdin: None,
        timeout_ms: Some(timeout_ms),
    };
    let direct_shell = crate::session_actions::shell::is_direct_shell();
    let eligible = (|| {
        let wait = crate::background_job::SHELL_WAIT.try_with(|wait| *wait).ok()?;
        let state = context.state()?;
        let session = context.session_scope.as_ref()?;
        let services = state.services();
        if direct_shell || services.workspace_worker.is_some()
            || !crate::caller::local_collaboration_session(services.shared_control_plane(), session)
        {
            return None;
        }
        context.ensure_allowed("background_task", "*").ok()?;
        context.ensure_allowed("background_task_result", "*").ok()?;
        Some((wait, state, session, context.plugin_snapshot.as_ref()?))
    })();
    let (status, mut rendered, capture_truncated, snapshot_before) = if let Some((wait, state, session, generation)) = eligible {
        use crate::background_job::{model_shell, shell_job, ShellOutcome};
        let job = shell_job(&session.id, description.clone(), command.clone(), cwd.clone(), shell,
            None, timeout_ms, 1024 * 1024, scan.clone());
        match model_shell(state, generation.clone(), job, spec, context.cancel.clone(), wait,
            snapshot_before, _handoff).await? {
            ShellOutcome::Running(result) => return Ok(result),
            ShellOutcome::Inline(status, output, truncated, before) => (status, output, truncated, before),
        }
    } else {
        let result = crate::local_process::run_observed(
            spec, context.cancel.clone(),
            crate::session_actions::shell::output_observer(false),
            crate::session_actions::shell::output_observer(true),
        ).await?;
        crate::session_actions::shell::record_exit_code(result.status);
        let mut rendered = String::from_utf8_lossy(&result.stdout).into_owned();
        if !result.stderr.is_empty() {
            if !rendered.is_empty() {
                rendered.push('\n');
            }
            rendered.push_str(&String::from_utf8_lossy(&result.stderr));
        }
        if rendered.is_empty() {
            rendered.push_str("(no output)");
        }
        if result.truncated {
            rendered.push_str("\n\n[process output capture truncated at the 1 MiB per-stream safety limit]");
        }
        (result.status, rendered, result.truncated, snapshot_before)
    };

    let exit = Some(status);
    if status != 0 && !direct_shell {
        let rendered = truncate::truncate_output(&rendered)?.output;
        anyhow::bail!(
            "{} command failed with status {:?}\n{}",
            runtime.display_name(),
            exit,
            rendered
        );
    }
    let snapshots = crate::snapshot::bash_after(snapshot_before);
    let mut metadata = json!({
        "command": command,
        "description": description.clone(),
        "exit": exit,
        "timeout": timeout_ms,
        "workdir": display_path(&context.cwd, &cwd),
        "truncated": capture_truncated,
        "captureTruncated": capture_truncated,
        "alwaysPatterns": scan.always_patterns.into_iter().collect::<Vec<_>>(),
        "commandPatterns": scan.command_patterns.into_iter().collect::<Vec<_>>(),
        "externalDirectories": scan.external_dirs.into_iter().collect::<Vec<_>>(),
    });
    if direct_shell && status != 0 {
        metadata["isError"] = json!(true);
        rendered = format!("{} command failed with status {:?}\n{}", runtime.display_name(), exit, rendered);
    }
    crate::snapshot::add_metadata_snapshots(&mut metadata, snapshots);

    Ok(ToolExecutionResult {
        title: description.clone(),
        output: rendered,
        metadata: Some(metadata),
    })
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn local_context(root: &std::path::Path) -> ToolContext {
        ToolContext::new(root).with_permission_rules(vec![
            neoism_agent_core::PermissionRule {
                permission: "*".into(),
                pattern: "*".into(),
                action: neoism_agent_core::PermissionAction::Allow,
            },
        ])
    }

    #[tokio::test]
    async fn local_bash_preserves_workdir_environment_and_metadata() {
        let root = std::env::temp_dir().join(format!(
            "neoism-bash-local-{}",
            neoism_agent_core::Id::ascending(neoism_agent_core::IdKind::Event)
        ));
        let workdir = root.join("child");
        std::fs::create_dir_all(&workdir).unwrap();
        let context =
            local_context(&root).with_env(std::collections::BTreeMap::from([(
                "NEOISM_BASH_TEST".into(),
                "local-value".into(),
            )]));
        let result = bash_tool(
            context,
            json!({
                "command": "printf '%s\\n' \"$NEOISM_BASH_TEST\"; pwd",
                "workdir": "child", "description": "local regression", "timeout": 5000
            }),
        )
        .await
        .unwrap();
        assert!(result.output.contains("local-value"));
        assert!(result
            .output
            .contains(&workdir.to_string_lossy().to_string()));
        assert_eq!(result.title, "local regression");
        assert_eq!(result.metadata.as_ref().unwrap()["exit"], 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn local_bash_nonzero_exit_retains_output() {
        let error = bash_tool(
            local_context(&std::env::temp_dir()),
            json!({
                "command": "printf failure-output; exit 7", "timeout": 5000
            }),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("failure-output"));
        assert!(error.to_string().contains("7"));
    }

    #[tokio::test]
    async fn local_bash_reports_timeout_and_cancellation() {
        let error = bash_tool(
            local_context(&std::env::temp_dir()),
            json!({
                "command": "sleep 30", "timeout": 50
            }),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("timed out"));
        let context = local_context(&std::env::temp_dir())
            .with_cancel(Some(Arc::new(AtomicBool::new(true))));
        let error = bash_tool(context, json!({ "command": "sleep 30" }))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("aborted"));
    }

    #[tokio::test]
    async fn login_environment_cache_stays_single_entry_when_shell_changes() {
        let cache = LoginShellEnvironment::default();
        let _ = cache.get("/definitely/missing-shell-a").await;
        let _ = cache.get("/definitely/missing-shell-b").await;
        assert_eq!(cache.cache_len().await, 1);
    }

    #[tokio::test]
    async fn expired_login_environment_is_recaptured() {
        let cache = LoginShellEnvironment::default();
        let first = cache.get("/definitely/missing-shell").await;
        cache.cached.lock().await.as_mut().unwrap().captured_at =
            std::time::Instant::now() - LOGIN_ENV_TTL;
        let second = cache.get("/definitely/missing-shell").await;
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(cache.cache_len().await, 1);
    }
}
