use sha2::{Digest, Sha256};
use std::{
    hash::{Hash, Hasher},
    ops::Deref,
    sync::Arc,
};

/// Cheaply cloned original URL with a SHA-256 identity computed at ingestion.
/// Private storage prevents mutations from leaving a stale render/measure key.
#[derive(Clone, Debug)]
pub struct AgentImagePayload(Arc<ImagePayload>);

#[derive(Debug)]
struct ImagePayload {
    url: String,
    identity: [u8; 32],
}

impl AgentImagePayload {
    pub fn cache_identity(&self) -> [u8; 32] {
        self.0.identity
    }
    pub fn as_str(&self) -> &str {
        &self.0.url
    }
}

impl From<String> for AgentImagePayload {
    fn from(url: String) -> Self {
        let identity = Sha256::digest(url.as_bytes()).into();
        Self(Arc::new(ImagePayload {
            url,
            identity,
        }))
    }
}
impl From<&str> for AgentImagePayload {
    fn from(url: &str) -> Self {
        url.to_owned().into()
    }
}
impl Deref for AgentImagePayload {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}
impl PartialEq for AgentImagePayload {
    fn eq(&self, other: &Self) -> bool {
        self.0.identity == other.0.identity
    }
}
impl Eq for AgentImagePayload {}
impl Hash for AgentImagePayload {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.identity.hash(state);
    }
}
// Keep prompt/file wire parts as URL strings, not wrapper objects.
impl serde::Serialize for AgentImagePayload {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}