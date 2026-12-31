use super::lsp_parse::{
    parse_completion, parse_diagnostics, parse_hover, parse_workspace_symbols,
};
use super::*;
use std::{
    env,
    fs::{self, File},
    io::Cursor,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use neoism_agent_service_api::{
    LanguageCapabilitySnapshot, LanguageRootPolicy, LanguageRouteCapability,
    LanguageServerCapability, LanguageServerOperations, LanguageServerTransport,
    StaticLanguageCapabilityService,
};
use serde_json::{json, Value};

fn fake_language(
    id: &str,
    name: &str,
    command: &[&str],
    routes: &[(&str, &str, &[&str], &[&str])],
    markers: &[&str],
) -> LanguageServerCapability {
    LanguageServerCapability {
        id: id.to_string(),
        name: name.to_string(),
        catalog_packages: Vec::new(),
        transport: LanguageServerTransport::Stdio {
            command: command.iter().map(|part| (*part).to_string()).collect(),
        },
        routes: routes
            .iter()
            .map(|(route_id, language_id, extensions, patterns)| {
                LanguageRouteCapability {
                    id: (*route_id).to_string(),
                    document_language_id: (*language_id).to_string(),
                    extensions: extensions
                        .iter()
                        .map(|value| (*value).to_string())
                        .collect(),
                    filename_patterns: patterns
                        .iter()
                        .map(|value| (*value).to_string())
                        .collect(),
                }
            })
            .collect(),
        markers: markers.iter().map(|marker| (*marker).to_string()).collect(),
        root_policy: if id == "rust" {
            LanguageRootPolicy::CargoMetadata {
                manifest: "Cargo.toml".to_string(),
            }
        } else {
            LanguageRootPolicy::NearestMarker
        },
        capabilities: LanguageServerOperations {
            workspace_symbols: true,
            completion: true,
            hover: true,
            definition: true,
            references: true,
            implementation: true,
            call_hierarchy: true,
            diagnostics: true,
            document_symbols: true,
            formatting: true,
            code_actions: true,
            rename: true,
        },
    }
}

fn test_runtime() -> LspRuntime {
    let languages = vec![
        fake_language(
            "rust",
            "Rust",
            &["rust-analyzer"],
            &[("rust", "rust", &["rs"], &[])],
            &["Cargo.toml"],
        ),
        fake_language(
            "typescript",
            "TypeScript",
            &["typescript-language-server", "--stdio"],
            &[
                ("typescript", "typescript", &["ts"], &[]),
                ("javascript", "javascript", &["js"], &[]),
            ],
            &["package.json"],
        ),
        fake_language(
            "python",
            "Python",
            &["pyright-langserver", "--stdio"],
            &[("python", "python", &["py"], &[])],
            &[],
        ),
        fake_language(
            "go",
            "Go",
            &["gopls"],
            &[("go", "go", &["go"], &[])],
            &["go.mod"],
        ),
        fake_language(
            "json",
            "JSON",
            &["json-lsp", "--stdio"],
            &[("json", "json", &["json"], &[])],
            &[],
        ),
        fake_language(
            "nix",
            "Nix",
            &["nil"],
            &[("nix", "nix", &["nix"], &[])],
            &["flake.nix"],
        ),
        fake_language(
            "docker",
            "Docker",
            &["docker-language-server", "start", "--stdio"],
            &[("dockerfile", "dockerfile", &[], &["Dockerfile"])],
            &[],
        ),
    ];
    let services =
        crate::standard_services().with_language_capabilities(std::sync::Arc::new(
            StaticLanguageCapabilityService::new(LanguageCapabilitySnapshot {
                generation: 1,
                languages: std::sync::Arc::from(languages),
            }),
        ));
    LspRuntime::new(services)
}

struct TempWorkspace {
    path: PathBuf,
    runtime: LspRuntime,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before unix epoch")
            .as_nanos();
        let path = env::temp_dir().join(format!("neoism-lsp-{name}-{nonce}"));
        fs::create_dir_all(path.join(".agent")).expect("create temp workspace");
        Self {
            path,
            runtime: test_runtime(),
        }
    }

    fn touch(&self, relative: &str) {
        let path = self.path.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent directory");
        }
        File::create(path).expect("create temp file");
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn detects_rust_from_cargo_marker_and_extension() {
    let workspace = TempWorkspace::new("rust");
    workspace.touch("Cargo.toml");
    workspace.touch("src/main.rs");

    let statuses = status(&workspace.runtime, &workspace.path);
    let rust = statuses
        .iter()
        .find(|item| item.id == "rust")
        .expect("rust LSP status");

    assert_eq!(rust.name, "Rust");
    assert_eq!(rust.detected.markers, vec!["Cargo.toml"]);
    assert_eq!(rust.detected.extensions.get("rs"), Some(&1));
    assert_eq!(rust.workspace.root, workspace.path.display().to_string());
    assert!(rust.workspace.root_uri.starts_with("file://"));
}

#[test]
fn detects_multiple_languages_and_skips_ignored_directories() {
    let workspace = TempWorkspace::new("mixed");
    workspace.touch("package.json");
    workspace.touch("src/index.ts");
    workspace.touch("script.py");
    workspace.touch("node_modules/ignored.go");

    let statuses = status(&workspace.runtime, &workspace.path);
    let ids: Vec<&str> = statuses.iter().map(|item| item.id.as_str()).collect();

    assert!(ids.contains(&"typescript"));
    assert!(ids.contains(&"python"));
    assert!(!ids.contains(&"go"));
}

#[test]
fn file_scoped_status_does_not_scan_or_report_unrelated_languages() {
    let workspace = TempWorkspace::new("file-scoped-status");
    workspace.touch("Cargo.toml");
    workspace.touch("src/main.rs");
    workspace.touch("package.json");
    workspace.touch("src/index.ts");
    workspace.touch("data/large.json");

    let file = workspace.path.join("data/large.json");
    let scan = workspace_scan_for_file(&workspace.path, &file);
    assert_eq!(scan.files, 0, "known extensions bypass workspace scans");

    let statuses = status_for_file(&workspace.runtime, &workspace.path, &file);
    assert_eq!(
        statuses
            .iter()
            .map(|status| status.id.as_str())
            .collect::<Vec<_>>(),
        vec!["json"]
    );
}

#[test]
fn unknown_file_extension_does_not_inherit_workspace_lsps() {
    let workspace = TempWorkspace::new("unknown-file-language");
    workspace.touch("Cargo.toml");
    workspace.touch("src/main.rs");
    workspace.touch("notes/example.unknown-language");

    let file = workspace.path.join("notes/example.unknown-language");
    let scan = workspace_scan_for_file(&workspace.path, &file);
    assert_eq!(
        scan.files, 0,
        "unknown extensions must not scan the workspace"
    );
    assert!(status_for_file(&workspace.runtime, &workspace.path, &file).is_empty());
    assert_eq!(
        file_query_specs(
            &workspace.runtime,
            &workspace.path,
            &file,
            LspOperation::Diagnostics
        )
        .len(),
        0,
        "workspace LSPs must never receive an unknown document language"
    );
}

#[test]
fn extensionless_file_does_not_inherit_workspace_lsps() {
    let workspace = TempWorkspace::new("extensionless-file-language");
    workspace.touch("Cargo.toml");
    workspace.touch("src/main.rs");
    workspace.touch("Makefile");

    let file = workspace.path.join("Makefile");
    let scan = workspace_scan_for_file(&workspace.path, &file);
    assert_eq!(
        scan.files, 0,
        "extensionless files must not scan the workspace"
    );
    assert!(status_for_file(&workspace.runtime, &workspace.path, &file).is_empty());
    assert_eq!(
        file_query_specs(
            &workspace.runtime,
            &workspace.path,
            &file,
            LspOperation::Diagnostics
        )
        .len(),
        0,
        "an unrelated extensionless file must not inherit workspace LSPs"
    );
}

/// Manual end-to-end smoke against the extension-managed rust-analyzer. Kept
/// ignored because normal CI must not depend on a machine-installed server.
/// Run with:
/// `cargo test -p neoism-agent-server --lib managed_rust_analyzer_publishes_fixture_diagnostics -- --ignored --nocapture`
#[test]
#[ignore = "requires an installed rust-analyzer"]
fn managed_rust_analyzer_publishes_fixture_diagnostics() {
    let runtime = test_runtime();
    // Deliberately pass the outer Neoism workspace, matching the live editor
    // tree. The engine must select the fixture's nearest Cargo.toml as RA's
    // project root while retaining the outer root for cache/event ownership.
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .expect("outer workspace");
    let project_root = workspace_root.join("fixtures/editor-diagnostics/rust");
    let file = project_root.join("src/main.rs");
    let text = fs::read_to_string(&file).expect("read fixture");

    shutdown_all(&runtime);
    assert_eq!(
        sync_document(&runtime, &workspace_root, &file, Some(&text)),
        vec!["rust"]
    );
    let status = status_for_file(&runtime, &workspace_root, &file);
    assert_eq!(status.len(), 1);
    assert_eq!(Path::new(&status[0].workspace.root), project_root);
    let deadline = Instant::now() + Duration::from_secs(30);
    let diagnostics = loop {
        let diagnostics = cached_diagnostics(&runtime, &workspace_root, &file);
        if diagnostics.len() >= 4 || Instant::now() >= deadline {
            break diagnostics;
        }
        thread::sleep(Duration::from_millis(100));
    };
    shutdown_all(&runtime);

    assert!(
        diagnostics.len() >= 4,
        "expected four fixture errors, got {diagnostics:#?}"
    );
    assert!(diagnostics.iter().any(|diagnostic| {
        diagnostic.message.contains("mismatched types")
            || diagnostic.message.contains("expected `i32`")
    }));
    assert!(diagnostics.iter().any(|diagnostic| {
        diagnostic
            .message
            .contains("missing_scroll_fixture_function")
    }));
    for line in [37, 103, 168, 221] {
        assert!(
            diagnostics.iter().any(|diagnostic| {
                diagnostic
                    .range
                    .as_ref()
                    .is_some_and(|range| range.start.line == line)
            }),
            "missing Rust fixture diagnostic at line {line}: {diagnostics:#?}"
        );
    }
}

/// Manual end-to-end smoke for a second stdio adapter. This guards against
/// accidentally making diagnostics or server-request routing Rust-specific.
/// Run with:
/// `cargo test -p neoism-agent-server --lib installed_nil_publishes_nix_fixture_diagnostics -- --ignored --nocapture`
#[test]
#[ignore = "requires an installed nil language server"]
fn installed_nil_publishes_nix_fixture_diagnostics() {
    let runtime = test_runtime();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../fixtures/editor-diagnostics/nix")
        .canonicalize()
        .expect("Nix fixture workspace");
    let file = root.join("flake.nix");
    let text = fs::read_to_string(&file).expect("read Nix fixture");

    shutdown_all(&runtime);
    assert_eq!(
        sync_document(&runtime, &root, &file, Some(&text)),
        vec!["nix"]
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    let diagnostics = loop {
        let diagnostics = cached_diagnostics(&runtime, &root, &file);
        if diagnostics.len() >= 3 || Instant::now() >= deadline {
            break diagnostics;
        }
        thread::sleep(Duration::from_millis(100));
    };
    shutdown_all(&runtime);

    assert!(
        diagnostics.len() >= 3,
        "expected all three intentional Nix fixture errors, got {diagnostics:#?}"
    );
    // nil deliberately reports the generic message "Undefined name" and puts
    // the identifier only in its range, so verify the three scroll-spanning
    // fixture lines instead of assuming message text it does not send.
    for line in [50, 117, 210] {
        assert!(
            diagnostics.iter().any(|diagnostic| {
                diagnostic
                    .range
                    .as_ref()
                    .is_some_and(|range| range.start.line == line)
            }),
            "missing Nix fixture diagnostic at line {line}: {diagnostics:#?}"
        );
    }
    assert!(diagnostics
        .iter()
        .all(|diagnostic| diagnostic.language.as_deref() == Some("nix")));
}

/// Manual end-to-end smoke against Docker's real language server installed by
/// Neoism's managed Mason pipeline. This verifies a filename-routed,
/// extensionless document and the server's required `start --stdio` command.
#[test]
#[ignore = "requires managed docker-language-server"]
fn managed_docker_language_server_publishes_dockerfile_diagnostics() {
    let runtime = test_runtime();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../fixtures/editor-diagnostics/docker")
        .canonicalize()
        .expect("Docker fixture workspace");
    let file = root.join("Dockerfile");
    let text = fs::read_to_string(&file).expect("read Docker fixture");

    shutdown_all(&runtime);
    assert_eq!(
        sync_document(&runtime, &root, &file, Some(&text)),
        vec!["docker"]
    );
    // Exercise a diagnostic touch (didOpen/didChange, never didSave).
    // Genuine editor saves use save_document separately.
    let _ = touch_document_diagnostics(&runtime, &root, &file, Some(&text));
    let deadline = Instant::now() + Duration::from_secs(30);
    let diagnostics = loop {
        let diagnostics = cached_diagnostics(&runtime, &root, &file);
        if diagnostics.len() >= 3 || Instant::now() >= deadline {
            break diagnostics;
        }
        thread::sleep(Duration::from_millis(100));
    };
    shutdown_all(&runtime);

    assert!(
        diagnostics.len() >= 3,
        "expected all three intentional Dockerfile errors, got {diagnostics:#?}"
    );
    for line in [50, 117, 210] {
        assert!(
            diagnostics.iter().any(|diagnostic| {
                diagnostic
                    .range
                    .as_ref()
                    .is_some_and(|range| range.start.line == line)
            }),
            "missing Docker fixture diagnostic at line {line}: {diagnostics:#?}"
        );
    }
    assert!(diagnostics
        .iter()
        .all(|diagnostic| { diagnostic.language.as_deref() == Some("dockerfile") }));
}

/// Manual end-to-end smoke for the shared TypeScript/JavaScript adapter.
/// Both document language ids must use the same server and publish live
/// diagnostics from the scroll fixtures. Run with a real
/// `typescript-language-server` on PATH.
#[test]
#[ignore = "requires typescript-language-server and TypeScript"]
fn installed_typescript_server_publishes_ts_and_js_fixture_diagnostics() {
    let runtime = test_runtime();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../fixtures/editor-diagnostics/typescript")
        .canonicalize()
        .expect("TypeScript fixture workspace");

    for (name, expected_language, expected_lines) in [
        // Public LspDiagnostic ranges use the same 1-based display
        // coordinates as the other engine query models. The daemon converts
        // them back to its internal zero-based grid exactly once.
        ("scroll_errors.ts", "typescript", [8, 108, 205]),
        ("javascript_scroll_errors.js", "javascript", [6, 109, 204]),
    ] {
        let file = root.join(name);
        let text = fs::read_to_string(&file).expect("read TypeScript fixture");
        shutdown_all(&runtime);
        assert_eq!(
            sync_document(&runtime, &root, &file, Some(&text)),
            vec!["typescript"]
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        let diagnostics = loop {
            let diagnostics = cached_diagnostics(&runtime, &root, &file);
            if diagnostics.len() >= 3 || Instant::now() >= deadline {
                break diagnostics;
            }
            thread::sleep(Duration::from_millis(100));
        };
        assert!(
            diagnostics.len() >= 3,
            "expected all three intentional {expected_language} errors, got {diagnostics:#?}"
        );
        for line in expected_lines {
            assert!(
                diagnostics.iter().any(|diagnostic| {
                    diagnostic
                        .range
                        .as_ref()
                        .is_some_and(|range| range.start.line == line)
                }),
                "missing {expected_language} fixture diagnostic at line {line}: {diagnostics:#?}"
            );
        }
        assert!(diagnostics.iter().all(|diagnostic| {
            diagnostic.language.as_deref() == Some(expected_language)
        }));

        // Mirror an insert-mode repair without touching disk. A real server
        // must receive didChange and publish the authoritative empty set;
        // clearing diagnostics must not depend on save or a client poll.
        let fixed = text
            .replace("\"not-a-number\"", "0")
            .replace("requiresLabel(42)", "requiresLabel(\"fixed\")")
            .replace("missingTypeScriptFixtureSymbol", "scrollSection001")
            .replace("missingJavaScriptFixtureSymbol", "scrollSection001");
        assert_eq!(
            sync_document(&runtime, &root, &file, Some(&fixed)),
            vec!["typescript"]
        );
        let clear_deadline = Instant::now() + Duration::from_secs(10);
        let cleared = loop {
            let diagnostics = cached_diagnostics(&runtime, &root, &file);
            if diagnostics.is_empty() || Instant::now() >= clear_deadline {
                break diagnostics;
            }
            thread::sleep(Duration::from_millis(25));
        };
        assert!(
            cleared.is_empty(),
            "{expected_language} diagnostics did not clear after an unsaved live edit: {cleared:#?}"
        );
        shutdown_all(&runtime);
    }
}

#[test]
fn returns_empty_status_for_unrecognized_workspace() {
    let workspace = TempWorkspace::new("empty");
    workspace.touch("README.md");

    assert!(status(&workspace.runtime, &workspace.path).is_empty());
}

#[test]
fn status_includes_configured_lsp_servers() {
    let workspace = TempWorkspace::new("configured");
    fs::write(
        workspace.path.join(".agent/agent.json"),
        r#"{
          "lsp": {
            "custom-rust": {
              "name": "Custom Rust",
              "language": "rust",
              "command": ["definitely-not-a-real-lsp-command"],
              "extensions": ["rs"],
              "capabilities": { "formatting": false }
            }
          }
        }"#,
    )
    .expect("write config");

    let statuses = status(&workspace.runtime, &workspace.path);
    let custom = statuses
        .iter()
        .find(|item| item.id == "custom-rust")
        .expect("configured server status");

    assert_eq!(custom.name, "Custom Rust");
    assert_eq!(custom.language, "rust");
    assert_eq!(custom.command_source, LspCommandSource::Missing);
    assert_eq!(custom.status, LspServerState::Error);
    assert!(!custom.capabilities.formatting);
    assert!(!custom.detected.command_available);
    assert_eq!(custom.detected.extensions.get("rs"), Some(&0));
}

#[test]
fn configured_status_supports_generic_tcp_endpoints_without_a_command() {
    let workspace = TempWorkspace::new("configured-tcp");
    fs::write(
        workspace.path.join(".agent/agent.json"),
        r#"{
          "lsp": {
            "remote-gdscript": {
              "name": "Remote GDScript",
              "language": "gdscript",
              "transport": "tcp",
              "host": "127.0.0.2",
              "port": 7005,
              "extensions": ["gd"]
            }
          }
        }"#,
    )
    .expect("write config");

    let configured = status(&workspace.runtime, &workspace.path)
        .into_iter()
        .find(|status| status.id == "remote-gdscript")
        .expect("configured TCP status");
    assert_eq!(configured.command, vec!["tcp://127.0.0.2:7005"]);
    assert_eq!(configured.command_source, LspCommandSource::Config);
    assert!(configured.detected.command_available);
}

#[test]
fn configured_stdio_adapter_adds_a_genuinely_new_language_route() {
    let workspace = TempWorkspace::new("dynamic-stdio-route");
    workspace.touch("src/example.quux");
    fs::write(
        workspace.path.join(".agent/agent.json"),
        r#"{
          "lsp": {
            "quux-lsp": {
              "name": "Quux Language Server",
              "transport": {
                "kind": "stdio",
                "command": ["/bin/sh", "--fake-quux-lsp"],
                "env": { "QUUX_MODE": "strict" }
              },
              "routes": [{
                "id": "quux",
                "documentLanguageId": "quux-script",
                "extensions": [".quux"],
                "filenamePatterns": ["Quuxfile.*"]
              }],
              "markers": ["quux.project.json"],
              "capabilities": {
                "completion": false,
                "formatting": false,
                "codeActions": false,
                "rename": false
              },
              "initializationOptions": { "dialect": 2 },
              "settings": { "quux": { "lint": true } }
            }
          }
        }"#,
    )
    .expect("write dynamic stdio config");

    let file = workspace.path.join("src/example.quux");
    assert_eq!(
        language_id_for_path_in(&workspace.runtime, &workspace.path, &file).as_deref(),
        Some("quux")
    );
    let adapters = file_query_specs(
        &workspace.runtime,
        &workspace.path,
        &file,
        LspOperation::Hover,
    );
    assert_eq!(adapters.len(), 1);
    assert_eq!(adapters[0].id, "quux-lsp");
    assert_eq!(
        adapters[0].document_language_id_for_path(&file),
        Some("quux-script")
    );
    assert!(file_query_specs(
        &workspace.runtime,
        &workspace.path,
        &file,
        LspOperation::Completion
    )
    .is_empty());

    let metadata = language_server_adapters_for(&workspace.runtime, &workspace.path)
        .into_iter()
        .find(|adapter| adapter.id == "quux-lsp")
        .expect("dynamic adapter metadata");
    assert_eq!(metadata.origin, LspAdapterOrigin::Configured);
    assert_eq!(
        metadata.environment.get("QUUX_MODE").map(String::as_str),
        Some("strict")
    );
    assert_eq!(
        metadata.initialization_options,
        Some(json!({ "dialect": 2 }))
    );
    assert_eq!(metadata.settings, Some(json!({ "quux": { "lint": true } })));
    assert!(!metadata.capabilities.completion);
    assert!(!metadata.capabilities.formatting);
    assert!(!metadata.capabilities.code_actions);
    assert!(!metadata.capabilities.rename);
}

#[test]
fn yarn_pnp_missing_sdk_is_a_visible_degraded_status_not_a_blocker() {
    let workspace = TempWorkspace::new("yarn-pnp-missing-sdk-status");
    workspace.touch("package.json");
    workspace.touch(".pnp.cjs");
    workspace.touch("src/index.ts");
    fs::write(
        workspace.path.join(".agent/agent.json"),
        r#"{ "lsp": { "typescript": { "command": ["/bin/sh"] } } }"#,
    )
    .expect("write TypeScript command override");
    let file = workspace.path.join("src/index.ts");

    let status = status_for_file(&workspace.runtime, &workspace.path, &file)
        .into_iter()
        .find(|status| status.id == "typescript")
        .expect("TypeScript status");

    assert_eq!(status.status, LspServerState::Available);
    assert!(status.capabilities.hover);
    assert!(status.detected.command_available);
    assert!(status.detected.message.as_deref().is_some_and(|message| {
        message.contains("corepack yarn dlx @yarnpkg/sdks base")
    }));
    let serialized = serde_json::to_value(&status).expect("serialize LSP status");
    assert_eq!(serialized["runtime"]["source"], "missing_yarn_sdk");
    assert!(serialized["runtime"]["path"]
        .as_str()
        .is_some_and(|path| path.ends_with(".yarn/sdks/typescript/lib")));
    assert_eq!(
        status.runtime.expect("runtime info").source,
        LspRuntimeSource::MissingYarnSdk
    );
}

#[test]
fn document_lifecycle_is_not_gated_by_diagnostics_capability() {
    let workspace = TempWorkspace::new("completion-only-lifecycle");
    workspace.touch("src/example.liveonly");
    fs::write(
        workspace.path.join(".agent/agent.json"),
        r#"{
          "lsp": {
            "live-only-lsp": {
              "command": ["/bin/sh"],
              "routes": [{
                "id": "live-only",
                "documentLanguageId": "live-only",
                "extensions": ["liveonly"]
              }],
              "capabilities": {
                "diagnostics": false,
                "completion": true,
                "hover": false,
                "definition": false,
                "references": false,
                "implementation": false,
                "callHierarchy": false,
                "documentSymbols": false,
                "formatting": false,
                "codeActions": false,
                "rename": false,
                "workspaceSymbols": false
              }
            }
          }
        }"#,
    )
    .expect("write completion-only adapter");

    let file = workspace.path.join("src/example.liveonly");
    assert!(
        file_query_specs(
            &workspace.runtime,
            &workspace.path,
            &file,
            LspOperation::Diagnostics
        )
        .is_empty(),
        "fixture intentionally disables diagnostics"
    );
    let lifecycle = file_lifecycle_specs(&workspace.runtime, &workspace.path, &file);
    assert_eq!(lifecycle.len(), 1);
    assert_eq!(lifecycle[0].id, "live-only-lsp");
}

#[test]
fn invalid_custom_route_is_actionable_and_never_falls_back_to_plaintext() {
    let workspace = TempWorkspace::new("invalid-plaintext-route");
    workspace.touch("broken.quux");
    fs::write(
        workspace.path.join(".agent/agent.json"),
        r#"{
          "lsp": {
            "broken-quux": {
              "command": ["/bin/sh"],
              "routes": [{
                "id": "quux",
                "documentLanguageId": "plaintext",
                "extensions": ["quux"]
              }]
            }
          }
        }"#,
    )
    .expect("write invalid adapter config");

    let file = workspace.path.join("broken.quux");
    assert_eq!(
        language_id_for_path_in(&workspace.runtime, &workspace.path, &file),
        None
    );
    assert!(file_query_specs(
        &workspace.runtime,
        &workspace.path,
        &file,
        LspOperation::Diagnostics
    )
    .is_empty());
    let status = status_for_file(&workspace.runtime, &workspace.path, &file)
        .into_iter()
        .find(|status| status.id == "broken-quux")
        .expect("invalid adapter status");
    assert_eq!(status.status, LspServerState::Error);
    assert!(status
        .detected
        .message
        .as_deref()
        .is_some_and(|message| message.contains("plaintext")));
}

#[test]
fn builtin_override_keeps_the_builtin_route_table() {
    let workspace = TempWorkspace::new("builtin-override");
    workspace.touch("src/lib.rs");
    fs::write(
        workspace.path.join(".agent/agent.json"),
        r#"{
          "lsp": {
            "rust": {
              "command": ["/bin/sh"]
            }
          }
        }"#,
    )
    .expect("write override");

    let adapter = workspace
        .runtime
        .adapters_for_root(&workspace.path)
        .into_iter()
        .find(|adapter| adapter.id == "rust")
        .expect("overridden Rust adapter");
    assert!(adapter.is_valid());
    assert_eq!(adapter.routes.len(), 1);
    assert_eq!(
        adapter.logical_language_for_path(Path::new("src/lib.rs")),
        Some("rust")
    );
}

#[test]
fn explicit_lsp_false_disables_builtins_and_cache_refreshes() {
    let workspace = TempWorkspace::new("lsp-disable-cache");
    fs::write(
        workspace.path.join(".agent/agent.json"),
        r#"{ "lsp": false }"#,
    )
    .expect("disable LSP");
    assert!(workspace
        .runtime
        .adapters_for_root(&workspace.path)
        .is_empty());

    fs::write(
        workspace.path.join(".agent/agent.json"),
        r#"{ "lsp": true }"#,
    )
    .expect("enable LSP");
    assert!(
        workspace
            .runtime
            .adapters_for_root(&workspace.path)
            .iter()
            .any(|adapter| adapter.id == "rust"),
        "snapshot identity invalidates stale adapter config immediately"
    );
    lsp_adapters::invalidate_adapter_cache(
        &workspace.runtime.service.adapter_cache,
        &workspace.path,
    );
}

#[test]
fn resolves_command_source_for_runtime_launches() {
    let runtime = test_runtime();
    let (missing_command, missing_source) = runtime.resolve_lsp_command(
        "definitely-not-installed-language-server",
        vec!["definitely-not-installed-language-server".to_string()],
    );
    assert_eq!(
        missing_command,
        vec!["definitely-not-installed-language-server".to_string()]
    );
    assert_eq!(missing_source, LspCommandSource::Missing);

    let (explicit_command, explicit_source) =
        runtime.resolve_lsp_command("sh", vec!["/bin/sh".to_string()]);
    assert_eq!(explicit_command, vec!["/bin/sh".to_string()]);
    assert_eq!(explicit_source, LspCommandSource::Config);

    let (path_command, path_source) =
        runtime.resolve_lsp_command("sh", vec!["sh".to_string()]);
    assert!(Path::new(&path_command[0]).is_file());
    assert_eq!(path_source, LspCommandSource::Path);
}

#[test]
fn workspace_symbols_queries_fake_stdio_server() {
    if std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_err()
    {
        return;
    }

    let workspace = TempWorkspace::new("fake-server");
    workspace.touch("src/main.rs");
    let script = workspace.path.join("fake_lsp.py");
    let uri = path_to_file_uri(&workspace.path.join("src/main.rs"));
    fs::write(
            &script,
            format!(
                r#"
import json
import sys

SYMBOL_URI = {uri:?}

def read_message():
    headers = {{}}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            sys.exit(0)
        if line in (b"\r\n", b"\n"):
            break
        name, value = line.decode("ascii").split(":", 1)
        headers[name.lower()] = value.strip()
    body = sys.stdin.buffer.read(int(headers["content-length"]))
    return json.loads(body)

def send(message):
    body = json.dumps(message, separators=(",", ":")).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body))
    sys.stdout.buffer.write(body)
    sys.stdout.buffer.flush()

while True:
    message = read_message()
    method = message.get("method")
    if method == "initialize":
        send({{"jsonrpc":"2.0","id":message["id"],"result":{{"capabilities":{{"workspaceSymbolProvider": True}}}}}})
    elif method == "workspace/symbol":
        send({{"jsonrpc":"2.0","id":message["id"],"result":[
            {{"name":"main","kind":12,"location":{{"uri":SYMBOL_URI,"range":{{"start":{{"line":2,"character":0}}}}}}}}
        ]}})
    elif method == "shutdown":
        send({{"jsonrpc":"2.0","id":message["id"],"result":None}})
    elif method == "exit":
        sys.exit(0)
"#
            ),
        )
        .expect("write fake LSP server");

    let command = vec!["python3".to_string(), script.display().to_string()];

    let symbols =
        query_workspace_symbols_with_command(&workspace.path, "main", &command, "rust")
            .expect("query fake LSP server");

    assert_eq!(
        symbols,
        vec![WorkspaceSymbol {
            name: "main".to_string(),
            kind: "function".to_string(),
            path: "src/main.rs".to_string(),
            line: Some(3),
            language: Some("rust".to_string()),
        }]
    );
}
