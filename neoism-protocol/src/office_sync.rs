//! Private daemon-to-store contract. Request, Entry and Reply never go on WSS.
use serde::{Deserialize, Serialize};

pub const MAX_RECORDS: usize = 128;
pub const MAX_PAGE_BYTES: usize = 256 * 1024;
// Same bound as the existing personal-history exporter. The local bridge
// carries JSON inside JSON; the device transport sends only bounded pages.
pub const MAX_NEO_HISTORY: usize = 32 * 1024 * 1024;
pub const MAX_NEO_ENVELOPE: usize = 2 * MAX_NEO_HISTORY + 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Governor,
    Minister,
    /// An independent project conversation. The profile is presentation only.
    Build,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Office {
    pub origin_id: String,
    pub appointment_id: String,
    pub session_id: String,
    pub kind: Kind,
    pub git_repo_key: String,
    pub revoked: bool,
    pub profile: crate::agent::Minister,
}

impl Office {
    /// Same source across role changes; never use a session ID alone across stores.
    pub fn source_id(&self) -> String {
        format!("chat:v1:{}:{}", self.origin_id, self.session_id)
    }

    /// Stable projection ID. Validated opaque components cannot include ':'.
    pub fn id(&self) -> String {
        format!("office:v1:{}:{}", self.origin_id, self.appointment_id)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cursor {
    pub revision: u64,
    pub digest: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub directory: String,
    pub office: Office,
    pub cursor: Cursor,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub message_id: String,
    pub role: Role,
    pub author: Option<String>,
    pub text: String,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub deleted: bool,
}

// Keep transcript bodies and device-specific author data out of debug logs.
impl std::fmt::Debug for Record {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Record").field("role", &self.role)
            .field("deleted", &self.deleted).finish_non_exhaustive()
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub office: Office,
    pub after: Cursor,
    pub cursor: Cursor,
    pub more: bool,
    pub records: Vec<Record>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// Opaque locally derived pairing digest. Not a bearer or an origin ID.
    pub peer: String,
    pub projects: std::collections::BTreeMap<String, String>,
    pub op: Operation,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Catalog,
    /// Includes independent Build streams. Only for negotiated desktop links.
    ProjectCatalog,
    /// Local daemon's current paired desktops. Never supplied by a peer.
    NeoSources { peers: Vec<String> },
    NeoCursor,
    NeoExport { cursor: String },
    NeoApply { cursor: String, body: String },
    Cursor { office: Office },
    Pull { office: Office, after: Cursor },
    Apply { directory: String, page: Page },
    Ack { office: Office, cursor: Cursor },
    Replicas,
    /// Local only: the authenticated link has been revoked, not just disconnected.
    Revoke,
    History { office: Office, cursor: Cursor, before: Option<String> },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Catalog { entries: Vec<Entry> },
    NeoCursor { cursor: String },
    NeoExport { cursor: String, body: Option<String> },
    Cursor { cursor: Cursor },
    Page { page: Page },
    Acked,
    Replicas { entries: Vec<Entry> },
    History { records: Vec<Record>, more: bool },
}