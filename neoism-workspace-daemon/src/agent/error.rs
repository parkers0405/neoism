use super::*;

pub(crate) fn emit_error(
    tx: &AgentReplySender,
    message: impl Into<String>,
) {
    let _ = tx.send(AgentServerMessage::Error {
        message: message.into(),
    });
}