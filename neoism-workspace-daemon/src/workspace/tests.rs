use super::*;
use tempfile::TempDir;

mod empty_lifecycle;
mod registry_isolation;

static NOTES_HOME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
struct NotesHomeGuard { previous: Option<std::ffi::OsString>, _lock: std::sync::MutexGuard<'static, ()> }
impl NotesHomeGuard {
    fn new(path: &std::path::Path) -> Self {
        let lock = NOTES_HOME_LOCK.lock().unwrap_or_else(|error|error.into_inner());
        let previous=std::env::var_os("NEOISM_NOTES_HOME");std::env::set_var("NEOISM_NOTES_HOME",path);
        Self { previous, _lock: lock }
    }
}
impl Drop for NotesHomeGuard {
    fn drop(&mut self) { match &self.previous { Some(value)=>std::env::set_var("NEOISM_NOTES_HOME",value),None=>std::env::remove_var("NEOISM_NOTES_HOME") } }
}

/// Back-compat shim for tests written before the `Hello` arm
/// gained the `pairing_tokens` + `peer_ip` parameters. The
/// pre-existing arms never touched either, so we pass `None` and
/// flatten the `DispatchOutcome` back to the legacy
/// `Vec<WorkspaceServerMessage>` return shape every assertion
/// below already speaks. New tests that exercise the `Hello`
/// flow live in `crate::handshake::tests` and call the real
/// `super::handle` directly.
fn handle(
    manager: &WorkspaceManager,
    conn: &mut ConnectionWorkspace,
    msg: WorkspaceClientMessage,
) -> Vec<WorkspaceServerMessage> {
    super::handle(manager, conn, None, None, msg).replies
}

fn make_manager(td: &TempDir) -> WorkspaceManager {
    let path = td.path().join("workspaces.json");
    let (preferences_tx, _) =
        tokio::sync::broadcast::channel(PREFERENCES_BROADCAST_CAPACITY);
    let (pane_layout_tx, _) =
        tokio::sync::broadcast::channel(PANE_LAYOUT_BROADCAST_CAPACITY);
    let (tree_tx, _) = tokio::sync::broadcast::channel(TREE_BROADCAST_CAPACITY);
    WorkspaceManager {
        inner: Arc::new(Mutex::new(ManagerInner {
            hosts: HashMap::new(),
            host_workspaces: HashMap::new(),
            previous_workspace_roots: HashMap::new(),
            workspace_tabs: HashMap::new(),
            active_workspace_by_host: HashMap::new(),
            workspaces: HashMap::new(),
            sessions: HashMap::new(),
            editor_surfaces: HashMap::new(),
            pane_layouts: HashMap::new(),
            windows: HashMap::new(),
            preferences: HashMap::new(),
            client_states: HashMap::new(),
            workspace_claims: HashMap::new(),
            workspace_claim_history: HashMap::new(),
            retired_workspaces: HashSet::new(),
            session_pty_links: HashMap::new(),
            next_route_id: 1,
        })),
        persistence_path: path,
        preferences_tx: Arc::new(preferences_tx),
        pane_layout_tx: Arc::new(pane_layout_tx),
        tree_tx: Arc::new(tree_tx),
        snapshot_writer: SnapshotWriter::ephemeral(),
    }
}

#[test]
fn open_workspace_creates_directory_when_requested() {
    let td = TempDir::new().unwrap();
    let mgr = make_manager(&td);
    let mut conn = ConnectionWorkspace::default();
    let path = td.path().join("new-ws");
    let out = handle(
        &mgr,
        &mut conn,
        WorkspaceClientMessage::OpenProjectRoot {
            path: path.clone(),
            init_if_missing: true,
        },
    );
    assert!(
        out.iter()
            .any(|m| matches!(m, WorkspaceServerMessage::ProjectRootOpened { .. })),
        "expected ProjectRootOpened, got {out:?}"
    );
    assert!(path.is_dir(), "init_if_missing should create the directory");
    assert!(conn.active_workspace.is_some());
}

#[test]
fn list_then_forget_round_trip() {
    let td = TempDir::new().unwrap();
    let mgr = make_manager(&td);
    let mut conn = ConnectionWorkspace::default();
    handle(
        &mgr,
        &mut conn,
        WorkspaceClientMessage::OpenProjectRoot {
            path: td.path().join("ws-a"),
            init_if_missing: true,
        },
    );
    let listed = handle(&mgr, &mut conn, WorkspaceClientMessage::ListProjectRoots);
    match listed.into_iter().next().unwrap() {
        WorkspaceServerMessage::ProjectRootList {
            project_roots: workspaces,
        } => {
            assert_eq!(workspaces.len(), 1);
            let id = workspaces[0].id.clone();
            let out = handle(
                &mgr,
                &mut conn,
                WorkspaceClientMessage::ForgetProjectRoot { id },
            );
            assert!(out.iter().any(|m| matches!(
                m,
                WorkspaceServerMessage::ProjectRootChanged { id: None }
            )));
        }
        other => panic!("unexpected reply {other:?}"),
    }
}

#[test]
fn workspace_root_change_resolves_relative_path_and_rejects_missing_directory() {
    let td = TempDir::new().unwrap();
    let original = td.path().join("projects").join("one");
    let target = td.path().join("projects").join("two with spaces");
    std::fs::create_dir_all(&original).unwrap();
    std::fs::create_dir_all(&target).unwrap();
    let mgr = make_manager(&td);
    mgr.create_host_workspace(
        "local".into(),
        Some("workspace-cd".into()),
        None,
        Some(original.clone()),
    );

    let updated = mgr
        .set_host_workspace_root("workspace-cd", PathBuf::from("'../two with spaces'"))
        .expect("existing relative directory accepted");
    assert_eq!(updated.root_dir.as_deref(), Some(target.as_path()));

    let previous = mgr
        .set_host_workspace_root("workspace-cd", PathBuf::from("-"))
        .expect("cd - returns to the previous workspace root");
    assert_eq!(previous.root_dir.as_deref(), Some(original.as_path()));
    assert_eq!(
        updated.id, previous.id,
        "cwd changes preserve current workspace identity"
    );
    assert_eq!(
        mgr.list_host_workspaces(None).len(),
        1,
        "no extra grid/workspace created"
    );
    let projects = mgr.list_workspaces();
    assert!(projects.iter().any(|p| p.path == original));
    assert!(projects.iter().any(|p| p.path == target));
    assert_eq!(projects.iter().filter(|p| p.path == target).count(), 1);
    let persisted = load_registry_full(&td.path().join("workspaces.json"));
    assert!(persisted.workspaces.iter().any(|p| p.path == target));

    let missing = td.path().join("projects").join("missing");
    assert!(mgr
        .set_host_workspace_root("workspace-cd", PathBuf::from("../missing"))
        .is_none());
    assert!(
        !missing.exists(),
        "a mistyped cd must not create a directory"
    );
}

#[test]
fn workspace_action_create_note_falls_back_to_default_vault() {
    let td = TempDir::new().unwrap();
    // `create_neoism_note` resolves the global Default vault when the
    // workspace root has no linked/local notes workspace; point the
    // vaults home at the tempdir so the test never touches the real
    // `~/Neoism/Vaults`.
    let _notes_home = NotesHomeGuard::new(&td.path().join("vaults"));
    let mgr = make_manager(&td);
    let mut conn = ConnectionWorkspace::default();
    handle(
        &mgr,
        &mut conn,
        WorkspaceClientMessage::OpenProjectRoot {
            path: td.path().join("ws"),
            init_if_missing: true,
        },
    );

    let out = handle(
        &mgr,
        &mut conn,
        WorkspaceClientMessage::RunWorkspaceAction {
            action: WorkspaceAction::CreateNeoismNote,
        },
    );
    let note = match out.first().unwrap() {
        WorkspaceServerMessage::WorkspaceActionCompleted { path, .. } => {
            path.clone().unwrap()
        }
        other => panic!("unexpected reply {other:?}"),
    };
    assert!(note.is_file());
    assert!(note.starts_with(td.path().join("vaults").join("Default")));
    // The legacy per-project init surface is gone: creating a note must
    // never write a `.neoism/workspace.toml` into the code root.
    let root = mgr
        .get_workspace(conn.active_workspace.as_deref().unwrap())
        .unwrap()
        .path;
    assert!(!root.join(".neoism/workspace.toml").exists());
}

#[test]
fn workspace_follows_directory_links_but_notes_opens_default_without_moving_workspace() {
    let td = TempDir::new().unwrap();
    let _notes_home = NotesHomeGuard::new(&td.path().join("vaults"));
    // Bootstrap Default before importing the separate linked vault.
    let default_vault = neoism_workspace_index::default_notes_vault().unwrap();
    let vault_dir = td.path().join("vaults").join("Linked");
    std::fs::create_dir_all(&vault_dir).unwrap();
    neoism_workspace_index::register_notes_vault("Linked", &vault_dir).unwrap();
    let code = td.path().join("code");
    let unlinked = td.path().join("unlinked");
    std::fs::create_dir_all(code.join("sub")).unwrap();
    std::fs::create_dir_all(&unlinked).unwrap();
    let mut notes = neoism_workspace_index::init_workspace(&code).unwrap();
    notes.config.notes.workspace = "Linked".into();
    notes.config.notes.vault_id = None;
    neoism_workspace_index::link_code_dir_to_workspace_vault(&mut notes, &code).unwrap();
    let mgr = make_manager(&td);
    let mut conn = ConnectionWorkspace::default();
    handle(
        &mgr,
        &mut conn,
        WorkspaceClientMessage::CreateWorkspace {
            workspace_id: Some("notes-follow".into()),
            title: None,
            root_dir: Some(code.clone()),
        },
    );
    let before = mgr.list_host_workspaces(None);
    for (root, linked) in [(code.join("sub"), true), (unlinked, false), (code, true)] {
        let expected = if linked { &vault_dir } else { &default_vault.path };
        assert_eq!(
            crate::path::canonicalize_lossy(&super::resolve_notes_vault_dir(&root)),
            crate::path::canonicalize_lossy(expected)
        );
        let replies = handle(
            &mgr,
            &mut conn,
            WorkspaceClientMessage::ResolveNotesVault { root_dir: root },
        );
        match &replies[..] {
            [WorkspaceServerMessage::NotesVaultResolved {
                notes_vault_dir,
                linked_vault_dir,
            }] => {
                assert_eq!(
                    crate::path::canonicalize_lossy(notes_vault_dir),
                    crate::path::canonicalize_lossy(&default_vault.path)
                );
                assert!(linked_vault_dir.is_none());
            }
            other => panic!("unexpected notes resolution: {other:?}"),
        }
    }
    assert_eq!(mgr.list_host_workspaces(None), before);
}

#[test]
fn refresh_host_workspace_notes_advertises_a_late_vault_link() {
    let td = TempDir::new().unwrap();
    let _notes_home = NotesHomeGuard::new(&td.path().join("vaults"));
    let vault_dir = td.path().join("vaults").join("neoism");
    std::fs::create_dir_all(&vault_dir).unwrap();
    neoism_workspace_index::register_notes_vault("neoism", &vault_dir).unwrap();
    let code = td.path().join("code");
    std::fs::create_dir_all(&code).unwrap();
    let mgr = make_manager(&td);
    let mut conn = ConnectionWorkspace::default();
    let created = handle(
        &mgr,
        &mut conn,
        WorkspaceClientMessage::CreateWorkspace {
            workspace_id: Some("ws-link".into()),
            title: Some("code".into()),
            root_dir: Some(code.clone()),
        },
    );
    let workspace = created
        .iter()
        .find_map(|message| match message {
            WorkspaceServerMessage::HostWorkspaceUpserted { workspace } => {
                Some(workspace.clone())
            }
            _ => None,
        })
        .expect("create upsert");
    assert!(workspace.linked_vault_dir.is_none());

    let mut notes = neoism_workspace_index::init_workspace(&code).unwrap();
    notes.config.notes.workspace = "neoism".into();
    notes.config.notes.vault_id = None;
    neoism_workspace_index::link_code_dir_to_workspace_vault(&mut notes, &code).unwrap();

    let out = handle(
        &mgr,
        &mut conn,
        WorkspaceClientMessage::RefreshHostWorkspaceNotes {
            workspace_id: "ws-link".into(),
        },
    );
    let refreshed = out
        .iter()
        .find_map(|message| match message {
            WorkspaceServerMessage::HostWorkspaceUpserted { workspace } => {
                Some(workspace.clone())
            }
            _ => None,
        })
        .expect("refresh upsert");
    let advertised = refreshed
        .linked_vault_dir
        .as_ref()
        .map(|path| crate::path::canonicalize_lossy(path));
    assert_eq!(
        advertised,
        Some(crate::path::canonicalize_lossy(&vault_dir))
    );
}

#[test]
fn registry_persists_across_managers() {
    let td = TempDir::new().unwrap();
    let path = td.path().join("workspaces.json");
    let (preferences_tx, _) =
        tokio::sync::broadcast::channel(PREFERENCES_BROADCAST_CAPACITY);
    let (pane_layout_tx, _) =
        tokio::sync::broadcast::channel(PANE_LAYOUT_BROADCAST_CAPACITY);
    let (tree_tx, _) = tokio::sync::broadcast::channel(TREE_BROADCAST_CAPACITY);
    let mgr = WorkspaceManager {
        inner: Arc::new(Mutex::new(ManagerInner {
            hosts: HashMap::new(),
            host_workspaces: HashMap::new(),
            previous_workspace_roots: HashMap::new(),
            workspace_tabs: HashMap::new(),
            active_workspace_by_host: HashMap::new(),
            workspaces: HashMap::new(),
            sessions: HashMap::new(),
            editor_surfaces: HashMap::new(),
            pane_layouts: HashMap::new(),
            windows: HashMap::new(),
            preferences: HashMap::new(),
            client_states: HashMap::new(),
            workspace_claims: HashMap::new(),
            workspace_claim_history: HashMap::new(),
            retired_workspaces: HashSet::new(),
            session_pty_links: HashMap::new(),
            next_route_id: 1,
        })),
        persistence_path: path.clone(),
        preferences_tx: Arc::new(preferences_tx),
        pane_layout_tx: Arc::new(pane_layout_tx),
        tree_tx: Arc::new(tree_tx),
        snapshot_writer: SnapshotWriter::ephemeral(),
    };
    let mut conn = ConnectionWorkspace::default();
    handle(
        &mgr,
        &mut conn,
        WorkspaceClientMessage::OpenProjectRoot {
            path: td.path().join("persisted"),
            init_if_missing: true,
        },
    );
    // Reload from disk.
    let restored = load_registry(&path);
    assert_eq!(restored.len(), 1, "registry should have one entry on disk");
}

#[test]
fn pane_layout_op_updates_canonical_full_snapshot() {
    let td = TempDir::new().unwrap();
    let mgr = make_manager(&td);
    let mut conn = ConnectionWorkspace::default();
    handle(
        &mgr,
        &mut conn,
        WorkspaceClientMessage::OpenProjectRoot {
            path: td.path().join("ws"),
            init_if_missing: true,
        },
    );
    let session = handle(
        &mgr,
        &mut conn,
        WorkspaceClientMessage::NewSession {
            cwd: None,
            label: None,
        },
    )
    .into_iter()
    .find_map(|m| match m {
        WorkspaceServerMessage::SessionCreated { session } => Some(session),
        _ => None,
    })
    .expect("session created");
    handle(
        &mgr,
        &mut conn,
        WorkspaceClientMessage::BindEditorSurface {
            surface_id: "7".into(),
            session_id: session.id.clone(),
            path: Some(PathBuf::from("src/lib.rs")),
        },
    );

    let op = PaneLayoutOp::Split {
        axis: neoism_protocol::workspace::PaneSplitAxis::Vertical,
        placement: neoism_protocol::workspace::PaneSplitPlacement::After,
    };
    let changed = handle(
        &mgr,
        &mut conn,
        WorkspaceClientMessage::PaneLayoutOp {
            pane_external_id: 7,
            op,
        },
    );
    let changed_layout = match changed.into_iter().next().expect("reply") {
        WorkspaceServerMessage::PaneLayoutChanged {
            new_layout_snapshot: Some(json),
            ..
        } => serde_json::from_str::<PaneLayoutSnapshot>(&json).expect("snapshot json"),
        other => panic!("unexpected reply {other:?}"),
    };
    assert_eq!(changed_layout.focused_pane_external_id, 8);
    assert_eq!(changed_layout.external_ids_in_order(), vec![7, 8]);

    let full = handle(
        &mgr,
        &mut conn,
        WorkspaceClientMessage::RequestFullSnapshot { since_offset: None },
    );
    match full.into_iter().next().expect("snapshot") {
        WorkspaceServerMessage::FullSnapshot {
            layout: Some(layout),
            ..
        } => assert_eq!(layout, changed_layout),
        other => panic!("unexpected full snapshot {other:?}"),
    }
}

#[test]
fn pane_layout_snapshot_rehydrates_from_g1_state() {
    let td = TempDir::new().unwrap();
    let mut mgr = make_manager(&td);
    let layout = PaneLayoutSnapshot {
        schema_version: neoism_protocol::workspace::PANE_LAYOUT_SNAPSHOT_SCHEMA_VERSION,
        workspace_id: "ws-1".into(),
        focused_pane_external_id: 7,
        root: neoism_protocol::workspace::PaneLayoutSnapshotNode::Leaf {
            pane_external_id: 7,
            surface_id: "7".into(),
            session_id: "sess-1".into(),
            path: Some(PathBuf::from("src/main.rs")),
            route_id: Some(1),
        },
    };
    mgr.rehydrate_from_snapshot(Snapshot {
        version: 1,
        saved_at_unix_secs: 0,
        hosts: Default::default(),
        host_workspaces: Default::default(),
        workspace_tabs: Default::default(),
        active_workspace_by_host: Default::default(),
        workspaces: vec![ProjectRootSummary {
            id: "ws-1".into(),
            name: "Workspace".into(),
            path: td.path().join("ws"),
            last_opened: 0,
        }],
        sessions: vec![SessionSummary {
            id: "sess-1".into(),
            workspace_id: "ws-1".into(),
            cwd: ".".into(),
            label: None,
            last_active: 0,
        }],
        editor_surfaces: Vec::new(),
        pane_layouts: vec![layout.clone()],
        windows: Vec::new(),
        preferences: HashMap::new(),
        next_route_id: 2,
    });
    let mut conn = ConnectionWorkspace {
        active_workspace: Some("ws-1".into()),
        ..Default::default()
    };

    let full = handle(
        &mgr,
        &mut conn,
        WorkspaceClientMessage::RequestFullSnapshot { since_offset: None },
    );
    match full.into_iter().next().expect("snapshot") {
        WorkspaceServerMessage::FullSnapshot {
            layout: Some(restored),
            ..
        } => assert_eq!(restored, layout),
        other => panic!("unexpected full snapshot {other:?}"),
    }
}

// ----------------------------------------------------------------
// F3 — per-workplace persistence coverage.
//   * round-trip: SetWorkplacePreferences -> reload from disk ->
//     GetWorkplacePreferences returns the same payload.
//   * broadcast: a SetWorkplacePreferences fan-outs a
//     WorkplacePreferencesChanged on every subscriber.
// ----------------------------------------------------------------

fn sample_prefs() -> WorkplacePreferences {
    let mut sidebar = HashMap::new();
    sidebar.insert("file_tree".to_string(), 280.0);
    sidebar.insert("diagnostics".to_string(), 200.0);
    WorkplacePreferences {
        theme: Some("solarized-dark".into()),
        font_size: Some(14.5),
        sidebar_widths: sidebar,
        session_tree: Some("{\"v\":1}".into()),
    }
}

#[test]
fn preferences_round_trip_through_disk() {
    let td = TempDir::new().unwrap();
    let path = td.path().join("workspaces.json");
    let (preferences_tx, _) =
        tokio::sync::broadcast::channel(PREFERENCES_BROADCAST_CAPACITY);
    let (pane_layout_tx, _) =
        tokio::sync::broadcast::channel(PANE_LAYOUT_BROADCAST_CAPACITY);
    let (tree_tx, _) = tokio::sync::broadcast::channel(TREE_BROADCAST_CAPACITY);
    let mgr = WorkspaceManager {
        inner: Arc::new(Mutex::new(ManagerInner {
            hosts: HashMap::new(),
            host_workspaces: HashMap::new(),
            previous_workspace_roots: HashMap::new(),
            workspace_tabs: HashMap::new(),
            active_workspace_by_host: HashMap::new(),
            workspaces: HashMap::new(),
            sessions: HashMap::new(),
            editor_surfaces: HashMap::new(),
            pane_layouts: HashMap::new(),
            windows: HashMap::new(),
            preferences: HashMap::new(),
            client_states: HashMap::new(),
            workspace_claims: HashMap::new(),
            workspace_claim_history: HashMap::new(),
            retired_workspaces: HashSet::new(),
            session_pty_links: HashMap::new(),
            next_route_id: 1,
        })),
        persistence_path: path.clone(),
        preferences_tx: Arc::new(preferences_tx),
        pane_layout_tx: Arc::new(pane_layout_tx),
        tree_tx: Arc::new(tree_tx),
        snapshot_writer: SnapshotWriter::ephemeral(),
    };
    let prefs = sample_prefs();
    mgr.set_preferences("ws-1".into(), prefs.clone());

    // Reload from disk into a fresh manager — proves the prefs map
    // is round-tripping through `PersistedRegistry`.
    let restored = load_registry_full(&path);
    assert_eq!(restored.workspaces.len(), 0, "no workspaces written");
    assert_eq!(restored.preferences.len(), 1);
    let restored_prefs = restored.preferences.get("ws-1").expect("prefs round-trip");
    assert_eq!(restored_prefs, &prefs);
}

#[test]
fn dispatcher_round_trips_preferences() {
    let td = TempDir::new().unwrap();
    let mgr = make_manager(&td);
    let mut conn = ConnectionWorkspace::default();
    let prefs = sample_prefs();
    // SetWorkplacePreferences returns no synchronous reply — the
    // submitter sees the new state through the broadcast subscription
    // wired on the websocket layer.
    let out = handle(
        &mgr,
        &mut conn,
        WorkspaceClientMessage::SetWorkplacePreferences {
            workspace_id: "ws-1".into(),
            prefs: prefs.clone(),
        },
    );
    assert!(out.is_empty(), "Set should not emit a direct reply");
    // GetWorkplacePreferences echoes whatever was last stored.
    let out = handle(
        &mgr,
        &mut conn,
        WorkspaceClientMessage::GetWorkplacePreferences {
            workspace_id: "ws-1".into(),
        },
    );
    match out.into_iter().next().expect("reply") {
        WorkspaceServerMessage::WorkplacePreferences {
            workspace_id,
            prefs: got,
        } => {
            assert_eq!(workspace_id, "ws-1");
            assert_eq!(got, prefs);
        }
        other => panic!("unexpected reply {other:?}"),
    }
}

#[tokio::test]
async fn set_preferences_broadcasts_to_subscribers() {
    let td = TempDir::new().unwrap();
    let mgr = make_manager(&td);
    let mut rx_a = mgr.subscribe_preferences();
    let mut rx_b = mgr.subscribe_preferences();
    let prefs = sample_prefs();
    mgr.set_preferences("ws-broadcast".into(), prefs.clone());
    let a = rx_a.recv().await.expect("subscriber a got broadcast");
    let b = rx_b.recv().await.expect("subscriber b got broadcast");
    assert_eq!(a.workspace_id, "ws-broadcast");
    assert_eq!(a.prefs, prefs);
    assert_eq!(b.workspace_id, "ws-broadcast");
    assert_eq!(b.prefs, prefs);
}
