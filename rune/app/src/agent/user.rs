//! A user message (`view/user_input.rs`, `render_user_message`): an Apple-blue capsule hugging
//! the right edge, white 13.5 pt text (one line centred), a curved tail at its lower right, and
//! the sender's presence orb in a lane beside the tail.

use crate::app::App;
use super::sender::BubbleSender;
use rune::{Color, El, Shape, canvas, col, row, text};

const ORB: f32 = 28.0;
const PAD_Y: f32 = 11.0;
const TAIL_H: f32 = 8.0;
const LINE_H: f32 = 19.0;
const FONT: f32 = 13.5;
/// Apple #007AFF.
pub(super) const BLUE: u32 = 0x007aff;

fn avatar_lane(width: f32, s: f32) -> f32 { ((ORB + 16.0) * s).min(width.max(0.0) * 0.4) }

pub(super) fn neo_column(width: f32, s: f32) -> f32 {
    (width - 2.0 * crate::ui::neo::REPLY_LANE * s).max(1.0)
}

/// Leave an incoming-message gutter on desktop widths; relax it on narrow panes.
pub(super) fn max_width(width: f32, s: f32) -> f32 {
    let width = width.max(0.0);
    (width * 0.8).max((width - 8.0 * s).max(0.0).min(320.0 * s)).min((width - avatar_lane(width, s)).max(0.0))
}

fn pad_x(width: f32, s: f32) -> f32 { (12.0 * s).min(max_width(width, s) * 0.2) }

/// The tail's two edges at `t` in 0..=1: the outside leaves the bubble's right side, the
/// underside leaves its bottom; both meet at the short down-right tip.
fn tail_edges(right: f32, bottom: f32, s: f32, t: f32) -> [[f32; 2]; 2] {
    let cubic = |p: [[f32; 2]; 4]| {
        let u = 1.0 - t;
        let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
        let (x, y) = (0..4).fold((0.0, 0.0), |(x, y), i| (x + p[i][0] * w[i], y + p[i][1] * w[i]));
        [right + x * s, bottom + y * s]
    };
    [
        cubic([[0.0, -22.0], [0.0, -6.0], [0.0, 1.5], [3.0, 5.0]]),
        cubic([[-22.0, 0.0], [-10.0, 0.0], [-8.0, 5.0], [3.0, 5.0]]),
    ]
}

pub(super) fn tail(s: f32, color: Color) -> El {
    tail_patch(s, color, false)
}

pub(super) fn reply_tail(s: f32, color: Color) -> El {
    tail_patch(s, color, true).pin(Some(-3.0 * s), None, None, Some(-5.0 * s))
}

/// Reflect the same lower-corner patch toward the speaker's avatar.
fn tail_patch(s: f32, color: Color, left: bool) -> El {
    const STEPS: usize = 32;
    let (w, h) = (25.0 * s, 27.0 * s);
    let (right, bottom) = (22.0 * s, 22.0 * s);
    let mut points = vec![[0.0, 0.0]];
    points.extend((0..=STEPS).map(|i| tail_edges(right, bottom, s, i as f32 / STEPS as f32)[0]));
    points.extend((0..=STEPS).rev().map(|i| tail_edges(right, bottom, s, i as f32 / STEPS as f32)[1]));
    if left {
        for point in &mut points { point[0] = w - point[0]; }
    }
    canvas(Shape::new().view_box(w, h).fill(points, color)).w(w).h(h)
}

/// The full-width row for one user message in a `width` point column.
pub fn view(app: &App, entry: &neoism_protocol::agent::HistoryMessage, width: f32) -> El {
    let sid = app.active_session().unwrap_or_default();
    sent(app, entry, width, &sid, app.bubble_sender(&sid, entry))
}

pub(super) fn sent(app: &App, entry: &neoism_protocol::agent::HistoryMessage, width: f32, sid: &str, sender: BubbleSender<'_>) -> El {
    bubble(app, entry, width, sid, sender, None)
}

pub(super) fn failed(app: &App, entry: &neoism_protocol::agent::HistoryMessage, width: f32, sid: &str, failure: super::delivery::Failure, sender: BubbleSender<'_>) -> El {
    let s = app.ty.scale();
    let lane = if app.is_neo() { crate::ui::neo::REPLY_LANE * s } else { avatar_lane(width, s) };
    let red = crate::ui::theme::rgb(if crate::ui::theme::is_dark(app.pal.bg) { 0xff625b } else { 0xc51f1a });
    let (session, id) = (sid.to_owned(), entry.id.clone());
    let alert = row().key(format!("delivery:{id}")).role("button").label(format!("{}. Message options", failure.label()))
        .w(44.0).h(44.0).center().cursor(rune::Cursor::Pointer)
        .child(row().w(21.0).h(21.0).radius(10.5).border(2.0, red).center()
            .child(text("!").font(app.ty.sans(15.0 / s, 700.0)).color(red)))
        .on_press(move |a: &mut App| a.delivery_options(&session, &id));
    col().w_full().items_end().child(bubble(app, entry, width, sid, sender, Some(alert)))
        .child(row().pr(lane).child(text(failure.label()).font(app.ty.sans(12.0, 600.0)).color(red)))
}

fn bubble(app: &App, entry: &neoism_protocol::agent::HistoryMessage, width: f32, sid: &str, sender: BubbleSender<'_>, alert: Option<El>) -> El {
    let neo = super::neo_message(entry);
    let (id, message, attachments) = (entry.id.as_str(), entry.text.as_str(), entry.attachments.as_slice());
    let s = app.ty.scale();
    let blue = crate::ui::theme::rgb(BLUE);
    let personal = app.is_neo();
    let (lane, max_w) = if personal {
        (crate::ui::neo::REPLY_LANE * s, neo_column(width, s))
    } else { (avatar_lane(width, s), max_width(width, s)) };
    let pad = pad_x(width, s).min(max_w * 0.2);
    let radius = 22.0 * s;
    let strip = super::attach::message_strip(app, sid, id, attachments, max_w.max(1.0));
    let message = if strip.is_some() {
        super::attach::display_attachment_text(message, attachments.iter().any(|a| a.mime.starts_with("image/")), attachments.iter().any(super::pdf::is_pdf))
    } else { message.to_owned() };
    // A decoded image can change size after mounting. Keep a definite wrapping width and
    // do not let its caption shrink vertically or inherit animated layout changes.
    let mut content = col().w(max_w).items_end().gap(8.0 * s).instant_changes();
    if neo {
        content = content.child(text(app.neo_lights.name.clone()).font(app.ty.sized(12.0))
            .color(crate::ui::theme::rgb(app.pal.fg)).max_w(max_w).max_lines(1));
    }
    if let Some(strip) = strip { content = content.child(strip); }
    if !message.is_empty() || attachments.is_empty() {
        // A reply leads with what it answers (`> …` lines): shown as an inset chip, then the text.
        let (quoted, message) = split_reply(&message);
        // Keep the tail's square root clear of the lower-left curve, even for a single glyph.
        let mut body = col().min_w((2.0 * radius).min(max_w)).max_w(max_w)
            .px(pad).py(PAD_Y * s).gap(8.0 * s).radius(radius).fill(blue);
        let font = app.ty.chat_sized(FONT).lh(LINE_H * s);
        let inner_width = (max_w - 2.0 * pad).max(1.0);
        let wrapped = personal && (quoted.is_some() || message.contains('\n')
            || rune::text::measure(&message, &[], font, None).0 > inner_width);
        if wrapped { body = body.w(max_w); }
        else if quoted.is_none() { body = body.items_center(); }
        if let Some(quoted) = quoted {
            // The chip is as wide as its text needs, never wider than the bubble's own text column.
            let inner = (max_w - 2.0 * pad - 20.0 * s).max(1.0);
            body = body.child(col().max_w(inner + 20.0 * s).px(10.0 * s).py(6.0 * s).radius(10.0 * s).fill(Color::BLACK.alpha(0.22)).clip_rounded(10.0 * s)
                .child(text(quoted).max_w(inner).font(app.ty.chat_sized(FONT * 0.93).lh(LINE_H * 0.95 * s)).color(Color::WHITE.alpha(0.78)).wrap_anywhere().max_lines(3)));
        }
        let body = body
            .child(text(message).max_w(inner_width)
            .font(font).color(Color::WHITE).wrap_anywhere()
            // White over the blue bubble: the accent highlight would vanish into it.
            .selectable(true).selection_color(Color::WHITE.alpha(0.3)));
        content = content.child(col().max_w(max_w)
            .child(tail(s, blue).pin(None, None, Some(-3.0 * s), Some(-5.0 * s)))
            .child(body));
    }
    let orb = if personal { crate::ui::neo::REPLY_AVATAR * s } else { (ORB * s).min(lane * 0.7) };
    if let Some(alert) = alert {
        return row().w_full().justify_end().items_end().pb(TAIL_H * s).child(content)
            .child(row().w(lane).h(orb).child(alert.pin(None, None, Some((orb - 44.0) / 2.0), Some((orb - 44.0) / 2.0))));
    }
    let (name, portrait) = if neo {
        (app.neo_lights.name.as_str(), crate::ui::neo::portrait(app, orb, app.neo_lights.look, false))
    } else {
        let BubbleSender { own, label, seed, gold } = sender;
        let portrait = match app.senders.photo.as_ref().filter(|_| own) {
            Some((photo, _)) => rune::el().w(orb).h(orb).radius(orb / 2.0).clip_rounded(orb / 2.0)
                .child(rune::el().w(orb).h(orb).pixels(photo)),
            None => app.orbs.view_with_palette(seed, orb, gold),
        };
        (label, portrait)
    };
    let tip = row().px(8.0 * s).h(22.0 * s).center_y().radius(6.0 * s)
        .fill(app.surface(app.pal.bg)).border(1.0, crate::ui::theme::rgb(app.pal.border))
        .child(text(name.to_owned()).font(app.ty.sized(12.0)).color(crate::ui::theme::rgb(app.pal.fg))
            .max_w((width - 16.0 * s).max(1.0)).max_lines(1))
        .pin(None, Some(orb + 5.0 * s), Some(0.0), None).raise().inert().group_opacity(0.0, 1.0);
    row().w_full().justify_end().items_end().pb(TAIL_H * s)
        .child(content)
        .child(row().w(lane).justify_end().child(portrait.key(format!("sender:{id}")).label(name.to_owned()).hover_group().child(tip)))
}

/// A sent reply's quote and its own text: the leading `> ` lines, then the rest.
fn split_reply(message: &str) -> (Option<String>, String) {
    let mut quoted = Vec::new();
    let mut rest = message;
    while let Some(line) = rest.strip_prefix("> ") {
        let (line, after) = line.split_once('\n').unwrap_or((line, ""));
        quoted.push(line);
        rest = after;
    }
    let rest = rest.trim_start_matches('\n');
    if quoted.is_empty() || rest.is_empty() { return (None, message.to_owned()); }
    (Some(quoted.join(" ")), rest.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_splits_into_its_quote_and_text() {
        assert_eq!(split_reply("> Six seveeen\n\nhi"), (Some("Six seveeen".into()), "hi".into()));
        assert_eq!(split_reply("> a\n> b\n\nc\nd"), (Some("a b".into()), "c\nd".into()));
        assert_eq!(split_reply("plain > text"), (None, "plain > text".into()));
        assert_eq!(split_reply("> only a quote"), (None, "> only a quote".into()));
    }

    #[test]
    fn widths_follow_the_original_rules() {
        let s = 1.0;
        assert_eq!(avatar_lane(600.0, s), 44.0);
        assert_eq!(max_width(600.0, s), 480.0);
        assert_eq!(max_width(200.0, s), 156.0, "narrow panes keep the avatar lane");
        assert_eq!(pad_x(600.0, s), 12.0);
    }

    #[test]
    fn tail_runs_from_both_roots_to_one_tip() {
        let root = tail_edges(100.0, 50.0, 1.0, 0.0);
        assert_eq!(root, [[100.0, 28.0], [78.0, 50.0]]);
        let tip = tail_edges(100.0, 50.0, 1.0, 1.0);
        assert_eq!(tip[0], tip[1]);
    }
}
