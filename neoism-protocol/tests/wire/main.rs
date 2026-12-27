mod agent;
mod auth;
mod catalog_activity;
mod diagnostics_compat;
mod editor;
mod files;
mod git;
mod host_path;
mod ide_tools;
mod neo_profile;
mod part_parent_identity;
mod project_pagination;
mod pty_compat;
mod queued_compaction;
mod search;
mod terminal_completion;
mod terminal_directory_change;

#[track_caller]
fn roundtrip<T: serde::Serialize + serde::de::DeserializeOwned>(message: &T) {
    let json = serde_json::to_string(message).expect("serialize");
    let decoded: T = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(json, serde_json::to_string(&decoded).expect("re-serialize"), "wire shape changed: {json}");
}