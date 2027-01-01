use super::*;
use neoism_protocol::workspace::WorkspaceVisibility;

fn create(manager: &WorkspaceManager, td: &TempDir) -> String {
    let workspace = manager.create_host_workspace(
        machine_host_id(), None, None, Some(td.path().into()),
    );
    // No custom vault; avoid depending on another test's notes-home override.
    manager.inner.lock().host_workspaces.get_mut(&workspace.id).unwrap().notes_vault_dir = None;
    workspace.id
}

fn replace(manager: &WorkspaceManager, conn: &mut ConnectionWorkspace, ids: &[&str], prune: Option<&str>) -> Vec<String> {
    let replies = handle(manager, conn, WorkspaceClientMessage::SetWindowWorkspaces {
        workspace_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
        prune_empty: prune.map(str::to_owned),
    });
    match replies.as_slice() {
        [WorkspaceServerMessage::HostWorkspaceTree { workspaces, .. }] => {
            workspaces.iter().map(|workspace| workspace.id.clone()).collect()
        }
        other => panic!("expected authoritative tree, got {other:?}"),
    }
}

fn real_pty(registry: &crate::sessions::SessionRegistry, manager: &WorkspaceManager, workspace: &str) -> String {
    use neoism_protocol::pty::{ClientMessage, ServerMessage};
    let replies = registry.handle(ClientMessage::CreatePty {
        cwd: None, cols: 80, rows: 24, shell: Some("/bin/sh".into()), shell_args: None, presentation: None,
    });
    let Some(ServerMessage::PtyCreated { session_id, .. }) = replies.first() else { panic!("{replies:?}"); };
    let id = session_id.clone();
    manager.insert_session(SessionSummary { id: id.clone(), workspace_id: workspace.into(), cwd: ".".into(), label: None, last_active: 0 });
    assert!(manager.link_pty_session(&id, id.clone()));
    assert!(registry.link_workspace_session(&id, id.clone()));
    id
}

fn explicit_close(manager: &WorkspaceManager, conn: &mut ConnectionWorkspace, registry: &crate::sessions::SessionRegistry, id: &str, global: bool) -> DispatchOutcome {
    let outcome = super::super::dispatch::handle(manager, conn, None, None, if global {
        WorkspaceClientMessage::CloseHostWorkspace { workspace_id: id.into() }
    } else { WorkspaceClientMessage::CloseWindowWorkspace { workspace_id: id.into() } });
    outcome.retirement.close_ptys(registry);
    outcome
}

#[tokio::test]
async fn explicit_close_retires_real_ptys_surfaces_tabs_and_prevents_late_metadata() {
    use neoism_protocol::pty::{ClientMessage, ServerMessage};
    let td = TempDir::new().unwrap();
    let manager = make_manager(&td);
    let registry = crate::sessions::SessionRegistry::new_for_test();
    let a = create(&manager, &td);
    let b = create(&manager, &td); // Same root, distinct identity.
    let mut conn = ConnectionWorkspace::default();
    replace(&manager, &mut conn, &[&a, &b], None);
    conn.active_workspace = Some(a.clone());
    let pty = real_pty(&registry, &manager, &a);
    let surviving = real_pty(&registry, &manager, &b);
    let session = manager.get_session(&pty).unwrap();
    let surface = EditorSurfaceSummary { surface_id: "closed-editor".into(), workspace_id: a.clone(), session_id: pty.clone(), path: None, route_id: None, last_active: 0 };
    manager.upsert_editor_surface(surface.clone());
    let tab = WorkspaceTabSummary {
        id: "closed-tab".into(), workspace_id: a.clone(), title: "terminal".into(),
        kind: None, session_id: Some(pty.clone()), surface_id: None, cwd: None, active: true, last_active: 0,
    };
    manager.publish_workspace_tabs(&a, vec![tab.clone()]);
    manager.set_preferences(a.clone(), WorkplacePreferences::default());
    manager.remember_client_state(&conn);
    let outcome = explicit_close(&manager, &mut conn, &registry, &a, false);
    assert!(matches!(outcome.replies.as_slice(), [WorkspaceServerMessage::HostWorkspaceTree { .. }]));
    assert!(outcome.retirement.surface_ids.contains("closed-editor"));
    assert!(matches!(registry.handle(ClientMessage::AttachPty { session_id: pty.clone(), cursor: None }).first(), Some(ServerMessage::Error { .. })));
    assert!(matches!(registry.handle(ClientMessage::AttachPty { session_id: surviving.clone(), cursor: None }).first(), Some(ServerMessage::PtyCreated { .. })));
    manager.insert_session(session);
    manager.upsert_editor_surface(surface);
    manager.publish_workspace_tabs(&a, vec![tab]);
    manager.set_preferences(a.clone(), WorkplacePreferences::default());
    assert!(!manager.preferences_snapshot().contains_key(&a));
    let replacement = manager.create_host_workspace(machine_host_id(), Some(a.clone()), None, Some(td.path().into()));
    assert_ne!(replacement.id, a, "retired identities cannot be recreated by a late create");
    assert!(!manager.link_pty_session(&pty, "late-pty".into()));
    assert!(manager.workspace_sessions(&a).is_empty());
    assert!(manager.editor_surfaces_for_workspace(&a).is_empty());
    assert!(manager.list_workspace_tabs(&a).is_empty());
    assert!(manager.pane_layout_for_workspace(&a).is_none());
    assert!(!manager.inner.lock().session_pty_links.contains_key(&pty));
    assert!(manager.get_host_workspace(&a).is_none());
    assert!(manager.inner.lock().client_states.values().all(|state| state.active_workspace.as_deref() != Some(&a)));
    assert!(conn.active_workspace.is_none());
    assert!(explicit_close(&manager, &mut conn, &registry, &a, false).retirement.session_ids.is_empty());
    assert!(td.path().is_dir());
    registry.handle(ClientMessage::ClosePty { session_id: surviving });
}

#[tokio::test]
async fn explicit_close_other_connection_detaches_but_global_close_terminates() {
    use neoism_protocol::pty::{ClientMessage, ServerMessage};
    let td = TempDir::new().unwrap();
    let manager = make_manager(&td);
    let registry = crate::sessions::SessionRegistry::new_for_test();
    let id = create(&manager, &td);
    let mut first = ConnectionWorkspace::default();
    let mut second = ConnectionWorkspace::default();
    replace(&manager, &mut first, &[&id], None);
    replace(&manager, &mut second, &[&id], None);
    let pty = real_pty(&registry, &manager, &id);
    manager.upsert_editor_surface(EditorSurfaceSummary {
        surface_id: "shared-editor".into(), workspace_id: id.clone(), session_id: pty.clone(),
        path: None, route_id: None, last_active: 0,
    });
    let detached = explicit_close(&manager, &mut first, &registry, &id, false);
    assert!(detached.retirement.session_ids.is_empty());
    assert!(detached.retirement.surface_ids.contains("shared-editor"));
    assert_eq!(manager.editor_surfaces_for_workspace(&id).len(), 1);
    assert!(manager.get_host_workspace(&id).is_some());
    assert!(matches!(registry.handle(ClientMessage::AttachPty { session_id: pty.clone(), cursor: None }).first(), Some(ServerMessage::PtyCreated { .. })));
    explicit_close(&manager, &mut second, &registry, &id, true);
    assert!(matches!(registry.handle(ClientMessage::AttachPty { session_id: pty, cursor: None }).first(), Some(ServerMessage::Error { .. })));
    assert!(manager.inner.lock().workspace_claims.values().all(|claims| !claims.contains(&id)));
}

#[tokio::test]
async fn explicit_close_preserves_shared_foreign_and_recovered_workspaces() {
    use neoism_protocol::pty::{ClientMessage, ServerMessage};
    let td = TempDir::new().unwrap();
    let manager = make_manager(&td);
    let registry = crate::sessions::SessionRegistry::new_for_test();
    for reason in 0..4 {
        let id = create(&manager, &td);
        let mut conn = ConnectionWorkspace::default();
        replace(&manager, &mut conn, &[&id], None);
        let pty = real_pty(&registry, &manager, &id);
        {
            let mut inner = manager.inner.lock();
            match reason {
                0 => inner.host_workspaces.get_mut(&id).unwrap().visibility = WorkspaceVisibility::Shared,
                1 => inner.host_workspaces.get_mut(&id).unwrap().host_id = "foreign".into(),
                2 => { inner.workspace_claim_history.remove(&id); }
                3 => inner.host_workspaces.get_mut(&id).unwrap().controlled_by_host_id = Some("foreign".into()),
                _ => unreachable!(),
            }
        }
        let outcome = explicit_close(&manager, &mut conn, &registry, &id, false);
        assert!(outcome.retirement.session_ids.is_empty(), "reason {reason}");
        assert!(manager.get_host_workspace(&id).is_some());
        assert!(manager.inner.lock().workspace_claims.values().all(|claims| !claims.contains(&id)));
        assert!(matches!(registry.handle(ClientMessage::AttachPty { session_id: pty.clone(), cursor: None }).first(), Some(ServerMessage::PtyCreated { .. })));
        registry.handle(ClientMessage::ClosePty { session_id: pty });
    }
}