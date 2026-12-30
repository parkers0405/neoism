use super::{NeoAvatar, NeoLook};
use serde::{Deserialize, Serialize};
use std::{fs, io::Read, path::Path};

impl<'de> Deserialize<'de> for NeoLook {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        // A saved palette index (including Cream at zero) must not inherit
        // the white RGB override. Only use white when neither colour was set.
        fn palette<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<usize>, D::Error> {
            usize::deserialize(de).map(Some)
        }
        #[derive(Deserialize)]
        #[serde(default)]
        struct Stored {
            shape: usize, face: usize, speed: usize, follow: bool, blink: bool,
            #[serde(deserialize_with = "palette")]
            color: Option<usize>,
            clay: Option<usize>,
            #[serde(deserialize_with = "NeoLook::deserialize_dough_color")]
            dough_color: usize,
            dough_rgb: Option<[u8; 3]>, dough_plain: bool,
            clay_shapes: u8, shape_rgb: Option<[u8; 3]>,
        }
        impl Default for Stored {
            fn default() -> Self {
                let NeoLook { shape, face, speed, follow, blink, clay, dough_color, dough_rgb,
                    dough_plain, clay_shapes, .. } = NeoLook::default();
                Self { shape, face, speed, follow, blink, clay, dough_color, dough_rgb,
                    dough_plain, clay_shapes, color: None, shape_rgb: None }
            }
        }
        let Stored { shape, face, speed, follow, blink, clay, dough_color, dough_rgb,
            dough_plain, clay_shapes, color, shape_rgb } = Stored::deserialize(de)?;
        let defaults = NeoLook::default();
        Ok(Self { shape, face, speed, follow, blink, clay, dough_color, dough_rgb,
            dough_plain, clay_shapes, color: color.unwrap_or(defaults.color),
            shape_rgb: if color.is_some() { shape_rgb } else { shape_rgb.or(defaults.shape_rgb) } })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NeoProfileUpdate {
    pub session: String,
    pub expected: NeoAvatar,
    pub change: NeoProfileChange,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum NeoProfileChange {
    Name(String),
    Look(NeoLook),
}

impl NeoProfileChange {
    pub fn apply(self, avatar: &mut NeoAvatar) -> Result<(), &'static str> {
        match self {
            Self::Name(name) => {
                if name.trim().is_empty() || name.chars().any(char::is_control) || name.chars().count() > 64 {
                    return Err("Use a name of 1 to 64 characters without control characters.");
                }
                avatar.name = name.trim().to_owned();
            }
            Self::Look(look) => {
                if look.shape >= NeoLook::SHAPE_COUNT || look.face >= 16 || look.color >= 8 || look.speed >= 3
                    || look.dough_color >= NeoLook::DOUGH_COLOR_COUNT
                    || look.clay.is_some_and(|id| !NeoLook::valid_clay(id))
                {
                    return Err("Unsupported Neo appearance.");
                }
                avatar.look = look;
            }
        }
        Ok(())
    }
}

const READ_ERROR: &str = "Cannot read the host's Neo profile.";
const WRITE_ERROR: &str = "Cannot save the host's Neo profile.";

fn load(path: &Path) -> Result<(serde_json::Value, NeoAvatar), &'static str> {
    let raw: serde_json::Value = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((serde_json::json!({}), NeoAvatar::default())),
        Ok(meta) if meta.is_file() && meta.len() <= 8192 => {
            let mut bytes = Vec::new();
            fs::File::open(path).map_err(|_| READ_ERROR)?.take(8193).read_to_end(&mut bytes).map_err(|_| READ_ERROR)?;
            if bytes.len() > 8192 { return Err(READ_ERROR); }
            serde_json::from_slice(&bytes).map_err(|_| READ_ERROR)?
        }
        _ => return Err(READ_ERROR),
    };
    decode(raw)
}

fn decode(raw: serde_json::Value) -> Result<(serde_json::Value, NeoAvatar), &'static str> {
    let mut avatar: NeoAvatar = serde_json::from_value(raw.clone()).map_err(|_| READ_ERROR)?;
    // Retired IDs fall back to Classic on load, but cannot be selected by new edits.
    if matches!(avatar.look.clay, Some(19 | 28..=30)) { avatar.look.clay = None; }
    if avatar.name.trim().is_empty() { avatar.name = "Neo".into(); }
    NeoProfileChange::Look(avatar.look).apply(&mut avatar)?;
    if avatar.name.chars().any(char::is_control) { return Err(READ_ERROR); }
    Ok((raw, avatar))
}

pub fn read_neo_avatar(path: &Path) -> Result<NeoAvatar, &'static str> {
    if path.ends_with("config.json") {
        return Ok(config_avatar(path)?.1.map(|(_, avatar)| avatar).unwrap_or_default());
    }
    load(path).map(|(_, avatar)| avatar)
}

type Profile = (serde_json::Value, NeoAvatar);

fn config_avatar(path: &Path) -> Result<(String, Option<Profile>), &'static str> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "{}\n".into(),
        Err(_) => return Err(READ_ERROR),
    };
    let profile = crate::jsonc_edit::section(&text, "neo").map_err(|_| READ_ERROR)?.map(|raw| {
        let mut appearance = raw.get("appearance").cloned().unwrap_or_else(|| serde_json::json!({}));
        if !raw.is_object() || !appearance.is_object() { return Err(READ_ERROR); }
        if let Some(name) = raw.get("name") { appearance["name"] = name.clone(); }
        let (_, avatar) = decode(appearance)?;
        Ok((raw, avatar))
    }).transpose()?;
    Ok((text, profile))
}

/// The host owns the profile. Clients only supply a typed edit, never a config document.
pub fn config_neo_avatar(path: &Path, state: &Path, edit: Option<(&NeoAvatar, NeoProfileChange)>) -> Result<NeoAvatar, &'static str> {
    if !path.ends_with("config.json") {
        return match edit {
            Some((expected, change)) => update_neo_avatar(path, expected, change),
            None => initialize_neo_avatar(path),
        };
    }
    fs::create_dir_all(state).map_err(|_| WRITE_ERROR)?;
    let lock = fs::File::options().create(true).write(true).truncate(false)
        .open(state.join("config.lock")).map_err(|_| WRITE_ERROR)?;
    if edit.is_none() { lock.lock().map_err(|_| WRITE_ERROR)?; }
    else { lock.try_lock().map_err(|_| "Neo is being updated. Try again.")?; }
    let root = path.parent().ok_or(WRITE_ERROR)?;
    fs::create_dir_all(root).map_err(|_| WRITE_ERROR)?;
    let target = if path.is_symlink() { path.canonicalize().map_err(|_| WRITE_ERROR)? } else { path.to_owned() };
    let (text, existing) = config_avatar(&target)?;
    let old = [state.join("neo-avatar.json"), root.join("state/neo-avatar.json"), root.join("neo-avatar.json")];
    let mut imported = None;
    let (mut raw, mut avatar) = if let Some(profile) = existing {
        if edit.is_none() { return Ok(profile.1); }
        profile
    } else if let Some(file) = old.iter().find(|p| p.exists()) {
        imported = Some(file);
        let (mut legacy, avatar) = load(file)?;
        legacy.as_object_mut().ok_or(READ_ERROR)?.remove("name");
        (serde_json::json!({"appearance": legacy}), avatar)
    } else {
        let mut avatar = NeoAvatar::default();
        if edit.is_none() { avatar.look = random_starter(); }
        (serde_json::json!({}), avatar)
    };
    if let Some((expected, change)) = edit {
        if &avatar != expected { return Err("Neo changed on another device. Review the latest profile and retry."); }
        change.apply(&mut avatar)?;
    }
    raw["name"] = serde_json::json!(avatar.name);
    let appearance = raw.as_object_mut().ok_or(READ_ERROR)?.entry("appearance").or_insert_with(|| serde_json::json!({}));
    merge_fields(appearance, &avatar)?;
    appearance.as_object_mut().ok_or(READ_ERROR)?.remove("name");
    let updated = crate::jsonc_edit::set_path(&text, &["neo"], raw).map_err(|_| WRITE_ERROR)?;
    let mut tmp = tempfile::NamedTempFile::new_in(target.parent().ok_or(WRITE_ERROR)?).map_err(|_| WRITE_ERROR)?;
    use std::io::Write;
    tmp.write_all(updated.as_bytes()).map_err(|_| WRITE_ERROR)?;
    tmp.as_file().sync_all().map_err(|_| WRITE_ERROR)?;
    if target.exists() {
        if fs::read_to_string(&target).map_err(|_| READ_ERROR)? != text { return Err(WRITE_ERROR); }
        tmp.persist(&target).map_err(|_| WRITE_ERROR)?;
    } else {
        tmp.persist_noclobber(&target).map_err(|_| WRITE_ERROR)?;
    }
    if let Some(file) = imported {
        let backup = state.join("migrations");
        if fs::create_dir_all(&backup).is_ok() && !backup.join("neo-avatar.json").exists() {
            let _ = fs::rename(file, backup.join("neo-avatar.json"));
        }
    }
    Ok(avatar)
}

fn starters() -> impl Iterator<Item = NeoLook> {
    (0..NeoLook::SHAPE_COUNT).map(|shape| NeoLook { shape, ..Default::default() })
        .chain(NeoLook::CLAY_IDS.into_iter().filter(|&id| NeoLook::clay_group(id).is_some())
            .map(|id| NeoLook { clay: Some(id), ..Default::default() }))
}

/// Only an identity owner creates a starter. Reads, fallback avatars and wire defaults stay inert.
pub fn initialize_neo_avatar(path: &Path) -> Result<NeoAvatar, &'static str> {
    initialize_with(path, random_starter)
}

fn random_starter() -> NeoLook {
    let random = uuid::Uuid::new_v4().as_u128() as u32;
    starters().nth(random as usize % starters().count()).unwrap()
}

fn initialize_with(path: &Path, choose: impl FnOnce() -> NeoLook) -> Result<NeoAvatar, &'static str> {
    match fs::symlink_metadata(path) {
        Ok(_) => return read_neo_avatar(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(_) => return Err(READ_ERROR),
    }
    let dir = path.parent().ok_or(WRITE_ERROR)?;
    let lock = profile_lock(dir)?;
    lock.lock().map_err(|_| WRITE_ERROR)?;
    // Another window, host or explicit edit may have won while we waited.
    if fs::symlink_metadata(path).is_ok() { return read_neo_avatar(path); }
    let avatar = NeoAvatar { look: choose(), ..Default::default() };
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|_| WRITE_ERROR)?;
    serde_json::to_writer(&mut file, &avatar).map_err(|_| WRITE_ERROR)?;
    file.as_file().sync_all().map_err(|_| WRITE_ERROR)?;
    match file.persist_noclobber(path) {
        Ok(_) => Ok(avatar),
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => read_neo_avatar(path),
        Err(_) => Err(WRITE_ERROR),
    }
}

fn profile_lock(dir: &Path) -> Result<fs::File, &'static str> {
    fs::create_dir_all(dir).map_err(|_| WRITE_ERROR)?;
    fs::File::options().create(true).write(true).truncate(false)
        .open(dir.join("neo-avatar.lock")).map_err(|_| WRITE_ERROR)
}

/// Desktop and daemon share the same lock across atomic replacements. Only
/// typed presentation fields can change; never persist the client's baseline.
pub fn update_neo_avatar(path: &Path, expected: &NeoAvatar, change: NeoProfileChange) -> Result<NeoAvatar, &'static str> {
    let dir = path.parent().ok_or(WRITE_ERROR)?;
    let lock = profile_lock(dir)?;
    lock.try_lock().map_err(|_| "Neo is being updated. Try again.")?;
    let (mut raw, mut avatar) = load(path)?;
    if &avatar != expected { return Err("Neo changed on another device. Review the latest profile and retry."); }
    change.apply(&mut avatar)?;
    merge_fields(&mut raw, &avatar)?;
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|_| WRITE_ERROR)?;
    serde_json::to_writer(&mut file, &raw).map_err(|_| WRITE_ERROR)?;
    if file.as_file().metadata().map_err(|_| WRITE_ERROR)?.len() > 8192 { return Err(WRITE_ERROR); }
    file.as_file().sync_all().map_err(|_| WRITE_ERROR)?;
    file.persist(path).map_err(|_| WRITE_ERROR)?;
    Ok(avatar)
}

fn merge_fields(raw: &mut serde_json::Value, avatar: &NeoAvatar) -> Result<(), &'static str> {
    let fields = serde_json::to_value(avatar).map_err(|_| WRITE_ERROR)?;
    let stored = raw.as_object_mut().ok_or(READ_ERROR)?;
    if avatar.look.clay.is_none() { stored.remove("clay"); }
    if avatar.look.shape_rgb.is_none() { stored.remove("shape_rgb"); }
    stored.extend(fields.as_object().ok_or(WRITE_ERROR)?.clone());
    Ok(())
}

#[cfg(test)]
mod starter_tests {
    use super::*;

    #[test]
    fn config_profile_import_and_host_edits_preserve_other_settings() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.json");
        let state = tmp.path().join("state");
        fs::write(&path, "{ // keep\n \"agent\": {\"model\":\"local\"},\n}").unwrap();
        fs::write(tmp.path().join("neo-avatar.json"), r#"{"name":"Sky","clay":2}"#).unwrap();
        let before = config_neo_avatar(&path, &state, None).unwrap();
        assert_eq!(before.name, "Sky");
        assert_eq!(before.look.clay, Some(2));
        let change = || NeoProfileChange::Name("River".into());
        let saved = config_neo_avatar(&path, &state, Some((&before, change()))).unwrap();
        assert_eq!(saved.name, "River");
        assert_eq!(read_neo_avatar(&path).unwrap(), saved);
        assert!(config_neo_avatar(&path, &state, Some((&before, change()))).is_err());
        assert!(fs::read_to_string(path).unwrap().contains("// keep\n \"agent\": {\"model\":\"local\"}"));
        assert!(state.join("migrations/neo-avatar.json").exists());
    }

    #[test]
    fn eligible_starters_are_exactly_the_visible_choices() {
        let choices: Vec<_> = starters().collect();
        assert_eq!(choices.len(), 55);
        for (shape, look) in choices[..8].iter().enumerate() {
            assert_eq!((look.shape, look.clay, look.shape_rgb, look.clay_style()), (shape, None, Some([255; 3]), true));
        }
        assert_eq!(choices[8..].iter().map(|v| v.clay.unwrap()).collect::<Vec<_>>(),
            (0..=50).filter(|id| !matches!(id, 19 | 28..=30)).collect::<Vec<_>>());
    }

    #[test]
    fn create_once_and_never_replace_an_explicit_choice() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("neo-avatar.json");
        let first = initialize_with(&path, || starters().last().unwrap()).unwrap();
        assert_eq!(first.look.clay, Some(50));
        assert_eq!(initialize_with(&path, || panic!("rerolled")).unwrap(), first);
        let manual = NeoLook { shape: 3, shape_rgb: Some([1,2,3]), clay_shapes: 0, ..Default::default() };
        let saved = update_neo_avatar(&path, &first, NeoProfileChange::Look(manual)).unwrap();
        assert_eq!(initialize_with(&path, || panic!("overwrote manual")).unwrap(), saved);
        let early = dir.path().join("onboarding.json");
        update_neo_avatar(&early, &NeoAvatar::default(), NeoProfileChange::Look(manual)).unwrap();
        assert_eq!(initialize_with(&early, || panic!("overwrote onboarding")).unwrap().look, manual);
        for bytes in [r#"{}"#, r#"{"clay":51,"color":0,"clay_shapes":0}"#, "invalid"] {
            fs::write(&path, bytes).unwrap();
            assert_eq!(initialize_with(&path, || panic!("existing file")), read_neo_avatar(&path));
            assert_eq!(fs::read_to_string(&path).unwrap(), bytes);
        }
    }
}