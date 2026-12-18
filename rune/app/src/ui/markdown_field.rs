use crate::{agent::timeline, app::App, ui::theme::rgb};
use rune::{Cursor, El, TextEdit, col, el, row, text};

pub fn rendered(app: &App, scope: &'static str, source: &str) -> El {
    let look = (app.pal as *const _ as usize, app.ty.size.to_bits(), app.ty.weight.to_bits(), app.window[0].to_bits());
    rune::memo(format!("markdown:{scope}"), (source, look), || {
        rune_kit::markdown::Markdown::new(source.to_owned())
            .highlights(crate::agent::prose::highlights(source, app.pal))
            .reveal(0.0).code_frame(timeline::code_frame(app, scope.into())).selectable(true)
            .on_link_tx(|a: &mut App, url: &str, _| a.open_link(url))
            .render(&timeline::markdown_style(app))
    })
}

pub fn field(app: &App, label: &'static str, value: &TextEdit, input: El, preview: bool, switch: fn(&mut App, bool)) -> El {
    let (p, s) = (app.pal, app.ty.scale());
    let mut header = row().w_full().center_y()
        .child(text(label).font(app.ty.sans(12.0, 550.0)).color(rgb(p.dim)).grow(1.0));
    for (mode, title) in [(false, "Edit"), (true, "Preview")] {
        let active = preview == mode;
        header = header.child(el().key(format!("md-{label}:{title}")).role("button").label(title)
            .px(8.0*s).h(24.0*s).radius(6.0*s).center().cursor(Cursor::Pointer)
            .fill(if active { rgb(p.hover) } else { rune::Color::TRANSPARENT }).hover(rgb(p.surface))
            .child(text(title).font(app.ty.sans(12.0, 500.0)).color(rgb(if active { p.fg } else { p.dim })))
            .on_press(move |a: &mut App| switch(a, mode)));
    }
    let body = if !preview { input.min_h(78.0*s) }
        else if value.text.trim().is_empty() { text("Nothing to preview yet").font(app.ty.chat_sized(14.0)).color(rgb(p.muted)) }
        else { rendered(app, label, &value.text) };
    col().w_full().min_w(0.0).gap(5.0*s).child(header)
        .child(col().w_full().min_h(98.0*s).padding(10.0*s).radius(7.0*s).fill(rgb(p.surface))
            .border(1.0, rgb(if !preview && value.focused { p.blue } else { p.border })).child(body))
}