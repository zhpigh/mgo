use serde_json::Value;

#[cfg(target_os = "macos")]
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::process::Stdio;
#[cfg(target_os = "macos")]
use std::sync::Arc;
#[cfg(target_os = "macos")]
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
#[cfg(target_os = "macos")]
use tokio::process::{Child, ChildStdin, Command};
#[cfg(target_os = "macos")]
use tokio::sync::Mutex;
#[cfg(target_os = "macos")]
use tokio::time::{Duration, Instant, sleep, timeout};

#[cfg(target_os = "macos")]
const SCRATCH_SWIFT_SRC: &str =
    include_str!("../../../examples/scripts/macos-scratch-window.swift");

#[cfg(target_os = "macos")]
pub struct ScratchWindowHandle {
    pub cg_rect: [i32; 4],
    pub center: [i32; 2],
    pub pid: u32,
    child: Child,
    stdin: Option<ChildStdin>,
    events: Arc<Mutex<Vec<Value>>>,
    reader_task: tokio::task::JoinHandle<()>,
    temp_dir: PathBuf,
}

#[cfg(target_os = "macos")]
impl ScratchWindowHandle {
    /// Compiles and launches the isolated floating Cocoa scratch window for zero-side-effect
    /// real-host macOS verification.
    pub async fn spawn() -> Result<Self, String> {
        let temp_dir = std::env::temp_dir().join(format!("mgo-scratch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&temp_dir)
            .map_err(|e| format!("failed to create scratch temp dir: {e}"))?;

        let src_path = temp_dir.join("scratch.swift");
        let bin_path = temp_dir.join("mgo-scratch-window");
        if let Err(e) = std::fs::write(&src_path, SCRATCH_SWIFT_SRC) {
            let _ = std::fs::remove_dir_all(&temp_dir);
            return Err(format!("failed to write scratch swift source: {e}"));
        }

        let compile = timeout(
            Duration::from_secs(30),
            Command::new("swiftc")
                .args([
                    "-O",
                    src_path.to_string_lossy().as_ref(),
                    "-o",
                    bin_path.to_string_lossy().as_ref(),
                ])
                .output(),
        )
        .await
        .map_err(|_| {
            let _ = std::fs::remove_dir_all(&temp_dir);
            "swiftc timed out compiling isolated scratch window".to_string()
        })?
        .map_err(|e| {
            let _ = std::fs::remove_dir_all(&temp_dir);
            format!("failed to run swiftc (Xcode Command Line Tools required): {e}")
        })?;

        if !compile.status.success() {
            let stderr = String::from_utf8_lossy(&compile.stderr).trim().to_string();
            let _ = std::fs::remove_dir_all(&temp_dir);
            return Err(format!("swiftc failed compiling scratch window: {stderr}"));
        }

        let mut child = Command::new(&bin_path)
            .args(["--rect", "120,120,420,260", "--timeout", "90"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                let _ = std::fs::remove_dir_all(&temp_dir);
                format!("failed to spawn isolated scratch window: {e}")
            })?;

        let stdin = child.stdin.take();
        let stdout = child.stdout.take().ok_or_else(|| {
            let _ = std::fs::remove_dir_all(&temp_dir);
            "scratch window stdout unavailable".to_string()
        })?;

        let mut reader = BufReader::new(stdout).lines();
        let first_line = timeout(Duration::from_secs(5), reader.next_line())
            .await
            .map_err(|_| "timed out waiting for scratch window ready event".to_string())?
            .map_err(|e| format!("failed reading scratch window stdout: {e}"))?
            .ok_or_else(|| "scratch window exited before ready event".to_string())?;

        let ready: Value = serde_json::from_str(&first_line)
            .map_err(|e| format!("invalid scratch window ready JSON: {e} ({first_line})"))?;
        if ready.get("event").and_then(Value::as_str) != Some("ready") {
            return Err(format!("unexpected first scratch event: {ready}"));
        }

        let parse_arr = |key: &str| -> Result<Vec<i32>, String> {
            ready
                .get(key)
                .and_then(Value::as_array)
                .ok_or_else(|| format!("missing {key} in scratch ready event"))?
                .iter()
                .map(|v| {
                    v.as_i64()
                        .map(|n| n as i32)
                        .ok_or_else(|| format!("non-integer in {key}"))
                })
                .collect()
        };
        let rect_v = parse_arr("cg_rect")?;
        let center_v = parse_arr("center")?;
        if rect_v.len() != 4 || center_v.len() != 2 {
            return Err(format!("malformed scratch geometry: {ready}"));
        }
        let cg_rect = [rect_v[0], rect_v[1], rect_v[2], rect_v[3]];
        let center = [center_v[0], center_v[1]];
        let pid = ready
            .get("pid")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| child.id().unwrap_or(0) as u64) as u32;

        let events = Arc::new(Mutex::new(vec![ready]));
        let events_c = Arc::clone(&events);
        let reader_task = tokio::spawn(async move {
            while let Ok(Some(line)) = reader.next_line().await {
                if let Ok(val) = serde_json::from_str::<Value>(&line) {
                    events_c.lock().await.push(val);
                }
            }
        });

        Ok(Self {
            cg_rect,
            center,
            pid,
            child,
            stdin,
            events,
            reader_task,
            temp_dir,
        })
    }

    pub fn contains_point(&self, x: i32, y: i32) -> bool {
        let [rx, ry, rw, rh] = self.cg_rect;
        x >= rx + 16 && x <= rx + rw - 16 && y >= ry + 16 && y <= ry + rh - 16
    }

    pub async fn wait_for_mouse_down(&self, min_clicks: usize, max_wait: Duration) -> bool {
        let deadline = Instant::now() + max_wait;
        while Instant::now() < deadline {
            let count = self
                .events
                .lock()
                .await
                .iter()
                .filter(|e| e.get("event").and_then(Value::as_str) == Some("mouse_down"))
                .count();
            if count >= min_clicks {
                return true;
            }
            sleep(Duration::from_millis(25)).await;
        }
        false
    }

    pub async fn wait_for_text_substring(&self, needle: &str, max_wait: Duration) -> bool {
        let deadline = Instant::now() + max_wait;
        while Instant::now() < deadline {
            let matched = self.events.lock().await.iter().rev().any(|e| {
                e.get("event").and_then(Value::as_str) == Some("key_down")
                    && e.get("accumulated_text")
                        .and_then(Value::as_str)
                        .is_some_and(|txt| txt.contains(needle))
            });
            if matched {
                return true;
            }
            sleep(Duration::from_millis(25)).await;
        }
        false
    }

    pub async fn events_snapshot(&self) -> Vec<Value> {
        self.events.lock().await.clone()
    }

    pub async fn close(mut self) {
        if let Some(mut stdin) = self.stdin.take() {
            let _ = stdin.write_all(b"quit\n").await;
            let _ = stdin.flush().await;
            drop(stdin);
        }
        if timeout(Duration::from_secs(2), self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.kill().await;
            let _ = self.child.wait().await;
        }
        self.reader_task.abort();
        let _ = std::fs::remove_dir_all(&self.temp_dir);
    }
}

#[cfg(target_os = "macos")]
impl Drop for ScratchWindowHandle {
    fn drop(&mut self) {
        let _ = self.stdin.take();
        let _ = self.child.start_kill();
        self.reader_task.abort();
        let _ = std::fs::remove_dir_all(&self.temp_dir);
    }
}

#[cfg(not(target_os = "macos"))]
pub struct ScratchWindowHandle {
    pub cg_rect: [i32; 4],
    pub center: [i32; 2],
    pub pid: u32,
}

#[cfg(not(target_os = "macos"))]
impl ScratchWindowHandle {
    pub async fn spawn() -> Result<Self, String> {
        Err("isolated macOS scratch window is only supported on macOS hosts".to_string())
    }

    pub fn contains_point(&self, _x: i32, _y: i32) -> bool {
        false
    }

    pub async fn wait_for_mouse_down(
        &self,
        _min_clicks: usize,
        _max_wait: std::time::Duration,
    ) -> bool {
        false
    }

    pub async fn wait_for_text_substring(
        &self,
        _needle: &str,
        _max_wait: std::time::Duration,
    ) -> bool {
        false
    }

    pub async fn events_snapshot(&self) -> Vec<Value> {
        Vec::new()
    }

    pub async fn close(self) {}
}
