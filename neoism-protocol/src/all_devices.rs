//! Local vetoes only. Pairing, authority, platform and project identity checks
//! still belong to each transport. Never read these from a project's config.
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feature {
    History,
    Cabinet,
    Preferences,
    Compute,
    Files,
}

impl Feature {
    pub fn for_office(kind: crate::office_sync::Kind) -> Self {
        use crate::office_sync::Kind;
        match kind {
            Kind::Build => Self::History,
            Kind::Governor | Kind::Minister => Self::Cabinet,
        }
    }

    pub const ALL: [Self; 5] = [Self::History, Self::Cabinet, Self::Preferences, Self::Compute, Self::Files];

    pub fn key(self) -> &'static str {
        match self {
            Self::History => "sync-chat-history",
            Self::Cabinet => "sync-cabinet",
            Self::Preferences => "sync-portable-preferences",
            Self::Compute => "remote-compute",
            Self::Files => "sync-matching-projects",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    pub enabled: bool,
    choices: [bool; 5],
    projects: Value,
}

impl Default for Policy {
    fn default() -> Self {
        Self::from_config(&Value::Null)
    }
}

impl Policy {
    pub fn from_config(config: &Value) -> Self {
        let agent = &config["agent"];
        Self {
            enabled: agent["all-devices"] == true,
            choices: Feature::ALL.map(|f| agent.get(f.key()).is_none_or(|v| v == true)),
            projects: agent.get("project-sync").cloned().unwrap_or_else(|| serde_json::json!({})),
        }
    }

    /// Saved choices remain editable while paused. Invalid values fail closed.
    pub fn selected(&self, feature: Feature) -> bool {
        self.choices[feature as usize] && !(feature == Feature::Files && cfg!(target_os = "ios"))
    }

    pub fn allows(&self, feature: Feature) -> bool {
        self.enabled && self.selected(feature)
    }

    pub fn project_selected(&self, feature: Feature, repo: &str) -> bool {
        self.projects.is_object() && self.projects.get(repo).is_none_or(|row| {
            row.is_object() && row.get(feature.key()).is_none_or(|v| v == true)
        })
    }

    pub fn allows_project(&self, feature: Feature, repo: &str) -> bool {
        self.allows(feature) && self.project_selected(feature, repo)
    }

    pub fn project_keys(&self) -> impl Iterator<Item = &String> {
        self.projects.as_object().into_iter().flat_map(|map| map.keys())
    }
}