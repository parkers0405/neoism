use super::*;
use rune::render::{Gpu, Offscreen, Renderer, OFFSCREEN_FORMAT, write_png};

fn capture(rt: &mut rune::Runtime<App>, key: &str) {
    let Some(prefix) = std::env::var_os("RUNE_MODAL_PNG") else { return };
    let gpu = Gpu::headless();
    let target = Offscreen::with_format(&gpu.device, 1200, 800, OFFSCREEN_FORMAT);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, (1200,800));
    renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0,0.0,0.0,1.0]);
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    let path = format!("{}-{key}.png", prefix.to_string_lossy());
    write_png(std::path::Path::new(&path),1200,800,&target.read(&gpu.device)).unwrap();
}

#[test]
fn window_dialogs() {
    for (w,h,sidebar,split) in [(1200.,800.,true,false),(960.,650.,false,true),(1380.,780.,true,true),(525.,360.,false,false)] {
        let mut app = App::new_surface(String::new());
        if split {
            app.chat_chrome.show_skills = true;
            app.open_management_tab(TabKind::Skills);
        } else { fixture(&mut app); }
        app.sidebar = None;
        if sidebar { open_history(&mut app); }
        app.chat_chrome.show_automations = true;
        crate::workflows::scene(&mut app);
        if split {
            let id = app.active_tab().id;
            app.layout.remove(id);
            app.layout.split(if sidebar { crate::panes::Axis::Horizontal } else { crate::panes::Axis::Vertical }, id);
            app.show_focused_pane();
        }
        crate::workflows::delete_scene(&mut app);
        let mut rt = chat_runtime(app, (w,h));
        let settle = |rt: &mut rune::Runtime<App>| for _ in 0..45 { rt.frame(0.016); };
        let check = |rt: &mut rune::Runtime<App>, key: &str| {
            settle(rt);
            if w == 1200. { capture(rt,key); }
            let ([x,y,cw,ch],_) = rt.presented(key).unwrap_or_else(|| panic!("missing {key}"));
            assert!((x+cw/2.-w/2.).abs()<0.5 && (y+ch/2.-h/2.).abs()<0.5,
                "{key} [{x}, {y}, {cw}, {ch}] in {w}x{h}");
            assert!(x>=8. && y>=38. && cw>0. && ch>0.);
            let actions: &[&str] = match key {
                "modal" => &["modal-actions"],
                "schedule-dialog" => &["schedule-apply", "schedule-cancel"],
                _ => &[],
            };
            for action in actions {
                let ([ax,ay,aw,ah],_) = rt.presented(action).unwrap();
                assert!(ax>=x && ay>=y && ax+aw<=x+cw+0.1 && ay+ah<=y+ch+0.1, "{action}: {ax} {ay} {aw} {ah}");
            }
        };
        check(&mut rt,"modal");
        assert_eq!(rt.state.layout.is_split(), split);
        assert_eq!(rt.state.sidebar.is_some(), sidebar);
        rt.update(|a,_| {
            a.dismiss_modal();
            assert!(matches!(a.active_tab().kind, TabKind::Automations));
            crate::workflows::design_scene(a, 2);
        });
        check(&mut rt,"schedule-dialog");
        let (x,y) = rt.find("schedule-cancel").unwrap();
        rt.pointer_down(x,y);
        rt.pointer_up(x,y);
        settle(&mut rt);
        assert!(rt.find("schedule-dialog").is_none());
        rt.update(|a,_| super::super::navigation::open_settings(a));
        check(&mut rt,"settings-modal");
        rt.update(|a,_| a.open_selection(crate::agent::slash::Kind::Model));
        check(&mut rt,"prompt-picker");
    }
}

#[test]
fn oversized_dialog_keeps_actions_inside_safe_window() {
    let mut app = App::new_surface(String::new());
    app.modal = Some(crate::ui::modal::Modal::notice("Details", &"Long message\n".repeat(80)));
    let mut rt = chat_runtime(app, (490., 420.));
    rt.set_safe_area([12., 44., 16., 0.]);
    for _ in 0..45 { rt.frame(0.016); }
    let rect = |key| rt.presented(key).unwrap().0;
    let [x,y,w,h] = rect("modal");
    assert!(x >= 44. && y >= 42. && (x+w/2.-245.).abs()<0.5 && (y+h/2.-210.).abs()<0.5);
    let [_,body,_,bh] = rect("modal-body");
    let [ax,ay,aw,ah] = rect("modal-actions");
    assert!(bh > 0. && body+bh <= ay && ay+ah <= y+h);
    let (x, y) = (ax + aw/2., ay + ah/2.);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.016);
    assert!(rt.state.modal.is_none());
}