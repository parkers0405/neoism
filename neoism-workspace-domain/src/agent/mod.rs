//! Agent event decoding and timeline projection. The client also compiles
//! these sources against its local types to retain its inherent pane APIs.
pub mod api_mapping;
pub mod history;
pub mod stream_events;

#[path = "identity.rs"]
pub mod icon;

pub mod mcp_icon {
    use base64::Engine;
    use serde_json::Value;
    use std::hash::{Hash, Hasher};
    use std::sync::Arc;

    include!("mcp.rs");
}

pub mod state {
    mod image_payload {
        include!("image_payload.rs");
    }
    pub use image_payload::AgentImagePayload;

    include!("message.rs");
}