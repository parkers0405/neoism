//! Offline editor input scenes for the chat-first desktop shell.
use crate::{app::App, panes::Axis};

// Based on anomalyco/blood's skills/blood/references/language.md example.
const CART: &str = r#"namespace shop.cart

/// A line item.
pub struct Line {
    sku: str
    qty: u64 = 1
}

@derive(Copy, Eq)
pub enum Status {
    Open
    Paid { at: u64 }
}

pub fn Line.total(l: Line) -> u64 { l.qty * 3 }

pub fn label(l: Line) -> str {
    let total = l.total() // price in cents
    "Item ${l.sku}: $total cents"
}
"#;

pub(super) fn blood(app: &mut App) {
    use serde_json::json;
    app.chat_chrome.content_tabs = true;
    app.set_editor_vi(true);
    app.apply_dir_listing("", &json!([{"name":"src", "is_dir":true}, {"name":"package.blood"}, {"name":"README.md"}]));
    app.apply_dir_listing("src", &json!([{"name":"shop", "is_dir":true}]));
    app.apply_dir_listing("src/shop", &json!([{"name":"cart.blood"}, {"name":"prices.blood"}]));
    app.tree.open.extend(["src".into(), "src/shop".into()]);
    for (path, code) in [("src/shop/prices.blood", "namespace shop.prices\n"), ("src/shop/cart.blood", CART)] {
        app.open_file(path, None);
        app.apply_opened_file(path, code.as_bytes());
    }
    app.sidebar = Some(crate::app::Sidebar::Files);
}

pub(super) fn blood_fence(app: &mut App) {
    blood(app);
    app.open_file("README.md", None);
    app.apply_opened_file("README.md", format!("# Cart\n\n```blood\n{CART}```\n").as_bytes());
}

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