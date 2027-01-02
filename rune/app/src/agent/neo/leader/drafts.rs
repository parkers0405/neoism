//! Identity-bound unsent content. Never put recovered drafts on a transport.
use super::App;
use crate::{agent::attach::Attached, tabs::TabKind};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, path::PathBuf, time::{Duration, Instant}};

#[derive(Default)]
pub(crate) struct Journal {
    current: Option<(String, u64, String)>,
    last: HashMap<String, Draft>,
    next: Option<Instant>,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Draft {
    text: String,
    pills: Vec<(usize, usize, String)>,
    pastes: HashMap<String, String>,
    attachments: Vec<(String, String, String, String)>,
}

fn path(key: &str) -> PathBuf {
    crate::config::state_dir().join("personal-drafts").join(format!("{:x}.json", Sha256::digest(key.as_bytes())))
}

fn disabled() -> bool {
    std::env::var_os("NEOISM_RUNE_OFFLINE").is_some() && std::env::var_os("NEOISM_RUNE_FIXTURE_DRAFTS").is_none()
}

impl Draft {
    fn write(&self, key: &str, expected: Option<&Self>) -> std::io::Result<()> {
        let file = path(key);
        let dir = file.parent().unwrap();
        std::fs::create_dir_all(dir)?;
        let lock = std::fs::File::options().write(true).create(true).truncate(false).open(file.with_extension("lock"))?;
        lock.try_lock().map_err(std::io::Error::from)?;
        if file.exists() {
            let current: Draft = serde_json::from_reader(std::fs::File::open(&file)?)?;
            if &current == self { return Ok(()); }
            if Some(&current) != expected && (!current.text.is_empty() || !current.attachments.is_empty()) {
                // A second window has a different draft. Preserve that version too.
                let mut backup = tempfile::NamedTempFile::new_in(dir)?;
                serde_json::to_writer(&mut backup, &current)?;
                backup.persist(file.with_extension(format!("{}.draft", uuid::Uuid::new_v4()))).map_err(|e| e.error)?;
            }
        }
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut temp, self)?;
        temp.as_file().sync_all()?;
        temp.persist(file).map_err(|e| e.error)?;
        Ok(())
    }
}

impl App {
    fn identity_key(&self) -> Option<String> {
        if !self.mobile_pairing.all || self.mobile_pairing.background || self.reading_copy() || disabled() { return None; }
        let TabKind::Agent { session: Some(sid) } = &self.active_tab().kind else { return None };
        if self.is_neo_session(sid) {
            let owner = self.mobile_pairing.leader.as_ref()?;
            if owner.workspace != self.workspace_id || owner.session != *sid { return None; }
            let origin = if owner.draft_origin.is_empty() { &owner.identity } else { &owner.draft_origin };
            return Some(format!("neo:{origin}:{sid}"));
        }
        let source = self.device_sources().find(|s| s.id == self.workspace_id && s.personal_ready())?;
        let directory = source.offices().find(|t| t.session_id == *sid)?.directory.as_deref()?;
        let (_, id) = source.office_identity(sid, directory)?;
        Some(format!("appointment:{id}"))
    }

    fn save_identity(&mut self, key: &str, id: u64, sid: &str) {
        let (edit, pastes, files) = if let Some(t) = self.tabs.iter().find(|t| t.id == id && matches!(&t.kind, TabKind::Agent { session: Some(s) } if s == sid)) {
            (&t.draft, &t.pastes, self.attach.pending.get(&id).map_or(&[][..], Vec::as_slice))
        } else if let Some(d) = self.chat_navigation.drafts.get(&Some(sid.to_owned())) {
            (&d.edit, &d.pastes, d.attachments.as_slice())
        } else { return };
        let journal = &mut self.mobile_pairing.journal;
        let old = journal.last.get(key);
        if edit.text.is_empty() && files.is_empty() && (old.is_none() || !journal.current.as_ref().is_some_and(|(w,t,k)|
            *w == self.workspace_id && *t == id && k == key)) { return; }
        if old.is_some_and(|d| d.text == edit.text && d.pastes == *pastes && d.attachments.len() == files.len()
            && d.attachments.iter().zip(files).all(|(saved, a)| saved.0 == a.token && saved.1 == a.name)) { return; }
        let draft = Draft { text: edit.text.clone(), pastes: pastes.clone(),
            pills: edit.pills().map(|(r, id)| (r.start, r.end, id.into())).collect(),
            attachments: files.iter().map(|a| (a.token.clone(), a.name.clone(), a.mime.clone(), STANDARD.encode(&a.bytes))).collect() };
        match draft.write(key, old) {
            Ok(()) => { journal.last.insert(key.into(), draft); }
            Err(err) => eprintln!("Could not checkpoint unsent personal draft: {err}"),
        }
    }

    pub(crate) fn checkpoint_identity_draft(&mut self) {
        if let Some(key) = self.identity_key() && let Some(sid) = self.active_session() {
            self.save_identity(&key, self.active_tab().id, &sid);
        }
    }

    pub(super) fn save_personal_before_handoff(&mut self) {
        if disabled() { return; }
        let Some(owner) = &self.mobile_pairing.leader else { return };
        let (wid, sid) = (owner.workspace.clone(), owner.session.clone());
        let origin = if owner.draft_origin.is_empty() { &owner.identity } else { &owner.draft_origin };
        let key = format!("neo:{origin}:{sid}");
        self.with_workspace(&wid, |a| {
            let id = a.tabs.iter().find(|t| matches!(&t.kind, TabKind::Agent { session: Some(s) } if s == &sid)).map_or(0, |t| t.id);
            a.save_identity(&key, id, &sid);
        });
    }

    pub(super) fn restore_identity_draft(&mut self) -> bool {
        let Some(key) = self.identity_key() else { return false };
        let tab = &mut self.tabs[self.active];
        if !tab.draft.text.is_empty() || self.attach.pending.get(&tab.id).is_some_and(|v| !v.is_empty()) { return false; }
        let Some(draft) = std::fs::File::open(path(&key)).ok().and_then(|f| serde_json::from_reader::<_, Draft>(f).ok()) else { return false };
        let Some(files) = draft.attachments.iter().map(|(token, name, mime, data)| Some(Attached {
            token: token.clone(), name: name.clone(), mime: mime.clone(), bytes: STANDARD.decode(data).ok()?.into(),
        })).collect::<Option<Vec<_>>>() else { return false };
        tab.draft.replace_text(&draft.text);
        tab.draft.set_marks(draft.pills.iter().filter(|(a,b,_)| a <= b && draft.text.is_char_boundary(*a) && draft.text.is_char_boundary(*b))
            .map(|(a,b,id)| rune::MarkRange { start: *a, end: *b, mark: rune::Mark::Pill(id.clone()) }).collect());
        tab.pastes.clone_from(&draft.pastes);
        if !files.is_empty() { self.attach.pending.insert(tab.id, files); }
        self.mobile_pairing.journal.current = Some((self.workspace_id.clone(), tab.id, key.clone()));
        self.mobile_pairing.journal.last.insert(key, draft);
        true
    }

    pub(crate) fn journal_identity_draft(&mut self, tx: &mut rune::Tx) -> bool {
        let now = Instant::now();
        let same = self.mobile_pairing.journal.current.as_ref().is_some_and(|(w,t,_)| *w == self.workspace_id && *t == self.active_tab().id);
        if same && let Some(at) = self.mobile_pairing.journal.next && at > now { tx.wake_after(at-now); return false; }
        let Some(key) = self.identity_key() else { self.mobile_pairing.journal.current = None; return false };
        let changed = (!same || self.mobile_pairing.journal.current.as_ref().is_some_and(|(_,_,k)| *k != key)) && self.restore_identity_draft();
        self.mobile_pairing.journal.current = Some((self.workspace_id.clone(), self.active_tab().id, key));
        self.checkpoint_identity_draft();
        let delay = Duration::from_millis(350);
        self.mobile_pairing.journal.next = Some(now + delay);
        tx.wake_after(delay);
        changed
    }
}