use crate::{agent::timeline, app::App, ui::theme::rgb};
use rune::{El, TextEdit, col, text};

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

pub fn field(app: &App, label: &'static str, value: &TextEdit, input: El) -> El {
    let (p, s) = (app.pal, app.ty.scale());
    col().w_full().min_w(0.0).gap(5.0*s)
        .child(text(label).font(app.ty.sans(12.0, 550.0)).color(rgb(p.dim)))
        .child(crate::editor::markdown::live_input(app, value, input).wrap_anywhere()
            .min_h(98.0*s).padding(10.0*s).radius(7.0*s).fill(rgb(p.surface))
            .border(1.0, rgb(if value.focused { p.blue } else { p.border })))
}