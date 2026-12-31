use super::*;
use crate::shells::chat_first::{skills, view::root};

type Rt = rune::Runtime<App>;

fn click(rt: &mut Rt, key: &str) {
    let [x,y,w,h] = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
    let (x,y) = (x+w/2.0, y+h/2.0);
    rt.pointer_move(x,y);
    rt.pointer_down(x,y);
    rt.pointer_up(x,y);
    rt.frame(0.016);
}

#[test]
fn pointer_delete_cancel_failure_and_refresh() {
    let mut app = App::new_surface(String::new());
    skills::edit_scene(&mut app);
    let (daemon, requests) = Daemon::capture_scoped_requests();
    app.daemon = Some(daemon);
    let form = app.composer.picker.as_mut().unwrap().skill_form.as_mut().unwrap();
    let original = form.original.clone().unwrap();
    let path = form.path.clone();
    form.name = TextEdit::new("unsaved");
    let draft = "- draft\n".repeat(80);
    form.instructions = TextEdit::new(&draft);
    form.error = Some("prior error".into());
    let mut rt = Rt::new(app, root, (1280.0, 760.0), rune::Env::default());
    rt.frame(0.0);
    let top = |rt: &Rt| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("skill-input:Instructions")).unwrap().rect[1];
    let initial = top(&rt);
    rt.update(|_,tx| tx.scroll_to_instant("skill-fields", 0.0, 150.0));
    rt.frame(0.016);
    let scrolled = top(&rt);
    assert!(scrolled < initial-50.0);
    let preserved = |rt: &Rt| {
        let form = rt.state.skills_page().unwrap().skill_form.as_ref().unwrap();
        assert_eq!(form.name.text, "unsaved");
        assert_eq!(form.instructions.text, draft);
        assert_eq!(form.error.as_deref(), Some("prior error"));
        assert!((top(rt)-scrolled).abs() < 1.0);
    };
    click(&mut rt,"skill-button:Delete");
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Delete “code-review”?")));
    click(&mut rt,"skill-button:Cancel");
    preserved(&rt);
    assert!(requests().is_empty());
    for fail in [true, false] {
        click(&mut rt,"skill-button:Delete");
        click(&mut rt,"skill-button:Delete skill");
        let batch = requests();
        let [(id,Family::Files,message,scope)] = batch.as_slice() else { panic!("expected one Files request") };
        assert_eq!(scope.as_ref(), Some(&rt.state.cwd));
        assert_eq!(*message, json!({"DeleteSkill":{"path":path,"original":original}}));
        if fail {
            rt.update(|a,_| assert!(a.skill_file_reply(*id, &json!({"Error":{"message":"denied"}}))));
            rt.frame(0.016);
            preserved(&rt);
            assert_eq!(rt.state.skills_page().unwrap().skill_form.as_ref().unwrap().delete_error.as_deref(), Some("denied"));
        } else {
            rt.update(|a,_| assert!(a.skill_file_reply(*id, &json!({"Deleted":{"path":path,"was_dir":false}}))));
            assert!(rt.state.skills_page().unwrap().skill_form.is_none());
            assert!(rt.state.skills_page().unwrap().loading);
        }
    }
}

#[test]
fn pointer_read_only_and_create_have_no_delete() {
    use neoism_protocol::agent::{AgentServerMessage, SkillInfo};
    let mut app = App::new_surface(String::new());
    skills::scene(&mut app);
    app.apply_slash_event(&AgentServerMessage::SkillCatalog { skills: vec![SkillInfo {
        name: "builtin".into(), description: "Bundled".into(), path: Some("builtin/skills/test/SKILL.md".into()),
    }] });
    let mut rt = Rt::new(app, root, (1280.0, 760.0), rune::Env::default());
    rt.frame(0.0);
    click(&mut rt,"skills-row:0");
    assert!(rt.state.skills_page().unwrap().skill_form.is_none());
    click(&mut rt,"add:New Skill");
    assert!(rt.state.skills_page().unwrap().skill_form.is_some());
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("skill-button:Delete")));
}