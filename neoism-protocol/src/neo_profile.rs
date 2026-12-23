use super::{NeoAvatar, NeoLook};
use serde::{Deserialize, Serialize};
use std::{fs, io::Read, path::Path};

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
                if look.shape >= 8 || look.face >= 16 || look.color >= 8 || look.speed >= 3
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
    let mut avatar: NeoAvatar = serde_json::from_value(raw.clone()).map_err(|_| READ_ERROR)?;
    // Retired IDs fall back to Classic on load, but cannot be selected by new edits.
    if matches!(avatar.look.clay, Some(19 | 28..=30)) { avatar.look.clay = None; }
    if avatar.name.trim().is_empty() { avatar.name = "Neo".into(); }
    NeoProfileChange::Look(avatar.look).apply(&mut avatar)?;
    if avatar.name.chars().any(char::is_control) { return Err(READ_ERROR); }
    Ok((raw, avatar))
}

pub fn read_neo_avatar(path: &Path) -> Result<NeoAvatar, &'static str> {
    load(path).map(|(_, avatar)| avatar)
}

/// Desktop and daemon share the same lock across atomic replacements. Only
/// typed presentation fields can change; never persist the client's baseline.
pub fn update_neo_avatar(path: &Path, expected: &NeoAvatar, change: NeoProfileChange) -> Result<NeoAvatar, &'static str> {
    let dir = path.parent().ok_or(WRITE_ERROR)?;
    fs::create_dir_all(dir).map_err(|_| WRITE_ERROR)?;
    let lock = fs::File::options().create(true).write(true).truncate(false)
        .open(dir.join("neo-avatar.lock")).map_err(|_| WRITE_ERROR)?;
    lock.try_lock().map_err(|_| "Neo is being updated. Try again.")?;
    let (mut raw, mut avatar) = load(path)?;
    if &avatar != expected { return Err("Neo changed on another device. Review the latest profile and retry."); }
    change.apply(&mut avatar)?;
    let fields = serde_json::to_value(&avatar).map_err(|_| WRITE_ERROR)?;
    let stored = raw.as_object_mut().ok_or(READ_ERROR)?;
    // Classic looks omit this key, so a merge alone would resurrect the old Clay selection.
    if avatar.look.clay.is_none() { stored.remove("clay"); }
    stored.extend(fields.as_object().ok_or(WRITE_ERROR)?.clone());
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|_| WRITE_ERROR)?;
    serde_json::to_writer(&mut file, &raw).map_err(|_| WRITE_ERROR)?;
    if file.as_file().metadata().map_err(|_| WRITE_ERROR)?.len() > 8192 { return Err(WRITE_ERROR); }
    file.as_file().sync_all().map_err(|_| WRITE_ERROR)?;
    file.persist(path).map_err(|_| WRITE_ERROR)?;
    Ok(avatar)
}