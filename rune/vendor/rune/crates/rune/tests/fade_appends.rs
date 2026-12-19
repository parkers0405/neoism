//! Exercise the same reveal-tracked text subtree that rune-kit's Markdown emits.
use rune::{Cx, El, Env, Runtime, col, text};

struct Doc {
    body: String,
    fade: Option<f32>,
    reduced: bool,
    hidden: bool,
}

fn view(s: &Doc, cx: &mut Cx<Doc>) -> El {
    cx.reduced_motion(s.reduced);
    let mut root = col().instant_changes();
    if !s.hidden {
        root = root.child(text(s.body.clone()).wrap().key("body").reveal(0.0));
    }
    if let Some(seconds) = s.fade { root = root.fade_appends(seconds); }
    root
}

fn runtime(fade: Option<f32>) -> Runtime<Doc> {
    let doc = Doc { body: "A".into(), fade, reduced: false, hidden: false };
    let mut rt = Runtime::new(doc, view, (480.0, 240.0), Env::new(true, 2.0));
    rt.frame(0.0);
    assert!(!revealing(&rt));
    rt
}

fn revealing(rt: &Runtime<Doc>) -> bool {
    rt.elements().iter().any(|e| e.revealing)
}

fn alpha(rt: &Runtime<Doc>) -> Vec<f32> {
    rt.instances.iter().filter(|i| i.params[1] == rune::render::KIND_GLYPH).map(|i| i.fill[3]).collect()
}

#[test]
fn instant_append_staggers_without_restarting_or_growing_a_backlog() {
    let mut rt = runtime(Some(0.30));
    rt.update(|s, tx| { s.body.push_str(" B C"); tx.instant(); });
    rt.frame(0.0);
    assert!(revealing(&rt));
    for _ in 0..5 { rt.frame(0.02); }
    let a = alpha(&rt);
    assert_eq!(a.len(), 3);
    assert!(a[0] == 1.0 && (0.20..0.32).contains(&a[1]) && a[1] > a[2] && a[2] > 0.0, "{a:?}");
    rt.update(|s, tx| { s.body.push_str("D E"); tx.instant(); });
    rt.frame(0.0);
    rt.frame(0.03);
    let b = alpha(&rt);
    assert_eq!(b.len(), 5);
    assert!(b[1] > a[1] && b[2] > a[2] && b[2] == b[3] && b[3] > b[4] && b[4] > 0.0, "{b:?}");
    rt.update(|s, _| s.body.push_str(&" test".repeat(50)));
    rt.frame(0.0);
    for _ in 0..18 { rt.frame(0.025); }
    assert!(!revealing(&rt));
    assert!(alpha(&rt).iter().all(|a| *a == 1.0));
}

#[test]
fn unicode_continuation_rewrite_and_remount_land_whole() {
    let mut rt = runtime(Some(0.15));
    rt.update(|s, _| s.body.push_str("é\u{301}"));
    rt.frame(0.01);
    assert!(!revealing(&rt));
    rt.update(|s, _| s.body.push_str("\u{2003}東京"));
    rt.frame(0.01);
    assert!(revealing(&rt));
    rt.update(|s, _| s.body = "new markdown with a longer prefix".into());
    rt.frame(0.01);
    assert!(!revealing(&rt));
    for hidden in [true, false] {
        rt.update(|s, _| s.hidden = hidden);
        rt.frame(0.01);
        assert!(!revealing(&rt));
    }
}

#[test]
fn completion_and_reduced_motion_cancel_active_words() {
    for reduced in [false, true] {
        let mut rt = runtime(Some(0.15));
        rt.update(|s, _| s.body.push_str(" B"));
        rt.frame(0.01);
        assert!(revealing(&rt));
        rt.update(|s, _| {
            if reduced { s.reduced = true; } else { s.fade = Some(0.0); }
            s.body.push_str(" C");
        });
        rt.frame(0.01);
        assert!(!revealing(&rt));
        assert_eq!(alpha(&rt), vec![1.0; 3]);
    }
    let mut rt = runtime(None);
    rt.update(|s, _| s.body.push_str(" B"));
    rt.frame(0.01);
    assert!(!revealing(&rt));
}