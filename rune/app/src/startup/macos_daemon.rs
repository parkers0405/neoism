use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::{NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSString, NSURL};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

pub(super) fn launch(
    app: &Path,
    directory: &str,
    log: Option<&Path>,
    args: &[String],
) -> Result<Retained<NSRunningApplication>, String> {
    let app = app.to_str().ok_or("The daemon bundle path is not UTF-8")?;
    let (send, receive) = mpsc::channel();
    autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(app), true);
        let config = NSWorkspaceOpenConfiguration::configuration();
        config.setActivates(false);
        config.setAddsToRecentItems(false);
        config.setCreatesNewApplicationInstance(true);
        config.setAllowsRunningApplicationSubstitution(false);
        let args: Vec<_> = [
            "--neoism-macos-local-bootstrap",
            directory,
            log.and_then(Path::to_str).unwrap_or(""),
        ]
        .into_iter()
        .chain(args.iter().map(String::as_str))
        .map(NSString::from_str)
        .collect();
        config.setArguments(&NSArray::from_retained_slice(&args));
        let (keys, values): (Vec<_>, Vec<_>) = std::env::vars_os()
            .filter(|(key, _)| key != "NEOISM_WORKSPACE_ROOT" && key != "__CFBundleIdentifier")
            .filter_map(|(key, value)| {
                Some((NSString::from_str(key.to_str()?), NSString::from_str(value.to_str()?)))
            })
            .chain(std::iter::once((
                NSString::from_str("NEOISM_WORKSPACE_ROOT"),
                NSString::from_str(directory),
            )))
            .unzip();
        let keys: Vec<_> = keys.iter().map(|key| &**key).collect();
        config.setEnvironment(&NSDictionary::from_retained_objects(&keys, &values));
        let complete = RcBlock::new(move |app: *mut NSRunningApplication, err: *mut NSError| {
            // AppKit owns these nullable arguments for the duration of the completion block.
            let result = unsafe { Retained::retain(app) }.ok_or_else(|| {
                unsafe { err.as_ref() }
                    .map(|err| err.localizedDescription().to_string())
                    .unwrap_or_else(|| "LaunchServices returned no running daemon".into())
            });
            let _ = send.send(result);
        });
        NSWorkspace::sharedWorkspace().openApplicationAtURL_configuration_completionHandler(
            &url, &config, Some(&complete),
        );
    });
    // Startup runs on a reconnect worker, not on AppKit's main thread. The completion block
    // runs on a concurrent queue, even when the workspace UI is not active.
    receive
        .recv_timeout(Duration::from_secs(15))
        .map_err(|e| format!("Waiting for LaunchServices: {e}"))?
}