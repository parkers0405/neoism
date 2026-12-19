use neoism_protocol::agent::{read_neo_avatar, update_neo_avatar, NeoProfileChange::*, NeoProfileUpdate};
use std::fs;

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