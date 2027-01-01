use super::*;

/// Older daemon schemas expose only the fixed-width face. Keep both controls available in Rune.
pub(super) fn descriptors(mut descriptors: Vec<ConfigDescriptor>) -> Vec<ConfigDescriptor> {
    let Some(mono) = descriptors.iter_mut().find(|d| d.path == "appearance.fonts.family") else { return descriptors };
    mono.label = "Monospace font family".into();
    mono.description = "Font for the editor, terminal, code blocks, tables and fixed-width interface text.".into();
    mono.default = json!(crate::ui::fonts::MONO);
    mono.static_suggestions.extend(["Geist Mono", "Cascadia Code NF"].map(str::to_owned));
    let mut chat = mono.clone();
    chat.path = "appearance.chat-font-family".into();
    chat.label = "Chat font family".into();
    chat.description = "Font for agent messages, reasoning and the composer. Code keeps the separate monospace font.".into();
    chat.default = json!(crate::ui::fonts::CHAT);
    chat.static_suggestions.extend([crate::ui::fonts::CHAT, "Geist", "Arial", "Helvetica Neue"].map(str::to_owned));
    if let Some(existing) = descriptors.iter_mut().find(|d| d.path == chat.path) {
        existing.static_suggestions.extend(chat.static_suggestions);
        // An older daemon still names the bundled face as the default.
        existing.default = chat.default;
        existing.label = chat.label;
        existing.description = chat.description;
    } else {
        descriptors.push(chat);
    }
    descriptors
}