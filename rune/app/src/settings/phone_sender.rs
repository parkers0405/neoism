//! Phone-only settings. Never route this draft through the host config writer.
use crate::{app::App, device_pair::ChatProfile, ui::theme::rgb};
use rune::{El, TextEdit, col, row, text, text_input};

pub(crate) struct Draft {
    name: TextEdit,
    gold: bool,
    error: Option<&'static str>,
}

impl Draft {
    pub(crate) fn new(app: &App) -> Self {
        Self { name: TextEdit::new(&app.local_name), gold: app.orbs.uses_gold(&app.local_name), error: None }
    }
}

fn draft(app: &mut App) -> &mut Draft {
    app.settings.as_mut().and_then(|s| s.phone_sender.as_mut()).expect("phone settings open")
}

fn save(app: &mut App) {
    let edit = draft(app);
    let profile = ChatProfile { author: edit.name.text.trim().into(), gold: edit.gold };
    if neoism_protocol::agent::SenderProfile::reserved_name(&profile.author) {
        edit.error = Some("That name is reserved. Choose a different display name.");
        return;
    }
    if !profile.valid() || edit.name.text.chars().any(char::is_control) {
        edit.error = Some("Enter a name of 1–32 characters on one line.");
        return;
    }
    if app.senders.save_phone_profile(&profile).is_err() {
        draft(app).error = Some("Couldn’t save this profile. Try again.");
        return;
    }
    app.local_name = profile.author;
    app.orbs.set_gold_seed(profile.gold.then(|| app.local_name.clone()));
    *draft(app) = Draft::new(app);
}

pub(super) fn view(app: &App, edit: &Draft) -> El {
    let p = app.pal;
    let changed = edit.name.text != app.local_name || edit.gold != app.orbs.uses_gold(&app.local_name);
    let choice = |key, label, gold| {
        let selected = edit.gold == gold;
        row().key(key).label(label).h(48.0).w(0.0).grow(1.0).gap(8.0).center().radius(10.0)
            .fill(rgb(p.surface)).border(1.0, rgb(if selected { p.fg } else { p.border }))
            .child(app.orbs.view_with_palette(&app.senders.seed, 28.0, gold))
            .child(text(label).font(app.ty.sans(14.0, 550.0)).color(rgb(p.fg)))
            .on_press(move |a: &mut App| draft(a).gold = gold)
    };
    col().w_full().gap(10.0).mb(12.0)
        .child(row().w_full().center_y()
            .child(text("Your chat profile").grow(1.0).font(app.ty.sans(16.0, 600.0)).color(rgb(p.fg)))
            .child(row().key("phone-sender-save").label("Save profile").h(44.0).px(12.0).center().radius(10.0)
                .fill(rgb(if changed { p.fg } else { p.surface }))
                .child(text(if changed { "Save" } else { "Saved" }).font(app.ty.sans(14.0, 600.0))
                    .color(rgb(if changed { p.bg } else { p.dim })))
                .on_press(move |a: &mut App| if changed { save(a) })))
        .child(row().w_full().h(48.0).center_y().px(14.0).radius(10.0).fill(rgb(p.surface)).border(1.0, rgb(p.border))
            .child(text_input(&edit.name, app.ty.sans(16.0, 450.0)).key("phone-sender-name").label("Display name")
                .single_line().placeholder("Display name", rgb(p.dim)).color(rgb(p.fg)).grow(1.0).shrink()
                .on_edit(|a: &mut App| &mut draft(a).name)))
        .child(row().w_full().gap(10.0)
            .child(choice("phone-sender-color", "Color", false))
            .child(choice("phone-sender-gold", "Gold", true)))
        .child(text(edit.error.unwrap_or("Your name and orb are shared with new messages. Older clients may show a device label."))
            .font(app.ty.chat_sized(13.0)).color(rgb(p.dim)).wrap())
}

#[cfg(test)]
#[test]
fn phone_sender_settings_survive_startup_without_desktop_presence() {
    use crate::agent::sender::Senders;
    let dir = tempfile::tempdir().unwrap();
    let boot = || App::surface_with_senders(String::new(), true, Senders::load(dir.path(), None), true);
    let mut app = boot();
    assert_eq!(app.local_name, "You");
    app.settings = Some(Default::default());
    app.settings.as_mut().unwrap().phone_sender = Some(Draft::new(&app));
    draft(&mut app).name.replace_text("  Lía  ");
    draft(&mut app).gold = true;
    save(&mut app);
    assert_eq!(app.local_name, "Lía");
    for bad in ["  ", "bad\nname", &"a".repeat(33)] {
        draft(&mut app).name.replace_text(bad);
        save(&mut app);
        assert!(draft(&mut app).error.is_some());
    }
    let restored = boot();
    assert_eq!(restored.local_name, "Lía");
    assert!(restored.orbs.uses_gold("Lía"));
    assert!(!dir.path().join("config.json").exists());
}