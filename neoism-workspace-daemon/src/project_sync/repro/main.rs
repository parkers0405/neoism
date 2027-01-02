//! Run `cargo run` here, using a local fixed NTFS temp directory on Windows.
//! No sockets, user settings, application startup or external Git commands.
#![allow(dead_code)]
#[path = "../engine.rs"]
mod engine;
#[path = "../../../../neoism-agent/crates/neoism-agent-service-api/src/git_identity.rs"]
pub mod identity;
mod agent {
    pub use super::identity as catalog_git;
}

use anyhow::{ensure, Result};
use git2::{Oid, Repository};
use std::{
    fs,
    path::Path,
    sync::mpsc::{channel, Receiver, Sender},
    time::Duration,
};

struct Pipe(Sender<Vec<u8>>, Receiver<Vec<u8>>);

impl engine::Wire for Pipe {
    #[cfg(windows)]
    fn local_setup_error(&self, error: &anyhow::Error) {
        eprintln!("NTFS fixture setup failed: {error:#}");
    }

    fn send(&mut self, frame: Vec<u8>) -> Result<()> {
        Ok(self.0.send(frame)?)
    }
    fn recv(&mut self) -> Result<Vec<u8>> {
        Ok(self.1.recv_timeout(Duration::from_secs(15))?)
    }
}

fn fixture(root: &Path, data: &str) -> Result<Oid> {
    let repo = if root.exists() {
        Repository::open(root)?
    } else {
        let repo = Repository::init(root)?;
        repo.remote("origin", "https://example.org/fixture/repro.git")?;
        repo.set_head("refs/heads/main")?;
        repo
    };
    let mut builder = repo.treebuilder(None)?;
    builder.insert("note", repo.blob(data.as_bytes())?, 0o100644)?;
    let tree = repo.find_tree(builder.write()?)?;
    let parent = repo
        .head()
        .ok()
        .map(|h| format!("parent {}\n", h.target().unwrap()))
        .unwrap_or_default();
    let raw = format!("tree {}\n{parent}author A <a@example.org> 1700000000 +0000\ncommitter A <a@example.org> 1700000000 +0000\n\nfixture\n", tree.id());
    let id = repo
        .odb()?
        .write(git2::ObjectType::Commit, raw.as_bytes())?;
    repo.reference("refs/heads/main", id, true, "fixture")?;
    let mut index = repo.index()?;
    index.read_tree(&tree)?;
    index.write()?;
    fs::write(root.join("note"), data)?;
    Ok(id)
}

fn main() -> Result<()> {
    #[cfg(not(windows))]
    let temp = tempfile::tempdir()?;
    #[cfg(not(windows))]
    let d = temp.path();
    // Windows TEMP can use an 8.3 alias. Use the runner's dedicated scratch
    // directory and pass only the long spelling of our own fresh fixture to
    // the engine. Never normalize a user-supplied checkout past its guards.
    #[cfg(windows)]
    let temp = {
        let base = std::env::var_os("RUNNER_TEMP")
            .filter(|p| !p.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        ensure!(base.is_absolute(), "Expected an absolute NTFS temp path");
        tempfile::Builder::new()
            .prefix("neo-sync-")
            .tempdir_in(base)?
    };
    #[cfg(windows)]
    let canonical = dunce::canonicalize(temp.path())?;
    #[cfg(windows)]
    let d = canonical.as_path();
    #[cfg(windows)]
    println!("NTFS fixture: {:?}; canonical: {d:?}", temp.path());
    for name in [
        "HOME",
        "USERPROFILE",
        "XDG_CONFIG_HOME",
        "APPDATA",
        "LOCALAPPDATA",
    ] {
        std::env::set_var(name, d);
    }
    std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    let (a, b) = (d.join("a"), d.join("b"));
    let (sa, sb) = (d.join("sa"), d.join("sb"));
    fs::create_dir(&sa)?;
    fs::create_dir(&sb)?;
    let base = fixture(&a, "base")?;
    ensure!(base == fixture(&b, "base")?);
    let key = identity::from_config(&fs::read_to_string(a.join(".git/config"))?).unwrap();
    let sync = || -> Result<()> {
        let (tx, rx) = channel();
        let (tx2, rx2) = channel();
        let (left, right) = std::thread::scope(|s| {
            let left = s.spawn(|| {
                engine::reconcile(&a, &key, "b", &sa, true, &mut Pipe(tx, rx2))
            });
            let right = engine::reconcile(&b, &key, "a", &sb, false, &mut Pipe(tx2, rx));
            (left.join().unwrap(), right)
        });
        println!("{left:?} / {right:?}");
        ensure!(left?.0 == "synced" && right?.0 == "synced");
        Ok(())
    };
    for path in [&a, &b] {
        fs::write(path.join("remove"), "original")?;
    }
    sync()?;
    fs::write(b.join("note"), "first")?;
    fs::remove_file(b.join("remove"))?;
    fs::create_dir(b.join("sub"))?;
    fs::write(b.join("sub/added"), "peer")?;
    sync()?;
    fs::write(b.join("note"), "second")?;
    sync()?;
    ensure!(fs::read(a.join("note"))? == b"second" && !a.join("remove").exists());
    let dir = fs::read_dir(&sa)?
        .map(|e| e.unwrap().path())
        .find(|p| p.join("undo").exists())
        .unwrap();
    fs::write(dir.join("pending"), "interruption")?;
    ensure!(engine::unsync(&sa).is_err());
    fs::remove_file(dir.join("pending"))?;
    let undo = dir.join("undo");
    let record = fs::read(&undo)?;
    fs::rename(&undo, dir.join("missing"))?;
    ensure!(engine::unsync(&sa).is_err());
    fs::rename(dir.join("missing"), &undo)?;
    fs::write(&undo, &record[..record.len() - 1])?;
    ensure!(engine::unsync(&sa).is_err() && fs::read(a.join("note"))? == b"second");
    #[cfg(windows)]
    ensure!(fs::read_dir(&sa)?.any(|e| e.unwrap().path().join("baseline").exists()));
    fs::write(&undo, &record)?;
    fs::write(a.join("note"), "late")?;
    ensure!(engine::unsync(&sa).is_err() && fs::read(a.join("note"))? == b"late");
    ensure!(fs::read(&undo)? == record);
    fs::write(a.join("note"), "second")?;
    fs::hard_link(a.join("sub/added"), d.join("outside"))?;
    ensure!(engine::unsync(&sa).is_err() && fs::read(d.join("outside"))? == b"peer");
    fs::remove_file(d.join("outside"))?;
    fs::write(a.join("remove"), "mine")?;
    ensure!(engine::unsync(&sa).is_err() && fs::read(a.join("remove"))? == b"mine");
    fs::remove_file(a.join("remove"))?;
    engine::unsync(&sa)?;
    engine::unsync(&sa)?;
    engine::unsync(&sb)?;
    ensure!(
        fs::read(a.join("note"))? == b"base"
            && fs::read(a.join("remove"))? == b"original"
    );
    ensure!(!a.join("sub/added").exists() && fs::read(b.join("note"))? == b"second");
    for state in [&sa, &sb] {
        ensure!(fs::read_dir(state)?.all(|e| !e
            .unwrap()
            .path()
            .join("baseline")
            .exists()));
    }
    println!("PASS repeated writes, deletion, addition, conflicts, retry and send-only");
    fs::remove_file(a.join("remove"))?;
    fixture(&b, "next")?;
    sync()?;
    let tip = fixture(&b, "tip")?;
    sync()?;
    let head = || {
        Repository::open(&a)
            .unwrap()
            .head()
            .unwrap()
            .target()
            .unwrap()
    };
    ensure!(head() == tip);
    let repo = Repository::open(&a)?;
    let mut index = repo.index()?;
    index.read_tree(&repo.find_commit(base)?.tree()?)?;
    index.write()?;
    ensure!(engine::unsync(&sa).is_err() && head() == tip);
    index.read_tree(&repo.find_commit(tip)?.tree()?)?;
    index.write()?;
    drop(index);
    drop(repo);
    engine::unsync(&sa)?;
    ensure!(head() == base && fs::read(a.join("note"))? == b"base");
    ensure!(Repository::open(&a)?
        .statuses(None)?
        .iter()
        .all(|s| !s.status().is_index_modified()));
    println!("PASS re-enrollment, repeated fast-forward, staged conflict and rewind");
    #[cfg(windows)]
    {
        let legacy = sa.join(format!("live-{}", "0".repeat(64)));
        fs::create_dir(&legacy)?;
        fs::write(legacy.join("baseline"), "legacy")?;
        ensure!(engine::unsync(&sa).is_err() && legacy.join("baseline").exists());
        println!("PASS unjournalled legacy Windows state refused");
    }
    Ok(())
}
