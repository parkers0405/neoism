use super::layout::{
    estimate_message_height, from_state_cache, into_state_cache,
    prepared_message_tool_diff_sections, timeline_message_visibility,
    timeline_row_range_for_source_range, timeline_row_range_intersects_viewport,
    visible_timeline_row_range,
};
use super::read_group::read_tool_group_at;

use super::*;

#[test]
fn question_rail_has_actual_count_and_scaled_centered_pitch() {
    for s in [0.75, 1.0, 1.5, 2.0] {
        for count in [2, 7, 23, 101] {
            let rail = super::render::timeline_scroll_rail_geometry(
                [400.0 * s, 40.0 * s, 20.0 * s, 300.0 * s], s, count,
            ).unwrap();
            assert_eq!(rail.tick_count, count);
            let height = ((count - 1) as f32 * 8.0 * s).min(296.0 * s);
            assert!((rail.track[3] - height).abs() < 0.001);
            assert!((rail.track[1] + rail.track[3] * 0.5 - 190.0 * s).abs() < 0.001);
        }
        for count in [0, 1] {
            assert!(super::render::timeline_scroll_rail_geometry(
                [400.0 * s, 40.0 * s, 20.0 * s, 300.0 * s], s, count,
            ).is_none());
        }
    }
}

#[test]
fn question_rail_never_changes_chat_width_or_covers_it_even_when_hovered() {
    use super::render::timeline_scroll_rail_geometry;
    for s in [0.75, 1.0, 1.5, 2.0] {
        for width in [320.0, 519.0, 520.0, 960.0, 1200.0, 2000.0] {
            let pane = [20.0 * s, 40.0 * s, width * s, 300.0 * s];
            let (x, w) = super::super::layout::chat_column(pane, s);
            let right = x + w;
            let rail = timeline_scroll_rail_geometry(
                [right, pane[1], pane[0] + pane[2] - right, pane[3]], s, 23,
            ).unwrap();
            assert!(rail.track[0] >= right);
            assert!(rail.track[0] <= right + 8.0 * s);
            for index in 0..rail.tick_count {
                let normal = rail.tick_rect(index, None);
                let hover = rail.tick_rect(index, Some(index));
                assert!(normal[0] > right);
                assert_eq!(normal[0], hover[0]);
                assert!((normal[2] * 3.0 - hover[2]).abs() < 0.001);
                assert!(hover[0] + hover[2] <= pane[0] + pane[2] + 0.001);
                assert!(hover[1] >= pane[1]);
                assert!(hover[1] + hover[3] <= pane[1] + pane[3] + 0.001);
                assert_eq!(
                    rail.hovered_tick(Some((hover[0] + hover[2] * 0.5, hover[1] + hover[3] * 0.5))),
                    Some(index),
                );
            }
            assert_eq!(rail.hovered_tick(None), None);
            assert_eq!(rail.hovered_tick(Some((right - 1.0, rail.track[1]))), None);
            assert_eq!(rail.hovered_tick(Some((pane[0] + pane[2] + 1.0, rail.track[1]))), None);
            assert_eq!(rail.hovered_tick(Some((f32::NAN, rail.track[1]))), None);
            assert_eq!(rail.hovered_tick(Some((rail.track[0], rail.track[1] - 1.0))), None);
            let padding = if width < 520.0 { 16.0 } else { 40.0 };
            assert!((w - (width - padding).min(960.0) * s).abs() < 0.001);
        }
    }
}

#[test]
fn question_rail_fisheye_keeps_all_questions_in_narrow_short_gutters() {
    let rail = super::render::timeline_scroll_rail_geometry(
        [400.0, 0.0, 8.0, 28.0], 1.0, 100,
    ).unwrap();
    assert_eq!(rail.tick_count, 100);
    let full = rail.tick_rect(50, Some(50))[2];
    for (index, ratio) in [(50, 1.0), (49, 2.0 / 3.0), (48, 5.0 / 12.0), (47, 1.0 / 3.0)] {
        assert!((rail.tick_rect(index, Some(50))[2] / full - ratio).abs() < 0.001);
    }
}

#[test]
fn question_targets_use_projected_users_and_final_assistant() {
    let messages = vec![
        NeoismAgentMessage::user("hidden"),
        NeoismAgentMessage::user("first").with_id("q1"),
        NeoismAgentMessage::assistant("interim"),
        NeoismAgentMessage::assistant("final"),
        NeoismAgentMessage::user("second").with_id("q2"),
        NeoismAgentMessage::assistant("last"),
    ];
    let rows = vec![
        layout_row(1, 0.0, 20.0), layout_row(2, 30.0, 20.0),
        layout_row(3, 60.0, 20.0), layout_row(4, 90.0, 20.0),
        layout_row(5, 120.0, 20.0),
    ];
    let targets = super::render::question_targets(&rows, &messages);
    assert_eq!(targets.len(), 2);
    assert_eq!(targets[0].message_id, "q1");
    assert_eq!(targets[0].source_index, 1);
    assert_eq!(targets[0].assistant_source_index, Some(3));
    assert_eq!(targets[1].top, 90.0);
    assert_eq!(targets[1].assistant_source_index, Some(5));
    assert!(Rc::ptr_eq(&targets, &targets.clone()));
}

#[test]
fn question_preview_is_plain_safe_compact_and_bounded_before_parsing() {
    use super::render::compact_question_preview;
    assert_eq!(
        compact_question_preview("# Title\n\n**bold** and `code`\n\n- item"),
        "Title bold and code item",
    );
    let safe = compact_question_preview("<div>Hello</div><script>secret()</script><!-- hidden -->");
    assert!(safe.contains("Hello"));
    assert!(!safe.contains("secret"));
    assert!(!safe.contains("hidden"));
    assert!(!safe.contains('<'));
    assert_eq!(compact_question_preview(&"界".repeat(2000)).chars().count(), 1500);
    assert_eq!(compact_question_preview("pre**bold**post and ~~old~~"), "preboldpost and old");
    assert_eq!(compact_question_preview("| a | b |\n|---|---|\n| c | d |"), "a b c d");
}

#[test]
fn question_preview_measurement_wraps_and_truncates_the_user_message() {
    use super::render::{question_preview_lines, question_user_preview};
    let measure = |text: &str| text.chars().count() as f32;
    let text = "a user message with words that must wrap and eventually truncate";
    let user = question_preview_lines(text, 12.0, 1, measure);
    assert_eq!(user.len(), 1);
    assert!(user[0].ends_with('…'));
    let wrapped = question_preview_lines(text, 12.0, 4, measure);
    assert_eq!(wrapped.len(), 4);
    assert!(wrapped.last().unwrap().ends_with('…'));
    assert!(wrapped.iter().all(|line| measure(line) <= 12.0));
    assert!(question_preview_lines(text, 12.0, 0, measure).is_empty());
    let unicode = question_preview_lines("界界界界界界界界界界", 4.0, 2, measure);
    assert_eq!(unicode, vec!["界界界界", "界界界…"]);
    assert_eq!(question_user_preview("", true), "Image attachment");
    assert_eq!(question_user_preview(" ", false), "User question");
    assert_eq!(question_user_preview("![diagram](file.png)", true), "diagram");
}

#[test]
fn question_hover_is_a_fitted_blue_user_bubble_without_answer_text() {
    use super::render::{build_question_preview, timeline_scroll_rail_geometry, render_timeline_scrollbar_with};
    use crate::panels::agent_pane::question_rail::TimelineQuestionTarget;
    use crate::primitives::paint_record::{PaintCommand, RecordingPainter};
    let mut painter = RecordingPainter::new("monospace", 400, vec![]);
    let target = TimelineQuestionTarget { source_index: 0, message_id: "q".into(), top: 0.0, assistant_source_index: Some(1) };
    let messages = vec![NeoismAgentMessage::user("Tell me a joke"), NeoismAgentMessage::assistant("ANSWER MUST NOT APPEAR")];
    for s in [0.75, 1.0, 2.0] {
        for width in [96.0, 320.0] {
            painter.begin_frame();
            let pane_rect = [0.0, 0.0, width * s, 100.0 * s];
            let mut rail = timeline_scroll_rail_geometry([width * s, 0.0, 20.0 * s, 100.0 * s], s, 2).unwrap();
            let preview = build_question_preview(&mut painter, &target, &messages, pane_rect, &rail, 0, s).unwrap();
            assert_eq!(preview.user.join(" "), "Tell me a joke");
            assert!(preview.rect[2] < pane_rect[2]);
            let bounds = preview.rect;
            rail.preview = Some(preview);
            render_timeline_scrollbar_with(&mut painter, &mut NeoismAgentPane::default(), &IdeTheme::default(), s, Some(&rail));
            let commands = painter.commands();
            let blue = [0.0, 122.0 / 255.0, 1.0, 1.0];
            assert!(commands.iter().any(|command| matches!(command, PaintCommand::Rect {color,radii,layer,..} if *color==blue && radii[0]>0.0 && *layer>=2)));
            assert!(commands.iter().any(|command| matches!(command, PaintCommand::Polygon {color,layer,..} if *color==blue && *layer==3)));
            for command in commands {
                match command {
                    PaintCommand::Text {text,color,layer,..} => {
                        assert!(!text.contains("ANSWER"));assert_eq!(color,[255;4]);assert_eq!(layer,3);
                    }
                    PaintCommand::Polygon {points,..} => for (x,y) in points {
                        assert!(x>=bounds[0] && x<=bounds[0]+bounds[2]);
                        assert!(y>=bounds[1] && y<=bounds[1]+bounds[3]);
                    },
                    _ => {}
                }
            }
        }
    }
}

#[test]
fn question_targets_ignore_reasoning_tool_system_and_trailing_unanswered_question() {
    let mut tool = NeoismAgentMessage::assistant("tool output");
    tool.kind = NeoismAgentMessageKind::Tool;
    let mut system = NeoismAgentMessage::assistant("system output");
    system.kind = NeoismAgentMessageKind::System;
    let messages = vec![
        NeoismAgentMessage::user("question"),
        NeoismAgentMessage::assistant("interim"),
        NeoismAgentMessage::reasoning("thinking"),
        NeoismAgentMessage::assistant("final answer"),
        tool,
        system,
        NeoismAgentMessage::user("unanswered"),
    ];
    let rows: Vec<_> = (0..messages.len())
        .map(|i| layout_row(i, i as f32 * 30.0, 20.0))
        .collect();
    let targets = super::render::question_targets(&rows, &messages);
    assert_eq!(targets.len(), 2);
    assert_eq!(targets[0].assistant_source_index, Some(3));
    assert_eq!(targets[1].assistant_source_index, None);
}

#[test]
fn question_preview_extends_left_clamps_inside_pane_and_masks_hits() {
    use super::render::{question_preview_rect, timeline_scroll_rail_geometry};
    for s in [0.75, 1.0, 1.5, 2.0] {
        let pane = [20.0 * s, 40.0 * s, 320.0 * s, 100.0 * s];
        let rail = timeline_scroll_rail_geometry(
            [340.0 * s, 40.0 * s, 8.0 * s, 100.0 * s], s, 40,
        ).unwrap();
        for index in [0, 20, 39] {
            let r = question_preview_rect(pane, rail.track, index, 40, 84.0 * s, s).unwrap();
            assert!(r[0] >= pane[0]);
            assert!(r[1] >= pane[1]);
            assert!(r[0] + r[2] < rail.track[0]);
            assert!(r[0] + r[2] <= pane[0] + pane[2]);
            assert!(r[1] + r[3] <= pane[1] + pane[3] + 0.001);
            let paint = TimelinePaintRegion { viewport: pane, occlusion_rects: vec![r] };
            assert!(!paint.contains(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5));
            assert!(paint.contains(pane[0] + s, r[1] + r[3] * 0.5), "the preview masks its rectangle, not the whole text row");
        }
    }
}


#[test]
fn floating_paint_preserves_scroll_metrics_and_following_activity_reservation() {
    use super::render::{activity_geometry, body_paint_clip};
    let metrics = [10.0, 30.0, 400.0, 300.0];
    let paint = [10.0, 30.0, 400.0, 440.0];
    for following in [false, true] {
        for status_h in [0.0, 72.0] {
            let geometry =
                activity_geometry(metrics, 1800.0, status_h, 18.0, 1.0, following, 800.0);
            let original_status = geometry.status_rect;
            let original_max = (geometry.content_h - metrics[3]).max(0.0);
            let body = body_paint_clip(&geometry, paint, following, status_h);
            assert_eq!(geometry.status_rect, original_status);
            assert_eq!(body[..3], metrics[..3]);
            if following && status_h > 0.0 {
                assert!(body[3] >= geometry.body_clip[3] + 5.0);
                assert!(body[1] + body[3] < geometry.status_rect[1]);
            } else {
                assert_eq!(body[3], paint[3]);
            }
            let mut pane = NeoismAgentPane::default();
            AgentTimelinePane::set_timeline_metrics(
                &mut pane,
                metrics,
                geometry.content_h,
                metrics[3],
                0.0,
                1.0,
            );
            let before = pane.timeline_scrollbar_state().unwrap();
            pane.set_timeline_paint_region(TimelinePaintRegion {
                viewport: paint,
                occlusion_rects: Vec::new(),
            });
            let after = pane.timeline_scrollbar_state().unwrap();
            assert_eq!(before.1, after.1);
            assert_eq!(after.2, metrics[3]);
            assert_eq!((after.1 - after.2).max(0.0), original_max);
        }
    }
}

#[test]
fn floating_paint_materializes_rows_below_metrics_without_moving_origin() {
    use super::render::{activity_geometry, body_paint_clip};
    let rows = vec![
        layout_row(0, 0.0, 60.0),
        layout_row(1, 110.0, 60.0),
        layout_row(2, 230.0, 60.0),
    ];
    let metrics = [20.0, 40.0, 400.0, 100.0];
    let paint = [20.0, 40.0, 400.0, 220.0];
    let geometry = activity_geometry(metrics, 290.0, 0.0, 18.0, 1.0, false, 0.0);
    let body = body_paint_clip(&geometry, paint, false, 0.0);
    assert_eq!(visible_timeline_row_range(&rows, 0.0, metrics[3]), 0..1);
    assert_eq!(visible_timeline_row_range(&rows, 0.0, body[3]), 0..2);
    assert_eq!(body[1], metrics[1]);
    let virtual_rows = super::layout::timeline_virtual_row_measurements(&rows, 18.0);
    let mut pane = NeoismAgentPane::default();
    pane.messages = vec![
        NeoismAgentMessage::assistant("first").with_id("a"),
        NeoismAgentMessage::assistant("below old clip").with_id("b"),
        NeoismAgentMessage::assistant("later").with_id("c"),
    ];
    pane.sync_virtual_timeline(body, body[2], 290.0, 0.0, 1.0, &virtual_rows);
    let (start, end) = pane.virtual_timeline_visible_source_range().unwrap();
    assert_eq!(start, 0);
    assert!(
        end >= 1,
        "paint extension must materialize the second source row"
    );
}

#[test]
fn lazy_exact_window_must_cover_paint_extension_at_the_original_scroll_top() {
    let rows = (0..20)
        .map(|index| layout_row(index, index as f32 * 100.0, 80.0))
        .collect();
    let cache = lazy_cache(rows, 0, 10);
    let metric_h = 100.0;
    let scroll_top = 200.0;
    let offset = cache.content_height - metric_h - scroll_top;
    assert!(super::layout::lazy_cache_covers_viewport(
        &cache, offset, metric_h, metric_h
    ));
    assert!(!super::layout::lazy_cache_covers_viewport(
        &cache, offset, metric_h, 800.0
    ));
}

#[test]
fn floating_composer_masks_block_hits_but_expose_corners_and_tray_sides() {
    use super::super::composer_geometry::ComposerGeometry;
    for scale in [1.0, 1.5, 2.0] {
        for footer in [false, true] {
            let composer =
                ComposerGeometry::new([10.0, 110.0, 400.0, 80.0], 1.0, scale, footer);
            let host_hole = [150.0, 40.0, 30.0, 20.0];
            let mut holes = vec![host_hole];
            holes.extend(composer.occlusion_rects());
            let region = TimelinePaintRegion {
                viewport: [10.0, 30.0, 400.0, 240.0],
                occlusion_rects: holes,
            };
            assert!(!region.contains(160.0, 50.0), "inherited host hole");
            assert!(!region.contains(210.0, 150.0), "card body");
            assert!(region.contains(11.0, 111.0), "uncovered top corner");
            assert!(region.contains(11.0, 189.0), "uncovered bottom corner");
            assert!(region.contains(12.0, 195.0), "beside inset tray");
            if let Some(tray) = composer.tray {
                assert!(!region.contains(tray[0] + tray[2] * 0.5, tray[1] + 2.0));
            } else {
                assert!(region.contains(210.0, 195.0));
            }
            let mut pane = NeoismAgentPane::default();
            pane.register_link_hit_rect("test-link".into(), region.viewport);
            pane.register_tool_hit_rect("test-tool".into(), region.viewport);
            pane.set_timeline_paint_region(region);
            pane.register_selectable_line(
                "exposed tray side",
                [10.0, 194.0, 400.0, 16.0],
            );
            pane.register_selectable_line("behind card", [10.0, 145.0, 400.0, 16.0]);
            assert!(pane.begin_selection_on_text_at(12.0, 195.0));
            assert!(!pane.begin_selection_on_text_at(210.0, 150.0));
            assert!(!pane.drag_selection_to(210.0, 150.0));
            assert!(pane.timeline_contains_point(11.0, 111.0));
            assert_eq!(pane.link_at(11.0, 111.0).as_deref(), Some("test-link"));
            assert!(pane.tool_hit(12.0, 195.0));
            assert!(!pane.timeline_contains_point(210.0, 150.0));
            assert!(pane.link_at(210.0, 150.0).is_none());
            assert!(!pane.tool_hit(210.0, 150.0));
            assert!(!pane.begin_selection_at(210.0, 150.0));
        }
    }
}

fn trace_reveal_tool(id: &str, batch: &str) -> NeoismAgentMessage {
    let mut message = NeoismAgentMessage::tool(
        "Read file",
        "one line",
        "completed",
        "read",
        crate::panels::agent_pane::state::NeoismAgentOutputKind::Text,
        "one line",
        Vec::new(),
    )
    .with_id(id);
    message.tool_batch_id = Some(batch.into());
    message
}

fn trace_reveal_extent(
    pane: &NeoismAgentPane,
) -> (f32, Vec<TimelineLayoutRow<NeoismAgentMessage>>) {
    let rows = super::layout::estimated_timeline_rows_for_test(pane, 400.0, 1.0, 18.0);
    let body = rows.last().map_or(0.0, |row| row.top + row.height);
    let geometry = super::render::activity_geometry(
        [0.0, 0.0, 400.0, 300.0],
        body,
        0.0,
        18.0,
        1.0,
        false,
        0.0,
    );
    (geometry.content_h, rows)
}

#[test]
fn same_chat_repro_short_tool_must_not_charge_revealed_old_trace() {
    let mut pane = NeoismAgentPane::default();
    pane.set_session_id(Some("a".into()));
    let mut history = vec![
        NeoismAgentMessage::user("Inspect the project").with_id("prompt"),
        NeoismAgentMessage::reasoning("Previous reasoning line\n".repeat(60))
            .with_id("old-reasoning"),
    ];
    // Twenty old two-member batches become twenty synthetic first_id.. rows.
    // They belong to the same turn but arrived in history, not this live event.
    for batch in 0..20 {
        for member in 0..2 {
            history.push(trace_reveal_tool(
                &format!("old-{batch}-{member}"),
                &format!("batch-{batch}"),
            ));
        }
    }
    history.push(
        NeoismAgentMessage::assistant("Existing answer line\n".repeat(30))
            .with_id("answer"),
    );
    pane.apply_history(history);
    let (old_extent, old_rows) = trace_reveal_extent(&pane);
    assert_eq!(old_rows.len(), 2); // prompt and answer, collapsed trace
    assert_eq!(pane.timeline_live_trace_start(), None);
    let rect = [0.0, 0.0, 400.0, 300.0];
    pane.set_timeline_metrics(rect, old_extent, 300.0);
    assert_eq!(pane.timeline_scroll_offset(), 0.0);
    assert_eq!(pane.timeline_scrollbar_state().unwrap().0, 0.0);
    let epoch = pane.timeline_layout_epoch();

    // Remain in this chat. One new, short completed read; no navigation,
    // paging, resize, delta text, history echo or activity/footer transition.
    pane.upsert_part_message(trace_reveal_tool("new-tool", "new-batch"));
    assert_eq!(pane.timeline_live_trace_start(), Some(1));
    assert!(pane.timeline_layout_epoch() > epoch);
    let (new_extent, new_rows) = trace_reveal_extent(&pane);
    assert_eq!(new_rows.len(), 24); // 2 texts + reasoning + 20 groups + new tool
    assert!(new_rows.iter().any(|row| row
        .display_message
        .as_ref()
        .is_some_and(|m| m.id == "old-0-0..")));
    pane.set_timeline_metrics(rect, new_extent, 300.0);
    let offset = pane.timeline_scroll_offset();
    eprintln!("same-chat short tool: rows {}->{} extent {}->{} delta={} offset={} scrollbar={:?}",
        old_rows.len(), new_rows.len(), old_extent, new_extent,
        new_extent - old_extent, offset, pane.timeline_scrollbar_state());
    assert_eq!(
        offset, 0.0,
        "old trace disclosure must open at bottom immediately"
    );
    assert!(!pane.timeline_is_inertial());
    assert!(pane.timeline_follow_bottom());
    assert!(!pane.tick_timeline_scroll());
    // Subsequent genuinely new output still uses the existing follow spring.
    pane.upsert_part_message(trace_reveal_tool("next-tool", "next-batch"));
    let (next_extent, _) = trace_reveal_extent(&pane);
    pane.set_timeline_metrics(rect, next_extent, 300.0);
    assert_eq!(pane.timeline_scroll_offset(), 48.0);
    assert!(pane.timeline_is_inertial());
}

#[test]
fn same_chat_repro_open_trace_group_creation_keeps_extent_continuous() {
    let mut pane = NeoismAgentPane::default();
    pane.set_session_id(Some("a".into()));
    pane.apply_history(vec![
        NeoismAgentMessage::user("Inspect the project").with_id("prompt"),
        NeoismAgentMessage::assistant("Existing answer line\n".repeat(30))
            .with_id("answer"),
    ]);
    pane.upsert_part_message(trace_reveal_tool("read-a", "batch"));
    let (old_extent, _) = trace_reveal_extent(&pane);
    let rect = [0.0, 0.0, 400.0, 300.0];
    pane.set_timeline_metrics(rect, old_extent, 300.0);
    pane.upsert_part_message(trace_reveal_tool("read-b", "batch"));
    let (new_extent, rows) = trace_reveal_extent(&pane);
    assert!(rows.iter().any(|row| row
        .display_message
        .as_ref()
        .is_some_and(|m| m.id == "read-a..")));
    pane.set_timeline_metrics(rect, new_extent, 300.0);
    assert_eq!(new_extent, old_extent);
    assert_eq!(pane.timeline_scroll_offset(), 0.0);
    assert!(!pane.timeline_is_inertial());
}

#[test]
fn starting_activity_follows_short_transcript_without_a_bottom_to_tail_jump() {
    for s in [0.75, 1.0, 1.5, 2.0] {
        for primary in [1, 2] {
            for (queued, background) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let rect = [21.0, 73.0, 440.0 * s, 500.0 * s];
                let gap = 18.0 * s;
                let status_h = STREAMING_STATUS_LINE_H
                    * s
                    * streaming_status_line_count(primary, queued, background) as f32;
                let user_h = 60.0 * s;
                let initial = super::render::activity_geometry(
                    rect, user_h, status_h, gap, s, true, 0.0,
                );
                assert_eq!(initial.status_rect[1], rect[1] + user_h + gap + 4.0 * s);
                assert!(initial.status_rect[1] + status_h < rect[1] + rect[3]);
                let mut previous_y = initial.status_rect[1];
                // First assistant delta, then growth through a full viewport.
                for response_h in [20.0, 100.0, 400.0, 700.0] {
                    let real_h = user_h + gap + response_h * s;
                    let content_h = real_h + gap + 4.0 * s + status_h + 14.0 * s;
                    let scroll_top = (content_h - rect[3]).max(0.0);
                    let g = super::render::activity_geometry(
                        rect, real_h, status_h, gap, s, true, scroll_top,
                    );
                    assert_eq!(g.content_h, content_h);
                    assert!(g.status_rect[1] >= previous_y);
                    assert!(
                        (g.status_rect[1]
                            - (rect[1] + real_h + gap + 4.0 * s - scroll_top))
                            .abs()
                            < 0.001
                    );
                    assert!(
                        g.status_rect[1] + status_h + 14.0 * s
                            <= rect[1] + rect[3] + 0.001
                    );
                    previous_y = g.status_rect[1];
                }
            }
        }
    }
}

#[test]
fn starting_activity_without_visible_messages_has_no_tail_gap() {
    let rect = [21.0, 73.0, 440.0, 500.0];
    let g = super::render::activity_geometry(rect, 0.0, 24.0, 18.0, 1.0, true, 0.0);
    assert_eq!(g.status_rect, [21.0, 77.0, 440.0, 24.0]);
    assert_eq!(g.content_h, 4.0 + 24.0 + 14.0);
}

#[test]
fn following_activity_pins_despite_positive_lag_and_reserves_body_once() {
    for s in [0.75, 1.0, 1.5, 2.0] {
        for primary in [1, 2, 5] {
            for (queued, background) in [(0, 0), (1, 0), (0, 1), (3, 4)] {
                let status_h = STREAMING_STATUS_LINE_H
                    * s
                    * streaming_status_line_count(primary, queued, background) as f32;
                let rect = [21.0, 73.0, 440.0 * s, 500.0 * s];
                let gap = 18.0 * s;
                let real_h = 1800.0 * s;
                let base = super::render::activity_geometry(
                    rect, real_h, status_h, gap, s, true, 0.0,
                );
                let max_scroll = base.content_h - rect[3];
                assert_eq!(base.content_h, real_h + gap + 4.0 * s + status_h + 14.0 * s);
                for lag in [0.0, 12.0 * s, 150.0 * s, 600.0 * s] {
                    let scroll = max_scroll - lag;
                    let g = super::render::activity_geometry(
                        rect, real_h, status_h, gap, s, true, scroll,
                    );
                    assert_eq!(
                        g.status_rect, base.status_rect,
                        "lag must not move pinned activity"
                    );
                    let ink_top = g.status_rect[1] - 4.0 * s;
                    let ink_bottom = g.status_rect[1] + status_h + 14.0 * s;
                    assert!(ink_top >= rect[1]);
                    assert!((ink_bottom - (rect[1] + rect[3])).abs() < 0.001);
                    assert!(g.body_clip[1] + g.body_clip[3] <= ink_top);
                    // Pinning actually moves the word into view, rather than
                    // leaving it below the composer and merely hiding its ink.
                    assert!(g.status_rect[1] < rect[1] + rect[3]);
                    let tail_y = rect[1] + real_h - scroll;
                    if lag == 0.0 {
                        assert!(
                            (tail_y - (g.body_clip[1] + g.body_clip[3])).abs() < 0.001
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn following_activity_short_viewport_bounds_primary_and_clips_children() {
    for s in [0.75, 1.0, 2.0] {
        for height in [0.0, 2.0, 18.0, 45.0, 90.0] {
            let rect = [21.0, 73.0, 240.0 * s, height * s];
            let status_h = STREAMING_STATUS_LINE_H * s * 8.0;
            let g = super::render::activity_geometry(
                rect,
                1800.0,
                status_h,
                18.0 * s,
                s,
                true,
                500.0,
            );
            assert!(g.status_rect[1] >= rect[1]);
            assert!(g.status_rect[1] <= rect[1] + rect[3]);
            assert!(g.status_rect[1] + g.status_rect[3] <= rect[1] + rect[3]);
            assert_eq!(g.body_clip[3], 0.0);
            // All paint is clipped to the current timeline rect, whose bottom
            // is the actual input-card top; oversized queues never enlarge it.
            let clipped_bottom =
                (g.status_rect[1] + status_h + 14.0 * s).min(rect[1] + rect[3]);
            assert!(clipped_bottom <= rect[1] + rect[3]);
            if height >= 18.0 {
                assert!(g.status_rect[1] < rect[1] + rect[3]);
            }
        }
    }
}

#[test]
fn activity_uses_current_viewport_and_never_intersects_resized_composer() {
    for s in [0.75, 1.0, 2.0] {
        // Simulate composer wrapping upward and pane resize/reposition. There
        // must be no cached/global bottom edge in activity placement.
        for (top, composer_top) in [(73.0, 700.0), (120.0, 360.0), (190.0, 240.0)] {
            let input = [21.0, composer_top, 440.0 * s, 120.0 * s];
            let viewport = [input[0], top, input[2], composer_top - top];
            let status_h =
                STREAMING_STATUS_LINE_H * s * streaming_status_line_count(3, 1, 2) as f32;
            let g = super::render::activity_geometry(
                viewport,
                1800.0,
                status_h,
                18.0 * s,
                s,
                true,
                500.0,
            );
            assert!(g.status_rect[1] >= top);
            assert!(g.status_rect[1] + g.status_rect[3] <= input[1]);
            assert!(g.body_clip[1] + g.body_clip[3] <= input[1]);
            assert!(g.status_rect[1] < input[1], "primary activity must be positioned above the card, not just clipped away");
        }
    }
}

#[test]
fn browsing_activity_remains_tail_attached_and_can_be_offscreen() {
    let rect = [21.0, 73.0, 440.0, 500.0];
    let a = super::render::activity_geometry(rect, 1800.0, 72.0, 18.0, 1.0, false, 200.0);
    let b = super::render::activity_geometry(rect, 1800.0, 72.0, 18.0, 1.0, false, 500.0);
    assert_eq!(a.status_rect[1] - b.status_rect[1], 300.0);
    assert!(b.status_rect[1] > rect[1] + rect[3]);
    assert_eq!(a.body_clip, rect);
    assert_eq!(b.body_clip, rect);
    let no_activity =
        super::render::activity_geometry(rect, 1800.0, 0.0, 18.0, 1.0, true, 500.0);
    assert_eq!(no_activity.content_h, 1800.0);
    assert_eq!(no_activity.body_clip, rect);
}

#[test]
fn wrapped_activity_primary_lines_and_children_fit_the_reserved_block() {
    use super::super::user_input::streaming_status_primary_y;
    for s in [0.75, 1.0, 1.5, 2.0] {
        let line_h = STREAMING_STATUS_LINE_H * s;
        for primary in [1, 2, 5] {
            let top = 73.0;
            let last = streaming_status_primary_y(top, primary, line_h);
            for ix in 0..primary {
                let row_y = last - (primary - 1 - ix) as f32 * line_h;
                assert!((row_y - (top + ix as f32 * line_h)).abs() < 0.001);
                assert!(row_y >= top);
                // ±3.2px wave + far 3.5px echo fits in the reserved ink
                // envelope, even with the 14px fallback font.
                let glyph_top = row_y + (line_h - 14.0 * s) * 0.5;
                assert!(glyph_top - 3.2 * s >= top - 4.0 * s);
                assert!(
                    glyph_top + 14.0 * s + 6.7 * s
                        <= top + primary as f32 * line_h + 14.0 * s
                );
            }
            for (queue, bg) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let lines = streaming_status_line_count(primary, queue, bg);
                if queue > 0 {
                    let queue_top = top + primary as f32 * line_h;
                    assert!(queue_top > last);
                    assert!(queue_top + line_h <= top + lines as f32 * line_h);
                }
                if bg > 0 {
                    let bg_top = top + (primary + usize::from(queue > 0)) as f32 * line_h;
                    assert!(bg_top > last);
                    assert_eq!(bg_top + line_h, top + lines as f32 * line_h);
                }
            }
        }
    }
}

#[test]
fn streaming_status_reserves_every_visible_child_line() {
    assert_eq!(streaming_status_line_count(1, 0, 0), 1);
    assert_eq!(streaming_status_line_count(2, 0, 0), 2);
    assert_eq!(streaming_status_line_count(1, 1, 0), 2);
    assert_eq!(streaming_status_line_count(1, 0, 1), 2);
    assert_eq!(streaming_status_line_count(2, 1, 1), 4);
}

fn tool_message(id: &str, tool: &str, title: &str, status: &str) -> NeoismAgentMessage {
    NeoismAgentMessage {
        id: id.to_string(),
        kind: NeoismAgentMessageKind::Tool,
        title: title.to_string(),
        text: format!("{title} preview"),
        status: status.to_string(),
        tool: tool.to_string(),
        tool_batch_id: None,
        agent_kind: None,
        mcp: None,
        composition_children: Vec::new(),
        composition_child: false,
        output_kind: NeoismAgentOutputKind::Text,
        lang: String::new(),
        line_offset: None,
        todos: Vec::new(),
        detail: format!("{title} detail"),
        usage: None,
        author: None,
        sender: None,
        images: Vec::new(),
    }
}

fn text_message(
    id: &str,
    kind: NeoismAgentMessageKind,
    text: &str,
) -> NeoismAgentMessage {
    NeoismAgentMessage {
        id: id.to_string(),
        kind,
        title: String::new(),
        text: text.to_string(),
        status: String::new(),
        tool: String::new(),
        tool_batch_id: None,
        agent_kind: None,
        mcp: None,
        composition_children: Vec::new(),
        composition_child: false,
        output_kind: NeoismAgentOutputKind::Text,
        lang: String::new(),
        line_offset: None,
        todos: Vec::new(),
        detail: String::new(),
        usage: None,
        author: None,
        sender: None,
        images: Vec::new(),
    }
}

fn generated_image_message(url: &str) -> NeoismAgentMessage {
    crate::panels::agent_pane::api_mapping::part_block(&serde_json::json!({
        "type": "file",
        "id": "part-image",
        "messageId": "message-image",
        "sessionId": "session-image",
        "mime": "image/jpeg",
        "url": url,
        "filename": "generated-image.jpg"
    }))
    .unwrap()
}

#[test]
fn generated_image_rows_survive_live_and_settled_timeline_filters() {
    for url in [
        "/v2/artifacts/art-image/content",
        "data:image/jpeg;base64,aW1hZ2U=",
    ] {
        for text in ["", "<!-- hidden metadata -->"] {
            let mut image = generated_image_message(url);
            image.text = text.to_string();
            let messages = vec![
                text_message(
                    "commentary",
                    NeoismAgentMessageKind::Assistant,
                    "Generating.",
                ),
                tool_message(
                    "tool-image",
                    "generate_image",
                    "GenerateImage",
                    "completed",
                ),
                image,
            ];
            for live_trace_start in [None, Some(0)] {
                let visibility = timeline_message_visibility(&messages, live_trace_start);
                assert!(visibility[2]);
                let displayed =
                    super::render::display_timeline_message(&messages[2], false).expect(
                        "generated image must reach card measurement and rendering",
                    );
                assert_eq!(displayed.kind, NeoismAgentMessageKind::Assistant);
                assert!(displayed.text.trim().is_empty());
                assert_eq!(displayed.images, messages[2].images);
                for scale in [1.0, 2.0] {
                    assert_eq!(
                        estimate_message_height(&displayed, 900.0, scale),
                        164.0 * scale
                    );
                }
            }
            let text_only =
                text_message("empty", NeoismAgentMessageKind::Assistant, text);
            assert!(super::render::display_timeline_message(&text_only, false).is_none());
        }
    }
}

#[test]
fn generated_image_survives_empty_edit_recap_stripping() {
    let mut message = generated_image_message("data:image/jpeg;base64,aW1hZ2U=");
    message.text = "```rust\nfn example() {}\n```".to_string();
    let displayed = super::render::display_timeline_message(&message, true)
        .expect("recap stripping must not discard an attached image");
    assert!(displayed.text.is_empty());
    assert_eq!(displayed.images, message.images);
    assert_eq!(estimate_message_height(&displayed, 900.0, 1.0), 164.0);

    message.images.clear();
    assert!(super::render::display_timeline_message(&message, true).is_none());
}

#[test]
fn generated_image_estimates_include_text_and_image_height() {
    let mut message = generated_image_message("data:image/jpeg;base64,aW1hZ2U=");
    message.text = "A fox spirit beneath cherry blossoms.".to_string();
    let text_only =
        text_message("text", NeoismAgentMessageKind::Assistant, &message.text);
    for width in [160.0, 900.0] {
        for scale in [1.0, 2.0] {
            assert_eq!(
                estimate_message_height(&message, width, scale),
                estimate_message_height(&text_only, width, scale) + 164.0 * scale
            );
        }
    }
}

#[test]
fn artifact_estimates_and_multi_message_prefixes_ignore_html_source_length() {
    let source = "<div>dashboard data</div>\n".repeat(500);
    let preview = format!("```neoism-html\n{source}```");
    let messages = [
        text_message("a", NeoismAgentMessageKind::Assistant, &preview),
        text_message("u", NeoismAgentMessageKind::User, "next prompt"),
        text_message(
            "b",
            NeoismAgentMessageKind::Assistant,
            &format!("{preview}\n{preview}"),
        ),
    ];
    let heights: Vec<_> = messages
        .iter()
        .map(|m| estimate_message_height(m, 900.0, 1.0))
        .collect();
    assert_eq!(heights, [194.0, 43.0, 354.0]);
    let mut top = 0.0;
    let rows = heights
        .iter()
        .enumerate()
        .map(|(index, height)| {
            let row = layout_row(index, top, *height);
            top += height + 18.0;
            row
        })
        .collect::<Vec<_>>();
    assert_eq!(
        rows.iter().map(|r| r.top).collect::<Vec<_>>(),
        [0.0, 212.0, 273.0]
    );
    let cache = lazy_cache(rows, 0, 3);
    assert_eq!(cache.content_height, 627.0);
    let measurements =
        super::layout::timeline_virtual_row_measurements(&cache.rows, 18.0);
    assert_eq!(
        measurements.iter().map(|m| m.height).sum::<f32>(),
        cache.content_height
    );
}

#[test]
fn estimated_hidden_artifact_rows_keep_learned_height_and_invalidate_geometry() {
    use super::super::markdown::{html_artifact_source_hash, HtmlArtifactLayout};
    struct LearnedPane {
        text: String,
        blocks: Rc<Vec<AssistantMarkdownBlock>>,
        metric: HtmlArtifactLayout,
    }
    impl AgentMarkdownPane for LearnedPane {
        fn cached_markdown_blocks_for(
            &self,
            text: &str,
            width: f32,
            scale: f32,
        ) -> Option<Rc<Vec<AssistantMarkdownBlock>>> {
            (text == self.text && width == 852.0 && scale == 1.0)
                .then(|| self.blocks.clone())
        }
        fn store_markdown_blocks_for(
            &self,
            _: &str,
            _: f32,
            _: f32,
            _: Rc<Vec<AssistantMarkdownBlock>>,
        ) {
        }
        fn register_selectable_line(&mut self, _: &str, _: [f32; 4]) -> usize {
            0
        }
        fn selectable_line_highlight(&self, _: usize) -> Option<(f32, f32)> {
            None
        }
        fn register_link_hit_rect(&mut self, _: String, _: [f32; 4]) {}
        fn link_hovered(&self, _: &str) -> bool {
            false
        }
        fn mermaid_raw_mode(&self, _: u64) -> bool {
            false
        }
        fn html_artifact_height(
            &self,
            key: &str,
            source: &str,
            width: f32,
            scale: f32,
        ) -> Option<f32> {
            (key == "markdown:a:html:1" && self.metric.matches(source, width, scale))
                .then_some(self.metric.height)
        }
    }
    let source = "<p>hello</p>";
    let text = format!("prose\n```neoism-html\n{source}\n```");
    let mut pane = LearnedPane {
        text: text.clone(),
        blocks: Rc::new(vec![
            AssistantMarkdownBlock::Paragraph(Vec::new()),
            AssistantMarkdownBlock::HtmlArtifact {
                source: source.into(),
                copy_target: String::new(),
            },
        ]),
        metric: HtmlArtifactLayout {
            source_hash: html_artifact_source_hash(source),
            width: 852.0,
            scale: 1.0,
            height: 48.0,
        },
    };
    let message = text_message("a", NeoismAgentMessageKind::Assistant, &text);
    for height in [48.0, 520.0] {
        pane.metric.height = height;
        // No measurement cache or source-line estimate can reset the footprint.
        for _ in 0..3 {
            assert_eq!(
                super::layout::estimate_message_height_with_pane(
                    &pane, &message, 900.0, 1.0
                ),
                height + 39.0
            );
        }
    }
    pane.metric.source_hash = html_artifact_source_hash("old source");
    assert_eq!(
        super::layout::estimate_message_height_with_pane(&pane, &message, 900.0, 1.0),
        199.0
    );
    assert_eq!(
        super::layout::estimate_message_height_with_pane(&pane, &message, 901.0, 1.0),
        estimate_message_height(&message, 901.0, 1.0)
    );
    let other = text_message("b", NeoismAgentMessageKind::Assistant, &text);
    assert_eq!(
        super::layout::estimate_message_height_with_pane(&pane, &other, 900.0, 1.0),
        199.0
    );
}

#[test]
fn shared_cache_transfer_preserves_vectors_and_revision_at_scale() {
    for count in [1, 128, 10_000] {
        let rows = (0..count)
            .map(|index| layout_row(index, index as f32 * 50.0, 40.0))
            .collect();
        let mut cache = lazy_cache(rows, 0, count);
        cache.artifact_revision = Some(91);
        cache.pages.push(TimelineLayoutPage {
            page_index: 0,
            source_start: 0,
            source_end: count,
            row_start: 0,
            row_end: count,
            top: 0.0,
            height: cache.content_height,
            measured: true,
        });
        let rows_ptr = cache.rows.as_ptr();
        let pages_ptr = cache.pages.as_ptr();
        let rows_capacity = cache.rows.capacity();
        for _ in 0..20 {
            cache = from_state_cache(into_state_cache(cache));
            assert_eq!(cache.rows.as_ptr(), rows_ptr);
            assert_eq!(cache.pages.as_ptr(), pages_ptr);
            assert_eq!(cache.rows.capacity(), rows_capacity);
            assert_eq!(cache.artifact_revision, Some(91));
            assert_eq!(cache.estimated_suffix_start, count);
        }
    }
}

#[test]
fn unchanged_artifact_reconciliation_does_no_history_or_body_work_at_scale() {
    use super::layout::{reconcile_artifact_rows, ArtifactReconcileWork};
    for count in [1, 128, 10_000] {
        let text = "ordinary unchanged answer ".repeat(64);
        let messages: Vec<_> = (0..count)
            .map(|index| {
                text_message(&index.to_string(), NeoismAgentMessageKind::Assistant, &text)
            })
            .collect();
        let rows = messages
            .iter()
            .enumerate()
            .map(|(index, message)| {
                let mut row = layout_row(index, index as f32 * 50.0, 40.0);
                row.display_message = Some(message.clone());
                row
            })
            .collect();
        let mut cache = lazy_cache(rows, 0, count);
        let mut dirty = TimelineDirtyMarks::default();
        let initial = reconcile_artifact_rows(&mut cache, &messages, Some(7), &mut dirty);
        assert_eq!(initial.rows_visited, count);
        assert_eq!(initial.candidates, 0);
        assert!(initial.candidate_body_bytes > 0);
        for _ in 0..20 {
            assert_eq!(
                reconcile_artifact_rows(&mut cache, &messages, Some(7), &mut dirty),
                ArtifactReconcileWork::default()
            );
        }
        // Geometry-only dirtiness keeps source reconciliation constant-time;
        // the caller still receives its dirty mark for ordinary suffix repair.
        dirty.indices.insert(count - 1);
        assert_eq!(
            reconcile_artifact_rows(&mut cache, &messages, Some(7), &mut dirty),
            ArtifactReconcileWork::default()
        );
        assert!(dirty.indices.remove(&(count - 1)));
        // Unknown revision hosts must not silently lose defensive repair.
        assert_eq!(
            reconcile_artifact_rows(&mut cache, &messages, None, &mut dirty).rows_visited,
            count
        );
        assert!(dirty.indices.is_empty());
    }
}

#[test]
fn artifact_revision_repairs_missing_dirty_marks_and_detects_removal() {
    use super::layout::reconcile_artifact_rows;
    let incomplete = text_message(
        "a",
        NeoismAgentMessageKind::Assistant,
        "```neoism-html\n<p>one</p>",
    );
    let mut row = layout_row(0, 0.0, 354.0);
    row.display_message = Some(incomplete);
    let mut cache = lazy_cache(vec![row], 0, 1);
    cache.artifact_revision = Some(1);
    let complete = text_message(
        "a",
        NeoismAgentMessageKind::Assistant,
        "```neoism-html\n<p>one</p>\n```",
    );
    let mut dirty = TimelineDirtyMarks::default();
    let work =
        reconcile_artifact_rows(&mut cache, &[complete.clone()], Some(2), &mut dirty);
    assert_eq!(work.candidates, 1);
    assert!(dirty.indices.contains(&0));
    cache.rows[0].display_message = Some(complete);
    dirty.indices.clear();
    let removed = text_message("a", NeoismAgentMessageKind::Assistant, "ordinary answer");
    reconcile_artifact_rows(&mut cache, &[removed], Some(3), &mut dirty);
    assert!(dirty.indices.contains(&0));
}

#[test]
fn shared_scrollbar_hover_suppresses_same_tick_motion() {
    let mut pane = NeoismAgentPane::default();
    pane.messages = (0..7)
        .map(|index| NeoismAgentMessage::user(format!("Question {index}")))
        .collect();
    let rows: Vec<_> = (0..7)
        .map(|index| layout_row(index, index as f32 * 80.0, 40.0))
        .collect();
    pane.set_timeline_question_rail_targets(super::render::question_targets(&rows, &pane.messages));
    let rail = super::render::timeline_scroll_rail_geometry(
        [400.0, 0.0, 22.0, 300.0], 1.0, 7,
    ).unwrap();
    pane.set_scrollbar_geometry(Some(rail.track), None);
    let x = rail.track[0] + 5.0;
    let y = rail.track[1] + 1.0;
    assert!(pane.update_scrollbar_hover(Some((x, y))));
    for index in 0..10_000 {
        assert!(!pane.update_scrollbar_hover(Some((x + (index % 3) as f32, y + 1.0))));
    }
    assert!(pane.update_scrollbar_hover(Some((x, y + 10.0))));
    assert!(pane.update_scrollbar_hover(None));
    assert!(!pane.update_scrollbar_hover(None));
}

#[test]
fn artifact_fence_completion_marks_owning_row_for_suffix_repatch() {
    let source = "<div>dashboard</div>\n".repeat(500);
    let incomplete = text_message(
        "a",
        NeoismAgentMessageKind::Assistant,
        &format!("```neoism-html\n{source}"),
    );
    let complete = text_message(
        "a",
        NeoismAgentMessageKind::Assistant,
        &format!("```neoism-html\n{source}```"),
    );
    let next = text_message("u", NeoismAgentMessageKind::User, "next");
    let mut row = layout_row(0, 0.0, 354.0);
    row.display_message = Some(incomplete);
    let cache = lazy_cache(vec![row, layout_row(1, 372.0, 43.0)], 0, 2);
    let mut dirty = TimelineDirtyMarks::default();
    super::layout::mark_changed_artifact_rows(
        &cache,
        &[complete.clone(), next.clone()],
        &mut dirty,
    );
    assert!(dirty.indices.contains(&0));
    assert_eq!(super::layout::patch_start_row(&cache, 0), Some(0));
    let mut current_cache = cache;
    current_cache.rows[0].display_message = Some(complete.clone());
    let mut unchanged = TimelineDirtyMarks::default();
    super::layout::mark_changed_artifact_rows(
        &current_cache,
        &[complete, next],
        &mut unchanged,
    );
    assert!(unchanged.indices.is_empty());
}

#[test]
fn lazy_tool_height_is_one_row_for_long_titles_and_outputs() {
    for status in ["pending", "running", "completed", "error"] {
        let mut message =
            tool_message("tool", "read", &"Read(long/path)".repeat(50), status);
        message.text = "output\n".repeat(1000);
        message.detail = "details\n".repeat(1000);
        for output_kind in [NeoismAgentOutputKind::Text, NeoismAgentOutputKind::Code] {
            message.output_kind = output_kind;
            for width in [160.0, 900.0] {
                assert_eq!(estimate_message_height(&message, width, 1.0), 30.0);
                assert_eq!(estimate_message_height(&message, width, 2.0), 60.0);
            }
        }
    }
}

#[test]
fn lazy_user_height_obeys_the_rendered_six_line_cap() {
    let long_paste = (0..200)
        .map(|index| format!("command line {index}"))
        .collect::<Vec<_>>()
        .join("\n");
    let message = text_message("user", NeoismAgentMessageKind::User, &long_paste);

    assert_eq!(estimate_message_height(&message, 900.0, 1.0), 138.0);
}

#[test]
fn settled_turns_show_only_prompts_and_all_answer_text() {
    // Settled turns declutter exactly like the original design: reasoning,
    // tools, and edits are hidden. The one difference: assistant text is
    // NEVER masked — the old trailing-text-only rule wiped answers on
    // reload.
    let messages = vec![
        text_message("u1", NeoismAgentMessageKind::User, "change it"),
        text_message("r1", NeoismAgentMessageKind::Reasoning, "planning"),
        text_message(
            "a-progress",
            NeoismAgentMessageKind::Assistant,
            "checking the build",
        ),
        tool_message("t1", "read", "Read(src/lib.rs)", "completed"),
        text_message("a1", NeoismAgentMessageKind::Assistant, "Done."),
        text_message("a2", NeoismAgentMessageKind::Assistant, "Tests pass."),
        text_message("u2", NeoismAgentMessageKind::User, "explain"),
        text_message("a3", NeoismAgentMessageKind::Assistant, "Part one."),
        text_message("a4", NeoismAgentMessageKind::Assistant, "Part two."),
    ];

    // Fully settled (reload): reasoning + tool hidden; every text part and
    // both prompts survive.
    assert_eq!(
        timeline_message_visibility(&messages, None),
        vec![true, false, true, false, true, true, true, true, true]
    );
    // Live from index 1: everything visible.
    assert_eq!(
        timeline_message_visibility(&messages, Some(1)),
        vec![true; messages.len()]
    );
}

#[test]
fn live_window_reveals_trace_and_system_stays_hidden() {
    let messages = vec![
        text_message("u1", NeoismAgentMessageKind::User, "old question"),
        text_message("r1", NeoismAgentMessageKind::Reasoning, "old trace"),
        text_message("a1", NeoismAgentMessageKind::Assistant, "Old answer."),
        text_message("u2", NeoismAgentMessageKind::User, "new question"),
        text_message("r2", NeoismAgentMessageKind::Reasoning, "live trace"),
        tool_message("t2", "read", "Read(src/main.rs)", "running"),
        text_message("a2", NeoismAgentMessageKind::Assistant, "live progress"),
        text_message("s2", NeoismAgentMessageKind::System, "internal"),
    ];

    // Old turn's trace hidden; live turn's trace visible; System never
    // shows; text always shows.
    assert_eq!(
        timeline_message_visibility(&messages, Some(4)),
        vec![true, false, true, true, true, true, true, false]
    );
    // Fully settled: all trace hidden, prompts + every answer text still
    // visible.
    assert_eq!(
        timeline_message_visibility(&messages, None),
        vec![true, false, true, true, false, false, true, false]
    );
}

#[test]
fn location_notice_stays_visible_without_exposing_other_system_messages() {
    let mut location = text_message(
        "location",
        NeoismAgentMessageKind::System,
        "Switched location to /tmp/project",
    );
    location.tool = "location_notice".to_string();
    let messages = vec![
        text_message("internal", NeoismAgentMessageKind::System, "internal"),
        location,
    ];

    assert_eq!(
        timeline_message_visibility(&messages, None),
        vec![false, true]
    );
    assert!(super::render::display_timeline_message(&messages[0], false).is_none());
    assert!(super::render::display_timeline_message(&messages[1], false).is_some());
}

#[test]
fn live_boundary_reveals_only_the_current_turn_trace() {
    let messages = vec![
        text_message("u1", NeoismAgentMessageKind::User, "old question"),
        text_message("r1", NeoismAgentMessageKind::Reasoning, "old thought"),
        tool_message("t1", "read", "Read(old.rs)", "completed"),
        text_message("a1", NeoismAgentMessageKind::Assistant, "Old answer."),
        text_message("u2", NeoismAgentMessageKind::User, "new question"),
        text_message("r2", NeoismAgentMessageKind::Reasoning, "new thought"),
        tool_message("t2", "grep", "Grep(new)", "running"),
        text_message("a2", NeoismAgentMessageKind::Assistant, "New answer."),
    ];

    assert_eq!(
        timeline_message_visibility(&messages, Some(5)),
        vec![true, false, false, true, true, true, true, true]
    );
}

#[test]
fn final_answer_remains_visible_when_a_settled_turn_ends_on_a_tool() {
    let messages = vec![
        text_message("u1", NeoismAgentMessageKind::User, "fix it"),
        text_message("r1", NeoismAgentMessageKind::Reasoning, "planning"),
        text_message("a1", NeoismAgentMessageKind::Assistant, "Implemented."),
        tool_message("t1", "bash", "Bash(cargo test)", "completed"),
    ];

    assert_eq!(
        timeline_message_visibility(&messages, None),
        vec![true, false, true, false]
    );
}

#[test]
fn every_assistant_chunk_survives_settling_around_tools() {
    let messages = vec![
        text_message("u1", NeoismAgentMessageKind::User, "investigate"),
        text_message(
            "a-progress",
            NeoismAgentMessageKind::Assistant,
            "I am checking it.",
        ),
        tool_message("t1", "grep", "Grep(problem)", "completed"),
        text_message(
            "a-result",
            NeoismAgentMessageKind::Assistant,
            "The cause is fixed.",
        ),
        tool_message("t2", "bash", "Bash(cargo test)", "completed"),
        text_message("a-final", NeoismAgentMessageKind::Assistant, "Tests pass."),
    ];

    assert_eq!(
        timeline_message_visibility(&messages, None),
        vec![true, true, false, true, false, true]
    );
}

#[test]
fn background_completion_sentinel_never_renders_as_a_timeline_row() {
    // The synthetic completion sentinel (id `background-task-{job}`) exists
    // only to settle runtime activity. A genuine background_task_result tool
    // CALL has a normal part id and remains visible while its turn is live.
    let messages = vec![
        text_message("u1", NeoismAgentMessageKind::User, "start the build"),
        tool_message(
            "background-task-job-1",
            "background_task_result",
            "background_task_result",
            "completed",
        ),
        tool_message(
            "prt-reread-1",
            "background_task_result",
            "background_task_result",
            "completed",
        ),
        text_message("a1", NeoismAgentMessageKind::Assistant, "It finished."),
    ];

    // Fully settled: both tool rows are hidden like ordinary turn trace.
    assert_eq!(
        timeline_message_visibility(&messages, None),
        vec![true, false, false, true]
    );
    // Live: the genuine model tool call is shown; the synthetic sentinel is
    // still hidden and cannot disturb visible transcript order.
    assert_eq!(
        timeline_message_visibility(&messages, Some(1)),
        vec![true, false, true, true]
    );
}

#[test]
fn runtime_system_rows_stay_hidden_even_inside_the_live_window() {
    let messages = vec![
        text_message(
            "msg_background_completion_job_1",
            NeoismAgentMessageKind::System,
            "Background shell task finished.",
        ),
        text_message(
            "msg_subtask_completion_child_1",
            NeoismAgentMessageKind::System,
            "Subagent task finished.",
        ),
    ];

    assert_eq!(
        timeline_message_visibility(&messages, Some(0)),
        vec![false, false]
    );
}

#[test]
fn subagent_runtime_notification_never_paints_during_role_races() {
    let text = "Subagent finished.\ntask_id: ses_child\nstatus: completed";
    let messages = vec![
        text_message("live-user", NeoismAgentMessageKind::User, text),
        text_message("live-assistant", NeoismAgentMessageKind::Assistant, text),
    ];

    assert_eq!(
        timeline_message_visibility(&messages, Some(0)),
        vec![false, false]
    );
    assert!(super::render::display_timeline_message(&messages[0], false).is_none());
    assert!(super::render::display_timeline_message(&messages[1], false).is_none());
}

#[test]
fn compaction_keeps_its_divider_but_hides_reasoning_live_and_after_reload() {
    let boundary = crate::panels::agent_pane::api_mapping::part_block(&serde_json::json!({
        "id": "start-part", "messageID": "start-message", "type": "compaction", "summary": false
    })).unwrap();
    let summary = crate::panels::agent_pane::api_mapping::part_block(&serde_json::json!({
        "id": "summary-part", "messageID": "summary-message", "type": "text",
        "compactionSummary": true, "text": "full summary"
    })).unwrap();
    let mut reasoning = text_message("compact-reasoning", NeoismAgentMessageKind::Reasoning, "reviewing context");
    reasoning.tool = "compaction_reasoning".into();
    let messages = vec![
        text_message("u1", NeoismAgentMessageKind::User, "work"),
        text_message("subtask", NeoismAgentMessageKind::Subtask, "exploring"),
        boundary,
        reasoning,
        summary,
        text_message("answer", NeoismAgentMessageKind::Assistant, "Done."),
    ];

    assert_eq!(
        timeline_message_visibility(&messages, Some(1)),
        vec![true, true, true, false, false, true]
    );
    assert_eq!(
        timeline_message_visibility(&messages, None),
        vec![true, false, true, false, false, true]
    );
    let divider = super::render::display_timeline_message(&messages[2], false).unwrap();
    assert_eq!(divider.kind, NeoismAgentMessageKind::Compaction);
    assert!(divider.text.is_empty());
    assert_eq!(messages[4].text, "full summary", "stored summary is unchanged");
}

#[test]
fn compaction_divider_arrives_in_parked_session_before_completion_without_reload() {
    use crate::panels::agent_pane::state::CompactionPhase;
    for finishes_while_parked in [false, true] {
        let mut pane = NeoismAgentPane::default();
        pane.set_session_id(Some("root".into()));
        pane.apply_history_to_cache("parked", vec![text_message("u1", NeoismAgentMessageKind::User, "work")], None);
        let boundary = crate::panels::agent_pane::api_mapping::part_block(&serde_json::json!({
            "id": "start-part", "messageID": "start-message", "type": "compaction", "summary": false
        })).unwrap();
        pane.cache_upsert_part_message("parked", boundary);
        pane.cache_note_streaming("parked", crate::panels::agent_pane::state::NeoismAgentStreamingState::Compacting, None);
        if finishes_while_parked {
            pane.cache_apply_part_delta_with_parent("parked", Some("summary-message"), Some("reasoning-part"), Some("reasoning"), "private reasoning");
            pane.cache_apply_part_delta_with_parent("parked", Some("summary-message"), Some("summary-message"), Some("compaction"), "full summary");
            pane.cache_note_compaction_ended("parked", Some(false));
        }
        pane.switch_session("parked".into());
        if finishes_while_parked {
            assert_eq!(timeline_message_visibility(pane.messages(), Some(0)), vec![true, true, false, false]);
            assert_eq!(pane.messages()[1].id, "start-message");
            continue;
        }
        assert_eq!(timeline_message_visibility(pane.messages(), None), vec![true, true]);
        // No history fetch or summary is needed to show the divider on return.
        pane.ingest_live_part_delta(Some("summary-message".into()), Some("summary-part".into()), Some("compaction".into()), "full summary");
        assert_eq!(timeline_message_visibility(pane.messages(), None), vec![true, true, false]);
        pane.note_compaction(CompactionPhase::Ended, None, None);
        assert_eq!(timeline_message_visibility(pane.messages(), None), vec![true, true, false]);
        assert_eq!(pane.messages()[1].id, "start-message");
    }
}

#[test]
fn restored_todos_do_not_appear_after_unrelated_replies() {
    use crate::panels::agent_pane::state::NeoismAgentTodo;

    for status in ["completed", "in_progress"] {
        let mut pane = NeoismAgentPane::default();
        let todos = vec![NeoismAgentTodo { content: "Old work".into(), status: status.into() }];
        pane.apply_history(vec![
            NeoismAgentMessage::user("Thanks").with_id("user"),
            NeoismAgentMessage::assistant("You're welcome").with_id("answer"),
        ]);
        pane.apply_todos(todos.clone());
        for live_start in [None, Some(0)] {
            assert_eq!(timeline_message_visibility(pane.messages(), live_start), [true, true, false]);
        }
        assert_eq!(pane.messages().last().unwrap().todos, todos);

        // Loading the real call restores the checklist at its historical position.
        let mut call = pane.messages().last().unwrap().clone();
        call.id = "original-call".into();
        let mut history = vec![call];
        history.extend_from_slice(&pane.messages()[..2]);
        pane.apply_history(history);
        assert_eq!(pane.messages()[0].id, "original-call");
        assert_eq!(timeline_message_visibility(pane.messages(), None), [true, true, true]);
    }
}

#[test]
fn stale_live_boundary_past_the_transcript_is_safely_treated_as_settled() {
    let messages = vec![
        text_message("u1", NeoismAgentMessageKind::User, "question"),
        text_message("r1", NeoismAgentMessageKind::Reasoning, "thought"),
        text_message("a1", NeoismAgentMessageKind::Assistant, "answer"),
    ];

    assert_eq!(
        timeline_message_visibility(&messages, Some(usize::MAX)),
        timeline_message_visibility(&messages, None)
    );
}

#[test]
fn read_summaries_keep_operation_families_separate() {
    let mut messages = vec![
        tool_message("read-a", "read", "Read(src/a.rs)", "completed"),
        tool_message("grep-b", "grep", "Grep(Thing)", "completed"),
        tool_message("list-c", "list", "List(src)", "running"),
    ];
    for message in &mut messages {
        message.tool_batch_id = Some("batch-a".to_string());
    }

    let (end, group) = read_tool_group_at(&messages, 0).expect("group");

    assert_eq!(end, 1);
    assert_eq!(group.id, "read-a..");
    assert_eq!(group.tool, "tool_group");
    assert_eq!(group.status, "completed");
    assert_eq!(group.title, "Read: 1 file");
    assert_eq!(group.text, "src/a.rs");
    assert!(group.detail.is_empty());
    assert_eq!(read_tool_group_at(&messages, 1).unwrap().0, 2);
}

#[test]
fn read_group_identity_survives_append_and_status_updates() {
    let mut messages = vec![
        tool_message("read-a", "read", "Read(src/same.rs)", "completed"),
        tool_message("read-b", "read", "Read(src/same.rs)", "running"),
        tool_message("read-c", "read", "Read(src/c.rs)", "completed"),
    ];
    for message in &mut messages {
        message.tool_batch_id = Some("batch-a".to_string());
    }
    let (_, before) = read_tool_group_at(&messages, 0).unwrap();
    messages[1].status = "completed".to_string();
    messages.push(tool_message(
        "read-d",
        "read",
        "Read(src/d.rs)",
        "completed",
    ));
    messages[3].tool_batch_id = Some("batch-a".to_string());
    let (_, after) = read_tool_group_at(&messages, 0).unwrap();
    assert_eq!(before.id, after.id);
    assert_eq!(after.status, "completed");
    assert_eq!(before.title, "Read: 2 files");
    assert_eq!(after.title, "Read: 3 files");
    assert_eq!(before.text, "src/same.rs\nsrc/c.rs");
    assert_eq!(after.text, "src/same.rs\nsrc/c.rs\nsrc/d.rs");
    assert!(after.detail.is_empty());
    assert!(!messages[1].detail.is_empty(), "source tool results remain intact");
}

#[test]
fn read_group_animation_dirties_its_source_row_without_new_messages() {
    let mut pane = NeoismAgentPane::default();
    pane.messages = vec![
        tool_message("read-a", "read", "Read(src/a.rs)", "completed"),
        tool_message("read-b", "read", "Read(src/b.rs)", "completed"),
        tool_message("read-c", "read", "Read(src/c.rs)", "completed"),
    ];
    for message in &mut pane.messages {
        message.tool_batch_id = Some("batch-a".to_string());
    }
    let (_, group) = read_tool_group_at(&pane.messages, 0).unwrap();
    pane.register_tool_hit_rect(group.id.clone(), [0.0, 0.0, 300.0, 30.0]);
    assert!(pane.toggle_tool_at(10.0, 10.0));
    let _ = pane.take_timeline_dirty_marks();
    let mut dirty = TimelineDirtyMarks::default();
    super::layout::mark_animating_tool_rows_dirty(&pane, &mut dirty);
    assert!(dirty.indices.contains(&0));
    assert!(pane.tool_expand_animating(&group.id));
    assert!(pane.tool_expand_animating("read-a"));
    assert!(!pane.tool_expand_animating("read-b"));
}

#[test]
fn adjacent_unbatched_reads_show_one_file_list_without_output() {
    let mut messages = (0..12)
        .map(|i| {
            tool_message(
                &format!("read-{i}"),
                "read",
                "Read(src/lib.rs)",
                "completed",
            )
        })
        .collect::<Vec<_>>();
    for batch_id in [None, Some(String::new()), Some("  ".to_string())] {
        for message in &mut messages {
            message.tool_batch_id = batch_id.clone();
        }
        let (end, group) = read_tool_group_at(&messages, 0).unwrap();
        assert_eq!(end, messages.len());
        assert_eq!(group.title, "Read: 1 file");
        assert_eq!(group.text, "src/lib.rs");
        assert!(group.detail.is_empty());
    }
}

#[test]
fn two_member_batches_bundle_without_merging_neighboring_batches() {
    let mut messages = (0..4)
        .map(|i| {
            tool_message(
                &format!("read-{i}"),
                "read",
                "Read(src/lib.rs)",
                "completed",
            )
        })
        .collect::<Vec<_>>();
    for (index, message) in messages.iter_mut().enumerate() {
        message.tool_batch_id = Some(format!("batch-{}", index / 2));
    }
    let (end, first) = read_tool_group_at(&messages, 0).unwrap();
    assert_eq!(end, 2);
    assert_eq!(first.id, "read-0..");
    let (end, second) = read_tool_group_at(&messages, 2).unwrap();
    assert_eq!(end, 4);
    assert_eq!(second.id, "read-2..");
    messages[1].tool_batch_id = None;
    assert_eq!(read_tool_group_at(&messages, 0).unwrap().0, 1);
}

#[test]
fn compact_summaries_keep_failed_calls_and_other_tools_separate() {
    let short = vec![
        tool_message("read-a", "read", "Read(src/a.rs)", "completed"),
        tool_message("grep-b", "grep", "Grep(Thing)", "completed"),
    ];
    assert_eq!(read_tool_group_at(&short, 0).unwrap().0, 1);

    let mut failed = vec![
        tool_message("read-a", "read", "Read(src/a.rs)", "completed"),
        tool_message("grep-b", "grep", "Grep(Thing)", "error"),
        tool_message("list-c", "list", "List(src)", "completed"),
    ];
    for message in &mut failed {
        message.tool_batch_id = Some("batch-a".to_string());
    }
    assert_eq!(read_tool_group_at(&failed, 0).unwrap().0, 1);
    assert!(read_tool_group_at(&failed, 1).is_none());
    failed[1].tool = "tool_group".to_string();
    failed[1].status = "completed".to_string();
    assert_eq!(read_tool_group_at(&failed, 0).unwrap().0, 1);
}

#[test]
fn grep_summary_lists_all_matching_files_without_source_snippets() {
    let mut message = tool_message("grep", "grep", "Grep(needle)", "completed");
    message.detail = format!("Grep: Found 8 matches in 8 files (this page)\n{}", (0..8).map(|i| format!("src/file-{i}.rs:\n  Line 2: secret source snippet\n")).collect::<String>());
    let (_, group) = read_tool_group_at(&[message], 0).unwrap();
    assert_eq!(group.title, "Grep: 8 files");
    assert_eq!(group.text.lines().count(), 8);
    assert!(group.text.ends_with("src/file-7.rs"));
    assert!(!group.text.contains("secret"));
    assert!(group.detail.is_empty());
}

#[test]
fn glob_summary_lists_results_and_does_not_call_queries_files() {
    let mut message = tool_message("glob", "glob", "Glob(*.rs)", "completed");
    let (_, fallback) = read_tool_group_at(&[message.clone()], 0).unwrap();
    assert_eq!(fallback.title, "Glob: 1 search");
    message.detail = "Glob *.rs\nsrc/first.rs\nsrc/second.rs".into();
    let (_, group) = read_tool_group_at(&[message.clone()], 0).unwrap();
    assert_eq!(group.title, "Glob: 2 files");
    assert_eq!(group.text, "src/first.rs\nsrc/second.rs");
    message.detail = "Glob *.rs\nNo files found".into();
    assert_eq!(read_tool_group_at(&[message], 0).unwrap().1.title, "Glob: 0 files");
}

#[test]
fn code_reads_are_compact_but_image_reads_keep_their_original_preview() {
    let mut message = tool_message("read", "read", "Read(src/a.rs)", "completed");
    message.output_kind = crate::panels::agent_pane::state::NeoismAgentOutputKind::Code;
    assert_eq!(read_tool_group_at(&[message.clone()], 0).unwrap().1.title, "Read: 1 file");
    message.images.push(crate::panels::agent_pane::state::NeoismAgentImage {
        filename: "screenshot.png".into(), mime: "image/png".into(), url: "data:image/png;base64,test".into(),
    });
    assert!(read_tool_group_at(&[message], 0).is_none());
}

#[test]
fn prepared_tool_diff_sections_survive_layout_cache_roundtrip() {
    let mut patch = tool_message("patch-1", "apply_patch", "Apply patch", "completed");
    patch.detail = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1 +1 @@
-old
+new
"
    .to_string();

    // File rows are prepared immediately, even without parent disclosure.
    assert!(prepared_message_tool_diff_sections(&patch, false).is_some());
    let mut pending = patch.clone();
    pending.status = "running".to_string();
    assert!(prepared_message_tool_diff_sections(&pending, false).is_none());
    assert!(prepared_message_tool_diff_sections(&pending, true).is_none());
    let read = tool_message("read", "read", "Read(src/lib.rs)", "completed");
    assert!(prepared_message_tool_diff_sections(&read, false).is_none());
    let sections =
        prepared_message_tool_diff_sections(&patch, true).expect("diff sections");
    assert!(!sections.is_empty());

    let cache = TimelineLayoutCache {
        question_targets: Default::default(),
        epoch: 1,
        artifact_revision: None,
        source_len: 1,
        width_bucket: 100,
        scale_bucket: 4,
        gap_bucket: 72,
        content_height: 64.0,
        pages: Vec::new(),
        rows: vec![TimelineLayoutRow {
            source_index: 0,
            source_end_index: 0,
            top: 0.0,
            height: 64.0,
            display_text: None,
            display_message: Some(patch),
            markdown_blocks: None,
            tool_diff_sections: Some(sections.clone()),
            is_edit_tool: true,
        }],
        estimated_prefix_rows: 0,
        estimated_suffix_start: 1,
    };

    let restored = from_state_cache(into_state_cache(cache));
    assert_eq!(
        restored.estimated_prefix_rows, 0,
        "web/state round-trip stays fully exact"
    );
    assert_eq!(restored.estimated_suffix_start, restored.rows.len());
}

#[test]
fn visible_row_range_skips_rows_outside_registration_band() {
    let rows = vec![
        layout_row(0, 0.0, 20.0),
        layout_row(1, 30.0, 20.0),
        layout_row(2, 60.0, 20.0),
        layout_row(3, 90.0, 20.0),
    ];

    assert_eq!(visible_timeline_row_range(&rows, 35.0, 85.0), 1..3);
}

#[test]
fn visible_row_range_includes_edge_intersections() {
    let rows = vec![layout_row(0, 0.0, 20.0), layout_row(1, 20.0, 20.0)];

    assert_eq!(visible_timeline_row_range(&rows, 20.0, 20.0), 0..2);
}

#[test]
fn visible_row_range_handles_empty_or_inverted_band() {
    let rows = vec![layout_row(0, 0.0, 20.0)];

    assert_eq!(
        visible_timeline_row_range::<NeoismAgentMessage>(&[], 0.0, 100.0),
        0..0
    );
    assert_eq!(visible_timeline_row_range(&rows, 100.0, 0.0), 0..0);
    assert_eq!(visible_timeline_row_range(&rows, 25.0, 40.0), 1..1);
}

#[test]
fn virtual_source_range_maps_to_grouped_timeline_rows() {
    let mut rows = vec![
        layout_row(0, 0.0, 20.0),
        layout_row(1, 30.0, 20.0),
        layout_row(4, 60.0, 20.0),
    ];
    rows[1].source_end_index = 3;

    assert_eq!(timeline_row_range_for_source_range(&rows, 2, 4), 1..3);
    assert_eq!(timeline_row_range_for_source_range(&rows, 5, 6), 3..3);
    assert_eq!(
        timeline_row_range_for_source_range::<NeoismAgentMessage>(&[], 0, 2),
        0..0
    );
}

#[test]
fn anchor_distinguishes_duplicate_optimistic_empty_ids() {
    let messages = vec![
        text_message("", NeoismAgentMessageKind::User, "first"),
        text_message("", NeoismAgentMessageKind::User, "second"),
    ];
    let key = TimelineViewAnchorKey::for_source(&messages, 1).expect("anchor key");

    assert_eq!(resolve_timeline_view_anchor(&messages, &key), Some(1));
}

#[test]
fn anchor_source_match_requires_the_same_transcript_shape() {
    let messages = vec![text_message(
        "anchor",
        NeoismAgentMessageKind::Assistant,
        "held",
    )];
    let key = TimelineViewAnchorKey::for_source(&messages, 0).expect("anchor key");

    assert!(key.is_for_source(0, 1));
    assert!(!key.is_for_source(0, 2));
    assert!(!key.is_for_source(1, 1));
}

#[test]
fn optimistic_anchor_survives_durable_id_transition() {
    let before = vec![
        text_message("", NeoismAgentMessageKind::User, "optimistic"),
        text_message("", NeoismAgentMessageKind::User, "other"),
    ];
    let key = TimelineViewAnchorKey::for_source(&before, 0).expect("anchor key");
    let after = vec![
        text_message("message-1", NeoismAgentMessageKind::User, "optimistic"),
        text_message("", NeoismAgentMessageKind::User, "other"),
    ];

    assert_eq!(resolve_timeline_view_anchor(&after, &key), Some(0));
}

#[test]
fn duplicate_durable_anchor_does_not_jump_after_its_row_is_removed() {
    let before = vec![
        text_message("duplicate", NeoismAgentMessageKind::User, "first"),
        text_message("duplicate", NeoismAgentMessageKind::User, "second"),
    ];
    let key = TimelineViewAnchorKey::for_source(&before, 1).expect("anchor key");
    let after = vec![text_message(
        "duplicate",
        NeoismAgentMessageKind::User,
        "first",
    )];

    assert_eq!(resolve_timeline_view_anchor(&after, &key), None);
}

#[test]
fn legacy_optimistic_anchor_can_move_and_gain_a_durable_id() {
    let before = vec![
        text_message("", NeoismAgentMessageKind::User, "optimistic"),
        text_message("other", NeoismAgentMessageKind::Assistant, "answer"),
    ];
    let key = TimelineViewAnchorKey::for_source(&before, 0).expect("anchor key");
    let after = vec![
        text_message("older", NeoismAgentMessageKind::User, "older"),
        text_message("message-1", NeoismAgentMessageKind::User, "optimistic"),
        text_message("other", NeoismAgentMessageKind::Assistant, "answer"),
    ];

    assert_eq!(resolve_timeline_view_anchor(&after, &key), Some(1));
}

#[test]
fn anchor_resolution_distinguishes_tail_append_from_history_prepend_by_identity() {
    let before = vec![
        text_message("a", NeoismAgentMessageKind::User, "a"),
        text_message("anchor", NeoismAgentMessageKind::Assistant, "held"),
    ];
    let key = TimelineViewAnchorKey::for_source(&before, 1).expect("anchor key");
    let appended = vec![
        before[0].clone(),
        before[1].clone(),
        text_message("tail", NeoismAgentMessageKind::Assistant, "tail"),
    ];
    let prepended = vec![
        text_message("older", NeoismAgentMessageKind::User, "older"),
        before[0].clone(),
        before[1].clone(),
    ];

    assert_eq!(resolve_timeline_view_anchor(&appended, &key), Some(1));
    assert_eq!(resolve_timeline_view_anchor(&prepended, &key), Some(2));
}

#[test]
fn grouped_row_anchor_includes_final_child() {
    let mut rows = vec![layout_row(2, 40.0, 20.0)];
    rows[0].source_end_index = 4;

    assert_eq!(
        timeline_row_for_anchor_source(&rows, 4).map(|row| row.source_index),
        Some(2)
    );
}

#[test]
fn stale_virtual_range_is_rejected_when_it_misses_registration_band() {
    let rows = vec![
        layout_row(0, 0.0, 20.0),
        layout_row(1, 30.0, 20.0),
        layout_row(2, 60.0, 20.0),
        layout_row(3, 90.0, 20.0),
    ];
    let stale_range = 0..1;
    let visible_range = visible_timeline_row_range(&rows, 55.0, 120.0);

    assert!(!timeline_row_range_intersects_viewport(
        &rows,
        stale_range,
        55.0,
        120.0
    ));
    assert_eq!(visible_range, 2..4);
}

fn layout_row(
    source_index: usize,
    top: f32,
    height: f32,
) -> TimelineLayoutRow<NeoismAgentMessage> {
    TimelineLayoutRow {
        source_index,
        source_end_index: source_index,
        top,
        height,
        display_text: None,
        display_message: None,
        markdown_blocks: None,
        tool_diff_sections: None,
        is_edit_tool: false,
    }
}

fn lazy_cache(
    rows: Vec<TimelineLayoutRow<NeoismAgentMessage>>,
    estimated_prefix_rows: usize,
    estimated_suffix_start: usize,
) -> TimelineLayoutCache<NeoismAgentMessage> {
    let content_height = rows.last().map(|row| row.top + row.height).unwrap_or(0.0);
    TimelineLayoutCache {
        question_targets: Default::default(),
        epoch: 1,
        artifact_revision: None,
        source_len: rows.len(),
        width_bucket: 100,
        scale_bucket: 4,
        gap_bucket: 72,
        content_height,
        pages: Vec::new(),
        rows,
        estimated_prefix_rows,
        estimated_suffix_start,
    }
}

#[test]
fn prepend_rejects_estimated_edit_rows_in_reused_cache() {
    let mut rows = vec![
        layout_row(0, 0.0, 48.0),
        layout_row(1, 60.0, 48.0),
        layout_row(2, 120.0, 48.0),
    ];
    rows[2].is_edit_tool = true;
    assert!(!super::layout::prepend_cache_is_exact(&lazy_cache(
        rows.clone(),
        0,
        2
    )));
    assert!(!super::layout::prepend_cache_is_exact(&lazy_cache(
        rows.clone(),
        1,
        3
    )));
    assert!(super::layout::prepend_cache_is_exact(&lazy_cache(
        rows, 0, 3
    )));
}

#[test]
fn streaming_tail_patch_cannot_strand_estimated_edit_rows() {
    let mut rows = (0..5)
        .map(|index| layout_row(index, index as f32 * 60.0, 48.0))
        .collect::<Vec<_>>();
    rows[2].is_edit_tool = true;
    rows[3].is_edit_tool = true;
    let cache = lazy_cache(rows, 0, 2);

    // Only the first two rows were measured. Streaming at the tail must not
    // patch row 4 exactly while leaving short Edit rows 2 and 3 in the middle.
    assert_eq!(super::layout::patch_start_row(&cache, 4), None);
    assert!(!super::layout::prepend_cache_is_exact(&cache));
    // A visible-row update must not turn the entire offscreen suffix exact.
    assert_eq!(super::layout::patch_start_row(&cache, 2), None);
    assert_eq!(super::layout::patch_start_row(&cache, 1), None);
}

#[test]
fn lazy_cache_covers_a_mid_history_exact_window() {
    let rows = vec![
        layout_row(0, 0.0, 100.0),
        layout_row(1, 120.0, 100.0),
        layout_row(2, 240.0, 100.0),
        layout_row(3, 360.0, 100.0),
        layout_row(4, 480.0, 100.0),
        layout_row(5, 600.0, 100.0),
    ];
    let cache = lazy_cache(rows, 1, 5);
    // content_h=700, viewport=100, offset=350 -> scroll_top=250.
    // Exact rows [1..5) span 120..600, so both edges keep a viewport of lead.
    assert!(super::layout::lazy_cache_covers_viewport_for_test(
        &cache, 350.0, 100.0
    ));
}

#[test]
fn lazy_cache_rebuilds_when_scroll_nears_estimated_suffix() {
    let rows = vec![
        layout_row(0, 0.0, 100.0),
        layout_row(1, 120.0, 100.0),
        layout_row(2, 240.0, 100.0),
        layout_row(3, 360.0, 100.0),
        layout_row(4, 480.0, 100.0),
        layout_row(5, 600.0, 100.0),
    ];
    let cache = lazy_cache(rows, 2, 4);
    // Scrolling toward later messages (smaller offset) pushes the viewport
    // into the estimated suffix, so the cache must rebuild.
    assert!(!super::layout::lazy_cache_covers_viewport_for_test(
        &cache, 20.0, 100.0
    ));
}

#[test]
fn lazy_rebuild_keeps_reader_window_when_streaming_suffix_estimates_change() {
    let rows = (0..200)
        .map(|index| layout_row(index, index as f32 * 60.0, 48.0))
        .collect::<Vec<_>>();
    let viewport = 300.0;
    let max_scroll = rows.last().unwrap().top + 48.0 - viewport;
    // The reader is partway into row 80. Exact patch cards later in the
    // transcript made the previous bottom-distance much larger than estimates.
    for suffix_correction in [0.0, 6000.0, 30_000.0, 50_000.0] {
        let offset = max_scroll + suffix_correction - (rows[80].top + 27.0);
        let (top, index) = super::layout::lazy_window_position(
            &rows,
            max_scroll,
            offset,
            Some((80, -27.0)),
        );
        assert_eq!(index, Some(80));
        assert_eq!(top, rows[80].top + 27.0);
        if suffix_correction > 0.0 {
            assert_ne!((max_scroll - offset).max(0.0), top);
        }
    }
}

#[test]
fn lazy_reader_window_includes_tall_clipped_group_and_falls_back_if_removed() {
    let mut rows = vec![
        layout_row(0, 0.0, 48.0),
        layout_row(1, 60.0, 30.0),
        layout_row(4, 108.0, 48.0),
    ];
    rows[1].source_end_index = 3;
    // A grouped patch card can be far taller than its estimated header.
    assert_eq!(
        super::layout::lazy_window_position(&rows, 100.0, 25.0, Some((3, -1500.0))),
        (1560.0, Some(1)),
    );
    assert_eq!(
        super::layout::lazy_window_position(&rows, 100.0, 25.0, Some((9, -20.0))),
        (75.0, None),
    );
}

#[test]
fn historical_refinement_and_live_patch_only_animate_live_tail_growth() {
    let old = lazy_cache(
        vec![layout_row(0, 0.0, 100.0), layout_row(1, 120.0, 200.0)],
        1,
        2,
    );
    let baseline = super::layout::measured_tail_baseline(&old, 1);
    assert_eq!(
        baseline,
        Some(super::layout::MeasuredTailBaseline::Row {
            source: 1,
            height: 200.0
        })
    );
    let new = lazy_cache(
        vec![layout_row(0, 0.0, 30_100.0), layout_row(1, 30_120.0, 224.0)],
        0,
        2,
    );
    let growth = super::layout::measured_tail_growth(&new, baseline);
    assert_eq!(growth, 24.0);

    let mut pane = NeoismAgentPane::default();
    pane.apply_history(vec![NeoismAgentMessage::assistant("live").with_id("tail")]);
    let rect = [0.0, 0.0, 400.0, 100.0];
    pane.set_timeline_metrics(rect, old.content_height, 100.0);
    pane.apply_part_delta(Some("tail".into()), None, None, " more");
    pane.set_timeline_metrics_with_live_growth(
        rect,
        new.content_height,
        100.0,
        Some(growth),
    );
    assert_eq!(pane.timeline_scroll_offset(), 24.0);
    assert!(pane.timeline_follow_bottom());
    assert!(pane.timeline_is_inertial());

    // A geometry-only pass during the same live revision neither increases the
    // spring's existing lag nor cancels its ordinary settling animation.
    pane.set_timeline_metrics_with_live_growth(
        rect,
        new.content_height + 10_000.0,
        100.0,
        Some(0.0),
    );
    assert_eq!(pane.timeline_scroll_offset(), 24.0);
    assert!(pane.timeline_is_inertial());
}

#[test]
fn unmeasured_history_is_not_live_growth_and_quiet_rebuild_does_not_start_spring() {
    let old = lazy_cache(
        vec![layout_row(0, 0.0, 100.0), layout_row(1, 120.0, 30.0)],
        0,
        1,
    );
    assert_eq!(super::layout::measured_tail_baseline(&old, 1), None);
    let new = lazy_cache(
        vec![layout_row(0, 0.0, 100.0), layout_row(1, 120.0, 20_000.0)],
        0,
        2,
    );
    assert_eq!(super::layout::measured_tail_growth(&new, None), 0.0);

    let mut pane = NeoismAgentPane::default();
    pane.apply_history(vec![NeoismAgentMessage::assistant("live").with_id("tail")]);
    let rect = [0.0, 0.0, 400.0, 100.0];
    pane.set_timeline_metrics(rect, old.content_height, 100.0);
    pane.apply_part_delta(Some("tail".into()), None, None, " more");
    pane.set_timeline_metrics_with_live_growth(
        rect,
        new.content_height,
        100.0,
        Some(0.0),
    );
    assert_eq!(pane.timeline_scroll_offset(), 0.0);
    assert!(!pane.timeline_is_inertial());
}

#[test]
fn paginated_reader_keeps_viewport_during_repeated_streaming_rebuilds() {
    let messages = (0..200)
        .map(|index| {
            NeoismAgentMessage::assistant("history").with_id(format!("row-{index}"))
        })
        .collect::<Vec<_>>();
    let mut pane = NeoismAgentPane::default();
    pane.apply_history(messages);
    let rect = [0.0, 0.0, 400.0, 300.0];
    let body_height = 12_000.0;
    let old_top = 4800.0 + 27.0;
    pane.set_timeline_metrics(rect, body_height, 300.0);
    pane.scroll_timeline_pixels(body_height - 300.0 - old_top);
    pane.set_timeline_view_anchor(
        TimelineViewAnchorKey::for_source(pane.messages(), 80),
        -27.0,
    );
    for (iteration, suffix_height) in
        [20_000.0, 40_000.0, 25_000.0].into_iter().enumerate()
    {
        pane.scroll_timeline_wheel_pixels(10.0);
        let (key, screen_offset) = pane.timeline_view_anchor().unwrap();
        pane.apply_part_delta(Some("row-199".into()), None, None, " more");
        let source = resolve_timeline_view_anchor(pane.messages(), &key).unwrap();
        let estimated = (0..200)
            .map(|index| layout_row(index, index as f32 * 60.0, 48.0))
            .collect::<Vec<_>>();
        let (_, row) = super::layout::lazy_window_position(
            &estimated,
            body_height - 300.0,
            pane.timeline_scroll_offset(),
            Some((source, screen_offset)),
        );
        assert_eq!(row, Some(80));

        // Historical refinement above and live growth below occur together.
        let prefix_shift = iteration as f32 * 6000.0;
        let new_height = body_height + prefix_shift + suffix_height;
        pane.set_timeline_metrics_with_live_growth(rect, new_height, 300.0, Some(24.0));
        pane.restore_timeline_view_anchor(4800.0 + prefix_shift, screen_offset);
        let new_top = new_height - 300.0 - pane.timeline_scroll_offset();
        assert_eq!((4800.0 + prefix_shift) - new_top, screen_offset);
        assert!(!pane.timeline_follow_bottom());
        assert!(pane.timeline_is_inertial());
    }
}

#[test]
fn nonempty_source_history_with_no_visible_rows_keeps_empty_growth_baseline() {
    let mut cache = lazy_cache(Vec::new(), 0, 0);
    cache.source_len = 1; // blank assistant placeholder, not an empty transcript
    assert!(super::layout::reusable_timeline_cache(
        &cache, 1, 100, 4, 72, 1
    ));
    assert!(!super::layout::reusable_timeline_cache(
        &cache, 1, 200, 4, 72, 1
    ));
    let baseline = super::layout::measured_tail_baseline(&cache, 0);
    let filled = lazy_cache(vec![layout_row(0, 0.0, 900.0)], 0, 1);
    let growth = super::layout::measured_tail_growth(&filled, baseline);
    assert_eq!(growth, 900.0);

    let mut pane = NeoismAgentPane::default();
    pane.apply_history(vec![NeoismAgentMessage::assistant("").with_id("live")]);
    let rect = [0.0, 0.0, 400.0, 300.0];
    pane.set_timeline_metrics(rect, 0.0, 300.0);
    pane.apply_part_delta(Some("live".into()), None, None, "first visible live output");
    pane.set_timeline_metrics_with_live_growth(rect, 900.0, 300.0, Some(growth));
    assert_eq!(pane.timeline_scroll_offset(), 600.0);
    assert!(pane.timeline_is_inertial());
}

#[test]
fn exact_empty_suffix_and_hidden_trailing_source_preserve_live_append_animation() {
    let empty = lazy_cache(Vec::new(), 0, 0);
    let first = lazy_cache(vec![layout_row(0, 0.0, 900.0)], 0, 1);
    let baseline = super::layout::measured_tail_baseline(&empty, 0);
    assert_eq!(super::layout::measured_tail_growth(&first, baseline), 900.0);

    let mut hidden_tail = lazy_cache(vec![layout_row(0, 0.0, 200.0)], 0, 1);
    hidden_tail.source_len = 3;
    // Production append repair begins at the old last source, which is hidden.
    let baseline = super::layout::measured_tail_baseline(&hidden_tail, 2);
    let appended = lazy_cache(
        vec![layout_row(0, 0.0, 30_200.0), layout_row(3, 30_218.0, 60.0)],
        0,
        2,
    );
    assert_eq!(
        super::layout::measured_tail_growth(&appended, baseline),
        78.0
    );

    let mut pane = NeoismAgentPane::default();
    let rect = [0.0, 0.0, 400.0, 300.0];
    pane.set_timeline_metrics(rect, 0.0, 300.0);
    pane.upsert_part_message(
        NeoismAgentMessage::assistant("first live output").with_id("live"),
    );
    pane.set_timeline_metrics_with_live_growth(rect, 900.0, 300.0, Some(900.0));
    assert_eq!(pane.timeline_scroll_offset(), 600.0);
    assert!(pane.timeline_is_inertial());
}

#[test]
fn earlier_dirty_estimates_do_not_suppress_already_measured_live_tail() {
    let old = lazy_cache(
        vec![
            layout_row(0, 0.0, 30.0),
            layout_row(1, 48.0, 100.0),
            layout_row(2, 166.0, 200.0),
        ],
        1,
        3,
    );
    // A historical/artifact row is dirty alongside the streamed tail. Repair
    // starts at source 0, but animation has a separate exact boundary at row 1.
    let baseline = super::layout::measured_tail_baseline(&old, 0);
    let new = lazy_cache(
        vec![
            layout_row(0, 0.0, 30_030.0),
            layout_row(1, 30_048.0, 100.0),
            layout_row(2, 30_166.0, 224.0),
        ],
        0,
        3,
    );
    assert_eq!(super::layout::measured_tail_growth(&new, baseline), 24.0);
}

#[test]
fn measured_tail_growth_keeps_appended_live_rows_but_rejects_changed_group_boundary() {
    let old = lazy_cache(vec![layout_row(0, 0.0, 200.0)], 0, 1);
    let baseline = super::layout::measured_tail_baseline(&old, 0);
    let appended = lazy_cache(
        vec![layout_row(0, 0.0, 200.0), layout_row(1, 218.0, 60.0)],
        0,
        2,
    );
    assert_eq!(
        super::layout::measured_tail_growth(&appended, baseline),
        78.0
    );
    let changed = lazy_cache(vec![layout_row(1, 0.0, 400.0)], 0, 1);
    assert_eq!(super::layout::measured_tail_growth(&changed, baseline), 0.0);
}

#[test]
fn large_scroll_reanchors_at_destination_without_measuring_the_gap() {
    use super::layout::retarget_scrolled_anchor;
    let rows = (0..500).map(|i| layout_row(i, i as f32 * 100.0, 80.0)).collect::<Vec<_>>();
    // Home moved the bottom row down by the entire transcript height.
    assert_eq!(retarget_scrolled_anchor(&rows, 499, 49900.0, 500.0), Some((0, 0.0)));
    // The reverse jump and a partial-row landing keep the requested position.
    assert_eq!(retarget_scrolled_anchor(&rows, 0, -45027.0, 500.0), Some((450, -27.0)));
    assert_eq!(retarget_scrolled_anchor(&rows, 450, -27.0, 500.0), None);
    let tall = vec![layout_row(0, 0.0, 20000.0), layout_row(1, 20018.0, 80.0)];
    assert_eq!(retarget_scrolled_anchor(&tall, 0, -18000.0, 500.0), None);
}

#[test]
fn suffix_patch_only_measures_rows_in_an_already_exact_tail() {
    let rows = (0..500).map(|i| layout_row(i, i as f32 * 100.0, 80.0)).collect::<Vec<_>>();
    let tail = lazy_cache(rows.clone(), 490, 500);
    assert_eq!(super::layout::patch_start_row(&tail, 495), Some(495));
    assert_eq!(super::layout::patch_start_row(&tail, 40), None);
    let middle = lazy_cache(rows, 240, 260);
    assert_eq!(super::layout::patch_start_row(&middle, 250), None);
}
