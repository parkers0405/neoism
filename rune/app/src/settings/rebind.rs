//! Shortcut capture and dispatch share one catalogue, so saved bindings take effect immediately.
use super::keybinds::{KEYBINDS, KeybindDef};
use crate::{app::App, palette::commands::Action, tabs::TabKind};
use rune::{Key, KeyEvent, Tx};
use serde_json::{Value, json};

fn action(name: &str) -> Option<Action> {
    Some(match name {
        "createtab" => Action::NewWorkspace,
        "closesplitortab" => Action::CloseTab,
        "selectnexttab" | "selectnextbuffertab" => Action::NextTab,
        "selectprevtab" | "selectprevbuffertab" => Action::PreviousTab,
        "splitright" => Action::SplitRight,
        "splitdown" => Action::SplitDown,
        "selectnextsplit" => Action::NextSplit,
        "selectprevsplit" => Action::PreviousSplit,
        "increasefontsize" => Action::IncreaseFontSize,
        "decreasefontsize" => Action::DecreaseFontSize,
        "resetfontsize" => Action::ResetFontSize,
        "quit" => Action::Quit,
        "togglegitdiffpanel" => Action::ToggleGitPanel,
        "searchfiles" => Action::SearchFiles,
        "openagent" => Action::OpenAgent,
        "toggleconversations" => Action::ToggleConversations,
        _ => return None,
    })
}
pub fn supported(name: &str) -> bool {
    action(name).is_some()
        || matches!(
            name,
            "opencommandpalette"
                | "togglefiletree"
                | "changedirectory"
                | "toggleneoismnotes"
                | "openconfigeditor"
                | "createworkspaceterminaltab"
                | "paste"
                | "copy"
                | "createwindow"
                | "togglefullscreen"
        )
}
fn default(def: &KeybindDef) -> (&str, &str) {
    if cfg!(target_os = "macos") {
        (def.mac_mods, def.mac_key)
    } else {
        (def.other_mods, def.other_key)
    }
}
fn binding<'a>(values: &'a Value, def: &'a KeybindDef) -> (&'a str, &'a str) {
    values
        .as_array()
        .and_then(|list| {
            list.iter()
                .find(|v| v["action"].as_str() == Some(def.action))
        })
        .map(|v| {
            (
                v["with"].as_str().unwrap_or(""),
                v["key"].as_str().unwrap_or(""),
            )
        })
        .unwrap_or_else(|| default(def))
}
pub fn hint(values: &Value, name: &str) -> String {
    let Some(def) = KEYBINDS.iter().find(|d| d.action == name) else { return String::new() };
    let (mods, key) = binding(values, def);
    if key.is_empty() { String::new() } else { super::keybinds::format_combo(mods, key) }
}
fn chord(event: &KeyEvent, base: Option<char>) -> Option<(String, String)> {
    // macOS Option can type a symbol instead of the letter named by the binding.
    let base = base.filter(|_| cfg!(target_os = "macos") && event.mods.alt);
    let key = match &event.key {
        Key::Command(c) => base.unwrap_or(*c).to_lowercase().to_string(),
        Key::Text(_) if base == Some(' ') => "space".into(),
        Key::Text(_) if let Some(c) = base => c.to_lowercase().to_string(),
        Key::Text(t) if t == " " => "space".into(),
        Key::Text(t) => t.to_lowercase(),
        Key::Tab => "tab".into(),
        Key::Enter => "enter".into(),
        Key::Left => "left".into(),
        Key::Right => "right".into(),
        Key::Up => "up".into(),
        Key::Down => "down".into(),
        Key::Home => "home".into(),
        Key::End => "end".into(),
        Key::PageUp => "pageup".into(),
        Key::PageDown => "pagedown".into(),
        Key::Backspace => "backspace".into(),
        Key::Delete => "delete".into(),
        _ => return None,
    };
    let m = event.mods;
    let mods = [
        (m.ctrl, "control"),
        (m.alt, "alt"),
        (m.shift, "shift"),
        (m.logo, "super"),
    ]
    .into_iter()
    .filter_map(|(on, s)| on.then_some(s))
    .collect::<Vec<_>>()
    .join(" | ");
    Some((mods, key))
}
fn same(a: (&str, &str), b: (&str, &str)) -> bool {
    let mods = |s: &str| {
        let mut v: Vec<_> = s
            .split('|')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase)
            .collect();
        v.sort();
        v
    };
    !a.1.is_empty() && a.1.eq_ignore_ascii_case(b.1) && mods(a.0) == mods(b.0)
}

pub(crate) fn chat_label(action: &str) -> Option<&'static str> {
    Some(match action {
        "createtab" => "New workspace",
        "openagent" => "New agent chat tab",
        "createworkspaceterminaltab" => "New terminal tab",
        "opencommandpalette" => "Command palette",
        "togglefiletree" => "Toggle Files sidebar",
        "toggleneoismnotes" => "Toggle Neoism Notes sidebar",
        "toggleconversations" => "Toggle Chats sidebar",
        "togglegitdiffpanel" => "Toggle Git panel",
        "selectnexttab" => "Next tab",
        "selectprevtab" => "Previous tab",
        _ => return None,
    })
}

// Keep the old Mac shortcut only while New Workspace uses its default binding.
fn workspace_alias(values: &Value, mods: &str, key: &str) -> Option<&'static str> {
    (cfg!(target_os = "macos") && key == "w" && same((mods, key), ("control | shift", "w"))
        && KEYBINDS.iter().any(|d| d.action == "createtab" && binding(values, d) == default(d)))
        .then_some("createtab")
}

pub(crate) fn chat_binding(values: &Value, event: &KeyEvent, tx: &Tx) -> Option<&'static str> {
    if !(event.mods.ctrl || event.mods.alt || event.mods.shift || event.mods.logo) { return None; }
    let (mods, key) = chord(event, tx.key_base())?;
    KEYBINDS.iter().find(|d| chat_label(d.action).is_some() && same(binding(values, d), (&mods, &key))).map(|d| d.action)
        .or_else(|| workspace_alias(values, &mods, &key))
}
impl App {
    /// Resolve hints through the same configured binding as dispatch and Settings.
    pub fn binding_hint(&self, name: &str) -> String {
        hint(&self.keybindings, name)
    }

    pub fn command_hint(&self, target: Action, fallback: &str) -> String {
        let def = KEYBINDS.iter().find(|d| action(d.action) == Some(target));
        match def {
            Some(def) => self.binding_hint(def.action),
            None => crate::startup::keys_label(fallback).into_owned(),
        }
    }

    pub fn start_rebind(&mut self, index: usize) {
        if !KEYBINDS.get(index).is_some_and(|d| supported(d.action)) {
            return;
        }
        if let Some(s) = &mut self.settings {
            s.rebinding = Some(index);
            s.binding_error = None;
            s.search.focused = false;
        }
    }
    pub fn reset_binding(&mut self, index: usize) {
        let Some(def) = KEYBINDS.get(index) else {
            return;
        };
        let mut list = self.keybindings.as_array().cloned().unwrap_or_default();
        list.retain(|v| v["action"].as_str() != Some(def.action));
        self.write_setting("keybinds.keys", json!(list));
    }
    pub fn capture_binding(&mut self, event: &KeyEvent, tx: &Tx) -> bool {
        let Some(index) = self.settings.as_ref().and_then(|s| s.rebinding) else {
            return false;
        };
        if event.key == Key::Escape {
            if let Some(s) = &mut self.settings {
                s.rebinding = None;
                s.binding_error = None;
            }
            return true;
        }
        let Some((mods, key)) = chord(event, tx.key_base()) else {
            return true;
        };
        let def = &KEYBINDS[index];
        let conflict = KEYBINDS.iter().find(|other| {
            other.action != def.action
                && (supported(other.action) || (other.action.is_empty() && other.literal.is_empty()))
                && same(binding(&self.keybindings, other), (&mods, &key))
        });
        let reserved = self.chat_first && (
            (same((&mods, &key), ("alt", &key)) && matches!(key.as_str(), "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "left" | "right" | "up" | "down"))
            || (matches!(key.as_str(), "left" | "right")
                && ["control | shift", "control | alt", "alt | shift", "control | alt | shift"].into_iter().any(|m| same((&mods, &key), (m, &key))))
            || (cfg!(target_os = "macos") && (
                (matches!(key.as_str(), "left" | "right" | "up" | "down") && same((&mods, &key), ("control | super", &key)))
                || (matches!(key.as_str(), "left" | "right") && same((&mods, &key), ("control | shift | super", &key)))
            ))
        );
        let error = if mods.is_empty() {
            Some("Use at least one modifier to preserve text and Vim input".to_owned())
        } else if reserved {
            Some("Reserved for tab or workspace navigation".into())
        } else {
            conflict.map(|other| format!("Already used by {}", other.label))
        };
        if let Some(error) = error {
            if let Some(s) = &mut self.settings {
                s.binding_error = Some(error);
            }
            return true;
        }
        let mut list = self.keybindings.as_array().cloned().unwrap_or_default();
        list.retain(|v| v["action"].as_str() != Some(def.action));
        list.push(json!({"action":def.action, "with":mods, "key":key}));
        self.write_setting("keybinds.keys", json!(list));
        if let Some(s) = &mut self.settings {
            s.rebinding = None;
            s.binding_error = None;
        }
        true
    }
    pub fn bound_shortcut(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        let Some((mods, key)) = chord(event, tx.key_base()) else {
            return false;
        };
        let chosen = KEYBINDS
            .iter()
            .find(|d| {
                supported(d.action)
                    && (!matches!(d.action, "selectnextbuffertab" | "selectprevbuffertab") || matches!(self.active_tab().kind, TabKind::Editor { .. }))
                    && same(binding(&self.keybindings, d), (&mods, &key))
            })
            .map(|d| d.action)
            .or_else(|| workspace_alias(&self.keybindings, &mods, &key));
        if let Some(name) = chosen {
            if let Some(action) = action(name) {
                self.run_action(action, tx);
            } else {
                match name {
                    "opencommandpalette" => {
                        self.open_picker(crate::palette::Mode::Commands)
                    }
                    "toggleneoismnotes" => self.toggle_tree(crate::app::Sidebar::Notes),
                    "togglefiletree" => self.toggle_file_tree(),
                    "changedirectory" => self.open_file_browser(crate::browser::Mode::ChooseDirectory),
                    "openconfigeditor" => self.open_config_editor(),
                    "createworkspaceterminaltab" => {
                        self.open_tab(TabKind::Terminal);
                    }
                    "togglefullscreen" => tx.toggle_full_screen(),
                    "createwindow" => {
                        match std::env::current_exe().and_then(|exe| std::process::Command::new(exe).current_dir(&self.cwd)
                            .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn()) {
                            Ok(mut child) => { std::thread::spawn(move || { let _ = child.wait(); }); },
                            Err(error) => { self.modal = Some(crate::ui::modal::Modal { title: "Could not open window".into(), body: error.to_string(), buttons: vec![], selected: 0 }); }
                        }
                    }
                    "copy" => self.copy_terminal_selection(tx),
                    "paste" => {
                        tx.request_paste();
                    }
                    _ => {}
                }
            }
            return true;
        }
        // An overridden default must not fall through to the old hardcoded shortcut.
        // Font zoom also has conventional app-wide aliases, after explicit bindings win.
        KEYBINDS.iter().any(|d| {
            supported(d.action)
                && !matches!(d.action, "increasefontsize" | "decreasefontsize" | "resetfontsize")
                && same(default(d), (&mods, &key))
                && !same(binding(&self.keybindings, d), default(d))
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_controls_dispatch_only_supported_actions_and_honor_overrides() {
        let values = json!([{"action":"openagent","with":"control | shift","key":"a"}]);
        let event = |key, ctrl, shift, alt| KeyEvent { key: Key::Text(key), mods: rune::Mods { ctrl, shift, alt, ..Default::default() } };
        let tx = Tx::default();
        assert_eq!(chat_binding(&values, &event("a".into(), true, true, false), &tx), Some("openagent"));
        assert_eq!(chat_binding(&values, &event("a".into(), false, false, true), &tx), None);
        assert_eq!(chat_binding(&values, &event("p".into(), false, false, true), &tx), Some("opencommandpalette"));
        assert_eq!(chat_binding(&values, &event("g".into(), false, false, true), &tx), Some("togglegitdiffpanel"));
    }
    #[cfg(target_os = "macos")]
    use crate::app::Sidebar;

    #[cfg(target_os = "macos")]
    #[test]
    fn option_s_symbol_matches_search_files_binding() {
        let event = KeyEvent {
            key: Key::Text("\u{df}".into()),
            mods: rune::Mods { alt: true, ..Default::default() },
        };
        let (mods, key) = chord(&event, Some('s')).unwrap();
        let def = KEYBINDS.iter().find(|d| d.action == "searchfiles").unwrap();
        assert!(same(default(def), (&mods, &key)));
    }

    #[test]
    fn modifier_order_and_overrides() {
        assert!(same(("control | shift", "T"), ("shift|control", "t")));
        assert!(!same(("control", "t"), ("shift|control", "t")));
        let def = KEYBINDS
            .iter()
            .find(|d| d.action == "opencommandpalette")
            .unwrap();
        let values = json!([{"action":def.action,"with":"control","key":"p"}]);
        assert_eq!(binding(&values, def), ("control", "p"));
        assert_eq!(hint(&values, def.action), super::super::keybinds::format_combo("control", "p"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn alt_a_opens_an_agent_tab() {
        let mut app = App::new();
        app.keybindings = json!([]);
        assert_eq!(app.binding_hint("openagent"), "Option A");
        let count = app.tabs.len();
        let event = KeyEvent { key: Key::Text("a".into()), mods: rune::Mods { alt: true, ..Default::default() } };
        assert!(crate::keys::shortcut(&mut app, &event, &mut Tx::default()));
        assert_eq!(app.tabs.len(), count + 1);
        assert!(matches!(app.active_tab().kind, TabKind::Agent { session: None }));
    }

    #[test]
    fn mac_app_defaults_match_panels_and_preserve_other_editing_chords() {
        for (name, mods, key) in [
            ("createtab", "alt", "w"),
            ("openagent", "alt", "a"),
            ("toggleconversations", "alt", "c"),
            ("togglefiletree", "alt", "e"),
            ("toggleneoismnotes", "alt", "n"),
            ("searchfiles", "alt", "s"),
            ("opencommandpalette", "alt", "p"),
            ("createworkspaceterminaltab", "alt", "t"),
            ("changedirectory", "alt", "d"),
            ("togglegitdiffpanel", "alt", "g"),
            ("openconfigeditor", "alt", ","),
            ("splitright", "super", "d"),
            ("splitdown", "super | shift", "d"),
        ] {
            let def = KEYBINDS.iter().find(|d| d.action == name).unwrap();
            assert!(supported(name));
            assert!(same((def.mac_mods, def.mac_key), (mods, key)), "{name}");
        }
        let defs: Vec<_> = KEYBINDS.iter().filter(|d| supported(d.action) && !d.mac_key.is_empty() && !matches!(d.action, "copy" | "paste")).collect();
        for (i, def) in defs.iter().enumerate() {
            for key in ["v", "x", "z"] {
                assert!(!same((def.mac_mods, def.mac_key), ("super", key)), "{}", def.action);
            }
            for other in &defs[i + 1..] {
                assert!(!same((def.mac_mods, def.mac_key), (other.mac_mods, other.mac_key)), "{} / {}", def.action, other.action);
            }
        }
        for (name, key) in [("openagent", "a"), ("toggleconversations", "c"), ("searchfiles", "s"), ("opencommandpalette", "p")] {
            let def = KEYBINDS.iter().find(|d| d.action == name).unwrap();
            assert_eq!((def.other_mods, def.other_key), ("alt", key));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn alt_panels_need_no_shift_and_command_selected_text_still_copies() {
        let mut app = App::new();
        app.keybindings = json!([]);
        for (key, sidebar) in [('e', Sidebar::Files), ('c', Sidebar::Conversations), ('n', Sidebar::Notes)] {
            let event = KeyEvent { key: Key::Text(key.to_string()), mods: rune::Mods { alt: true, ..Default::default() } };
            assert!(crate::keys::shortcut(&mut app, &event, &mut Tx::default()));
            assert_eq!(app.sidebar, Some(sidebar));
            assert!(crate::keys::shortcut(&mut app, &event, &mut Tx::default()));
            assert_eq!(app.sidebar, None);
        }
        app.tabs[app.active].draft.replace_text("copy me");
        app.tabs[app.active].draft.focused = true;
        app.tabs[app.active].draft.anchor = 0;
        app.tabs[app.active].draft.focus = "copy me".len();
        let event = KeyEvent { key: Key::Command('c'), mods: rune::Mods { logo: true, ..Default::default() } };
        assert!(crate::keys::shortcut(&mut app, &event, &mut Tx::default()));
        assert_eq!(app.clipboard.as_deref(), Some("copy me"));
        assert_eq!(app.sidebar, None);
    }
}
