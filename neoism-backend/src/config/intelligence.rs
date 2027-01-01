//! Canonical config descriptors and host-side suggestion discovery.

use neoism_protocol::config::{
    ConfigCategory as C, ConfigConstraints, ConfigControl as Control,
    ConfigDescriptor as D, ConfigOption, ConfigSuggestionProvider as Provider,
    ConfigValueKind as Kind,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;

fn d(
    path: &str,
    label: &str,
    description: &str,
    kind: Kind,
    default: Value,
    suggestions: &[&str],
    extensible: bool,
    category: C,
    control: Control,
) -> D {
    let nullable = default.is_null();
    let options = suggestions
        .iter()
        .map(|value| ConfigOption {
            value: suggestion_value(value, kind),
            label: None,
            description: None,
        })
        .collect();
    D {
        path: path.into(),
        label: label.into(),
        description: description.into(),
        value_kind: kind,
        default,
        static_suggestions: suggestions.iter().map(|value| (*value).into()).collect(),
        runtime_suggestions: Vec::new(),
        options,
        provider: None,
        constraints: ConfigConstraints {
            nullable,
            ..ConfigConstraints::default()
        },
        accepted_kinds: Vec::new(),
        extensible,
        category,
        control,
        settings_visible: true,
    }
}

fn suggestion_value(value: &str, kind: Kind) -> Value {
    match kind {
        Kind::Integer => value
            .parse::<i64>()
            .map_or_else(|_| json!(value), |number| json!(number)),
        Kind::Number => value
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map_or_else(|| json!(value), Value::Number),
        Kind::Boolean => value
            .parse::<bool>()
            .map_or_else(|_| json!(value), Value::Bool),
        _ => json!(value),
    }
}

/// Every leaf currently surfaced by Neoism's grouped Settings/config UI,
/// plus canonical programmable fields whose host suggestions are useful.
pub fn config_descriptors() -> Vec<D> {
    let mut rows = vec![
        d(
            "appearance.theme",
            "Theme",
            "IDE theme for chrome, editor, and terminal.",
            Kind::String,
            json!("neoism_dark"),
            &[
                "neoism_dark",
                "neoism_light",
                "nvchad_one",
                "tokyo_night",
                "catppuccin_mocha",
                "retro_95",
            ],
            true,
            C::Appearance,
            Control::Select,
        ),
        d(
            "appearance.palette",
            "Terminal palette",
            "Terminal color palette from the themes directory.",
            Kind::String,
            json!(""),
            &[],
            true,
            C::Appearance,
            Control::Select,
        ),
        d(
            "appearance.mashup-pack",
            "Mash Up Pack",
            "Active visual Mash Up Pack identifier.",
            Kind::String,
            Value::Null,
            &[],
            true,
            C::Appearance,
            Control::Select,
        ),
        d(
            "appearance.fonts.family",
            "Font family",
            "Installed font used by terminal and editor.",
            Kind::String,
            json!("Cascadia Code"),
            &[],
            true,
            C::Appearance,
            Control::FontFamily,
        ),
        d(
            "appearance.chat-font-family",
            "Chat font family",
            "Agent chat prose font. Independent of terminal, editor, and code fonts.",
            Kind::String,
            json!("Geist"),
            &[
                "Geist",
                "Helvetica Neue",
                "Arial",
                "Helvetica",
                "Verdana",
                "Trebuchet MS",
                "Segoe UI",
                "DejaVu Sans",
                "Geist Mono",
            ],
            true,
            C::Appearance,
            Control::FontFamily,
        ),
        d(
            "appearance.fonts.size",
            "Font size",
            "Terminal and editor font size.",
            Kind::Number,
            json!(14.0),
            &["12", "13", "14", "16", "18", "19", "20", "22"],
            true,
            C::Appearance,
            Control::Number,
        ),
        d(
            "appearance.fonts.weight",
            "Font weight",
            "Base text weight.",
            Kind::Integer,
            json!(400),
            &["300", "400", "500", "600", "700", "800"],
            true,
            C::Appearance,
            Control::Number,
        ),
        d(
            "appearance.wordmark-fire",
            "Wordmark flames",
            "Show persistent pixel fire on NEOISM logos in Home and Agent tabs without changing click effects.",
            Kind::Boolean,
            json!(true),
            &[],
            false,
            C::Appearance,
            Control::Toggle,
        ),
        d(
            "appearance.effects.liquid-glass-cursor",
            "Liquid glass cursor",
            "Use native Liquid Glass for the app-wide keyboard cursor on macOS 26+. Other platforms keep the normal cursor.",
            Kind::Boolean,
            json!(false),
            &[],
            false,
            C::Appearance,
            Control::Toggle,
        ),
        d(
            "appearance.effects.liquid-glass-selection",
            "Liquid glass selection",
            "A sliding glass pill behind the active rail panel. Independent of the keyboard cursor; accessibility and unsupported renderers use a solid indicator.",
            Kind::Boolean,
            json!(false),
            &[],
            false,
            C::Appearance,
            Control::Toggle,
        ),
        d(
            "presence.display-name",
            "Display name",
            "Name shown to collaborators.",
            Kind::String,
            Value::Null,
            &[],
            true,
            C::Presence,
            Control::Text,
        ),
        d(
            "ui.window.background-image",
            "Backgrounds",
            "Choose an installed background, inherit the active Mash Up Pack wallpaper, or disable images.",
            Kind::Object,
            json!(null),
            &[],
            true,
            C::Ui,
            Control::Object,
        ),
        d(
            "ui.window.background-image.path",
            "Background image path",
            "Explicit wallpaper path. Absolute, ~/home-relative and config-directory-relative paths are supported. An empty path or null image inherits the active pack.",
            Kind::String,
            json!(null),
            &[],
            true,
            C::Ui,
            Control::Text,
        ),
        d(
            "ui.window.background-image.opacity",
            "Background image opacity",
            "Image alpha multiplier from 0 (transparent) to 1 (opaque). Independent of window and panel opacity.",
            Kind::Number,
            json!(1.0),
            &[],
            true,
            C::Ui,
            Control::Number,
        ),
        d(
            "ui.window.background-image-disabled",
            "Disable background images",
            "Suppress explicit images and pack wallpapers. When false, an explicit image wins; a null image inherits the active pack.",
            Kind::Boolean,
            json!(false),
            &[],
            false,
            C::Ui,
            Control::Toggle,
        ),
        d(
            "editor.vim-mode",
            "Vim mode",
            "Use Vim keybindings in code and Markdown editors.",
            Kind::Boolean,
            json!(true),
            &[],
            false,
            C::Editor,
            Control::Toggle,
        ),
        d(
            "editor.markdown.spellcheck",
            "Markdown spell check",
            "Opt in to spelling underlines and correction menus in Markdown editors.",
            Kind::Boolean,
            json!(false),
            &[],
            false,
            C::Editor,
            Control::Toggle,
        ),
        d(
            "terminal.shell.program",
            "Shell",
            "Program used for new terminal panes.",
            Kind::String,
            json!(""),
            &["bash", "zsh", "fish", "pwsh", "nu"],
            true,
            C::Terminal,
            Control::Select,
        ),
        d(
            "terminal.block-ui",
            "Block terminal",
            "Use command blocks and a pinned input area. Turn off for the classic terminal; applies to new sessions.",
            Kind::Boolean,
            json!(true),
            &[],
            false,
            C::Terminal,
            Control::Toggle,
        ),
        d(
            "terminal.shell.args",
            "Shell arguments",
            "Arguments passed to the terminal shell.",
            Kind::Array,
            json!([]),
            &[],
            true,
            C::Terminal,
            Control::StringList,
        ),
        d(
            "keybinds.keys",
            "Keybindings",
            "User keybinding overrides.",
            Kind::Array,
            json!([]),
            &[],
            true,
            C::Keybinds,
            Control::Keybinding,
        ),
        d(
            "agent.model",
            "Agent model",
            "Default provider/model identifier.",
            Kind::String,
            Value::Null,
            &[],
            true,
            C::Agent,
            Control::Select,
        ),
        d(
            "agent.smallModel",
            "Small model",
            "Model used for lightweight agent tasks.",
            Kind::String,
            Value::Null,
            &[],
            true,
            C::Agent,
            Control::Select,
        ),
        d(
            "agent.defaultAgent",
            "Default agent",
            "Agent selected for new sessions.",
            Kind::String,
            json!("build"),
            &["build", "plan", "general", "explore"],
            true,
            C::Agent,
            Control::Select,
        ),
        d(
            "agent.defaultSubagentHarness",
            "Default subagent harness",
            "Harness for new tasks without an explicit subagent. Neoism keeps the built-in default.",
            Kind::String,
            json!("neoism"),
            &["neoism", "claude", "codex", "antigravity", "opencode", "cursor", "grok", "kiro", "fx"],
            false,
            C::Agent,
            Control::Select,
        ),
        d(
            "agent.reasoning-effort",
            "Reasoning effort",
            "How much supported models reason.",
            Kind::String,
            json!("medium"),
            &["low", "medium", "high", "xhigh", "max"],
            false,
            C::Agent,
            Control::Select,
        ),
        d(
            "agent.textVerbosity",
            "Response length",
            "Final-answer detail for supported models.",
            Kind::String,
            json!("low"),
            &["low", "medium", "high"],
            false,
            C::Agent,
            Control::Select,
        ),
        d(
            "agent.experimental.options.computer-typesafe.enabled",
            "Experimental TypeSafe/Jev browser goals",
            "Opt into bounded Jev goals for attached-page DOM actions. Sends visible page text, labels, ordinary field values, goals, exact supplied values and a compact action trace to TypeSafe. This does not provide native desktop semantics. Requires computer MCP permission and attachment. Enter credentials in the agent GUI's MCP computer settings or set TYPESAFE_API_KEY on the server; never put a key in workspace config.",
            Kind::Boolean, json!(false), &[], false, C::Agent, Control::Toggle,
        ),
        d(
            "agent.compaction.auto",
            "Automatic compaction",
            "Summarize long sessions automatically. Disable to bypass automatic compaction, including overflow recovery; /compact remains available.",
            Kind::Boolean, json!(true), &[], false, C::Agent, Control::Toggle,
        ),
        d(
            "agent.compaction.prune",
            "Prune old tool output",
            "Remove older tool output from model context independently of automatic summarization.",
            Kind::Boolean, json!(true), &[], false, C::Agent, Control::Toggle,
        ),
        d(
            "agent.compaction.threshold-percent",
            "Auto-compaction threshold (%)",
            "Compact when the upcoming request reaches this percentage of the model context window (1-100), bounded by safe input/output limits.",
            Kind::Number, json!(65), &[], false, C::Agent, Control::Number,
        ),
        d(
            "agent.compaction.buffer",
            "Compaction headroom (tokens)",
            "Minimum context headroom reserved before automatic compaction.",
            Kind::Integer, json!(20_000), &[], false, C::Agent, Control::Number,
        ),
        d(
            "agent.compaction.keep.tokens",
            "Recent context to retain (tokens)",
            "Recent conversation retained alongside the summary, bounded by the context budget.",
            Kind::Integer, json!(8_000), &[], false, C::Agent, Control::Number,
        ),
        d(
            "agent.dangerouslySkipPermissions",
            "Skip permission prompts",
            "Allow actions that would otherwise ask.",
            Kind::Boolean,
            json!(false),
            &[],
            false,
            C::Agent,
            Control::Toggle,
        ),
        d(
            "agent.lsp",
            "Language servers",
            "Language-server configuration keyed by identifier.",
            Kind::Object,
            json!({}),
            &[
                "rust",
                "typescript",
                "python",
                "go",
                "c",
                "cpp",
                "json",
                "yaml",
                "toml",
                "markdown",
            ],
            true,
            C::Agent,
            Control::Object,
        ),
        d(
            "developer.enable-fps-counter",
            "Show FPS",
            "Show the frame rate in the status bar.",
            Kind::Boolean,
            json!(false),
            &[],
            false,
            C::Developer,
            Control::Toggle,
        ),
    ];
    append_grouped_backend_fields(&mut rows);
    apply_schema_metadata(&mut rows);
    rows.sort_by(|left, right| left.path.cmp(&right.path));
    enrich_runtime_suggestions(&mut rows);
    rows
}

fn apply_schema_metadata(rows: &mut Vec<D>) {
    // Optional images serialize as null, so their leaves need explicit descriptors.
    let mut blur = d(
        "ui.window.background-image.blur",
        "Image blur",
        "Approximate Gaussian sigma in source-image pixels (0-100). Zero disables image blur.",
        Kind::Number,
        json!(0.0),
        &[],
        false,
        C::Ui,
        Control::Number,
    );
    blur.constraints.min = Some(0.0);
    blur.constraints.max = Some(100.0);
    blur.constraints.step = Some(0.5);
    blur.constraints.unit = Some("px".to_string());
    rows.push(blur);
    let fit = d(
        "ui.window.background-image.fit",
        "Background image fit",
        "Cover fills the window with cropping; contain shows the entire image. Both preserve aspect ratio without stretching.",
        Kind::String,
        json!("cover"),
        &["cover", "contain"],
        false,
        C::Ui,
        Control::Select,
    );
    rows.push(fit);
    for (axis, label, description) in [
        (
            "x",
            "Background horizontal position",
            "Horizontal alignment from 0 (left) to 1 (right); 0.5 centers the image.",
        ),
        (
            "y",
            "Background vertical position",
            "Vertical alignment from 0 (top) to 1 (bottom); 0.5 centers the image.",
        ),
    ] {
        let mut position = d(
            &format!("ui.window.background-image.position-{axis}"),
            label,
            description,
            Kind::Number,
            json!(0.5),
            &[],
            false,
            C::Ui,
            Control::Number,
        );
        position.constraints.min = Some(0.0);
        position.constraints.max = Some(1.0);
        position.constraints.step = Some(0.05);
        rows.push(position);
    }
    set_kind(
        rows,
        "ui.window.background-image",
        Kind::Object,
        Control::Object,
        true,
    );

    for (path, options) in [
        ("appearance.force-theme", &["dark", "light"][..]),
        (
            "appearance.look.markdown.checkbox",
            &["modern", "retro95"][..],
        ),
        ("agent.share", &["manual", "auto", "disabled"][..]),
    ] {
        make_select(rows, path, options);
    }

    for (path, min, max, step, unit) in [
        ("agent.compaction.threshold-percent", 1.0, 100.0, 1.0, "%"),
        (
            "agent.compaction.buffer",
            0.0,
            10_000_000.0,
            1000.0,
            "tokens",
        ),
        (
            "agent.compaction.keep.tokens",
            0.0,
            10_000_000.0,
            1000.0,
            "tokens",
        ),
        ("appearance.fonts.size", 6.0, 96.0, 0.5, "pt"),
        ("appearance.fonts.weight", 100.0, 900.0, 100.0, "weight"),
        (
            "ui.window.background-image.opacity",
            0.0,
            1.0,
            0.05,
            "opacity",
        ),
    ] {
        if let Some(row) = rows.iter_mut().find(|row| row.path == path) {
            row.constraints.min = Some(min);
            row.constraints.max = Some(max);
            row.constraints.step = Some(step);
            row.constraints.unit = Some(unit.to_string());
        }
    }

    if let Some(row) = rows.iter_mut().find(|row| row.path == "agent.autoupdate") {
        row.value_kind = Kind::String;
        row.control = Control::Select;
        row.options = vec![
            ConfigOption {
                value: json!("notify"),
                label: Some("Notify only".into()),
                description: None,
            },
            ConfigOption {
                value: json!(true),
                label: Some("Automatically update".into()),
                description: None,
            },
            ConfigOption {
                value: json!(false),
                label: Some("Disabled".into()),
                description: None,
            },
        ];
        row.accepted_kinds = vec![Kind::Boolean];
        row.constraints.nullable = true;
        row.extensible = false;
    }
    for path in [
        "agent.model",
        "agent.smallModel",
        "agent.agent.*.model",
        "agent.mode.*.model",
    ] {
        if let Some(row) = rows.iter_mut().find(|row| row.path == path) {
            row.provider = Some(Provider::Models);
        }
    }
    for path in ["agent.enabledProviders", "agent.disabledProviders"] {
        if let Some(row) = rows.iter_mut().find(|row| row.path == path) {
            row.provider = Some(Provider::ProviderIds);
        }
    }
}

fn make_select(rows: &mut [D], path: &str, options: &[&str]) {
    if let Some(row) = rows.iter_mut().find(|row| row.path == path) {
        row.value_kind = Kind::String;
        row.control = Control::Select;
        row.static_suggestions =
            options.iter().map(|value| (*value).to_string()).collect();
        row.options = options
            .iter()
            .map(|value| ConfigOption {
                value: json!(value),
                label: None,
                description: None,
            })
            .collect();
        row.extensible = false;
    }
}

fn set_kind(rows: &mut [D], path: &str, kind: Kind, control: Control, nullable: bool) {
    if let Some(row) = rows.iter_mut().find(|row| row.path == path) {
        row.value_kind = kind;
        row.control = control;
        row.constraints.nullable = nullable;
    }
}

/// Keep the schema exhaustive as grouped backend structs evolve. Richly
/// curated rows above win; this fills advanced leaves from the serialized
/// canonical defaults so a new supported field cannot silently disappear.
fn append_grouped_backend_fields(rows: &mut Vec<D>) {
    let Ok(defaults) = serde_json::to_value(super::Config::default()) else {
        return;
    };
    let mut generated = Vec::new();
    collect_defaults("", &defaults, &mut generated);
    if let Ok(agent_defaults) =
        serde_json::to_value(neoism_agent_core::api::AgentConfigDocument::default())
    {
        collect_defaults("agent", &agent_defaults, &mut generated);
    }
    let agent_definition = json!({
        "name": null,
        "model": null,
        "variant": null,
        "temperature": null,
        "topP": null,
        "prompt": null,
        "tools": {},
        "disable": false,
        "description": null,
        "mode": null,
        "hidden": null,
        "options": {},
        "color": null,
        "steps": null,
        "maxSteps": null,
        "permission": {},
    });
    for prefix in ["agent.agent.*", "agent.mode.*"] {
        collect_defaults(prefix, &agent_definition, &mut generated);
    }
    let existing = rows
        .iter()
        .map(|row| row.path.clone())
        .collect::<BTreeSet<_>>();
    rows.extend(
        generated
            .into_iter()
            .filter(|row| !existing.contains(&row.path)),
    );
}

fn collect_defaults(prefix: &str, value: &Value, output: &mut Vec<D>) {
    match value {
        Value::Object(map) if !map.is_empty() => {
            for (key, child) in map {
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                collect_defaults(&path, child, output);
            }
        }
        _ if !prefix.is_empty() => {
            output.push(generated_descriptor(prefix, value.clone()))
        }
        _ => {}
    }
}

fn generated_descriptor(path: &str, default: Value) -> D {
    let kind = match default {
        Value::Bool(_) => Kind::Boolean,
        Value::Number(ref number) if number.is_i64() || number.is_u64() => Kind::Integer,
        Value::Number(_) => Kind::Number,
        Value::String(_) | Value::Null => Kind::String,
        Value::Array(_) => Kind::Array,
        Value::Object(_) => Kind::Object,
    };
    let control = match kind {
        Kind::Boolean => Control::Toggle,
        Kind::Integer | Kind::Number => Control::Number,
        Kind::String => Control::Text,
        Kind::Array => Control::StringList,
        Kind::Object => Control::Object,
    };
    let category = match path.split('.').next().unwrap_or_default() {
        "appearance" => C::Appearance,
        "editor" => C::Editor,
        "terminal" => C::Terminal,
        "ui" => C::Ui,
        "presence" => C::Presence,
        "keybinds" => C::Keybinds,
        "agent" => C::Agent,
        "developer" => C::Developer,
        _ => C::General,
    };
    let leaf = path.rsplit('.').next().unwrap_or(path);
    let label = leaf
        .split('-')
        .map(|part| {
            let mut chars = part.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ");
    let kind_name = match kind {
        Kind::Boolean => "true/false value",
        Kind::Integer => "whole number",
        Kind::Number => "number",
        Kind::String => "text value",
        Kind::Array => "JSON list",
        Kind::Object => "JSON object",
    };
    let group = path.split('.').next().unwrap_or("Neoism");
    let mut descriptor = d(
        path,
        &label,
        &format!("Set {label} in the {group} configuration. Accepts a {kind_name}."),
        kind,
        default,
        &[],
        !matches!(kind, Kind::Boolean),
        category,
        control,
    );
    descriptor.settings_visible = false;
    descriptor
}

fn enrich_runtime_suggestions(rows: &mut [D]) {
    let fonts = installed_font_families();
    let ide_themes = installed_ide_themes();
    let palettes = installed_themes();
    let packs = installed_mashup_packs();
    let shells = installed_shells();
    let agents = installed_agents();
    for row in rows {
        let (provider, values) = if row.path == "appearance.fonts.family"
            || row.path == "appearance.chat-font-family"
        {
            (Some(Provider::SystemFonts), fonts.clone())
        } else {
            match row.path.as_str() {
                "appearance.theme" => (Some(Provider::IdeThemes), ide_themes.clone()),
                "appearance.palette" => {
                    (Some(Provider::TerminalPalettes), palettes.clone())
                }
                "appearance.mashup-pack" => (Some(Provider::MashupPacks), packs.clone()),
                "terminal.shell.program" => (Some(Provider::Shells), shells.clone()),
                "agent.defaultAgent" | "agent.agent" | "agent.mode" => {
                    (Some(Provider::AgentNames), agents.clone())
                }
                _ => (None, Vec::new()),
            }
        };
        if provider.is_some() {
            row.provider = provider;
        }
        row.runtime_suggestions = values.clone();
        row.options
            .extend(values.into_iter().map(|value| ConfigOption {
                value: json!(value),
                label: None,
                description: None,
            }));
    }
}

pub fn installed_font_families() -> Vec<String> {
    #[cfg(target_os = "macos")]
    let mut families: Vec<String> = {
        let collection = core_text::font_collection::create_for_all_families();
        let Some(descriptors) = collection.get_descriptors() else {
            return Vec::new();
        };
        descriptors.iter().map(|desc| desc.family_name()).collect()
    };
    #[cfg(all(not(target_os = "macos"), not(target_arch = "wasm32")))]
    let mut families = font_kit::source::SystemSource::new()
        .all_families()
        .unwrap_or_default();
    #[cfg(target_arch = "wasm32")]
    let mut families = Vec::new();

    families.sort_unstable();
    families.dedup();
    families
}

fn installed_themes() -> Vec<String> {
    let mut values = BTreeSet::new();
    if let Ok(entries) = std::fs::read_dir(super::config_dir_path().join("themes")) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) == Some("json") {
                if let Some(stem) = path.file_stem().and_then(|value| value.to_str()) {
                    values.insert(stem.to_string());
                }
            }
        }
    }
    values.into_iter().collect()
}

fn installed_ide_themes() -> Vec<String> {
    super::mashup::load_ide_theme_specs()
        .into_iter()
        .map(|theme| theme.name)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn installed_mashup_packs() -> Vec<String> {
    super::mashup::load_mashup_packs()
        .into_iter()
        .map(|pack| pack.id)
        .collect()
}

fn installed_shells() -> Vec<String> {
    let mut values = BTreeSet::new();
    if let Some(shell) = std::env::var_os("SHELL") {
        values.insert(shell.to_string_lossy().into_owned());
    }
    if let Ok(content) = std::fs::read_to_string("/etc/shells") {
        values.extend(
            content
                .lines()
                .map(str::trim)
                .filter(|line| line.starts_with('/'))
                .map(str::to_owned),
        );
    }
    values.into_iter().collect()
}

fn installed_agents() -> Vec<String> {
    let mut values = BTreeSet::from(["build".to_string(), "plan".to_string()]);
    for directory in ["agent", "mode"] {
        if let Ok(entries) = std::fs::read_dir(super::config_dir_path().join(directory)) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|value| value.to_str()) == Some("md") {
                    if let Some(stem) = path.file_stem().and_then(|value| value.to_str())
                    {
                        values.insert(stem.to_string());
                    }
                }
            }
        }
    }
    values.into_iter().collect()
}
