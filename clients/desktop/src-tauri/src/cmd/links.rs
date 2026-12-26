//! Opening a link from a message in the system's browser. Sona itself never asks for anything
//! under it: the address is handed over, and what the browser does with it is the browser's.
//!
//! The text came from somebody else, so what may be handed over is decided here and not only in
//! the page: a web address, whole and written out, and nothing that would open a file, an app
//! or a second meaning.

/// As much as an address may have.
const MAX_LINK: usize = 2048;

/// The address to hand over, spelled out (`%20`, `xn--…`), or why not.
fn web_address(link: &str) -> Result<String, String> {
    let bad = || "This link cannot be opened.".to_string();
    if link.len() > MAX_LINK || link.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(bad());
    }
    let url = tauri::Url::parse(link).map_err(|_| bad())?;
    let web = matches!(url.scheme(), "http" | "https") && url.host_str().is_some();
    // (`https://bank.example@other.example` goes to the second one.)
    if !web || !url.username().is_empty() || url.password().is_some() {
        return Err(bad());
    }
    let out = String::from(url);
    // (Spelling it out makes it longer.)
    if out.len() > 3 * MAX_LINK || !out.bytes().all(|b| b.is_ascii_graphic() && b != b'"') {
        return Err(bad());
    }
    Ok(out)
}

#[tauri::command]
pub async fn open_link(url: String) -> Result<(), String> {
    open(&web_address(&url)?).map_err(|e| {
        eprintln!("[link] not opened: {e}"); // (never which)
        "No browser could be opened.".to_string()
    })
}

#[cfg(target_os = "linux")]
fn open(url: &str) -> Result<(), String> {
    use std::process::{Command, Stdio};
    let mut child = Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    // It may stay for as long as the browser does; somebody has to take note of its end.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(target_os = "macos")]
fn open(url: &str) -> Result<(), String> {
    std::process::Command::new("open")
        .arg(url)
        .status()
        .map_err(|e| e.to_string())
        .and_then(|s| s.success().then_some(()).ok_or("open failed".to_string()))
}

#[cfg(target_os = "windows")]
fn open(url: &str) -> Result<(), String> {
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (verb, file) = (wide("open"), wide(url));
    // SAFETY: both strings end in a NUL and outlive the call; the rest may be null.
    let r = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // (A number, for all its type: above 32 is good.)
    match r as usize {
        0..=32 => Err(format!("ShellExecute {}", r as usize)),
        _ => Ok(()),
    }
}

#[cfg(target_os = "android")]
fn open(url: &str) -> Result<(), String> {
    crate::notifier::open_link(url)
}

#[cfg(test)]
mod tests {
    use super::web_address;

    #[test]
    fn only_a_web_address_is_handed_over_and_it_is_spelled_out() {
        let ok = |s: &str| web_address(s).unwrap();
        assert_eq!(
            ok("https://example.org/a?b=c#d"),
            "https://example.org/a?b=c#d"
        );
        assert_eq!(ok("HTTP://Example.org"), "http://example.org/");
        assert_eq!(
            ok("https://пример.бг/х"),
            "https://xn--e1afmkfd.xn--90ae/%D1%85"
        );
        assert_eq!(
            ok("https://example.org/$(id);`id`&x=1"),
            "https://example.org/$(id);%60id%60&x=1"
        );
        for bad in [
            "",
            "example.org",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ssh://example.org",
            "--version",
            "https://",
            "https://bank.example@other.example/",
            "https://a:b@other.example/",
            "https://example.org/ --new-window",
            "https://example.org/\n",
        ] {
            assert!(web_address(bad).is_err(), "{bad:?}");
        }
        assert!(web_address(&format!("https://example.org/{}", "a".repeat(3000))).is_err());
        assert!(!ok("https://example.org/\"x\"").contains('"'));
    }
}
