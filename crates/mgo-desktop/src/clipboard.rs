//! Native zero-dependency host clipboard UTF-8 reader for `Cmd/Ctrl + V` forwarding.
//!
//! Strictly bounds pasted payloads to [`MAX_CLIPBOARD_BYTES`] (4096 bytes), enforces an async
//! subprocess timeout (`CLIPBOARD_CMD_TIMEOUT`) with `.kill_on_drop(true)` so stalled clipboard
//! providers never leak processes or block shutdown, ignores empty or binary/non-UTF-8 clipboard
//! contents, strips unsafe control characters, and NEVER logs raw clipboard text.

use std::time::Duration;

/// Maximum UTF-8 byte length forwarded from the host clipboard on `Cmd/Ctrl + V`.
pub const MAX_CLIPBOARD_BYTES: usize = 4096;

/// Upper bound on waiting for a host clipboard provider command before killing it and failing closed.
pub const CLIPBOARD_CMD_TIMEOUT: Duration = Duration::from_millis(800);

/// Sanitizes and bounds raw clipboard bytes into clean UTF-8 text suitable for phone injection.
///
/// - Rejects empty payloads, NUL bytes, and invalid UTF-8 (binary data such as images/files).
/// - Normalizes `\r\n` and `\r` to `\n`.
/// - Strips non-whitespace control characters (preserving `\n` and `\t`).
/// - Truncates cleanly on a UTF-8 character boundary to `<= MAX_CLIPBOARD_BYTES`.
pub fn sanitize_clipboard_bytes(raw: &[u8]) -> Option<String> {
    sanitize_clipboard_bytes_inner(raw, false)
}

fn sanitize_clipboard_bytes_inner(raw: &[u8], truncated_read: bool) -> Option<String> {
    if raw.is_empty() {
        return None;
    }

    let text = match std::str::from_utf8(raw) {
        Ok(s) => s,
        Err(err) if truncated_read && err.error_len().is_none() => {
            // Bounded stream read landed mid-character at the very tail of valid UTF-8.
            std::str::from_utf8(&raw[..err.valid_up_to()]).ok()?
        }
        Err(_) => return None,
    };

    if text.contains('\0') {
        return None;
    }

    let mut out = String::with_capacity(text.len().min(MAX_CLIPBOARD_BYTES));
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        let normalized = if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                let _ = chars.next();
            }
            '\n'
        } else if (ch.is_control() && ch != '\n' && ch != '\t')
            || ('\u{F700}'..='\u{F8FF}').contains(&ch)
        {
            continue;
        } else {
            ch
        };

        if out.len() + normalized.len_utf8() > MAX_CLIPBOARD_BYTES {
            break;
        }
        out.push(normalized);
    }

    if out.is_empty() { None } else { Some(out) }
}

/// Reads bounded UTF-8 text asynchronously from the host OS clipboard, returning `None` for
/// empty, unavailable, timed-out, or binary clipboard contents.
pub async fn read_host_clipboard_text_async() -> Option<String> {
    platform::read_clipboard_text_async().await
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
async fn run_bounded_clipboard_cmd(
    program: &str,
    args: &[&str],
    utf8_locale: bool,
    timeout_dur: Duration,
) -> Option<String> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;
    use tokio::process::Command;

    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if utf8_locale {
        cmd.env("LC_CTYPE", "UTF-8");
    }

    let mut child = cmd.spawn().ok()?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        return None;
    };

    let read_and_wait = async {
        let mut buf = Vec::new();
        let mut reader = stdout.take(MAX_CLIPBOARD_BYTES as u64 + 1);
        if reader.read_to_end(&mut buf).await.is_err() {
            drop(reader);
            let _ = child.kill().await;
            return None;
        }
        drop(reader);

        if buf.len() > MAX_CLIPBOARD_BYTES {
            buf.truncate(MAX_CLIPBOARD_BYTES);
            let _ = child.kill().await;
            Some((buf, true))
        } else {
            let status = child.wait().await.ok()?;
            if !status.success() {
                return None;
            }
            Some((buf, false))
        }
    };

    match tokio::time::timeout(timeout_dur, read_and_wait).await {
        Ok(Some((buf, truncated))) => sanitize_clipboard_bytes_inner(&buf, truncated),
        Ok(None) => None,
        Err(_) => {
            // Timed out: kill and reap the stalled clipboard provider so it never leaks or hangs exit.
            let _ = child.kill().await;
            None
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{CLIPBOARD_CMD_TIMEOUT, run_bounded_clipboard_cmd};

    pub async fn read_clipboard_text_async() -> Option<String> {
        let program = if std::path::Path::new("/usr/bin/pbpaste").exists() {
            "/usr/bin/pbpaste"
        } else {
            "pbpaste"
        };
        run_bounded_clipboard_cmd(program, &[], true, CLIPBOARD_CMD_TIMEOUT).await
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{CLIPBOARD_CMD_TIMEOUT, run_bounded_clipboard_cmd};

    pub async fn read_clipboard_text_async() -> Option<String> {
        tokio::time::timeout(CLIPBOARD_CMD_TIMEOUT, async {
            if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                if let Some(text) = run_bounded_clipboard_cmd(
                    "wl-paste",
                    &["--no-newline", "--type", "text/plain;charset=utf-8"],
                    false,
                    CLIPBOARD_CMD_TIMEOUT,
                )
                .await
                {
                    return Some(text);
                }
                if let Some(text) = run_bounded_clipboard_cmd(
                    "wl-paste",
                    &["--no-newline"],
                    false,
                    CLIPBOARD_CMD_TIMEOUT,
                )
                .await
                {
                    return Some(text);
                }
            }

            if let Some(text) = run_bounded_clipboard_cmd(
                "xclip",
                &["-selection", "clipboard", "-o"],
                false,
                CLIPBOARD_CMD_TIMEOUT,
            )
            .await
            {
                return Some(text);
            }

            run_bounded_clipboard_cmd(
                "xsel",
                &["--clipboard", "--output"],
                false,
                CLIPBOARD_CMD_TIMEOUT,
            )
            .await
        })
        .await
        .ok()
        .flatten()
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::{MAX_CLIPBOARD_BYTES, sanitize_clipboard_bytes_inner};
    use std::ffi::c_void;

    const CF_UNICODETEXT: u32 = 13;
    const MAX_UTF16_UNITS: usize = MAX_CLIPBOARD_BYTES * 2;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(hwnd_new_owner: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn GetClipboardData(format: u32) -> *mut c_void;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalLock(hmem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(hmem: *mut c_void) -> i32;
    }

    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }

    struct GlobalLockGuard(*mut c_void);
    impl Drop for GlobalLockGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = GlobalUnlock(self.0);
            }
        }
    }

    pub async fn read_clipboard_text_async() -> Option<String> {
        read_clipboard_text()
    }

    pub fn read_clipboard_text() -> Option<String> {
        // SAFETY: Win32 clipboard APIs are paired with RAII guards (`ClipboardGuard` and
        // `GlobalLockGuard`) so handles are always unlocked and closed on every exit path.
        unsafe {
            if OpenClipboard(std::ptr::null_mut()) == 0 {
                return None;
            }
            let _clip_guard = ClipboardGuard;

            let handle = GetClipboardData(CF_UNICODETEXT);
            if handle.is_null() {
                return None;
            }
            let ptr = GlobalLock(handle) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let _lock_guard = GlobalLockGuard(handle);

            let mut len = 0usize;
            while len < MAX_UTF16_UNITS && *ptr.add(len) != 0 {
                len += 1;
            }
            if len == 0 {
                return None;
            }
            let mut slice = std::slice::from_raw_parts(ptr, len);
            // If we hit the cap right on a leading UTF-16 surrogate, drop that trailing half.
            if len == MAX_UTF16_UNITS
                && let Some(&last) = slice.last()
                && (0xD800..=0xDBFF).contains(&last)
            {
                slice = &slice[..len - 1];
            }
            let text = String::from_utf16(slice).ok()?;
            sanitize_clipboard_bytes_inner(text.as_bytes(), false)
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
mod platform {
    pub async fn read_clipboard_text_async() -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_clipboard_accepts_ascii_unicode_and_normalizes_newlines() {
        assert_eq!(
            sanitize_clipboard_bytes(b"hello world"),
            Some("hello world".to_string())
        );
        assert_eq!(
            sanitize_clipboard_bytes("你好世界 🚀\r\nline2\tindented".as_bytes()),
            Some("你好世界 🚀\nline2\tindented".to_string())
        );
    }

    #[test]
    fn sanitize_clipboard_ignores_empty_binary_nul_and_control_only() {
        assert_eq!(sanitize_clipboard_bytes(b""), None);
        // PNG binary header (invalid UTF-8)
        assert_eq!(
            sanitize_clipboard_bytes(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0xFF]),
            None
        );
        // Embedded NUL byte
        assert_eq!(sanitize_clipboard_bytes(b"abc\0def"), None);
        // Only non-whitespace control characters
        assert_eq!(sanitize_clipboard_bytes(b"\x01\x02\x07\x1B"), None);
        // Strips inline control characters while keeping printable text
        assert_eq!(
            sanitize_clipboard_bytes(b"hi\x07there\x1B!"),
            Some("hithere!".to_string())
        );
    }

    #[test]
    fn sanitize_clipboard_bounds_to_4096_bytes_on_utf8_char_boundary() {
        let ascii = "a".repeat(MAX_CLIPBOARD_BYTES + 500);
        let bounded = sanitize_clipboard_bytes(ascii.as_bytes()).expect("bounded ascii");
        assert_eq!(bounded.len(), MAX_CLIPBOARD_BYTES);

        // 3-byte CJK chars ("中") must never split mid-character at byte 4096.
        let cjk = "中".repeat(2000); // 6000 bytes
        let bounded_cjk = sanitize_clipboard_bytes(cjk.as_bytes()).expect("bounded cjk");
        assert!(bounded_cjk.len() <= MAX_CLIPBOARD_BYTES);
        assert_eq!(bounded_cjk.len(), (MAX_CLIPBOARD_BYTES / 3) * 3);
        assert!(bounded_cjk.chars().all(|c| c == '中'));

        // Truncated raw stream landing mid-UTF-8 char at the tail is still recovered safely.
        let mut cut = cjk.as_bytes()[..4501].to_vec(); // 4501 % 3 == 1 (incomplete trailing char)
        let recovered = sanitize_clipboard_bytes_inner(&cut, true).expect("recovered prefix");
        assert_eq!(recovered.len(), (MAX_CLIPBOARD_BYTES / 3) * 3);

        // Non-truncated invalid byte is still rejected as binary.
        cut[0] = 0xFF;
        assert_eq!(sanitize_clipboard_bytes_inner(&cut, true), None);
    }

    #[tokio::test]
    async fn stalled_clipboard_command_times_out_cleanly_and_terminates_child() {
        let started = std::time::Instant::now();
        let timeout = Duration::from_millis(200);

        #[cfg(unix)]
        let result = run_bounded_clipboard_cmd("sleep", &["10"], false, timeout).await;
        #[cfg(windows)]
        let result =
            run_bounded_clipboard_cmd("ping", &["-n", "11", "127.0.0.1"], false, timeout).await;

        let elapsed = started.elapsed();
        assert_eq!(result, None, "stalled clipboard command must return None");
        assert!(
            elapsed < Duration::from_secs(2),
            "stalled clipboard command should abort promptly after timeout (took {elapsed:?})"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn oversized_clipboard_command_stdout_is_bounded_and_child_terminated() {
        let started = std::time::Instant::now();
        let result = run_bounded_clipboard_cmd(
            "sh",
            &[
                "-c",
                "dd if=/dev/zero bs=1024 count=64 2>/dev/null | tr '\\0' 'a'",
            ],
            false,
            Duration::from_secs(2),
        )
        .await;

        let text = result.expect("oversized UTF-8 stdout should truncate cleanly");
        assert_eq!(text.len(), MAX_CLIPBOARD_BYTES);
        assert!(text.bytes().all(|b| b == b'a'));
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
