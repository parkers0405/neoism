//! Release-only integration check. Never install into the running user's installation.
#[cfg(target_os = "linux")]
#[allow(dead_code)]
#[path = "../src/macos_update.rs"]
mod macos_update;

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::{fs, path::PathBuf, process::Command};

    let source = PathBuf::from(std::env::args_os().nth(1).ok_or("missing bundle path")?);
    let target = tempfile::tempdir()?;
    let app = target.path().join("neoism");
    let note = target.path().join("unrelated-note");
    fs::write(&app, "old installation")?;
    fs::write(&note, "keep me")?;
    macos_update::install_unix_loose(&app, &source)?;

    for file in [
        "web/index.html",
        "web/agent-gui/index.html",
        "web/native/libghostty-vt.so",
        "resources/docs/api/docs/index.html",
        "resources/docs/api/docs/reference/index.html",
        "resources/docs/content.json",
    ] {
        if !source.join(file).is_file() || !target.path().join(file).is_file() {
            return Err(format!("missing staged or installed file: {file}").into());
        }
    }
    if target.path().join("libghostty-vt.so").exists()
        || fs::read_to_string(note)? != "keep me"
    {
        return Err("unexpected change outside the managed runtime".into());
    }
    for args in [
        &["--neoism-verify-runtime"][..],
        &["update", "--help"],
        &["--update", "nightly", "--help"],
    ] {
        if !Command::new(&app).args(args).status()?.success() {
            return Err(format!("installed app failed: {args:?}").into());
        }
    }
    println!("Linux installer payload verified");
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    panic!("Linux payload verification requires Linux");
}
