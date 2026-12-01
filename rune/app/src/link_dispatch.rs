//! Transcript URL routing and the iOS in-app browser boundary. Never include URLs in errors.

pub(crate) fn is_external(target: &str) -> bool {
    target.split_once(':').is_some_and(|(scheme, _)| {
        ["http", "https", "mailto"].iter().any(|allowed| scheme.eq_ignore_ascii_case(allowed))
    })
}

#[cfg(any(target_os = "ios", test))]
fn web_url(target: &str) -> std::io::Result<url::Url> {
    use std::io::{Error, ErrorKind};
    let invalid = || Error::new(ErrorKind::InvalidInput, "This is not a valid HTTP or HTTPS link.");
    let target = target.trim();
    let (scheme, rest) = target.split_once(':').ok_or_else(invalid)?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(Error::new(ErrorKind::Unsupported, "Only HTTP and HTTPS links can be opened on this device."));
    }
    // Do not let WHATWG parsing repair a malformed authority or strip embedded controls.
    if !rest.starts_with("//") || rest.starts_with("///") || target.len() > 8192
        || target.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\') {
        return Err(invalid());
    }
    let bytes = target.as_bytes();
    for (i, byte) in bytes.iter().enumerate() {
        if *byte == b'%' && !bytes.get(i + 1..i + 3).is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit)) {
            return Err(invalid());
        }
    }
    let url = url::Url::parse(target).map_err(|_| invalid())?;
    if url.host_str().is_none() { return Err(invalid()); }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Error::new(ErrorKind::InvalidInput, "Links containing embedded credentials cannot be opened."));
    }
    Ok(url)
}

#[cfg(target_os = "ios")]
unsafe extern "C" {
    fn neoism_mobile_browser_attach(view: *mut std::ffi::c_void);
    fn neoism_mobile_browser_open(url: *const std::ffi::c_char) -> i32;
}

/// Called with the actual Rune view, not an arbitrary connected scene's first window.
#[cfg(target_os = "ios")]
pub(crate) unsafe fn attach(view: *mut std::ffi::c_void) {
    // SAFETY: the caller supplies Rune's live UIKit view on the main thread; native stores it weakly.
    unsafe { neoism_mobile_browser_attach(view); }
}

#[cfg(target_os = "ios")]
pub(crate) fn open_mobile(target: &str) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    let url = web_url(target)?;
    let url = std::ffi::CString::new(url.as_str())
        .map_err(|_| Error::new(ErrorKind::InvalidInput, "This link contains an invalid character."))?;
    // SAFETY: the string lives through the synchronous call. Native validates it again and
    // refuses off-main-thread calls rather than touching UIKit or risking a dispatch deadlock.
    match unsafe { neoism_mobile_browser_open(url.as_ptr()) } {
        0 => Ok(()),
        1 => Err(Error::new(ErrorKind::InvalidInput, "This is not a valid HTTP or HTTPS link.")),
        2 => Err(Error::other("Return to the active chat window and try opening the link again.")),
        3 => Err(Error::other("Close the current browser or dialog before opening another link.")),
        _ => Err(Error::other("The in-app browser could not open. Return to chat and try again.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_external_routes_are_case_insensitive_and_allowlisted() {
        for target in ["https://example.com", "HTTP://example.com", "HtTpS://example.com", "mailto:a@example.com", "MAILTO:a@example.com", "https:broken"] {
            assert!(is_external(target));
        }
        for target in ["README.md#intro", "src/main.rs:12", "file:///tmp/a", "#heading", "javascript:alert(1)", "data:text/html,test", "neoism://join", "https-file.md"] {
            assert!(!is_external(target));
        }
    }

    #[test]
    fn mobile_web_urls_are_validated_and_normalized() {
        assert_eq!(web_url(" HTTPS://example.com/a?q=hello%20world#section ").unwrap().as_str(), "https://example.com/a?q=hello%20world#section");
        for target in ["http://localhost:8080/", "https://[::1]:443/a", "https://例え.jp/道", "https://example.com/?token=private"] {
            assert!(web_url(target).is_ok());
        }
    }

    #[test]
    fn mobile_rejects_nonweb_malformed_and_credential_links_without_echoing_them() {
        for target in ["", "README.md", "file:///tmp/a", "mailto:a@example.com", "javascript:alert(1)", "data:text/html,test", "https:", "https:example.com", "https:///example.com", "https://", "https://?q=x", "https://[bad]", "https://example.com:99999", "https://exam ple.com", "https://example.com/\nsecret", "https://example.com/\0secret", "https://example.com\\@evil.test", "https://example.com/%", "https://example.com/%zz", "https://user:private@example.com/?token=private"] {
            let error = web_url(target).unwrap_err().to_string();
            assert!(!error.contains("private"));
            assert!(!error.contains("secret"));
        }
    }
}