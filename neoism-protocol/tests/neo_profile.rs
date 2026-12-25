use neoism_protocol::agent::{read_neo_avatar, update_neo_avatar, AgentServerMessage, NeoAvatar, NeoLook, NeoProfileChange::*, NeoProfileUpdate};
use serde_json::{json, Value};
use std::fs;

#[test]
fn unconfigured_profiles_start_on_a_white_textured_circle() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("neo-avatar.json");
    let fresh = read_neo_avatar(&path).unwrap();
    assert_eq!(fresh, NeoAvatar::default());
    assert_eq!((fresh.look.clay, fresh.look.shape), (None, 0));
    assert_eq!(fresh.look.shape_rgb, Some([255; 3]));
    assert_eq!(fresh.look.clay_shapes, 0xff);
    assert_eq!((fresh.look.dough_color, fresh.look.dough_plain), (0, false));
    assert!(!path.exists());
    let renamed = update_neo_avatar(&path, &fresh, Name("Sky".into())).unwrap();
    assert_eq!(read_neo_avatar(&path).unwrap().look, fresh.look);
    let cream = NeoLook { shape_rgb: None, ..fresh.look };
    update_neo_avatar(&path, &renamed, Look(cream)).unwrap();
    assert_eq!(read_neo_avatar(&path).unwrap().look, cream);
    for legacy in [json!({}), json!({"name":"Pip"}), json!({"clay":null}), json!({"clay":42})] {
        fs::write(&path, legacy.to_string()).unwrap();
        let avatar = read_neo_avatar(&path).unwrap();
        assert_eq!(avatar.look, NeoLook { clay: legacy["clay"].as_u64().map(|id| id as usize), ..fresh.look });
        assert_eq!(serde_json::from_value::<NeoAvatar>(legacy).unwrap(), avatar);
    }
}

#[test]
fn legacy_palette_and_explicit_finish_masks_survive_paired_round_trips() {
    for (color, mask) in [(0, 0), (5, 0xaa)] {
        let avatar: NeoAvatar = serde_json::from_value(json!({
            "name":"Pip", "shape":2, "color":color, "clay_shapes":mask
        })).unwrap();
        assert_eq!(avatar.look.color, color);
        assert_eq!(avatar.look.shape_rgb, None);
        assert_eq!(avatar.look.clay_shapes, mask);
        let reply = AgentServerMessage::NeoAppearance(avatar);
        assert_eq!(serde_json::from_value::<AgentServerMessage>(json!(reply)).unwrap(), reply);
    }
    let custom: NeoLook = serde_json::from_value(json!({"shape_rgb":[1,2,3]})).unwrap();
    assert_eq!(custom.shape_rgb, Some([1,2,3]));
    assert!(custom.clay_style());
}

#[test]
fn paired_dough_settings_persist_reset_and_reject_invalid_colors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("neo-avatar.json");
    let fresh = read_neo_avatar(&path).unwrap();
    let edit: NeoProfileUpdate = serde_json::from_value(json!({
        "session":"socket", "expected":fresh,
        "change":{"Look":{"clay":0,"dough_color":7,"dough_rgb":[59,176,189],"dough_plain":true}}
    })).unwrap();
    let saved = update_neo_avatar(&path, &edit.expected, edit.change).unwrap();
    assert_eq!((saved.look.dough_color, saved.look.dough_plain), (7, true));
    assert!(saved.look.clay_style(), "legacy Smooth Dough must render sculpted");
    assert_eq!(saved.look.dough_rgb,Some([59,176,189]));
    assert_eq!(read_neo_avatar(&path).unwrap(), saved);
    assert!(update_neo_avatar(&path, &fresh, Name("Stale".into())).is_err());
    let reply = AgentServerMessage::NeoProfile {
        session: edit.session, avatar: saved.clone(), request_id: 1, error: None,
    };
    assert_eq!(serde_json::from_value::<AgentServerMessage>(json!(reply)).unwrap(), reply);
    update_neo_avatar(&path, &saved, Look(fresh.look)).unwrap();
    assert_eq!(read_neo_avatar(&path).unwrap(), fresh);
    for dough_color in [8, usize::MAX] {
        let invalid = NeoLook { dough_color, ..fresh.look };
        assert!(update_neo_avatar(&path, &fresh, Look(invalid)).is_err());
        assert_eq!(read_neo_avatar(&path).unwrap(), fresh);
        assert!(serde_json::from_value::<AgentServerMessage>(json!({"NeoAppearance":invalid})).is_err());
    }
    for invalid in [json!({"dough_color":8}), json!({"dough_color":-1}), json!({"dough_plain":1})] {
        fs::write(&path, invalid.to_string()).unwrap();
        assert!(read_neo_avatar(&path).is_err());
    }
}

#[test]
fn each_shape_keeps_its_style_across_reload_and_paired_edits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("neo-avatar.json");
    for shape in 0..8 {
        fs::write(&path,json!({"shape":shape,"color":5,"face":7}).to_string()).unwrap();
        let mut avatar = read_neo_avatar(&path).unwrap();
        assert!(avatar.look.clay_style());
        assert_eq!(avatar.look.shape_rgb, None);
        for clay in [false,true] {
            let mut look = avatar.look;
            look.set_clay_style(clay);
            let edit: NeoProfileUpdate = serde_json::from_value(json!({"session":"phone","expected":avatar,"change":Look(look)})).unwrap();
            update_neo_avatar(&path,&edit.expected,edit.change).unwrap();
            avatar = read_neo_avatar(&path).unwrap();
            assert_eq!(avatar.look.clay_style(),clay);
            assert_eq!((avatar.look.shape,avatar.look.color,avatar.look.face),(shape,5,7));
            let mut other = avatar.look;
            other.shape = (shape+1)%8;
            assert!(other.clay_style());
        }
    }
}

#[test]
fn paired_clay_edit_round_trips_and_restores_classic_profile() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("neo-avatar.json");
    let classic = json!({"name":"Pip", "shape":7, "face":15, "color":6, "speed":2,
                         "follow":false, "blink":false, "dough_color":0, "dough_rgb":null,"dough_plain":false,"clay_shapes":0});
    let mut saved = classic.clone();
    saved["private"] = true.into();
    for retired in [19, 28, 29, 30] {
        saved["clay"] = retired.into();
        fs::write(&path, saved.to_string()).unwrap();
        assert_eq!(json!(read_neo_avatar(&path).unwrap()), classic);
    }
    let baseline = read_neo_avatar(&path).unwrap();

    let mut look = json!(baseline.look);
    look["clay"] = 50.into();
    let edit: NeoProfileUpdate = serde_json::from_value(json!({
        "session":"socket", "expected":classic, "change":{"Look":look}
    })).unwrap();
    let clay = update_neo_avatar(&path, &edit.expected, edit.change).unwrap();
    assert_eq!(clay.look.clay, Some(50));
    assert_eq!(read_neo_avatar(&path).unwrap(), clay);
    assert!(update_neo_avatar(&path, &baseline, Name("Stale".into())).is_err());

    let reply = AgentServerMessage::NeoProfile {
        session: edit.session, avatar: clay.clone(), request_id: 1, error: None,
    };
    let wire = json!(reply);
    assert_eq!(wire["NeoProfile"]["avatar"]["clay"], 50);
    assert_eq!(serde_json::from_value::<AgentServerMessage>(wire).unwrap(), reply);
    let renamed = update_neo_avatar(&path, &clay, Name("Sky".into())).unwrap();
    assert_eq!(renamed.look, clay.look);
    let mut restored = renamed.look;
    restored.clay = None;
    assert_eq!(restored, baseline.look);
    update_neo_avatar(&path, &renamed, Look(restored)).unwrap();
    saved["name"] = "Sky".into();
    saved.as_object_mut().unwrap().remove("clay");
    assert_eq!(serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap(), saved);
}

#[test]
fn clay_bounds_apply_to_edits_and_disk_without_relaxing_classic_checks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("neo-avatar.json");
    assert_eq!(NeoLook::CLAY_COUNT, 48);
    let mut current = read_neo_avatar(&path).unwrap();
    for id in (0..=18).chain(20..=27).chain(31..=51) {
        let mut look = current.look;
        look.clay = Some(id);
        current = update_neo_avatar(&path, &current, Look(look)).unwrap();
        assert_eq!(read_neo_avatar(&path).unwrap().look, look);
    }
    let mut look = current.look;
    look.shape = 8;
    assert!(update_neo_avatar(&path, &current, Look(look)).is_err());
    look = current.look;
    for id in [19, 28, 29, 30, 52, usize::MAX] {
        look.clay = Some(id);
        assert!(update_neo_avatar(&path, &current, Look(look)).is_err());
    }
    assert_eq!(read_neo_avatar(&path).unwrap(), current);
    fs::write(&path, r#"{"clay":52}"#).unwrap();
    assert!(read_neo_avatar(&path).is_err());
}

#[test]
fn host_profile_is_atomic_scoped_and_conflict_checked() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("neo-avatar.json");
    fs::write(&path, r#"{"name":"Pip","color":5,"extra":true}"#).unwrap();
    let old = read_neo_avatar(&path).unwrap();
    let renamed = update_neo_avatar(&path, &old, Name(" Sky ".into())).unwrap();
    assert_eq!(renamed.name, "Sky");
    assert_eq!(renamed.look.color, 5);
    assert!(update_neo_avatar(&path, &old, Look(old.look)).is_err());
    let mut look = old.look;
    look.shape = 4;
    let result = update_neo_avatar(&path, &renamed, Look(look)).unwrap();
    assert_eq!(result.name, "Sky");
    assert_eq!(result.look, look);
    assert_eq!(result, read_neo_avatar(&path).unwrap());
    let saved = fs::read(&path).unwrap();
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&saved).unwrap()["extra"], true);
    look.speed = 3;
    for change in [Look(look), Name(" ".into()), Name("bad\n".into()), Name("x".repeat(65))] {
        assert!(update_neo_avatar(&path, &result, change).is_err());
    }
    assert_eq!(saved, fs::read(&path).unwrap());
    let mut request = serde_json::json!({"session":"socket", "expected":result, "change":{"Name":"Pip"}});
    assert!(serde_json::from_value::<NeoProfileUpdate>(request.clone()).is_ok());
    request["path"] = "config.json".into();
    assert!(serde_json::from_value::<NeoProfileUpdate>(request).is_err());
}

#[cfg(unix)]
#[test]
fn never_follow_a_profile_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("neo-avatar.json");
    let expected = read_neo_avatar(&path).unwrap();
    let other = dir.path().join("other");
    fs::write(&other, "{}").unwrap();
    std::os::unix::fs::symlink(&other, &path).unwrap();
    assert!(update_neo_avatar(&path, &expected, Name("Sky".into())).is_err());
    assert_eq!(fs::read_to_string(other).unwrap(), "{}");
}