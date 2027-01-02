use super::*;
use neoism_agent_service_api::{
    CredentialScope, LocalProviderCredentialStore, ProviderCredentialStore,
};
use std::io::{Read, Write};

// Do not let arbitrary model refs (local endpoints, account-specific aliases,
// paths) or arbitrary font strings turn into an extra data channel.
impl Key {
    fn path(self, doc: &Value) -> (&'static str, &'static str) {
        match self {
            Self::Model => ("agent", "model"),
            Self::Effort if doc["agent"].get("reasoning-effort").is_some() => {
                ("agent", "reasoning-effort")
            }
            Self::Effort => ("agent", "variant"),
            Self::Font => ("appearance", "chat-font-family"),
            Self::Focus => ("appearance", "agent-focused-view"),
            Self::Top => ("appearance", "agent-turn-at-top"),
        }
    }

    pub(super) fn valid(self, value: &Value) -> bool {
        if value.is_null() {
            return true;
        }
        let s = value.as_str().unwrap_or_default();
        match self {
            Self::Model => matches!(
                s,
                "openai/gpt-5.4"
                    | "openai/gpt-5.4-mini"
                    | "openai/gpt-5.5"
                    | "openai/gpt-6.1-sol"
                    | "openai/gpt-5.3-codex"
                    | "openai/gpt-5.2"
                    | "openai/gpt-5"
                    | "openai/gpt-4o"
                    | "anthropic/claude-opus-4-6"
                    | "anthropic/claude-sonnet-4-6"
                    | "anthropic/claude-opus-4-7"
                    | "anthropic/claude-haiku-4-5"
                    | "google/gemini-2.5-pro"
                    | "google/gemini-2.5-flash"
            ),
            Self::Effort => matches!(s, "low" | "medium" | "high" | "xhigh" | "max"),
            Self::Font => matches!(
                s,
                "Geist"
                    | "Arial"
                    | "Inter"
                    | "Helvetica Neue"
                    | "Segoe UI"
                    | "System Font"
            ),
            Self::Focus | Self::Top => value.is_boolean(),
        }
    }
}

pub(super) struct Config {
    text: String,
    json: Value,
}

fn text(path: &Path) -> Result<String> {
    let mut opts = fs::File::options();
    opts.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut opts,
        libc::O_NOFOLLOW | libc::O_NONBLOCK,
    );
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut opts, 0x00200000);
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "Invalid configuration file");
    #[cfg(unix)]
    ensure!(
        std::os::unix::fs::MetadataExt::nlink(&meta) == 1,
        "Linked configuration file"
    );
    #[cfg(windows)]
    ensure!(
        std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 == 0,
        "Indirect configuration file"
    );
    let mut content = String::new();
    file.take((4 << 20) + 1).read_to_string(&mut content)?;
    ensure!(content.len() <= 4 << 20, "Configuration too large");
    Ok(content)
}

pub(super) fn read(path: &Path) -> Result<Config> {
    let config = load(path)?;
    ensure!(config.json["agent"]["all-devices"] == true
        && config.json["agent"].get("sync-portable-preferences").is_none_or(|v| v == true),
        "Portable settings not enabled");
    Ok(config)
}

pub(super) fn read_disabled(path: &Path) -> Result<Config> {
    let config = load(path)?;
    ensure!(config.json["agent"]["all-devices"] == false, "All Devices is still enabled");
    Ok(config)
}

fn load(path: &Path) -> Result<Config> {
    ensure!(
        cfg!(any(target_os = "macos", target_os = "linux", windows)),
        "Desktop settings only"
    );
    let text = text(path)?;
    // Same strict JSON opt-in as office_sync. Never rewrite invalid, commented
    // or ambiguous documents as a fresh/default configuration.
    let json: Value = serde_json::from_str(&text)?;
    ensure!(
        json.get("appearance").is_none_or(Value::is_object),
        "Invalid appearance preferences"
    );
    let root = members(&text)?;
    for key in ["agent", "appearance"] {
        if let Some(field) = root.get(key) {
            members(&text[field.value.clone()])?;
        }
    }
    Ok(Config { text, json })
}

impl Config {
    pub(super) fn check(&self, path: &Path) -> Result<()> {
        ensure!(
            self.text == text(path)?,
            "Configuration changed during sync"
        );
        Ok(())
    }

    pub(super) fn preferences(&self) -> Preferences {
        let agent = &self.json["agent"];
        KEYS.into_iter()
            .filter_map(|key| {
                if key == Key::Effort
                    && agent.get("variant").is_some()
                    && agent.get("reasoning-effort").is_some()
                {
                    return None;
                }
                let (group, name) = key.path(&self.json);
                let value = &self.json[group][name];
                key.valid(value).then(|| (key, value.clone()))
            })
            .collect()
    }

    pub(super) async fn available(&self, model: &Value) -> bool {
        let Some((provider, id)) = model.as_str().and_then(|s| s.split_once('/')) else {
            return false;
        };
        let agent = &self.json["agent"];
        for key in [
            "enabledProviders",
            "enabled-providers",
            "disabledProviders",
            "disabled-providers",
        ] {
            if let Some(v) = agent.get(key) {
                let Some(ids) = v.as_array() else {
                    return false;
                };
                if ids.iter().any(|p| p == provider) != key.starts_with("enabled") {
                    return false;
                }
            }
        }
        let custom = &agent["provider"][provider];
        if !custom.is_null() {
            if !custom["models"].get(id).is_some_and(Value::is_object) {
                return false;
            }
            if custom["auth"] == "none" {
                return true;
            }
        }
        LocalProviderCredentialStore::from_environment()
            .list(Some(provider), &CredentialScope::local())
            .await
            .is_ok_and(|rows| {
                rows.iter()
                    .any(|r| r.is_default && r.provider_id == provider)
            })
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    pub(super) fn apply(&self, _: &Path, _: &Preferences) -> Result<()> {
        anyhow::bail!("Desktop settings only")
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    pub(super) fn apply(&self, path: &Path, updates: &Preferences) -> Result<()> {
        let mut next = self.text.clone();
        let mut expected = self.json.clone();
        for (&key, value) in updates {
            let (group, name) = key.path(&self.json);
            if value.is_null() {
                let section = members(&next)?[group].value.clone();
                let field = members(&next[section.clone()])?
                    .remove(name)
                    .context("Missing preference")?;
                next.replace_range(
                    section.start + field.remove.start..section.start + field.remove.end,
                    "",
                );
                expected[group]
                    .as_object_mut()
                    .context("Invalid section")?
                    .remove(name);
            } else {
                next = neoism_protocol::jsonc_edit::set_path(
                    &next,
                    &[group, name],
                    value.clone(),
                )?;
                expected[group][name] = value.clone();
            }
        }
        ensure!(
            next.len() <= 4 << 20 && serde_json::from_str::<Value>(&next)? == expected,
            "Unexpected preference edit"
        );
        neoism_backend::config::validate_config_document(&next)
            .map_err(|_| anyhow::anyhow!("Invalid preference document"))?;
        let parent = path.parent().context("Missing config parent")?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        #[cfg(windows)]
        crate::windows_acl::harden_owner_only(tmp.path())?;
        tmp.write_all(next.as_bytes())?;
        tmp.as_file().sync_all()?;
        self.check(path)?;
        tmp.persist(path)?;
        #[cfg(unix)]
        fs::File::open(parent)?.sync_all()?;
        Ok(())
    }
}

struct Field {
    value: std::ops::Range<usize>,
    remove: std::ops::Range<usize>,
}

// Locate members in a previously validated JSON object. Using serde's byte
// offsets keeps untouched sections (including credentials) byte-for-byte intact.
fn members(s: &str) -> Result<BTreeMap<String, Field>> {
    let mut fields = BTreeMap::new();
    let mut pos = s.find('{').context("Missing object")? + 1;
    let mut comma = None;
    while !s[pos..].trim_start().starts_with('}') {
        let start = pos;
        let mut key = serde_json::Deserializer::from_str(&s[pos..]).into_iter::<String>();
        let name = key.next().context("Missing field")??;
        pos += key.byte_offset();
        pos += s[pos..].find(':').context("Missing separator")? + 1;
        let mut val = serde_json::Deserializer::from_str(&s[pos..])
            .into_iter::<serde::de::IgnoredAny>();
        val.next().context("Missing value")??;
        let end = pos + val.byte_offset();
        let delimiter = s.len() - s[end..].trim_start().len();
        let more = s[delimiter..].starts_with(',');
        let remove = if more {
            start..delimiter + 1
        } else {
            comma.unwrap_or(start)..end
        };
        ensure!(
            fields
                .insert(
                    name,
                    Field {
                        value: pos..end,
                        remove
                    }
                )
                .is_none(),
            "Duplicate configuration field"
        );
        if !more {
            break;
        }
        comma = Some(delimiter);
        pos = delimiter + 1;
    }
    Ok(fields)
}
