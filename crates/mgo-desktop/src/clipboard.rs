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

/// Failure classification when reading UTF-8 text from the host OS clipboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardReadError {
    /// Clipboard is empty, contains only control characters, or holds non-text data (e.g. image/file).
    EmptyOrNonText,
    /// Host clipboard provider timed out before returning data.
    Timeout,
    /// Host clipboard provider could not be opened or spawned.
    Unavailable,
}

impl ClipboardReadError {
    /// Returns a concise `(error_code, user_message)` pair suitable for the local error toast pill.
    pub fn toast_notice(self) -> (&'static str, &'static str) {
        match self {
            Self::EmptyOrNonText => ("CLIPBOARD_EMPTY", "Clipboard is empty or non-text"),
            Self::Timeout => ("CLIPBOARD_TIMEOUT", "Host clipboard read timed out"),
            Self::Unavailable => ("CLIPBOARD_UNAVAILABLE", "Failed to read host clipboard"),
        }
    }
}

/// Reads bounded UTF-8 text asynchronously from the host OS clipboard, returning a structured
/// [`ClipboardReadError`] when the clipboard is empty/non-text, timed out, or unavailable.
pub async fn read_host_clipboard_text_result_async() -> Result<String, ClipboardReadError> {
    platform::read_clipboard_text_result_async().await
}

/// Reads bounded UTF-8 text asynchronously from the host OS clipboard, returning `None` for
/// empty, unavailable, timed-out, or binary clipboard contents.
pub async fn read_host_clipboard_text_async() -> Option<String> {
    read_host_clipboard_text_result_async().await.ok()
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
async fn run_bounded_clipboard_cmd_result(
    program: &str,
    args: &[&str],
    utf8_locale: bool,
    timeout_dur: Duration,
) -> Result<String, ClipboardReadError> {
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

    let mut child = cmd.spawn().map_err(|_| ClipboardReadError::Unavailable)?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        return Err(ClipboardReadError::Unavailable);
    };

    let read_and_wait = async {
        let mut buf = Vec::new();
        let mut reader = stdout.take(MAX_CLIPBOARD_BYTES as u64 + 1);
        if reader.read_to_end(&mut buf).await.is_err() {
            drop(reader);
            let _ = child.kill().await;
            return Err(ClipboardReadError::Unavailable);
        }
        drop(reader);

        if buf.len() > MAX_CLIPBOARD_BYTES {
            buf.truncate(MAX_CLIPBOARD_BYTES);
            let _ = child.kill().await;
            Ok((buf, true))
        } else {
            let status = child
                .wait()
                .await
                .map_err(|_| ClipboardReadError::Unavailable)?;
            if !status.success() {
                return Err(ClipboardReadError::EmptyOrNonText);
            }
            Ok((buf, false))
        }
    };

    match tokio::time::timeout(timeout_dur, read_and_wait).await {
        Ok(Ok((buf, truncated))) => sanitize_clipboard_bytes_inner(&buf, truncated)
            .ok_or(ClipboardReadError::EmptyOrNonText),
        Ok(Err(err)) => Err(err),
        Err(_) => {
            // Timed out: kill and reap the stalled clipboard provider so it never leaks or hangs exit.
            let _ = child.kill().await;
            Err(ClipboardReadError::Timeout)
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{CLIPBOARD_CMD_TIMEOUT, ClipboardReadError, run_bounded_clipboard_cmd_result};

    pub async fn read_clipboard_text_result_async() -> Result<String, ClipboardReadError> {
        let program = if std::path::Path::new("/usr/bin/pbpaste").exists() {
            "/usr/bin/pbpaste"
        } else {
            "pbpaste"
        };
        run_bounded_clipboard_cmd_result(program, &[], true, CLIPBOARD_CMD_TIMEOUT).await
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{CLIPBOARD_CMD_TIMEOUT, ClipboardReadError, run_bounded_clipboard_cmd_result};

    pub async fn read_clipboard_text_result_async() -> Result<String, ClipboardReadError> {
        tokio::time::timeout(CLIPBOARD_CMD_TIMEOUT, async {
            let mut saw_empty = false;
            let mut saw_timeout = false;

            if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                for args in [
                    &["--no-newline", "--type", "text/plain;charset=utf-8"][..],
                    &["--no-newline"][..],
                ] {
                    match run_bounded_clipboard_cmd_result(
                        "wl-paste",
                        args,
                        false,
                        CLIPBOARD_CMD_TIMEOUT,
                    )
                    .await
                    {
                        Ok(text) => return Ok(text),
                        Err(ClipboardReadError::EmptyOrNonText) => saw_empty = true,
                        Err(ClipboardReadError::Timeout) => saw_timeout = true,
                        Err(ClipboardReadError::Unavailable) => break,
                    }
                }
            }

            for (prog, args) in [
                ("xclip", &["-selection", "clipboard", "-o"][..]),
                ("xsel", &["--clipboard", "--output"][..]),
            ] {
                match run_bounded_clipboard_cmd_result(prog, args, false, CLIPBOARD_CMD_TIMEOUT)
                    .await
                {
                    Ok(text) => return Ok(text),
                    Err(ClipboardReadError::EmptyOrNonText) => saw_empty = true,
                    Err(ClipboardReadError::Timeout) => saw_timeout = true,
                    Err(ClipboardReadError::Unavailable) => {}
                }
            }

            if saw_empty {
                Err(ClipboardReadError::EmptyOrNonText)
            } else if saw_timeout {
                Err(ClipboardReadError::Timeout)
            } else {
                Err(ClipboardReadError::Unavailable)
            }
        })
        .await
        .unwrap_or(Err(ClipboardReadError::Timeout))
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::{ClipboardReadError, MAX_CLIPBOARD_BYTES, sanitize_clipboard_bytes_inner};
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

    pub async fn read_clipboard_text_result_async() -> Result<String, ClipboardReadError> {
        read_clipboard_text_result()
    }

    fn read_clipboard_text_result() -> Result<String, ClipboardReadError> {
        // SAFETY: Win32 clipboard APIs are paired with RAII guards (`ClipboardGuard` and
        // `GlobalLockGuard`) so handles are always unlocked and closed on every exit path.
        unsafe {
            if OpenClipboard(std::ptr::null_mut()) == 0 {
                return Err(ClipboardReadError::Unavailable);
            }
            let _clip_guard = ClipboardGuard;

            let handle = GetClipboardData(CF_UNICODETEXT);
            if handle.is_null() {
                return Err(ClipboardReadError::EmptyOrNonText);
            }
            let ptr = GlobalLock(handle) as *const u16;
            if ptr.is_null() {
                return Err(ClipboardReadError::Unavailable);
            }
            let _lock_guard = GlobalLockGuard(handle);

            let mut len = 0usize;
            while len < MAX_UTF16_UNITS && *ptr.add(len) != 0 {
                len += 1;
            }
            if len == 0 {
                return Err(ClipboardReadError::EmptyOrNonText);
            }
            let mut slice = std::slice::from_raw_parts(ptr, len);
            // If we hit the cap right on a leading UTF-16 surrogate, drop that trailing half.
            if len == MAX_UTF16_UNITS
                && let Some(&last) = slice.last()
                && (0xD800..=0xDBFF).contains(&last)
            {
                slice = &slice[..len - 1];
            }
            let text = String::from_utf16(slice).map_err(|_| ClipboardReadError::EmptyOrNonText)?;
            sanitize_clipboard_bytes_inner(text.as_bytes(), false)
                .ok_or(ClipboardReadError::EmptyOrNonText)
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
mod platform {
    use super::ClipboardReadError;

    pub async fn read_clipboard_text_result_async() -> Result<String, ClipboardReadError> {
        Err(ClipboardReadError::Unavailable)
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
        let result = run_bounded_clipboard_cmd_result("sleep", &["10"], false, timeout).await;
        #[cfg(windows)]
        let result =
            run_bounded_clipboard_cmd_result("ping", &["-n", "11", "127.0.0.1"], false, timeout)
                .await;

        let elapsed = started.elapsed();
        assert_eq!(
            result,
            Err(ClipboardReadError::Timeout),
            "stalled clipboard command must return Timeout"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "stalled clipboard command should abort promptly after timeout (took {elapsed:?})"
        );
    }

    #[tokio::test]
    async fn missing_clipboard_provider_returns_unavailable_error() {
        let result = run_bounded_clipboard_cmd_result(
            "mgo_nonexistent_clipboard_provider_binary_xyz",
            &[],
            false,
            Duration::from_secs(1),
        )
        .await;
        assert_eq!(result, Err(ClipboardReadError::Unavailable));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn empty_clipboard_stdout_returns_empty_or_non_text_error() {
        let result = run_bounded_clipboard_cmd_result(
            "sh",
            &["-c", "printf ''"],
            false,
            Duration::from_secs(1),
        )
        .await;
        assert_eq!(result, Err(ClipboardReadError::EmptyOrNonText));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn oversized_clipboard_command_stdout_is_bounded_and_child_terminated() {
        let started = std::time::Instant::now();
        let result = run_bounded_clipboard_cmd_result(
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
