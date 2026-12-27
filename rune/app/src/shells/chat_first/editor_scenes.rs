//! Offline editor input scenes for the chat-first desktop shell.
use crate::{app::App, panes::Axis};

pub(super) fn input(app: &mut App) {
    app.set_editor_vi(true);
    app.open_file("src/input.rs", None);
    let mut source = String::from("fn main() {\n");
    for n in 2..=300 {
        source.push_str(&format!("    let row_{n:03} = {n};\n"));
    }
    source.push_str("}\n");
    app.apply_opened_file("src/input.rs", source.as_bytes());
}

pub(super) fn splits(app: &mut App) {
    app.set_editor_vi(true);
    app.open_file("src/left.rs", None);
    app.apply_opened_file("src/left.rs", b"let left_value = 1;\n");
    app.open_file("src/right.rs", None);
    app.apply_opened_file("src/right.rs", b"let right_value = 2;\n");
    let right = app.active_tab().id;
    app.layout.remove(right);
    app.layout.split(Axis::Horizontal, right);
    app.show_focused_pane();
}