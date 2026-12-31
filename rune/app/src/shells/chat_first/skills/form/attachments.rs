use super::*;
use std::{io::Read, path::PathBuf, sync::mpsc};

const MAX_FILE: usize = 256 * 1024;
const MAX_TOTAL: usize = 1024 * 1024;
const START: &str = "\n<!-- neoism:attachments -->\n## Attachments\n";
const END: &str = "<!-- /neoism:attachments -->\n";

pub(super) struct File {
    pub(super) path: String,
    size: usize,
    pub(super) bytes: Option<Vec<u8>>,
}

#[derive(Default)]
pub(super) struct Attachments {
    pub(super) items: Vec<File>,
    reader: Option<mpsc::Receiver<Result<Vec<File>, String>>>,
    dialog: Option<std::sync::Arc<()>>,
}

fn read_files(paths: Vec<PathBuf>) -> Result<Vec<File>, String> {
    let mut items = Vec::new();
    let mut total = 0;
    for path in paths {
        let name = path.file_name().and_then(|n| n.to_str()).ok_or("Invalid filename.")?;
        if name.starts_with('.') || name.chars().any(char::is_control) || !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
            return Err("Select regular files, not folders, hidden files or links.".into());
        }
        let file = std::fs::File::open(&path).map_err(|e| format!("{name}: {e}"))?;
        let mut bytes = vec![];
        file.take((MAX_FILE + 1) as u64).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        total += bytes.len();
        if bytes.len() > MAX_FILE || total > MAX_TOTAL { return Err("Use files up to 256 KiB each and 1 MiB total.".into()); }
        let folder = match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
            "md" | "txt" | "pdf" | "rst" | "html" => "references",
            "sh" | "py" | "rb" | "js" | "ts" | "ps1" | "bash" => "scripts",
            _ => "assets",
        };
        let safe: String = name.chars().map(|c| if c.is_alphanumeric() || "-_.".contains(c) { c } else { '_' }).collect();
        items.push(File { path: format!("{folder}/{safe}"), size: bytes.len(), bytes: Some(bytes) });
    }
    Ok(items)
}

impl Attachments {
    pub(super) fn reading(&self) -> bool { self.reader.is_some() }

    pub(super) fn append_links(&self, output: &mut Vec<u8>) -> Result<(), String> {
        if self.items.is_empty() { return Ok(()); }
        output.extend(START.as_bytes());
        let mut size = 0usize;
        for file in &self.items {
            size = size.saturating_add(file.size);
            output.extend(format!("- [{0}]({0}) ({1} bytes)\n",file.path,file.size).as_bytes());
        }
        output.extend(END.as_bytes());
        if size.saturating_add(output.len()) > MAX_TOTAL { return Err("Skill and attachments must fit within 1 MiB.".into()); }
        Ok(())
    }

    // Only interpret our own generated links, never arbitrary paths in Markdown.
    pub(super) fn parse<'a>(&mut self, body: &'a str) -> &'a str {
        let Some((instructions,links)) = body.strip_suffix(END).and_then(|b| b.rsplit_once(START)) else { return body };
        let mut items = Vec::new();
        for line in links.lines() {
            let Some((path,rest)) = line.strip_prefix("- [").and_then(|s| s.split_once("](")) else { return body };
            let Some(size) = rest.strip_prefix(path).and_then(|v| v.strip_prefix(") (")).and_then(|v| v.strip_suffix(" bytes)")).and_then(|v| v.parse().ok()) else { return body };
            items.push(File { path:path.to_owned(), size, bytes:None });
        }
        self.items = items;
        instructions
    }

    pub(super) fn view(&self, app: &App) -> El {
        let (s,p) = (app.ty.scale(), app.pal);
        let mut body = col().w_full().gap(5.0*s)
            .child(text("Attachments").font(app.ty.sans(12.0,550.0)).color(rgb(p.dim)))
            .child(row().key("skill-attach").label("Attach file").w_full().h(36.0*s).center().gap(8.0*s).radius(7.0*s)
                .border(1.0,rgb(p.border)).hover(rgb(p.hover)).cursor(Cursor::Pointer)
                .child(feather::view(app,Icon::Paperclip,15.0,p.dim))
                .child(text(if self.reading() { "Reading…" } else { "Choose a file or drop files here" }).font(app.ty.chat_sized(13.0)).color(rgb(p.dim)))
                .on_press_tx(App::choose_skill_file));
        for (i,file) in self.items.iter().enumerate() {
            body = body.child(row().w_full().center_y().gap(8.0*s).px(6.0*s)
                .child(text(file.path.clone()).font(app.ty.chat_sized(13.0)).color(rgb(p.fg)).grow(1.0).shrink().truncate())
                .child(text(format!("{} B",file.size)).font(app.ty.chat_sized(12.0)).color(rgb(p.dim)))
                .child(el().key(format!("unlink-skill-file:{i}")).label("Unlink attachment").w(24.0*s).h(24.0*s).center().radius(5.0*s).hover(rgb(p.hover)).cursor(Cursor::Pointer)
                    .child(feather::view(app,Icon::Close,13.0,p.dim)).on_press(move |a: &mut App| {
                        if let Some(f) = a.attachment_form() && i < f.files.items.len() { f.files.items.remove(i); f.error = None; }
                    })));
        }
        body.on_drop_files(|a: &mut App, paths: &[PathBuf], _: &mut rune::Tx| a.stage_skill_files(paths))
    }
}

impl Form {
    pub(super) fn saving(&self) -> bool { (self.local_io.is_some() && self.original.is_some()) || matches!(self.pending,Some((_,Step::Create | Step::Reserve(_) | Step::Copy(_) | Step::Write | Step::Delete))) }

    pub(super) fn attachment_path(&self, i: usize) -> String {
        format!("{}/{}",self.path.trim_end_matches("/SKILL.md"),self.files.items[i].path)
    }

    pub(super) fn copy_next(&mut self, daemon: Option<&Daemon>) {
        let step = self.files.items.iter().position(|f| f.bytes.is_some()).map_or(Step::Write,Step::Reserve);
        self.send(daemon,step);
    }
}

impl App {
    fn attachment_form(&mut self) -> Option<&mut Form> {
        self.composer.picker.as_mut()?.skill_form.as_mut().filter(|f| f.pending.is_none() && f.local_io.is_none() && f.root == self.cwd)
    }

    fn choose_skill_file(&mut self, tx: &mut rune::Tx) {
        let Some(form) = self.attachment_form() else { return };
        let token = std::sync::Arc::new(());
        form.files.dialog = Some(token.clone());
        tx.open_file(rune::FileDialogOptions {title:"Attach to skill".into(),..Default::default()}, move |a: &mut App,result,_| {
            let Some(form) = a.attachment_form() else { return };
            if !form.files.dialog.take().is_some_and(|t| std::sync::Arc::ptr_eq(&t,&token)) { return; }
            match result {
                Ok(Some(path)) => a.stage_skill_files(&[path]),
                Err(_) => form.error = Some("Could not open the file picker.".into()),
                Ok(None) => {}
            }
        });
    }

    fn stage_skill_files(&mut self, paths: &[PathBuf]) {
        let wake = self.waker.clone();
        let Some(form) = self.attachment_form() else { return };
        if form.files.reading() { return; }
        if form.files.items.len() + paths.len() > 32 { form.error = Some("Up to 32 attachments per skill.".into()); return; }
        let paths = paths.to_vec();
        let (send,rx) = mpsc::channel();
        form.files.reader = Some(rx);
        std::thread::spawn(move || {
            if send.send(read_files(paths)).is_ok() && let Some(wake) = wake { wake(); }
        });
    }

    pub(crate) fn poll_skill_attachments(&mut self) -> bool {
        let Some(form) = self.attachment_form() else { return false };
        let Some(reader) = &form.files.reader else { return false };
        let result = match reader.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(_) => Err("Failed to read attachment.".into()),
        };
        form.files.reader = None;
        form.error = result.and_then(|files| {
            let mut names = std::collections::HashSet::new();
            for file in form.files.items.iter().chain(&files) {
                if !names.insert(file.path.to_lowercase()) { return Err(format!("{} is already attached.",file.path)); }
            }
            form.files.items.extend(files);
            Ok(())
        }).err();
        true
    }
}

#[test]
fn skill_attachment_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Review tips.md");
    std::fs::write(&path,b"hello").unwrap();
    let mut files = Attachments::default();
    files.items = read_files(vec![path.clone()]).unwrap();
    let mut output = b"Review changes.\n".to_vec();
    files.append_links(&mut output).unwrap();
    let body = String::from_utf8(output).unwrap();
    let mut loaded = Attachments::default();
    assert_eq!(loaded.parse(&body),"Review changes.\n");
    assert_eq!(loaded.items[0].path,"references/Review_tips.md");
    assert_eq!(loaded.items[0].size,5);
    assert!(loaded.items[0].bytes.is_none());
    assert_eq!(std::fs::read(path).unwrap(),b"hello");
}