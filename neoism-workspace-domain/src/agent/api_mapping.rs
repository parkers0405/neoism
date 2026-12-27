use std::collections::HashMap;

use neoism_agent_core::{AssistantMessage, MessageInfo};
use serde_json::{json, Value};

use super::state::{
    NeoismAgentImage, NeoismAgentMessage, NeoismAgentMessageKind, NeoismAgentOutputKind,
    NeoismAgentTodo, NeoismAgentUsage,
};

#[path = "composition.rs"]
mod composition;
#[path = "text.rs"]
mod output_text;

include!("projection.rs");