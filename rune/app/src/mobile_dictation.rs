//! Text from Apple's Speech framework belongs to the draft that started recording.
use crate::app::App;
use crate::ui::{dictation::Scope, theme::is_dark};
#[cfg(target_os = "ios")]
use std::{ffi::{CStr, c_char, c_void}, sync::{Arc, Mutex}, time::{Duration, Instant}};

#[cfg(target_os = "ios")]
type ResultSlot = Arc<Mutex<Option<Result<Option<String>, String>>>>;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Action { Cancel, Stop, Send }

pub(crate) struct Dictation {
    tab: u64,
    workspace: String,
    session: Option<String>,
    #[cfg(target_os = "ios")]
    reply: ResultSlot,
    finishing: Option<Action>,
    scope: Scope,
    #[cfg(target_os = "ios")]
    started: Option<Instant>,
    #[cfg(target_os = "ios")]
    next_frame: Instant,
}

impl Dictation {
    fn new(app: &App) -> Box<Self> {
        Box::new(Self {
            tab: app.active_tab().id, workspace: app.workspace_id.clone(),
            session: app.active_session(), finishing: None, scope: Scope::new(is_dark(app.pal.bg)),
            #[cfg(target_os = "ios")]
            reply: Default::default(),
            #[cfg(target_os = "ios")]
            started: None,
            #[cfg(target_os = "ios")]
            next_frame: Instant::now(),
        })
    }

    fn owns(&self, app: &App) -> bool {
        self.workspace == app.workspace_id && self.tab == app.active_tab().id
            && matches!(&app.active_tab().kind, crate::tabs::TabKind::Agent { session } if *session == self.session)
    }

    pub fn bar(&self, app: &App) -> Option<rune::El> {
        self.owns(app).then(|| self.scope.view(app, self.finishing))
    }
}

pub fn preview(app: &mut App, theme: &str) {
    app.chat_chrome = Default::default();
    app.chat_chrome.chat_width_percent = None;
    app.pal = crate::ui::theme::palette(theme);
    app.tabs[app.active].draft.focused = false;
    let mut work = Dictation::new(app);
    work.scope.update(7.3, 0.8, is_dark(app.pal.bg));
    app.mobile_dictation = Some(work);
}

#[cfg(target_os = "ios")]
unsafe extern "C" {
    fn neoism_mobile_dictate(context: *mut c_void, reply: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char));
    fn neoism_mobile_dictate_finish();
    fn neoism_mobile_dictate_cancel();
    fn neoism_mobile_dictate_level() -> f32;
}

#[cfg(target_os = "ios")]
pub(crate) fn start(app: &mut App, tab: u64, tx: &mut rune::Tx) {
    if app.mobile_dictation.is_some() || tab != app.active_tab().id { return; }
    app.close_prompt_picker();
    app.mobile_composer_menu = false;
    // Replace the focused field in the same commit that resigns the keyboard.
    tx.blur();
    tx.instant();
    app.tabs[app.active].draft.focused = false;
    let work = Dictation::new(app);
    let context = Box::new((work.reply.clone(), app.waker.clone()));
    app.mobile_dictation = Some(work);
    unsafe { neoism_mobile_dictate(Box::into_raw(context).cast(), completed) };
}

pub(crate) fn finish(app: &mut App, action: Action) {
    let Some(work) = app.mobile_dictation.as_mut() else { return };
    if action == Action::Cancel {
        app.mobile_dictation = None;
        #[cfg(target_os = "ios")]
        unsafe { neoism_mobile_dictate_cancel() };
        return;
    }
    if work.finishing.is_some() { return; }
    #[cfg(target_os = "ios")]
    if action == Action::Send && work.started.is_none_or(|start| start.elapsed() < Duration::from_millis(300)) { return; }
    work.finishing = Some(action);
    #[cfg(target_os = "ios")]
    unsafe { neoism_mobile_dictate_finish() };
}

#[cfg(target_os = "ios")]
unsafe extern "C" fn completed(context: *mut c_void, text: *const c_char, error: *const c_char) {
    let (slot, wake) = *unsafe { Box::from_raw(context.cast::<(ResultSlot, Option<rune::Waker>)>()) };
    let copy = |s| unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned();
    if let Ok(mut slot) = slot.lock() {
        *slot = Some(if error.is_null() { Ok((!text.is_null()).then(|| copy(text))) } else { Err(copy(error)) });
    }
    if let Some(wake) = wake { wake(); }
}

#[cfg(target_os = "ios")]
pub(crate) fn poll(app: &mut App, tx: &mut rune::Tx) -> bool {
    let Some(work) = &app.mobile_dictation else { return false };
    if !work.owns(app) {
        finish(app, Action::Cancel);
        return true;
    }
    let result = work.reply.lock().unwrap().take();
    if let Some(result) = result {
        deliver(app, result);
        return true;
    }
    let work = app.mobile_dictation.as_mut().unwrap();
    if work.finishing.is_some() { return false; }
    let now = Instant::now();
    if now >= work.next_frame {
        let level = unsafe { neoism_mobile_dictate_level() };
        if level >= 0.0 {
            let seconds = now.duration_since(*work.started.get_or_insert(now)).as_secs_f32();
            work.scope.update(seconds, level, is_dark(app.pal.bg));
        }
        work.next_frame = now + Duration::from_millis(33);
    }
    tx.wake_after(work.next_frame.saturating_duration_since(now));
    false
}

#[cfg(any(test, target_os = "ios"))]
fn deliver(app: &mut App, result: Result<Option<String>, String>) {
    let Some(work) = app.mobile_dictation.take() else { return };
    if !work.owns(app) { return; }
    match result {
        Ok(Some(text)) if !text.trim().is_empty() => {
            let draft = &mut app.tabs[app.active].draft;
            let insert_space = draft.anchor == draft.focus && draft.text.get(..draft.focus)
                .and_then(|s| s.chars().next_back()).is_some_and(|c| !c.is_whitespace());
            let text = text.trim();
            if insert_space { draft.paste(&format!(" {text}")); } else { draft.paste(text); }
            // A question may have arrived during transcription. Never answer it implicitly.
            if work.finishing == Some(Action::Send) && !app.has_prompt() { app.submit(); }
        }
        Err(error) => app.modal = Some(crate::ui::modal::Modal::notice("Dictation", &error)),
        _ => {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recording() -> App {
        let mut app = App::new_surface(String::new(), true);
        app.load_fixture("voice", "Dictation", "[]");
        app.tabs[app.active].draft.paste("Keep this");
        app.mobile_dictation = Some(Dictation::new(&app));
        app
    }

    #[test]
    fn stop_appends_to_the_draft_without_submitting() {
        let mut app = recording();
        finish(&mut app, Action::Stop);
        deliver(&mut app, Ok(Some("  in the draft  ".into())));
        assert_eq!(app.active_tab().draft.text, "Keep this in the draft");
        assert!(app.mobile_dictation.is_none());
    }

    #[test]
    fn cancelled_or_retargeted_recordings_never_deliver_late_words() {
        let mut app = recording();
        finish(&mut app, Action::Cancel);
        deliver(&mut app, Ok(Some("discard".into())));
        assert_eq!(app.active_tab().draft.text, "Keep this");
        app.mobile_dictation = Some(Dictation::new(&app));
        finish(&mut app, Action::Send);
        app.tabs[app.active].kind = crate::tabs::TabKind::Agent { session: Some("other".into()) };
        deliver(&mut app, Ok(Some("discard".into())));
        assert_eq!(app.active_tab().draft.text, "Keep this");
    }
}