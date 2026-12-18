//! The inline picker card (`widgets/inline_picker.rs`) and the skit layer. The card locks to
//! the composer card's width and x and sits 6 pt above it: a 54 pt header (bold 13 pt title,
//! `esc`, the query row), then up to eight 46 pt rows (bold 14 pt title, 12 pt description,
//! 11 pt footer on the right), the selected one on a rounded hover fill.

use super::effects::{self, Op};
use super::logos;
use super::model_rail;
use super::picker::{Icon, Kind, MAX_ROWS, Picker, Status};
use crate::app::App;
use crate::ui::ChildIf;
use crate::ui::theme::{NERD, rgb};
use rune::tok::TextStyle;
use rune::{Color, El, Shape, Tx, WheelEvent, canvas, el, text};

const FIELD_H: f32 = 40.0;
const FIELD_SPACE: f32 = FIELD_H + 8.0;
const ROW_H: f32 = 46.0;
const MODEL_H: f32 = 40.0;
/// The original picker's list scroll and cursor springs (`LIST_SCROLL_ANIMATION_LENGTH` and
/// `CURSOR_ANIMATION_LENGTH`, 0.12 s to within 2%: ω = 4 / 0.12, a 2π/ω Rune spring).
const LIST_SPRING: rune::Spring = rune::Spring::new(0.188, 0.0);
const CURSOR_SPRING: rune::Spring = rune::Spring::new(0.188, 0.0);
const RADIUS: f32 = 14.0;
/// Geist Mono advances 0.6 em; used to wrap activity text and right-align footers.
const ADVANCE: f32 = 0.6;

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;

fn width_of(text: &str, size: f32) -> f32 { text.chars().count() as f32 * size * ADVANCE }

pub(super) fn mono(size: f32, bold: bool) -> TextStyle { TextStyle::new(size, if bold { 700.0 } else { 400.0 }).mono() }

/// The card's words: the proportional UI face. Footers, `esc` and activity logs stay mono
/// (they are measured to right-align and wrap).
pub(super) fn sans(size: f32, weight: f32) -> TextStyle { TextStyle::new(size, weight) }

/// Greedy word wrap at `width` points.
fn wrap(text: &str, width: f32, size: f32) -> Vec<String> {
    let max = ((width / (size * ADVANCE)).floor() as usize).max(1);
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > max {
                lines.push(std::mem::take(&mut line));
            }
            if !line.is_empty() { line.push(' '); }
            line.push_str(word);
        }
        lines.push(line);
    }
    lines
}

/// Card height pieces for `picker` in a `width` point card.
struct Layout {
    header_h: f32,
    activity: Vec<String>,
    visible: usize,
}

fn layout(picker: &Picker, width: f32, title_h: f32, s: f32) -> Layout {
    let rows = picker.rows().len();
    let reserve_empty = picker.loading || (picker.activity.is_none() && !picker.kind.is_entry());
    let visible = if rows == 0 && !reserve_empty { 0 } else { rows.min(picker.limit.get().clamp(1, MAX_ROWS)).max(1) };
    let (header_h, activity) = match &picker.activity {
        Some(a) => {
            let lines = wrap(&format!("{}\n{}", a.body, a.status), width - 48.0 * s, 13.0 * s);
            let lines = lines.into_iter().rev().take(12).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>();
            let h = (36.0 + lines.len() as f32 * 18.0) * s + if a.show_input { FIELD_SPACE * s } else { 0.0 } + if a.url.is_some() { 24.0 * s } else { 0.0 };
            (h, lines)
        }
        None => (title_h, Vec::new()),
    };
    Layout { header_h, activity, visible }
}

/// The picker card, placed in window coordinates over the composer card.
pub(crate) fn composer_transition(scale: f32) -> rune::Transition {
    rune::Transition::scale(0.94).combined(rune::Transition::offset(0.0, 14.0 * scale))
}

pub(super) fn chat_picker_layer() -> El {
    el().key("prompt-picker-layer").transition(rune::Transition::none()).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
}

/// Keep the footer buttons reachable without allowing clicks through to the transcript.
pub(super) fn chat_picker_scrim(app: &App, modal: bool) -> El {
    let drag = |_: &mut App, _: &mut rune::Drag, _: &mut rune::Tx| {};
    let hit = || el().on_drag(drag).on_press_tx(|a: &mut App, tx: &mut rune::Tx| {
        a.dismiss_prompt_picker();
        tx.animated();
    });
    let scrim = el().key("prompt-picker-scrim").transition(rune::Transition::none()).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
    let footer = (!modal && app.chat_chrome.input_bar_style != crate::shells::chat_first::InputBarStyle::SingleLine)
        .then(|| app.rects.get(&format!("chat-composer-footer:{}", app.active_tab().id))).flatten();
    let Some(&[x, y, w, h]) = footer else {
        return scrim.child(hit().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(if modal { Color::BLACK.alpha(0.4) } else { Color::TRANSPARENT }));
    };
    scrim.child(hit().pin(Some(0.0), Some(0.0), Some(0.0), None).h(y.max(0.0)))
        .child(hit().pin(Some(0.0), Some((y + h).max(0.0)), Some(0.0), Some(0.0)))
        .child(hit().pin(Some(0.0), Some(y), None, None).w(x.max(0.0)).h(h))
        .child(hit().pin(Some(x + w), Some(y), Some(0.0), None).h(h))
}

// Chat pickers may cover the conversation tabs, but not the workspace tabs.
pub(super) fn picker_top(app: &App, safe_top: f32) -> f32 {
    let edge = if app.chat_first {
        app.rects.get("workspace-tabs").filter(|_| app.chat_chrome.workspace_tabs).map(|r| r[1] + r[3])
    } else {
        app.rects.get(&format!("agent-area:{}", app.active_tab().id)).map(|r| r[1])
    };
    edge.unwrap_or(safe_top).max(safe_top) + 8.0 * app.ty.scale()
}

pub fn picker_card(app: &App, safe_area: [f32; 4]) -> El {
    let settings = app.chat_first && app.settings.is_some();
    let anchor = app.rects.get(&format!("composer-card:{}", app.active_tab().id)).copied().or_else(|| settings.then_some([0.0; 4]));
    let (Some(picker), Some(composer)) = (app.composer.picker.as_ref(), anchor) else {
        return if app.chat_first { chat_picker_layer() } else { el() };
    };
    let p = app.pal;
    let s = app.ty.scale();
    // Opened out (the corner arrows in its header), a menu is a modal in the middle of the
    // window. The `/` list and `$` completion follow the composer's own text and stay put.
    let can_modal = picker.kind != Kind::Slash && picker.mention.is_none();
    let directory = picker.kind == Kind::Connect && picker.activity.is_none() && app.composer.connect.is_some();
    let palette = app.chat_first && directory;
    let modal = settings || (can_modal && app.composer.card_modal);
    let anchored = composer;
    let show_rail = app.composer.connect_from_model && matches!(picker.kind, Kind::Connect | Kind::ConnectAccount |
        Kind::ConnectAccountActions | Kind::ConnectAuth | Kind::ConnectSecret | Kind::ConnectLabel | Kind::ConnectConfirm);
    let [safe_top, safe_right, safe_bottom, safe_left] = safe_area;
    let composer = if modal {
        let usable_w = app.window[0] - safe_left - safe_right;
        let w = ((if palette { 460.0 } else if show_rail { 820.0 } else { 760.0 }) * s).min((usable_w - if palette { 24.0 } else { 48.0 }).max(1.0));
        [safe_left + (usable_w - w) / 2.0, (app.window[1] - safe_bottom).min((app.window[1] * 0.78).max(200.0)), w, 0.0]
    } else if (show_rail && !directory) || (palette && app.window[0] < 600.0) { model_rail::chat_anchor(app, composer, safe_left, safe_right) } else { composer };
    let [cx, cy, card_w, _] = composer;
    let oauth = picker.oauth_wait();
    let connected = picker.connected();
    let progress = if picker.loading && picker.rows().is_empty() && picker.query.text.is_empty() && picker.activity.is_none() {
        match picker.kind {
            Kind::Mcp => Some("Checking servers…"),
            // Keep the Models back button available while its provider directory loads.
            Kind::Connect | Kind::ConnectAccount | Kind::ModelAccount if !show_rail => Some("Loading…"),
            _ => None,
        }
    } else {
        picker.activity.as_ref().filter(|a| a.busy && !a.show_input && a.url.is_none()).map(|a| a.body.as_str())
    };
    let strip = oauth.is_some() || connected || progress.is_some();
    let (cx, card_w) = if strip && app.chat_first && card_w < 350.0 * s && app.window[0] < 600.0 * s {
        let width = (app.window[0] - safe_left - safe_right - 24.0 * s).max(1.0);
        (safe_left + 12.0 * s, width)
    } else { (cx, card_w) };
    if picker.kind == Kind::Model && picker.activity.is_none() { return model_card(app, picker, anchored, safe_area); }
    if matches!(picker.kind, Kind::AgentConnections | Kind::SubagentModels) { return super::agent_connections::view(app, picker, anchored, safe_area); }
    let top = if modal { safe_top + 24.0 } else { picker_top(app, safe_top) };
    if picker.kind == Kind::Usage { return super::usage::view(app, anchored, top); }
    if picker.kind == Kind::Tasks { return super::tasks::view(app, anchored, top); }
    if picker.kind == Kind::Context { return super::context::view(app, anchored, top); }
    if picker.kind == Kind::Goals { return super::goals::view(app, anchored, top); }
    let rail_w = if show_rail && !directory { model_rail::width(s) } else { 0.0 };
    let cw = (card_w - rail_w).max(1.0);
    let cy = if !strip && show_rail && !directory && app.chat_first && !modal && cy - top < 175.0 * s { app.window[1] - safe_bottom - 6.0 } else { cy };
    let guidance = match picker.kind {
        Kind::ConnectLabel => Some("Use a name like Work or Personal."),
        Kind::ConnectSecret if picker.activity.is_none() => Some("Use the credential from your provider."),
        _ => None,
    };
    let title_h = if guidance.is_some() { 52.0 + FIELD_SPACE } else if directory { 44.0 + FIELD_SPACE } else if can_modal { 34.0 + FIELD_SPACE } else { 54.0 } * s;
    let bottom_pad = if directory { 6.0 * s } else { 0.0 };
    let fit = (((cy - top - 6.0 * s - title_h - bottom_pad) / (ROW_H * s)).floor().max(1.0) as usize).min(MAX_ROWS);
    picker.limit.set(if palette { fit.min(8) } else { fit });
    let Layout { header_h, activity, visible } = layout(picker, cw, title_h, s);
    let stacked = progress.is_none() && card_w < 560.0 * s;
    let instructions = oauth.map(|a| wrap(&a.body, card_w - 36.0 * s, 13.0 * s)).unwrap_or_default();
    let height = if strip { ((if stacked { 124.0 } else { 84.0 }) + 18.0 * instructions.len() as f32) * s }
        else if directory { header_h + visible as f32 * ROW_H * s + bottom_pad }
        else { (header_h + visible as f32 * ROW_H * s).max(if show_rail { (cy - top - 6.0 * s).clamp(92.0 * s, 170.0 * s) } else { 0.0 }) };
    let y = if modal { ((app.window[1] + safe_top - safe_bottom - height) / 2.0).max(top) } else { (cy - height - 6.0 * s).max(top) };

    // The window's own background, set off by its border and shadow.
    let panel = rgb(p.bg);
    let mut card = el().key("prompt-picker").w(card_w).h(height).fill(panel).radius(RADIUS * s).border(1.0, rgb(p.fg).alpha(0.1))
        .shadow(8.0 * s, 28.0 * s, Color::BLACK.alpha(0.45))
        // The menu grows up out of the composer when it first appears, and shrinks back.
        .transition(composer_transition(s))
        .clip_rounded(RADIUS * s)
        .on_press(|_: &mut App| {})
        .preserve_focus_on_press(app.chat_first).on_drag(drag_rows(ROW_H * s))
        .on_wheel(move |a: &mut App, e: WheelEvent, tx: &mut Tx| {
            // Notches step a row each; trackpad distance adds up to whole rows. Either way the
            // window slides on the list spring.
            let Some(picker) = a.composer.picker.as_mut() else { return true };
            let rows = if e.precise {
                picker.wheel += e.dy;
                let steps = (picker.wheel / (ROW_H * s)).trunc();
                picker.wheel -= steps * ROW_H * s;
                -steps as isize
            } else if e.dy < 0.0 { 1 } else { -1 };
            if rows != 0 { picker.scroll(rows); tx.animated(); }
            true
        });

    if strip {
        let content = connection_strip(app, picker, progress, card_w, stacked, instructions);
        return picker_layer(card.child(content).absolute(cx, y), modal, true);
    }
    // Header changes land together, including the input's nested text/placeholder. Do not
    // extend this scope to the card: its list and highlight own independent offset springs.
    let mut header = el().key("picker-header").w(cw).h(header_h)
        .transition(rune::Transition::none()).instant_changes();
    let header_icon = picker.kind == Kind::McpActions;
    if header_icon {
        if let Some(name) = app.composer.mcp_server.as_ref() {
            header = header.child(row_icon(app, Icon::Mcp(name.clone()), 18.0 * s).key("mcp-header-icon").absolute(14.0 * s, 6.0 * s));
        }
    }
    let title_x = if header_icon { 40.0 } else { 14.0 } * s;
    // Header: title and esc; then the query row, or the activity in its place.
    if directory {
        let header_w = cw;
        let back = show_rail && header_w > 320.0 * s;
        let x = if back { 104.0 } else { 16.0 } * s;
        if show_rail && app.chat_first && app.window[0] < 600.0 {
            header = header.child(model_rail::tabs(app, true, cw - 44.0*s).absolute(0.0, 0.0));
        } else {
        header = header
            .child_if(show_rail, || rune::row().key("model-section:model").label("Back to Models").center_y().gap(5.0 * s)
                .h(30.0 * s).px(6.0 * s).radius(6.0 * s).hover(rgb(p.hover)).absolute(8.0 * s, 7.0 * s)
                .child(crate::ui::feather::view(app, crate::ui::feather::Icon::Left, 15.0, p.dim))
                .child_if(back, || text("Models").font(sans(13.0 * s, 500.0)).color(rgb(p.dim)))
                .on_press(|a: &mut App| {
                    a.composer.connect = None;
                    a.composer.connect_from_model = false;
                    a.open_selection(Kind::Model);
                }))
            .child(text(if cw < 250.0 * s { "Providers".to_owned() } else { picker.title.clone() }).font(sans(16.0 * s, 650.0)).color(rgb(p.fg)).truncate()
                .w((header_w - x - 60.0 * s).max(1.0)).absolute(if show_rail && !back { 42.0 * s } else { x }, 11.0 * s));
        }
        header = header.child(el().key("picker-close").label("Close providers").center().w(30.0 * s).h(30.0 * s).radius(7.0 * s).hover(rgb(p.hover))
                .absolute(header_w - 40.0 * s, 7.0 * s).child(crate::ui::feather::view(app, crate::ui::feather::Icon::Close, 16.0, p.dim))
                .on_press(|a: &mut App| a.close_prompt_picker()));
    } else {
    header = header
        .child(text(picker.title.clone()).font(sans(13.0 * s, 600.0)).color(rgb(p.fg)).truncate().w(cw - title_x - 84.0 * s).absolute(title_x, 9.0 * s))
        .child(el().w(22.0 * s).h(22.0 * s).radius(6.0 * s).center().hover(rgb(p.red).alpha(0.15)).child(text("\u{f0156}").font(rune::tok::TextStyle::new(14.0 * s, 400.0).family(crate::ui::theme::NERD)).color(rgb(p.red))).key("picker-close").absolute(cw - 34.0 * s, 5.0 * s)
            .on_press(|a: &mut App| { if !a.picker_back() { a.close_prompt_picker(); } }));
    }
    if let Some(sentence) = guidance {
        header = header.child(text(sentence).font(sans(12.0 * s, 400.0)).color(rgb(p.dim)).truncate()
            .w((cw - title_x - 14.0 * s).max(1.0)).absolute(title_x, 28.0 * s));
    }
    if can_modal && !settings && !palette {
        header = header.child(el().key("picker-expand").w(22.0 * s).h(22.0 * s).radius(6.0 * s).center().hover(rgb(p.fg).alpha(0.1))
            .absolute(cw - 62.0 * s, if directory { 11.0 } else { 5.0 } * s)
            .child(text(if modal { "\u{f0615}" } else { "\u{f0616}" }).font(TextStyle::new(13.0 * s, 400.0).family(NERD)).color(rgb(p.dim)))
            .on_press_tx(App::toggle_picker_modal));
    }
    if let Some(a) = &picker.activity {
        let x = if a.busy { 32.0 } else { 14.0 } * s;
        for (i, line) in activity.iter().enumerate() {
            header = header.child(text(line.clone()).font(mono(13.0 * s, false)).color(rgb(p.fg)).absolute(x, (31.0 + i as f32 * 18.0) * s));
        }
        if a.busy {
            header = header.child(el().w(4.0 * s).h(4.0 * s).radius(s).fill(rgb(p.fg)).absolute(17.0 * s, 35.5 * s));
        }
        if let Some(url) = a.url.clone() {
            let link_y = header_h - if a.show_input { FIELD_SPACE * s } else { 0.0 } - 24.0 * s;
            header = header.child(text("Open sign-in page").font(mono(12.0 * s, false)).color(rgb(p.accent)).absolute(14.0 * s, link_y + 3.0 * s)
                .on_press(move |_: &mut App| { let _ = crate::cli::open_external(&url); }));
        }
    }
    if picker.activity.as_ref().is_none_or(|a| a.show_input) {
        let field_y = header_h - FIELD_SPACE * s;
        let query_y = if can_modal { field_y + 10.0 * s } else { 31.0 * s };
        let pad = if can_modal { 10.0 * s } else { 0.0 };
        let entry = picker.kind.is_entry() || picker.activity.is_some();
        let input_x = if entry { 14.0 } else { 36.0 } * s + pad;
        header = header
            .child_if(can_modal, || field_background(app, cw - 24.0 * s).absolute(12.0 * s, field_y))
            .child_if(!entry, || text(crate::ui::theme::glyph::SEARCH_LINE).font(TextStyle::new(14.0 * s, 400.0).family(NERD)).color(rgb(p.dim)).absolute(14.0 * s + pad, query_y + 1.0 * s))
            .child(query_row(app, picker, (cw - input_x - 14.0 * s - pad).max(1.0)).absolute(input_x, query_y));
    }
    card = card.child(header);

    // Rows: a clipped viewport whose content slides by whole rows on the list spring as the
    // window moves, and one highlight gliding between rows on the cursor spring (the original
    // picker's `list_scroll` / `cursor_spring`, 0.12 s each). Rows near the window are built;
    // a new query or kind starts both at rest.
    let rows = picker.rows();
    let grouped = rows.iter().any(|r| r.header && r.icon.is_some());
    let first = picker.top.min(rows.len().saturating_sub(visible));
    let row_h = ROW_H * s;
    let reset = format!("{:?}:{}:{}", picker.kind, picker.query.text, picker.provider.as_deref().unwrap_or(""));
    let mut content = el().key(format!("picker-rows:{reset}")).w(cw).h(rows.len() as f32 * row_h)
        .absolute(0.0, 0.0).offset(0.0, -(first as f32) * row_h).offset_motion(LIST_SPRING)
        .transition(rune::Transition::none());
    if rows.get(picker.selected).is_some_and(|r| !r.header) {
        content = content.child(el().key("picker-highlight").w(cw).h(row_h).absolute(0.0, 0.0)
            .transition(rune::Transition::none())
            .offset(0.0, picker.selected as f32 * row_h).offset_motion(CURSOR_SPRING)
            .child(el().transition(rune::Transition::none()).w(cw - 12.0 * s).h(row_h - 4.0 * s).radius(9.0 * s).fill(rgb(p.fg).alpha(0.07)).absolute(6.0 * s, 2.0 * s)));
    }
    let span = first.saturating_sub(visible * 2)..(first + visible * 3).min(rows.len());
    for (index, row) in rows.iter().enumerate().skip(span.start).take(span.len()) {
        let mut item = el().key(format!("picker-row:{index}")).w(cw).h(row_h).absolute(0.0, index as f32 * row_h)
            .transition(rune::Transition::none()).instant_changes();
        if row.header {
            // A project heading carries its folder, in the tree's colour.
            if let Some(Icon::Glyph(folder)) = row.icon.clone().filter(|_| picker.kind == Kind::Session) {
                item = item.child(text(folder).font(TextStyle::new(13.0 * s, 400.0).family(NERD)).color(rgb(p.folder)).absolute(22.0 * s, 19.0 * s));
            }
            if !row.title.is_empty() {
                let x = if row.icon.is_some() { 48.0 } else { 22.0 } * s;
                item = item.child(text(row.title.clone()).font(sans(11.5 * s, 600.0)).color(rgb(p.muted)).truncate().w(cw - x - 22.0 * s).absolute(x, 20.0 * s));
            }
            content = content.child(item);
            continue;
        }
        if row.current {
            item = item.child(el().w(15.0 * s).h(15.0 * s).radius(7.5 * s).fill(rgb(p.blue)).center().absolute(cw - 34.0 * s, (ROW_H - 15.0) * 0.5 * s)
                .child(text(crate::ui::theme::glyph::CHECK).font(TextStyle::new(8.0 * s, 400.0).family(NERD)).color(rgb(p.bg))));
        }
        let provider = picker.kind == Kind::Connect && matches!(row.footer.as_str(), "Manage" | "Connect");
        let connected = provider && row.footer == "Manage";
        let account = picker.kind == Kind::ConnectAccount && matches!(row.footer.as_str(), "account" | "default")
            && !app.paired_chat_device() && app.composer.connect.as_ref().is_some_and(|f| f.connections.len() > 1);
        if provider {
            item = item.label(format!("{} {}", row.footer, row.title)).cursor(rune::Cursor::Pointer)
                .child(model_mark(app, &row.value, &row.title, 20.0).absolute(22.0 * s, (ROW_H - 20.0) * 0.5 * s));
        } else if let Some(icon) = row.icon.clone() {
            item = item.child(row_icon(app, icon, 18.0 * s).key(format!("picker-row-icon:{index}")).absolute(22.0 * s, (ROW_H - 18.0) * 0.5 * s));
        }
        let title_x = if provider { 56.0 } else if row.icon.is_some() || grouped { 48.0 } else { 22.0 } * s;
        let footer_w = if account { 48.0 * s } else if provider {
            if !connected { 0.0 } else if cw < 250.0 * s { 32.0 * s } else { 108.0 * s }
        } else if row.footer.is_empty() { 0.0 } else { width_of(&row.footer, 11.0 * s) + 22.0 * s + if row.status.is_some() { 12.0 * s } else { 0.0 } };
        let footer_x = cw - footer_w - if row.current { 28.0 * s } else { 0.0 };
        // Conversations read as the sidebar's cards do: the project small on top, the title
        // in the heavier weight under it.
        let card = picker.kind == Kind::Session && !row.description.is_empty();
        let title_y = if card { 21.0 } else if provider || row.description.is_empty() { 13.0 } else { 5.0 } * s;
        item = item.child(text(row.title.clone()).font(sans(14.0 * s, if card { 600.0 } else { 500.0 })).color(rgb(p.fg)).truncate()
            .max_w((footer_x - title_x - 14.0 * s).max(48.0)).absolute(title_x, title_y));
        if card {
            item = item.child(text(row.description.clone()).font(sans(11.5 * s, 400.0)).color(rgb(p.muted)).truncate()
                .max_w((footer_x - title_x - 12.0 * s).max(48.0)).absolute(title_x, 6.0 * s));
        } else if !provider && !row.description.is_empty() {
            item = item.child(text(row.description.clone()).font(sans(12.0 * s, 400.0)).color(rgb(p.muted)).truncate()
                .max_w((footer_x - title_x - 12.0 * s).max(48.0)).absolute(title_x, 25.0 * s));
        }
        if account {
            let default = row.footer == "default";
            if default || index == picker.selected || cfg!(target_os = "ios") {
                let star = el().w(30.0 * s).h(30.0 * s).center().radius(7.0 * s).absolute(cw - 44.0 * s, (ROW_H - 30.0) * 0.5 * s)
                    .child(text(if default { "\u{f04ce}" } else { "\u{f04d2}" }).font(TextStyle::new(16.0 * s, 400.0).family(NERD)).color(rgb(if default { p.yellow } else { p.dim })));
                let id = row.value.clone();
                item = item.child(if default { star.label("Default account") } else {
                    star.key(format!("account-default:{index}")).role("button").label(format!("Make {} the default account", row.title))
                        .cursor(rune::Cursor::Pointer).hover(rgb(p.fg).alpha(0.1)).touch_scroll()
                        .on_press(move |a: &mut App| a.make_default_account(&id))
                });
            }
        } else if connected {
            item = item.child(rune::row().w(footer_w - 18.0 * s).h(row_h).gap(6.0 * s).center_y().absolute(footer_x, 0.0)
                .child(el().grow(1.0))
                .child(el().w(6.0 * s).h(6.0 * s).radius(3.0 * s).fill(rgb(p.green)))
                .child_if(cw >= 250.0 * s, || text("Connected").font(sans(12.0 * s, 500.0)).color(rgb(p.green)).shrink().truncate()));
        } else if !provider && !row.footer.is_empty() {
            if let Some(status) = row.status {
                let color = match status { Status::Good => p.green, Status::Warning => p.yellow, Status::Error => p.red, Status::Muted => p.muted };
                item = item.child(el().w(6.0 * s).h(6.0 * s).radius(3.0 * s).fill(rgb(color)).absolute(footer_x - 12.0 * s, (ROW_H - 6.0) * 0.5 * s));
            }
            item = item.child(text(row.footer.clone()).font(mono(11.0 * s, false)).color(rgb(p.muted)).absolute(footer_x, 15.0 * s));
        }
        let pick = index;
        content = content.child(item
            // Only a moving pointer selects (`onMouseMove`): a row appearing under a resting
            // pointer must not steal the keyboard selection.
            .on_pointer_move(move |a: &mut App, _| {
                if let Some(picker) = a.composer.picker.as_mut().filter(|p| p.selected != pick) { picker.selected = pick; }
            })
            .on_drag(drag_rows(ROW_H * s))
            .on_press_tx(move |a: &mut App, tx: &mut Tx| if tapped(a) { a.accept_picker_row(Some(pick), tx) }));
    }
    if !rows.is_empty() {
        card = card.child(el().key("picker-list").w(cw).h(visible as f32 * row_h).absolute(0.0, header_h)
            .transition(rune::Transition::none()).clip_rounded(0.0).motion(rune::Spring::NONE).child(content));
    }
    if rows.is_empty() && visible > 0 {
        if picker.loading {
            for i in 0..visible {
                let w = (cw - 44.0 * s) * [0.42, 0.6, 0.35][i % 3];
                card = card.child(el().transition(rune::Transition::none()).w(w).h(10.0 * s).radius(5.0 * s).fill(rgb(p.surface)).absolute(22.0 * s, header_h + i as f32 * ROW_H * s + 18.0 * s));
            }
        } else if picker.activity.is_none() {
            card = card.child(text("No results").transition(rune::Transition::none()).instant_changes().font(sans(13.0 * s, 400.0)).color(rgb(p.muted)).absolute(22.0 * s, header_h + (ROW_H - 14.0) * 0.5 * s));
        }
    }

    card = card.child_if(show_rail && !directory, || model_rail::view(app, true, height).absolute(cw, 0.0));
    picker_layer(card.absolute(cx, y), modal, can_modal)
}

fn picker_layer(card: El, modal: bool, dismiss_outside: bool) -> El {
    let scrim = el().key("prompt-picker-scrim").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .transition(rune::Transition::none())
        .fill(if modal { Color::BLACK.alpha(0.4) } else { Color::TRANSPARENT })
        .on_drag(swallow_drag)
        .on_press(|a: &mut App| a.dismiss_prompt_picker());
    let layer = el().key("prompt-picker-layer").transition(rune::Transition::none()).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
    layer.child_if(dismiss_outside, || scrim).child(card)
}

fn connection_strip(app: &App, picker: &Picker, progress: Option<&str>, w: f32, stacked: bool, instructions: Vec<String>) -> El {
    use crate::ui::feather::{view, Icon as F};
    let p = app.pal;
    let s = app.ty.scale();
    let wait = picker.oauth_wait();
    let connected = wait.is_none() && progress.is_none();
    let mcp = app.composer.mcp_server.is_some();
    let (title, mark) = if progress.is_some() {
        if let Some(name) = app.composer.mcp_server.as_ref() {
            (format!("{name} MCP"), row_icon(app, Icon::Mcp(name.clone()), 22.0 * s))
        } else if picker.kind == Kind::Mcp {
            (picker.title.clone(), view(app, F::Server, 22.0, p.blue))
        } else if let Some(provider) = app.composer.connect.as_ref().and_then(|flow| flow.provider.as_ref()) {
            (provider.name.clone(), model_mark(app, &provider.id, &provider.name, 24.0))
        } else { (picker.title.clone(), view(app, F::Globe, 22.0, p.blue)) }
    } else if let Some(name) = app.composer.mcp_server.as_deref() {
        (if connected { format!("{name} MCP connected") } else { format!("Connect {name} MCP") }, view(app, F::Server, 22.0, p.fg))
    } else if let Some(provider) = app.composer.connect.as_ref().and_then(|flow| flow.provider.as_ref()) {
        (if connected { format!("{} connected", provider.name) } else { format!("Sign in to {}", provider.name) }, model_mark(app, &provider.id, &provider.name, 24.0))
    } else { ("Sign in".into(), view(app, F::Globe, 22.0, p.fg)) };
    let top = if stacked { 14.0 } else { 21.0 } * s;
    let action_w = if mcp { 86.0 } else { 141.0 } * s;
    let x = if stacked && connected && mcp { w - action_w - 16.0 * s } else if stacked { 16.0 * s } else if connected { w - action_w - 63.0 * s } else { w - 298.0 * s };
    let icon_only = w < 267.0 * s;
    let copy_w = if icon_only { 34.0 } else { 86.0 } * s;
    let y = if stacked { 74.0 } else { 25.0 } * s;
    let text_w = ((if stacked || progress.is_some() { w - 48.0 * s } else { x }) - 84.0 * s).max(1.0);
    let mut strip = el().w(w).h_full().instant_changes()
        .child(el().w(42.0*s).h(42.0*s).radius(12.0*s).fill(rgb(p.fg).alpha(0.055)).center().absolute(18.0*s, top).child(mark))
        .child(text(title).font(sans(16.0*s, 650.0)).color(rgb(p.fg)).truncate().w(text_w).absolute(74.0*s, top))
        .child(el().key("picker-close").role("button").label(if progress.is_some() { "Close" } else { "Close sign-in" }).cursor(rune::Cursor::Pointer).center()
            .w(32.0*s).h(32.0*s).radius(8.0*s).hover(rgb(p.hover)).absolute(w - 43.0*s, top + 5.0*s)
            .child(view(app, F::Close, 17.0, p.dim)).on_press(|a: &mut App| a.close_prompt_picker()));
    if let Some(message) = progress {
        return strip.child(crate::agent::sidebar::loader(app, p.blue).absolute(75.0*s, top + 27.0*s))
            .child(text(message.to_owned()).font(sans(13.0*s, 500.0)).color(rgb(p.fg).alpha(0.8)).truncate().w((text_w - 18.0*s).max(1.0)).absolute(92.0*s, top + 23.0*s));
    }
    let Some(wait) = wait else {
        let label = if mcp { "Done" } else { "Choose model" };
        let message = if mcp { "Tools are ready to use." } else { "Account ready to use." };
        return strip
            .child(text("\u{f012c}").font(TextStyle::new(15.0*s, 600.0).family(NERD)).color(rgb(p.green)).absolute(74.0*s, top + 23.0*s))
            .child(text(message).font(sans(13.0*s, 500.0)).color(rgb(p.green)).truncate().w((text_w - 18.0*s).max(1.0)).absolute(92.0*s, top + 23.0*s))
            .child(el().key("connection-finish").role("button").label(label).cursor(rune::Cursor::Pointer)
                .w(action_w).h(34.0*s).radius(9.0*s).fill(rgb(p.fg)).center().absolute(x, y)
                .child(text(label).font(sans(13.0*s, 600.0)).color(rgb(p.bg)))
                .on_press(|a: &mut App| a.finish_connection()));
    };
    strip = strip.child(crate::agent::sidebar::loader(app, p.fg).absolute(75.0*s, top + 27.0*s))
        .child(text(wait.status.clone()).font(sans(13.0*s, 500.0)).color(rgb(p.fg).alpha(0.8)).truncate().w((text_w - 18.0*s).max(1.0)).absolute(92.0*s, top + 23.0*s))
        .child(rune::row().key("oauth-copy").role("button").label("Copy sign-in link").cursor(rune::Cursor::Pointer)
            .w(copy_w).h(34.0*s).radius(9.0*s).fill(rgb(p.fg).alpha(0.07)).hover(rgb(p.hover)).center().gap(6.0*s).absolute(x + 149.0*s, y)
            .child(text("\u{f018f}").font(TextStyle::new(14.0*s, 400.0).family(NERD)).color(rgb(p.fg)))
            .child_if(!icon_only, || text("Copy").font(sans(13.0*s, 600.0)).color(rgb(p.fg)))
            .on_press_tx(|a: &mut App, tx: &mut Tx| {
                if let Some(url) = a.composer.picker.as_ref().and_then(Picker::oauth_wait).and_then(|a| a.url.as_ref()) { tx.copy(url.clone()); }
            }))
        .child(rune::row().key("oauth-open").role("button").label("Open browser").cursor(rune::Cursor::Pointer)
            .w(141.0*s).h(34.0*s).radius(9.0*s).fill(rgb(p.fg)).center().gap(8.0*s).absolute(x, y)
            .child(text("Open browser").font(sans(13.0*s, 600.0)).color(rgb(p.bg)))
            .child(view(app, F::External, 14.0, p.bg))
            .on_press(|a: &mut App| {
                if let Some(url) = a.composer.picker.as_ref().and_then(Picker::oauth_wait).and_then(|a| a.url.as_deref()) { super::actions::open_in_browser(url); }
            }));
    for (i, line) in instructions.into_iter().enumerate() {
        strip = strip.child(text(line).font(sans(13.0*s, 400.0)).color(rgb(p.fg)).absolute(18.0*s, y + (48.0 + 18.0*i as f32)*s));
    }
    strip
}

/// A finger (or pointer) dragged over a menu scrolls its rows, a row's height at a time, and
/// never reaches the transcript behind it.
fn drag_rows(row_h: f32) -> impl Fn(&mut App, &mut rune::Drag, &mut Tx) + 'static {
    move |a: &mut App, d: &mut rune::Drag, tx: &mut Tx| {
        let Some(picker) = a.composer.picker.as_mut() else { return };
        if d.phase == rune::Phase::Down { d.data = 0.0; picker.dragged = false; return; }
        if d.dy.abs() > 4.0 { picker.dragged = true; }
        if a.chat_first && d.phase == rune::Phase::Up && !d.cancelled() && picker.dragged {
            tx.blur();
        }
        let steps = ((d.dy - d.data) / row_h.max(1.0)).trunc();
        if steps == 0.0 { return; }
        d.data += steps * row_h;
        picker.scroll(-steps as isize);
        tx.animated();
    }
}

/// A row's press, unless it is the release of a drag that scrolled the list.
fn tapped(a: &mut App) -> bool {
    !a.composer.picker.as_mut().is_some_and(|picker| std::mem::take(&mut picker.dragged))
}

/// A scrim swallows drags, so a pan over the dimmed window does not scroll what is under it.
fn swallow_drag(_: &mut App, _: &mut rune::Drag, _: &mut Tx) {}

/// Providers and favourites on the left, searchable models and reasoning in the middle, and
/// section tabs on the right.
fn model_card(app: &App, picker: &Picker, composer: [f32; 4], [safe_top, safe_right, safe_bottom, safe_left]: [f32; 4]) -> El {
    const STRIP: f32 = super::subagent_models::RAIL_WIDTH;
    const SEARCH_H: f32 = 46.0;
    const SIDE: f32 = 190.0;
    let (p, s) = (app.pal, app.ty.scale());
    // Opened out, the card is a modal in the middle of the window with room for more models.
    let settings = app.chat_first && app.settings.is_some();
    let modal = settings || app.composer.card_modal;
    let footer_h = if settings { 40.0 * s } else if app.chat_first { (66.0 * s).max(50.0) } else { 0.0 };
    let [cx, cy, card_w, _] = if modal {
        let width = app.window[0] - safe_left - safe_right;
        let w = (820.0 * s).min((width - 48.0).max(1.0));
        [safe_left + (width - w) / 2.0, app.window[1] - safe_bottom, w, 0.0]
    } else { model_rail::chat_anchor(app, composer, safe_left, safe_right) };
    let compact = app.chat_first && app.window[0] < 600.0;
    let tabs_h = if compact { 44.0*s } else { 0.0 };
    let rail_w = if compact { 0.0 } else { model_rail::width(s) };
    let cw = (card_w - rail_w).max(1.0);
    let top = if modal { safe_top + 24.0 } else { picker_top(app, safe_top) };
    let usable_bottom = app.window[1] - safe_bottom - 12.0;
    let anchored_bottom = (cy - 6.0 * s).min(usable_bottom);
    let (top, bottom, opens_below) = if app.chat_first && !modal {
        // The New Chat folder bar sits immediately below the composer card.
        let mut edge = cy + composer[3];
        if let Some([_, y, _, h]) = app.rects.get("mobile-composer-folder") {
            if (*y - edge).abs() < 1.0 { edge = y + h; }
        }
        let below = edge + 6.0 * s;
        let minimum = (SEARCH_H + if compact { 2.0 * MODEL_H + 8.0 } else { MODEL_H }) * s + footer_h + tabs_h;
        let above_space = anchored_bottom - top;
        let below_space = usable_bottom - below;
        if above_space.max(below_space) < minimum {
            // Allow the picker to overlap the composer when the keyboard crowds both sides.
            (top, (top + minimum).min(usable_bottom), false)
        } else if below_space > above_space {
            (below, usable_bottom, true)
        } else {
            (top, anchored_bottom, false)
        }
    } else { (top, anchored_bottom, false) };
    let list_space = bottom - top - SEARCH_H * s - footer_h - tabs_h;
    let fit = ((list_space - 8.0 * s) / (MODEL_H * s)).floor().max(2.0) as usize;
    let visible = fit.min(if modal { 11 } else { 7 });
    let list_h = visible as f32 * MODEL_H * s + 8.0 * s;
    let list_h = list_h.min(list_space.max(0.0));
    picker.limit.set(((list_h - 8.0 * s) / (MODEL_H * s)).floor().max(1.0) as usize);
    let body_h = SEARCH_H * s + list_h;
    let height = body_h + footer_h + tabs_h;
    let favorites = app.favorite_models();
    let y = if app.chat_first && modal { (top + (bottom - top - height) / 2.0).max(top) }
        else if modal { ((app.window[1] - height) / 2.0).max(top) }
        else if opens_below { top }
        else if app.chat_first { (bottom - height).max(top) }
        else { (cy - height - 6.0 * s).max(top) };
    let glyph = |g: &'static str, size: f32, color: u32| text(g).font(TextStyle::new(size * s, 400.0).family(NERD)).color(rgb(color));

    // Providers: a mark each, the shown one filled with an accent bar.
    let searching = !picker.query.text.trim().is_empty();
    let shown = picker.provider.as_deref().filter(|_| !searching);
    let mut strip = rune::col().w_full().gap(4.0 * s).items_center();
    // Favourites lead the strip, above a rule.
    let starred = shown == Some(super::actions::FAVORITES);
    strip = strip.child(el().key("model-favorites").w(STRIP * s).h(40.0 * s).center()
        .child(el().w(38.0 * s).h(38.0 * s).radius(10.0 * s).center()
            .fill(if starred { rgb(p.fg).alpha(0.1) } else { Color::TRANSPARENT }).hover(rgb(p.fg).alpha(0.1))
            .child(glyph("\u{f04ce}", 19.0, if starred { p.fg } else { p.dim })))
        .child(el().w(3.0 * s).h(20.0 * s).radius(1.5 * s).fill(if starred { rgb(p.blue) } else { Color::TRANSPARENT }).absolute(STRIP * s - 5.0 * s, 10.0 * s))
        .touch_scroll().on_press(|a: &mut App| a.select_model_provider(super::actions::FAVORITES)))
        .child(el().w(30.0 * s).h(1.0).my(2.0 * s).fill(rgb(p.fg).alpha(0.1)));
    for provider in app.composer.providers.iter().filter(|provider| !provider.models.is_empty()) {
        let on = shown == Some(provider.id.as_str());
        let id = provider.id.clone();
        strip = strip.child(el().key(format!("model-provider:{}", provider.id)).w(STRIP * s).h(40.0 * s).center()
            .child(el().w(38.0 * s).h(38.0 * s).radius(10.0 * s).center()
                .fill(if on { rgb(p.fg).alpha(0.1) } else { Color::TRANSPARENT }).hover(rgb(p.fg).alpha(0.1))
                .opacity(if on { 1.0 } else { 0.6 })
                .child(model_mark(app, &provider.id, &provider.name, 20.0)))
            .child(el().w(3.0 * s).h(20.0 * s).radius(1.5 * s).fill(if on { rgb(p.blue) } else { Color::TRANSPARENT }).absolute(STRIP * s - 5.0 * s, 10.0 * s))
            .touch_scroll().on_press(move |a: &mut App| a.select_model_provider(&id)));
    }
    let strip = rune::col().key("model-providers").w(STRIP * s).h(body_h).py(8.0 * s).gap(4.0 * s).items_center()
        .border_sides([0.0, 1.0, 0.0, 0.0], rgb(p.fg).alpha(0.08))
        .child(rune::col().key("model-provider-scroll").w_full().grow(1.0).min_h(0.0)
            .scroll(rune::ScrollSpec { stick_bottom: false }).blur_after_touch_scroll().child(strip));

    let side_w = if app.chat_first { 0.0 } else { (SIDE * s).min(cw * 0.34) };
    let list_w = (cw - STRIP * s - side_w).max(1.0);
    let close_w = if app.chat_first { 32.0 * s } else { 0.0 };
    let expand_w = close_w;
    let search = el().key("picker-header").w(list_w).h(SEARCH_H * s).min_h(SEARCH_H * s).instant_changes()
        .child(field_background(app, list_w - close_w - expand_w - 10.0 * s).absolute(6.0 * s, 3.0 * s))
        .child(glyph(crate::ui::theme::glyph::SEARCH_LINE, 14.0, p.muted).absolute(16.0 * s, 15.0 * s))
        .child(query_row(app, picker, (list_w - 60.0 * s - close_w - expand_w).max(1.0)).absolute(40.0 * s, 13.0 * s))
        .child_if(app.chat_first && !settings, || el().key("model-card-expand").role("button").label(if modal { "Collapse model selector" } else { "Expand model selector" })
            .w(expand_w).h(SEARCH_H * s).center().absolute(list_w - close_w - expand_w, 0.0)
            .child(glyph(if modal { "\u{f0615}" } else { "\u{f0616}" }, 14.0, p.dim))
            .on_press_tx(App::toggle_picker_modal))
        .child_if(app.chat_first, || el().key("model-card-close").label("Close model selector")
            .w(close_w).h(SEARCH_H * s).center().absolute(list_w - close_w, 0.0)
            .child(glyph("\u{f0156}", 15.0, p.dim)).on_press(|a: &mut App| a.close_prompt_picker()))
        .child(el().w(list_w - 28.0 * s).h(1.5 * s).fill(rgb(p.blue).alpha(0.75)).absolute(14.0 * s, SEARCH_H * s - 2.0 * s));

    // The provider's models, or every match while searching.
    let scroll_key = picker.model_scroll_key();
    let initial_top = picker.top.min(picker.rows().len().saturating_sub(picker.limit.get()));
    let mount_key = scroll_key.clone();
    let mut list = rune::col().key(scroll_key).w(list_w).h(list_h).transition(rune::Transition::none()).motion(rune::Spring::NONE)
        .scroll(rune::ScrollSpec { stick_bottom: false })
        .blur_after_touch_scroll()
        .on_layout_tx(move |a: &mut App, _, tx: &mut Tx| {
            tx.live_only();
            let Some(picker) = &mut a.composer.picker else { return };
            if picker.mounted_model_scroll.as_ref() == Some(&mount_key) { return; }
            picker.mounted_model_scroll = Some(mount_key.clone());
            if initial_top > 0 { tx.scroll_to_y(mount_key.clone(), initial_top as f32 * MODEL_H * s); }
        })
        .child(rune::col().w(list_w).pt(6.0 * s).pb(2.0 * s).growth(rune::GrowthSpec::default())
            .virtual_rows(picker.rows().len(), MODEL_H * s,
                |_: &App, index| format!("picker-row:{index}").into(),
                move |a: &App, index| model_row(a, index, list_w, &favorites)));
    if picker.rows().is_empty() {
        let note = if picker.loading { "Loading models\u{2026}" } else if starred { "No favourites yet. Star a model to keep it here." } else if app.composer.providers.is_empty() { "No providers yet. Open Connect to add one." } else { "No models found" };
        list = list.child(text(note).font(sans(13.0 * s, 400.0)).color(rgb(p.muted)).w((list_w - 36.0 * s).max(1.0)).wrap().absolute(18.0 * s, 16.0 * s));
    }

    // Reasoning: its own column on the right, a row a level, the one in use ticked.
    let model = &app.composer.selection.model;
    let levels = super::catalog::thinking(model, &app.composer.selection.thinking);
    let side = rune::col().key("model-thinking").w(side_w).h(body_h).px(8.0 * s)
        .border_sides([0.0, 0.0, 0.0, 1.0], rgb(p.fg).alpha(0.08))
        .child(rune::row().h(SEARCH_H * s).px(8.0 * s).gap(8.0 * s).center_y()
            .child(text(if model.to_lowercase().contains("claude") { "Thinking" } else { "Reasoning" }).font(sans(13.0 * s, 500.0)).color(rgb(p.dim)).grow(1.0))
            // The corner arrows: open the card out into a modal, or fold it back over the composer.
            .child(el().key("model-card-expand").w(24.0 * s).h(24.0 * s).radius(6.0 * s).center().hover(rgb(p.fg).alpha(0.1))
                .child(glyph(if modal { "\u{f0615}" } else { "\u{f0616}" }, 14.0, p.dim))
                .on_press_tx(App::toggle_picker_modal))
            .child(el().w(22.0 * s).h(22.0 * s).radius(6.0 * s).center().hover(rgb(p.red).alpha(0.15)).child(text("\u{f0156}").font(rune::tok::TextStyle::new(14.0 * s, 400.0).family(crate::ui::theme::NERD)).color(rgb(p.red))).key("model-card-close").on_press(|a: &mut App| a.close_prompt_picker())))
        .child(el().h(1.0).mx(8.0 * s).mb(6.0 * s).fill(rgb(p.fg).alpha(0.08)));
    let mut options = rune::col().w_full();
    let footer = app.chat_first.then(|| {
        if settings {
            return rune::row().w(cw).h(footer_h).px(16.0 * s).center_y().fill(rgb(p.surface))
                .child(text("Select a default model for new chats").font(sans(12.0 * s, 550.0)).color(rgb(p.dim)).truncate());
        }
        let selected = levels.iter().position(|level| level.current).unwrap_or(0);
        let label = levels.get(selected).filter(|_| levels.len() > 1).map(|level| thinking_label(&level.title))
            .unwrap_or_else(|| "Unavailable".into());
        let track = (levels.len() > 1).then(|| {
            let width = (cw - 28.0 * s).max(1.0);
            let thumb = (28.0 * s).min(width);
            let height = 24.0 * s;
            let radius = height / 2.0;
            let inset = thumb / 2.0;
            let travel = width - thumb;
            let last = (levels.len() - 1) as f32;
            let stop = |index| inset + travel * index as f32 / last;
            let center = stop(selected);
            let mut pill = el().w(width).h(height).radius(radius).clip_rounded(radius)
                .fill(rgb(p.fg).alpha(0.12)).border(1.0, rgb(p.fg).alpha(0.16))
                .child(el().w(center).h(height).fill(rgb(p.blue)).absolute(0.0, 0.0));
            let dot = 4.0 * s;
            for index in 0..levels.len() {
                pill = pill.child(el().w(dot).h(dot).radius(dot / 2.0)
                    .fill(if index < selected { Color::WHITE.alpha(0.35) } else { rgb(p.fg).alpha(0.35) })
                    .absolute(stop(index) - dot / 2.0, (height - dot) / 2.0));
            }
            let values: Vec<_> = levels.iter().map(|level| level.value.clone()).collect();
            el().key("model-reasoning-slider").label("Reasoning level").w_full().grow(1.0).center()
                .cursor(rune::Cursor::Pointer).instant_changes()
                .child(el().w(width).h(thumb)
                    .child(pill.absolute(0.0, (thumb - height) / 2.0))
                    .child(el().w(thumb).h(thumb).radius(inset).fill(Color::WHITE)
                        .shadow(1.0 * s, 4.0 * s, Color::BLACK.alpha(0.22)).absolute(center - inset, 0.0)))
                .on_drag(move |a: &mut App, d: &mut rune::Drag, tx: &mut Tx| {
                    if d.cancelled() { tx.live_only(); return; }
                    let index = (((d.x - inset) / (d.w - thumb).max(1.0)).clamp(0.0, 1.0) * last).round() as usize;
                    if a.composer.selection.thinking != values[index] {
                        a.set_thinking(values[index].clone());
                        tx.instant();
                    } else {
                        tx.live_only();
                    }
                })
        });
        rune::col().key("model-reasoning-bar").w(cw).h(footer_h).px(14.0 * s).pt(8.0 * s)
            .border_sides([1.0, 0.0, 0.0, 0.0], rgb(p.fg).alpha(0.08))
            .child(rune::row().w_full().center_y()
                .child(text(if model.to_ascii_lowercase().contains("claude") { "Thinking" } else { "Reasoning" }).font(sans(12.0 * s, 550.0)).color(rgb(p.dim)).grow(1.0))
                .child(text(label).font(sans(12.0 * s, 550.0)).color(rgb(p.fg))))
            .children(track)
    });
    if model.is_empty() {
        options = options.child(text("Pick a model first").font(sans(12.5 * s, 400.0)).color(rgb(p.muted)).mx(8.0 * s).mt(8.0 * s));
    } else if levels.len() < 2 {
        options = options.child(text(levels.first().map(|r| r.description.clone()).unwrap_or_default()).font(sans(12.5 * s, 400.0).lh(18.0 * s)).color(rgb(p.muted)).wrap().mx(8.0 * s).mt(8.0 * s));
    } else {
        for level in levels {
            let value = level.value.clone();
            let name = thinking_label(&level.title);
            options = options.child(rune::row().key(format!("think:{}", level.title)).h(MODEL_H * s - 4.0 * s).px(10.0 * s).radius(8.0 * s).center_y()
                .hover(rgb(p.fg).alpha(0.07))
                .child(text(name).font(sans(14.0 * s, if level.current { 500.0 } else { 400.0 })).color(rgb(if level.current { p.fg } else { p.dim })).grow(1.0))
                .child_if(level.current, || glyph(crate::ui::theme::glyph::CHECK, 12.0, p.fg))
                .touch_scroll().on_press(move |a: &mut App| a.set_thinking(value.clone())));
        }
    }
    let side = side.child(rune::col().key("model-thinking-scroll").w_full().grow(1.0).min_h(0.0)
        .scroll(rune::ScrollSpec { stick_bottom: false }).child(options));

    let card = rune::row().key("prompt-picker").w(card_w).h(height).fill(rgb(p.bg)).radius(RADIUS * s).border(1.0, rgb(p.fg).alpha(0.1))
        .shadow(8.0 * s, 28.0 * s, Color::BLACK.alpha(0.45)).transition(composer_transition(s)).clip_rounded(RADIUS * s)
        .on_press(|_: &mut App| {})
        // The native viewports handle gestures before they reach the card. Block gestures
        // over the other columns from reaching the conversation behind it.
        .on_drag(swallow_drag)
        .on_wheel(|_: &mut App, _, tx: &mut Tx| { tx.live_only(); true })
        .child(rune::col().w(cw).h(height)
            .child_if(compact, || model_rail::tabs(app, false, cw))
            .child(rune::row().w(cw).h(body_h).child(strip).child(rune::col().w(list_w).h(body_h).child(search).child(list))
                .child_if(!app.chat_first, || side))
            .children(footer))
        .child_if(!compact, || model_rail::view(app, false, height));
    if app.chat_first { return chat_picker_layer().child(chat_picker_scrim(app, modal)).child(card.absolute(cx, y)); }
    let scrim = el().key("prompt-picker-scrim").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(if modal { Color::BLACK.alpha(0.4) } else { Color::TRANSPARENT })
        .on_drag(swallow_drag)
        .on_press(|a: &mut App| a.dismiss_prompt_picker());
    el().key("prompt-picker-layer").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).child(scrim).child(card.absolute(cx, y))
}

fn thinking_label(title: &str) -> String {
    match title {
        "xhigh" => "Extra High".into(),
        "none" | "default" => "Default".into(),
        title => {
            let mut name = title.to_owned();
            if let Some(first) = name.get_mut(0..1) { first.make_ascii_uppercase(); }
            name
        }
    }
}

pub(super) fn model_mark(app: &App, provider: &str, name: &str, size: f32) -> El {
    let size = size * app.ty.scale();
    match super::catalog::provider_logo(provider) {
        Some(index) => row_icon(app, Icon::Provider(index), size),
        None => text(name.chars().next().unwrap_or('?').to_uppercase().to_string()).font(sans(size * 0.8, 600.0)).color(rgb(app.pal.fg)),
    }
}

fn model_row(app: &App, index: usize, width: f32, favorites: &[String]) -> El {
    let (p, s) = (app.pal, app.ty.scale());
    let Some(picker) = &app.composer.picker else { return el() };
    let Some(row) = picker.rows().get(index) else { return el() };
    let item = el().w(width).h(MODEL_H * s).transition(rune::Transition::none()).instant_changes();
    if row.header {
        return item.child(text(row.title.clone()).font(sans(11.5 * s, 600.0)).color(rgb(p.dim)).truncate().max_w((width - 36.0 * s).max(1.0)).absolute(18.0 * s, 15.0 * s));
    }
    use crate::ui::feather::{view, Icon as F};
    let selected = index == picker.selected;
    let provider = row.value.split_once('/').map(|(provider, _)| provider).unwrap_or_default();
    // Leave the title room up to the trailing controls, not a fixed desktop-sized gutter.
    let default = app.configured_model() == Some(row.value.as_str());
    let offer_default = selected && !default && row.value.contains('/');
    let compact = width < 330.0 * s;
    let slot = 26.0;
    let action_w = if compact { slot } else { 56.0 };
    let current = row.current && app.settings.is_none();
    let star_right = 42.0 + if current { slot } else { 0.0 };
    let control_y = (MODEL_H - slot) * 0.5 * s;
    let title_right = star_right + 6.0 + if offer_default { action_w } else { 0.0 };
    let badge = default && width > 248.0 * s;
    let mut item = item.child_if(selected, || el().key("picker-highlight").w(width - 16.0 * s).h((MODEL_H - 4.0) * s)
        .radius(8.0 * s).fill(rgb(p.fg).alpha(0.07)).absolute(8.0 * s, 2.0 * s))
        .child(model_mark(app, provider, &row.section, 16.0).absolute(18.0 * s, (MODEL_H - 16.0) * 0.5 * s))
        .child(text(row.title.clone()).font(sans(14.0 * s, 500.0)).color(rgb(p.fg)).truncate()
            .max_w((width - (44.0 + title_right + if badge { 64.0 } else { 0.0 }) * s).max(1.0))
            .absolute(44.0 * s, if default && !badge { 1.0 } else { 10.0 } * s));
    if default {
        let label = text("Default").font(sans(11.0 * s, 600.0)).color(rgb(p.blue));
        item = item.child(if badge {
            el().w(56.0 * s).h(21.0 * s).radius(6.0 * s).center().fill(rgb(p.blue).alpha(0.12)).child(label)
                .absolute(width - (title_right + 56.0) * s, (MODEL_H - 21.0) * 0.5 * s)
        } else { label.absolute(44.0 * s, 20.0 * s) });
    }
    if current {
        item = item.child(el().w(slot * s).h(slot * s).center().absolute(width - 42.0 * s, control_y).child(view(app, F::Check, 16.0, p.dim)));
    }
    if offer_default {
        let model = row.value.clone();
        item = item.child(el().key("make-default").role("button").label("Make default").cursor(rune::Cursor::Pointer)
            .w(action_w * s).h(slot * s).radius(7.0 * s).center().absolute(width - (star_right + action_w) * s, control_y)
            .hover(rgb(p.fg).alpha(0.1)).touch_scroll()
            .child(if compact { view(app, F::Pin, 16.0, p.dim) } else { text("Default").font(sans(12.0 * s, 500.0)).color(rgb(p.dim)) })
            .on_press(move |a: &mut App| a.write_setting("agent.model", serde_json::json!(model))));
    }
    let favorite = favorites.iter().any(|model| model == &row.value);
    if favorite || selected {
        let model = row.value.clone();
        item = item.child(el().key("star").w(slot * s).h(slot * s).radius(7.0 * s).center().absolute(width - star_right * s, control_y)
            .hover(rgb(p.fg).alpha(0.1)).touch_scroll()
            .child(view(app, if favorite { F::StarFilled } else { F::Star }, 16.0, if favorite { p.yellow } else { p.dim }))
            .on_press(move |a: &mut App| a.toggle_favorite_model(&model)));
    }
    item.touch_scroll()
        .on_pointer_move(move |a: &mut App, _| { if let Some(picker) = a.composer.picker.as_mut().filter(|p| p.selected != index) { picker.selected = index; } })
        .on_press_tx(move |a: &mut App, tx: &mut Tx| a.accept_picker_row(Some(index), tx))
}

pub(super) fn field_background(app: &App, width: f32) -> El {
    let s = app.ty.scale();
    el().w(width.max(1.0)).h(FIELD_H * s).radius(9.0 * s).fill(rgb(app.pal.surface)).border(1.0, rgb(app.pal.border))
}

/// The header's query row: the composer's own text for `/`, else this picker's field.
pub(super) fn query_row(app: &App, picker: &Picker, width: f32) -> El {
    let p = app.pal;
    let s = app.ty.scale();
    if picker.mention.is_some() {
        return text(if picker.query.text.is_empty() { "Type a skill name".into() } else { format!("${}", picker.query.text) })
            .font(sans(13.5 * s, 400.0)).color(rgb(p.blue)).w(width).truncate();
    }
    if picker.kind == Kind::Slash {
        let query = app.active_tab().draft.text.trim_start_matches('/').to_owned();
        return if query.is_empty() {
            text(picker.placeholder.clone()).font(sans(13.5 * s, 400.0)).color(rgb(p.muted)).ml(5.0 * s)
        } else {
            text(query).font(sans(13.5 * s, 400.0)).color(rgb(p.fg))
        };
    }
    let hint = picker.kind == Kind::ConnectLabel && picker.query.text.is_empty();
    let placeholder = if matches!(picker.kind, Kind::Connect | Kind::Model) && width < 160.0 * s { "Search" } else { &picker.placeholder };
    let mut input = rune::text_input(&picker.query, sans(if hint { 13.0 } else { 16.0 } * s, 400.0))
        // Keys through this field (list arrows, wheel-free navigation) commit animated: without
        // it Rune lands every change in the commit at once, cutting the slides mid-list.
        .animate_edit_layout()
        .key("prompt-picker-query")
        .caret(if app.chat_first { rgb(p.fg) } else { Color::TRANSPARENT }, crate::ui::cursor::selection(app))
        .placeholder(if app.chat_first && picker.query.focused { format!(" {placeholder}") } else { placeholder.to_owned() }, rgb(if hint { p.dim } else { p.muted }))
        .color(rgb(p.fg)).w(width)
        .on_edit(|a: &mut App| match &mut a.composer.picker {
            Some(picker) => &mut picker.query,
            None => &mut a.dismissed_picker_query,
        })
        .on_input_change(|a: &mut App, _: &mut Tx| {
            if let Some(picker) = a.composer.picker.as_mut() { let q = picker.query.text.clone(); picker.set_query(&q); }
            a.sync_subagent_models();
            a.directory_query_changed();
        })
        .on_input_key(|a: &mut App, e: &rune::KeyEvent, tx: &mut Tx| a.picker_key(e, tx))
        .on_submit(|a: &mut App, tx: &mut Tx| a.accept_picker_row(None, tx));
    if app.chat_first && picker.kind == Kind::Model { input = input.single_line(); }
    if picker.kind == Kind::ConnectSecret { input = input.secure(); }
    input
}

/// The selected model's provider mark, for the composer's model chip (`ProviderLogo`).
pub fn provider_mark(app: &App, size: f32) -> El {
    let provider = app.composer.selection.model.split_once('/').map(|(p, _)| p).unwrap_or_default();
    match super::catalog::provider_logo(provider) {
        Some(index) => row_icon(app, Icon::Provider(index), size),
        None => el(),
    }
}

/// A provider's mark by its id, for surfaces outside the composer (the conversations panel).
pub fn provider_mark_for(app: &App, provider: &str, size: f32) -> Option<El> {
    super::catalog::provider_logo(provider).map(|index| row_icon(app, Icon::Provider(index), size))
}

fn row_icon(app: &App, icon: Icon, size: f32) -> El {
    match icon {
        Icon::Mcp(name) => crate::agent::mcp::view(app, &name, &app.composer.mcp_status[&name], size),
        Icon::Provider(index) => {
            let image = app.images.as_ref().and_then(|images| app.composer.logos.image(images, index, logos::color(index, app.pal)));
            match image {
                Some(image) => el().w(size).h(size).pixels(image.pixels()),
                None => el().w(size).h(size),
            }
        }
        // The `+` mark: two bars, two thirds of the box long, a ninth thick.
        Icon::Glyph("+") => {
            let (length, stroke) = (size * 2.0 / 3.0, size / 9.0);
            el().w(size).h(size)
                .child(el().w(length).h(stroke).fill(rgb(app.pal.fg)).absolute((size - length) / 2.0, (size - stroke) / 2.0))
                .child(el().w(stroke).h(length).fill(rgb(app.pal.fg)).absolute((size - stroke) / 2.0, (size - length) / 2.0))
        }
        Icon::Glyph(glyph) => text(glyph).font(TextStyle::new(size, 400.0).family(NERD)).color(rgb(app.pal.fg)),
    }
}

fn linear(c: [f32; 4]) -> Color {
    let f = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
    Color { r: f(c[0]), g: f(c[1]), b: f(c[2]), a: c[3] }
}

/// The playing skit over the transcript, above the composer.
pub fn effect_layer(app: &App) -> El {
    let (Some(running), Some(&pane), Some(&composer)) = (app.composer.effect.as_ref(), app.rects.get(&format!("agent-area:{}", app.active_tab().id)), app.rects.get(&format!("composer-card:{}", app.active_tab().id))) else { return el() };
    let s = app.ty.scale();
    let rect = effects::scene_rect(pane, composer[1], s);
    let frame = effects::draw(running.effect, rect, running.elapsed(), s, &effects::Theme::new(app.pal));
    let [ox, oy, w, h] = rect;
    let mut shape = Shape::new().view_box(w, h);
    let (mut under, mut over) = (Vec::new(), Vec::new());
    for op in frame.ops {
        match op {
            Op::Rect([x, y, rw, rh], color) => {
                let (x, y) = (x - ox, y - oy);
                shape = shape.fill(vec![[x, y], [x + rw, y], [x + rw, y + rh], [x, y + rh]], linear(color));
            }
            Op::Rounded([x, y, rw, rh], radius, color) => {
                under.push(el().w(rw).h(rh).radius(radius).fill(linear(color)).absolute(x - ox, y - oy));
            }
            Op::Text { at: [x, y], text: t, size, color } => {
                over.push(text(t).font(mono(size, true)).color(linear(color)).absolute(x - ox, y - oy));
            }
        }
    }
    // Rounded props (throne, puddle, bubble) under the pixels; notes and grawlix over them.
    let mut layer = el().key("slash-effect").w(w).h(h).clip_rounded(0.0).absolute(ox, oy);
    for prop in under { layer = layer.child(prop); }
    layer = layer.child(canvas(shape).w(w).h(h).absolute(0.0, 0.0));
    for label in over { layer = layer.child(label); }
    layer
}
