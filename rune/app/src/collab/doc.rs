//! One open file's shared document (`shared/src/editor/code/doc_sync.rs` and GPUiX's
//! `editor_collaboration.rs`): a Yrs replica of the daemon's authoritative text beside the
//! editor's [`Document`]. Local edits are found by diffing the document against the text both
//! last agreed on and sent as Yrs updates; remote updates (collaborators, agents, disk changes
//! the daemon merges in) are spliced into the document with the caret carried through them.
//! Undo and redo are the replica's, so they only ever revert this user's own edits.

use crate::crdt::{CrdtTextBuffer, CrdtTextEdit, CrdtTextUpdate};
use crate::editor::{Document, LineEnding, Mode};
use crate::editor::vim::{Pos, floor_char_boundary};
use neoism_protocol::crdt::{CrdtClientMessage as Out, CrdtServerMessage as In, CrdtSyncEnvelope};

/// A single replaced span turning one text into another (`MarkdownTextDelta`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delta {
    /// Byte offset of the span in the old text, and the bytes it removes.
    pub start: usize,
    pub removed: usize,
    /// The same span in UTF-16 units, as Yrs counts.
    pub utf16_start: u32,
    pub utf16_removed: u32,
    pub inserted: String,
}

/// The smallest single span that turns `old` into `new` (`diff_doc_texts`): the longest common
/// prefix and suffix are trimmed, on character boundaries of both.
pub fn diff(old: &str, new: &str) -> Option<Delta> {
    if old == new { return None; }
    let (a, b) = (old.as_bytes(), new.as_bytes());
    let mut prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    while !old.is_char_boundary(prefix) || !new.is_char_boundary(prefix) { prefix -= 1; }
    let limit = a.len().min(b.len()) - prefix;
    let mut suffix = a.iter().rev().zip(b.iter().rev()).take(limit).take_while(|(x, y)| x == y).count();
    while !old.is_char_boundary(a.len() - suffix) || !new.is_char_boundary(b.len() - suffix) { suffix -= 1; }
    let removed = &old[prefix..a.len() - suffix];
    Some(Delta {
        start: prefix,
        removed: removed.len(),
        utf16_start: old[..prefix].encode_utf16().count() as u32,
        utf16_removed: removed.encode_utf16().count() as u32,
        inserted: new[prefix..b.len() - suffix].to_owned(),
    })
}

/// A caret's byte offset carried through a remote edit (`transform_doc_byte`): before the span
/// it stays, after it it shifts by the change in length, inside it it clamps into the new text.
fn carry(offset: usize, delta: &Delta) -> usize {
    let end = delta.start + delta.removed;
    if offset <= delta.start { offset }
    else if offset >= end { offset - delta.removed + delta.inserted.len() }
    else { delta.start + (offset - delta.start).min(delta.inserted.len()) }
}

fn separator(doc: &Document) -> &'static str {
    match doc.line_ending { LineEnding::Lf => "\n", LineEnding::Crlf => "\r\n" }
}

/// A position as a byte offset into `Document::text_for_disk`.
fn offset_of(doc: &Document, pos: Pos) -> usize {
    let sep = separator(doc).len();
    let line = pos.line.min(doc.lines.len().saturating_sub(1));
    doc.lines[..line].iter().map(|l| l.len() + sep).sum::<usize>() + pos.col.min(doc.lines[line].len())
}

fn pos_at(doc: &Document, mut offset: usize) -> Pos {
    let sep = separator(doc).len();
    for (line, text) in doc.lines.iter().enumerate() {
        if offset <= text.len() { return Pos { line, col: floor_char_boundary(text, offset) }; }
        offset = offset.saturating_sub(text.len() + sep);
    }
    let line = doc.lines.len().saturating_sub(1);
    Pos { line, col: doc.lines[line].len() }
}

/// Where the caret goes when the document takes a new text.
enum Caret<'a> {
    /// Carried through the edit, as a collaborator's change does.
    Carry(&'a Delta),
    /// To a byte offset of the new text, as undo and redo do.
    At(usize),
}

/// Put `text` (a whole file: its own line endings and final newline) in the document without
/// touching its history or scrolling to the caret. The document keeps its way of holding the
/// final newline, so a caret on a last empty line stays on a line that exists.
fn set_text(doc: &mut Document, text: &str, caret: Caret) {
    let (cursor, anchor) = match caret {
        Caret::Carry(delta) => (carry(offset_of(doc, doc.cursor()), delta), doc.visual_anchor.map(|a| carry(offset_of(doc, a), delta))),
        Caret::At(offset) => (offset, None),
    };
    doc.line_ending = if text.contains("\r\n") { LineEnding::Crlf } else { LineEnding::Lf };
    let cleaned = text.replace('\r', "");
    let mut lines: Vec<String> = cleaned.split('\n').map(str::to_owned).collect();
    if doc.trailing_newline || doc.lines == [String::new()] {
        doc.trailing_newline = cleaned.ends_with('\n');
        if doc.trailing_newline { lines.pop(); }
    }
    if lines.is_empty() { lines.push(String::new()); }
    doc.lines = lines;
    let cursor = pos_at(doc, cursor);
    doc.cursor_line = cursor.line;
    doc.cursor_col = cursor.col;
    doc.visual_anchor = anchor.map(|a| pos_at(doc, a));
    if doc.visual_anchor.is_none() && doc.mode == Mode::Visual { doc.mode = Mode::Normal; }
    doc.clamp_cursor();
    doc.goal_visual_col = None;
    doc.revision = doc.revision.wrapping_add(1);
}

/// Keystrokes made while the first snapshot was in flight, replayed on the text it brought
/// (`rebase_pending`): the local and remote changes to `base`, each one span, merged.
fn rebase(base: &str, local: &str, remote: &str) -> String {
    if local == remote { return remote.to_owned(); }
    let Some(ours) = diff(base, local) else { return remote.to_owned() };
    let Some(theirs) = diff(base, remote) else { return local.to_owned() };
    let (ls, le) = (ours.start, ours.start + ours.removed);
    let (rs, re) = (theirs.start, theirs.start + theirs.removed);
    let mut bounds = vec![0, ls, le, rs, re, base.len()];
    bounds.sort_unstable();
    bounds.dedup();
    let mut merged = String::new();
    for (i, &at) in bounds.iter().enumerate() {
        // Text inserted on either side survives the other side deleting around it.
        if at == rs { merged.push_str(&theirs.inserted); }
        if at == ls { merged.push_str(&ours.inserted); }
        if let Some(&next) = bounds.get(i + 1) {
            if !(at >= ls && at < le || at >= rs && at < re) { merged.push_str(&base[at..next]); }
        }
    }
    merged
}

/// What a daemon message did to a bound document.
#[derive(Default)]
pub struct Outcome {
    /// Messages to send (already wrapped for this binding's lease).
    pub send: Vec<Out>,
    /// The document's text changed.
    pub changed: bool,
    /// Post-edit logical rows, only for an actual inbound change after hydration.
    pub external_rows: Option<(usize, usize)>,
    /// The daemon saved the file and nothing of ours is still in flight.
    pub saved: bool,
    /// The daemon no longer knows this document or lease: acquire it again.
    pub reacquire: bool,
    pub error: Option<String>,
}

pub struct Binding {
    pub buffer_id: String,
    pub owner_id: String,
    replica: CrdtTextBuffer,
    seeded: bool,
    /// The text the replica and the document last agreed on.
    shadow: String,
    /// The document revision `shadow` was read at.
    synced: u64,
    /// Our updates the daemon has not echoed yet; replayed when the connection returns.
    pending: Vec<CrdtTextUpdate>,
    /// The saved text, revision and dirtiness when the document was bound: anything else by
    /// the time the first snapshot lands was typed while waiting, and is kept.
    initial_text: String,
    initial_revision: u64,
}

impl Binding {
    pub fn new(client_id: u64, buffer_id: String, doc: &Document) -> Binding {
        let mut replica = CrdtTextBuffer::new(client_id);
        replica.enable_undo();
        Binding {
            buffer_id, owner_id: uuid::Uuid::new_v4().to_string(), replica, seeded: false, shadow: String::new(), synced: doc.revision,
            pending: Vec::new(), initial_text: doc.saved_text_for_disk(), initial_revision: doc.revision,
        }
    }

    pub fn is_seeded(&self) -> bool { self.seeded }
    pub fn in_flight(&self) -> bool { !self.pending.is_empty() }

    fn owned(&self, message: Out) -> Out { Out::Owned { owner_id: self.owner_id.clone(), message: Box::new(message) } }

    fn sync(&self, update: &CrdtTextUpdate) -> Out {
        self.owned(Out::ApplySync { envelope: CrdtSyncEnvelope {
            buffer_id: self.buffer_id.clone(), origin_client_id: update.origin_client_id,
            update_v1: update.update_v1.clone(), state_vector_v1: update.state_vector_v1.clone(),
        } })
    }

    fn push(&mut self, update: CrdtTextUpdate, out: &mut Vec<Out>) {
        out.push(self.sync(&update));
        self.pending.push(update);
    }

    /// Take the lease (again): the daemon answers with a snapshot of its text. Disk wins there;
    /// `initial_text` only seeds a file the daemon cannot read.
    pub fn acquire(&self, doc: &Document) -> Out {
        Out::AcquireBuffer {
            buffer_id: self.buffer_id.clone(), owner_id: self.owner_id.clone(),
            initial_text: if self.seeded { self.replica.text() } else { doc.text_for_disk() },
        }
    }

    /// After a reconnect or a daemon that forgot the document: the lease, everything not yet
    /// acknowledged, the whole replica, and a request for what we missed.
    pub fn reconnect(&mut self, doc: &mut Document) -> Vec<Out> {
        let mut out = self.flush(doc);
        out.clear();
        out.push(self.acquire(doc));
        if self.seeded {
            for update in &self.pending { out.push(self.sync(update)); }
            let full = CrdtTextUpdate { origin_client_id: self.replica.client_id(), update_v1: self.replica.encode_full_update_v1(), state_vector_v1: self.replica.state_vector_v1() };
            self.push(full, &mut out);
            out.push(self.owned(Out::RequestSnapshot { buffer_id: self.buffer_id.clone(), state_vector_v1: self.replica.state_vector_v1() }));
        }
        out
    }

    /// Give the lease back, after everything local has been sent.
    pub fn close(&mut self, doc: &mut Document) -> Vec<Out> {
        let mut out = self.flush(doc);
        out.push(Out::CloseBuffer { buffer_id: self.buffer_id.clone(), owner_id: self.owner_id.clone() });
        out
    }

    pub fn save(&self) -> Out { self.owned(Out::SaveBuffer { buffer_id: self.buffer_id.clone() }) }

    /// The document's edits since the last call, and any undo or redo it asked for.
    pub fn flush(&mut self, doc: &mut Document) -> Vec<Out> {
        let mut out = Vec::new();
        if !self.seeded { return out; }
        // Each undo step the editor ended closes here, with the edits made up to it.
        for (revision, text) in doc.take_history_breaks() {
            if let Some(text) = text { self.flush_text(text, revision, &mut out); }
            self.replica.break_undo_capture();
        }
        self.flush_local(doc, &mut out);
        for redo in doc.take_history_requests() {
            let update = if redo { self.replica.redo() } else { self.replica.undo() };
            let Ok(Some(update)) = update else { continue };
            self.push(update, &mut out);
            let text = self.replica.text();
            // The caret lands at the end of what the step restored.
            if let Some(delta) = diff(&self.shadow, &text) {
                set_text(doc, &text, Caret::At(delta.start + delta.inserted.len()));
                doc.follow_cursor = true;
            }
            self.shadow = text;
            self.synced = doc.revision;
            self.replica.break_undo_capture();
        }
        out
    }

    fn flush_local(&mut self, doc: &Document, out: &mut Vec<Out>) {
        if doc.revision != self.synced { self.flush_text(doc.text_for_disk(), doc.revision, out); }
    }

    /// Bring the replica to `text`, the document at `revision`.
    fn flush_text(&mut self, text: String, revision: u64, out: &mut Vec<Out>) {
        self.synced = revision;
        let Some(mut delta) = diff(&self.shadow, &text) else { return };
        let edit = |d: &Delta| CrdtTextEdit::Replace { index: d.utf16_start, len: d.utf16_removed, content: d.inserted.clone() };
        let mut update = self.replica.apply_local_edit(edit(&delta));
        if update.is_err() {
            // The shadow drifted from the replica: diff against what the replica really holds.
            let Some(actual) = diff(&self.replica.text(), &text) else { self.shadow = text; return };
            delta = actual;
            update = self.replica.apply_local_edit(edit(&delta));
        }
        if let Ok(update) = update { self.push(update, out); }
        self.shadow = text;
    }

    fn apply_remote(&mut self, origin: u64, update_v1: &[u8], doc: &mut Document, outcome: &mut Outcome) {
        if origin == self.replica.client_id() {
            self.pending.retain(|pending| pending.update_v1 != update_v1);
            return;
        }
        if !self.seeded {
            if let Err(error) = self.replica.apply_update_v1(update_v1) { outcome.error = Some(error.to_string()); }
            return;
        }
        // Local edits go first, so the replica holds exactly what the document shows.
        self.flush_local(doc, &mut outcome.send);
        if let Err(error) = self.replica.apply_update_v1(update_v1) {
            outcome.error = Some(error.to_string());
            outcome.send.push(self.owned(Out::RequestSnapshot { buffer_id: self.buffer_id.clone(), state_vector_v1: self.replica.state_vector_v1() }));
            return;
        }
        let text = self.replica.text();
        if let Some(delta) = diff(&self.shadow, &text) {
            set_text(doc, &text, Caret::Carry(&delta));
            let first = pos_at(doc, delta.start).line;
            // Exclusive inserted end: a newline must not light the untouched next row.
            // Pure deletions still mark their surviving landing row (including EOF).
            let start_row = text[..delta.start].bytes().filter(|&b| b == b'\n').count();
            let end_row = start_row + delta.inserted.bytes().filter(|&b| b == b'\n').count();
            let last = end_row.saturating_sub(usize::from(delta.inserted.ends_with('\n')))
                .min(doc.lines.len().saturating_sub(1));
            outcome.external_rows = Some((first, last.max(first)));
            outcome.changed = true;
        }
        self.shadow = text;
        self.synced = doc.revision;
    }

    /// The first snapshot: the daemon's text becomes the document, and whatever was typed (or recovered) while waiting is replayed over it as an edit.
    fn seed(&mut self, update_v1: &[u8], doc: &mut Document, outcome: &mut Outcome) {
        if let Err(error) = self.replica.apply_update_v1(update_v1) { outcome.error = Some(error.to_string()); return; }
        let local = doc.text_for_disk();
        let remote = self.replica.text();
        let typed = doc.is_dirty() || doc.revision != self.initial_revision || local != self.initial_text;
        // The saved baseline stays the file as it was read: a shared document others have
        // changed and not saved shows as unsaved here too.
        if let Some(delta) = diff(&local, &remote) { set_text(doc, &remote, Caret::Carry(&delta)); outcome.changed = true; }
        self.shadow = remote.clone();
        self.synced = doc.revision;
        self.seeded = true;
        doc.set_shared_history(true);
        if typed {
            let desired = rebase(&self.initial_text, &local, &remote);
            if let Some(delta) = diff(&remote, &desired) {
                set_text(doc, &desired, Caret::Carry(&delta));
                outcome.changed = true;
                self.flush_local(doc, &mut outcome.send);
            }
        }
    }

    /// A daemon message for this document.
    pub fn event(&mut self, message: &In, doc: &mut Document) -> Outcome {
        let mut outcome = Outcome::default();
        match message {
            In::Snapshot { update_v1, .. } | In::SnapshotFallback { update_v1, .. } => {
                if self.seeded { self.apply_remote(0, update_v1, doc, &mut outcome); } else { self.seed(update_v1, doc, &mut outcome); }
            }
            // Before the snapshot, broadcasts still in flight belong to the document's last life.
            In::Sync { .. } | In::Update { .. } | In::Saved { .. } if !self.seeded => {}
            In::Sync { envelope } => self.apply_remote(envelope.origin_client_id, &envelope.update_v1, doc, &mut outcome),
            In::Update { update } => self.apply_remote(update.origin_client_id, &update.update_v1, doc, &mut outcome),
            In::Saved { .. } => {
                self.flush_local(doc, &mut outcome.send);
                outcome.saved = self.pending.is_empty();
            }
            In::Error { message, .. } if message.contains("unknown CRDT buffer") || message.contains("unknown CRDT document owner") => outcome.reacquire = true,
            In::Error { message, .. } => outcome.error = Some(message.clone()),
            _ => {}
        }
        outcome
    }
}

/// The buffer id a message is about, if it is about a document.
pub fn buffer_of(message: &In) -> Option<&str> {
    match message {
        In::Snapshot { buffer_id, .. } | In::SnapshotFallback { buffer_id, .. } | In::Saved { buffer_id, .. } => Some(buffer_id),
        In::Sync { envelope } => Some(&envelope.buffer_id),
        In::Update { update } => Some(&update.buffer_id),
        In::Error { buffer_id, .. } => buffer_id.as_deref(),
        _ => None,
    }
}
