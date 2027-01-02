//! Two real reconciliation engines, temporary checkouts and an in-memory wire.
#![cfg(any(target_os = "macos", target_os = "linux"))]

#[allow(dead_code)]
#[path = "../src/project_sync/engine.rs"]
mod engine;
#[path = "../src/project_sync/progress.rs"]
mod progress;
#[path = "../src/sync_progress.rs"]
mod sync_progress;
mod agent {
    pub use neoism_agent_service_api::git_identity as catalog_git;
}

use anyhow::{Result, ensure};
use engine::{Measurement, Wire};
use neoism_protocol::{
    agent::AgentServerMessage,
    sync_progress::{Batch, Phase, Round, State},
};
use std::{cell::Cell, fs, path::Path, sync::mpsc, time::Duration};
use sync_progress::{Meter, PROJECTS, snapshot};

struct Pipe {
    tx: mpsc::Sender<Vec<u8>>,
    rx: mpsc::Receiver<Vec<u8>>,
    meter: Meter<Batch>,
    interrupt: bool,
    closed: Cell<bool>,
}

impl Wire for Pipe {
    fn observe(&self, event: Measurement) {
        if self.interrupt && matches!(event, Measurement::Verifying) {
            self.closed.set(true);
        }
        self.meter.measure(event);
    }

    fn send(&mut self, frame: Vec<u8>) -> Result<()> {
        ensure!(!self.closed.get());
        Ok(self.tx.send(frame)?)
    }

    fn recv(&mut self) -> Result<Vec<u8>> {
        ensure!(!self.closed.get());
        Ok(self.rx.recv_timeout(Duration::from_secs(5))?)
    }
}

const CONFIG: &str =
    "[remote \"origin\"]\nurl = https://example.invalid/probe/demo.git\n";

fn fixture(root: &Path) -> Result<()> {
    let repo = git2::Repository::init(root)?;
    fs::write(repo.path().join("config"), CONFIG)?;
    // Synthetic empty-tree fixture; never stage files or invoke a Git command.
    let db = repo.odb()?;
    let tree = db.write(git2::ObjectType::Tree, &[])?;
    let who = "probe <probe@example.invalid> 1000000000 +0000";
    let object = format!("tree {tree}\nauthor {who}\ncommitter {who}\n\nfixture\n");
    let id = db.write(git2::ObjectType::Commit, object.as_bytes())?;
    repo.reference("refs/heads/main", id, true, "fixture")?;
    repo.set_head("refs/heads/main")?;
    Ok(())
}

fn exchange(dir: &Path, interrupt: bool) -> Result<Round<Batch>> {
    let (tx, rx) = mpsc::channel();
    let (back, replies) = mpsc::channel();
    let key = agent::catalog_git::from_config(CONFIG).unwrap();
    let run = PROJECTS.start("private-peer");
    let initial = snapshot().projects.remove(0);
    assert_eq!(initial.state, State::Discovering);
    assert_eq!(initial.progress.matching, None);
    run.0.batch(Some(1), 1);
    run.0.project();
    let (a, b) = std::thread::scope(|scope| {
        let other = sync_progress::Recent::<Batch>::default().start("sender");
        let mut left = Pipe {
            tx,
            rx: replies,
            meter: other.0.clone(),
            interrupt: false,
            closed: Cell::new(false),
        };
        let mut right = Pipe {
            tx: back,
            rx,
            meter: run.0.clone(),
            interrupt,
            closed: Cell::new(false),
        };
        let key = &key;
        let sender = scope.spawn(move || {
            engine::reconcile(
                &dir.join("a"),
                key,
                "fixture",
                &dir.join("sa"),
                true,
                &mut left,
            )
        });
        let b = engine::reconcile(
            &dir.join("b"),
            key,
            "fixture",
            &dir.join("sb"),
            false,
            &mut right,
        );
        drop(right);
        (sender.join().unwrap(), b)
    });
    if interrupt {
        assert!(a.is_err() && b.is_err());
        let detached = run.0.clone();
        drop(run);
        detached.result("synced");
    } else {
        let (state, _) = b?;
        assert_eq!(a?.0, state);
        run.0.result(&state);
        run.observed();
    }
    let message = AgentServerMessage::SyncProgress {
        request_id: 7,
        snapshot: snapshot(),
    };
    let json = serde_json::to_string(&message)?;
    assert!(!json.contains("private") && !json.contains("git:") && !json.contains('/'));
    assert_eq!(serde_json::from_str::<AgentServerMessage>(&json)?, message);
    println!("{json}");
    Ok(snapshot().projects.remove(0))
}

#[test]
fn sync_progress_across_real_exchanges() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().canonicalize()?;
    let a = dir.join("a");
    let b = dir.join("b");
    fixture(&a)?;
    fixture(&b)?;
    assert!(snapshot().projects.is_empty());
    fs::write(a.join("private.txt"), "hello")?;
    fs::write(a.join("copy.txt"), "hello")?;
    let first = exchange(&dir, false)?.progress.started.remove(0);
    assert_eq!(first.phase, Phase::Verified);
    assert_eq!(first.had_baseline, Some(false));
    assert_eq!(
        (first.worktree_bytes.done, first.worktree_bytes.total),
        (5, Some(5))
    );
    assert_eq!(
        (first.applied_paths.done, first.verified_files.done),
        (2, 2)
    );
    assert_eq!(fs::read(b.join("copy.txt"))?, b"hello");
    let unchanged = exchange(&dir, false)?.progress.started.remove(0);
    assert_eq!(unchanged.worktree_bytes.total, Some(0));
    assert_eq!(unchanged.verified_files.done, 2);
    fs::write(a.join("private.txt"), "catch-up")?;
    fs::remove_file(a.join("copy.txt"))?;
    let delta = exchange(&dir, false)?.progress.started.remove(0);
    assert_eq!(delta.had_baseline, Some(true));
    assert_eq!(
        (
            delta.worktree_bytes.done,
            delta.applied_paths.done,
            delta.verified_files.done
        ),
        (8, 2, 1)
    );
    fs::write(a.join("private.txt"), "left")?;
    fs::write(b.join("private.txt"), "right")?;
    let conflict = exchange(&dir, false)?.progress.started.remove(0);
    assert_eq!(conflict.phase, Phase::Conflict);
    assert_eq!(conflict.verified_files.total, None);
    fs::remove_file(a.join("private.txt"))?;
    fs::remove_file(b.join("private.txt"))?;
    let empty = exchange(&dir, false)?.progress.started.remove(0);
    assert_eq!(
        (empty.phase, empty.verified_files.total),
        (Phase::Verified, Some(0))
    );
    // Isolate the cut from the earlier conflict and its undo journal.
    let pair = dir.join("interrupt");
    fs::create_dir(&pair)?;
    fixture(&pair.join("a"))?;
    fixture(&pair.join("b"))?;
    fs::write(pair.join("a/new.txt"), "interrupted")?;
    let cut = exchange(&pair, true)?;
    assert_eq!(fs::read(pair.join("b/new.txt"))?, b"interrupted");
    assert_eq!(cut.state, State::Interrupted);
    let p = &cut.progress.started[0];
    assert_eq!(
        (
            p.applied_paths.done,
            p.verified_files.done,
            p.verified_files.total
        ),
        (1, 0, Some(1))
    );
    let repo = git2::Repository::open(&b)?;
    repo.reference(
        "refs/heads/other",
        repo.head()?.target().unwrap(),
        true,
        "fixture",
    )?;
    repo.set_head("refs/heads/other")?;
    let mismatch = exchange(&dir, false)?.progress.started.remove(0);
    assert_eq!(
        (mismatch.phase, mismatch.worktree_bytes.total),
        (Phase::Paused, None)
    );
    let now = std::time::Instant::now();
    assert_eq!(
        PROJECTS.read_at(now + Duration::from_secs(46))[0].state,
        State::Stale
    );
    assert!(PROJECTS.read_at(now + Duration::from_secs(121)).is_empty());
    PROJECTS.forget("private-peer");
    assert!(snapshot().projects.is_empty());
    Ok(())
}
