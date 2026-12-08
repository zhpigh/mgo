//! A daemon-created human client, never an FD/path supplied by the AI. Its
//! AppKit window has one button. Only the runtime verifier can turn that
//! request into a human fence. No human credential or grant crosses this IPC.
use super::*;
use std::{
    io::{self, BufRead},
    os::fd::OwnedFd,
    process::{Child, Command, Stdio},
};

pub(super) struct HumanGuard {
    child: Child,
    peer: UnixStream,
}
impl Drop for HumanGuard {
    fn drop(&mut self) {
        // This dedicated UI owns no session state. Reap only our own child.
        let _ = self.peer.shutdown(std::net::Shutdown::Both);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl HumanGuard {
    pub(super) fn open(e: &ActionEnvelope, until: Instant) -> Result<Self, ErrorCode> {
        let unavailable = |_| ErrorCode::BrokerUnavailable;
        let (peer, ui) = UnixStream::pair().map_err(unavailable)?;
        let mut cmd = Command::new(std::env::current_exe().map_err(unavailable)?);
        cmd.env_clear();
        #[cfg(not(test))]
        cmd.arg("--launch-stop-ui");
        #[cfg(test)]
        cmd.args(["--exact", "launch_mac::tests::guard_child"])
            .env(tests::CHILD, std::env::var(tests::CHILD).map_err(|_| DENY)?)
            .env(
                "MGO_UNIT_LAUNCH_DIR",
                std::env::var_os("MGO_UNIT_LAUNCH_DIR").ok_or(DENY)?,
            );
        let child = cmd
            .stdin(Stdio::from(OwnedFd::from(ui)))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(unavailable)?;
        let mut g = Self { child, peer };
        // Exact echo from the dedicated child after the stop UI is ready. The
        // private endpoint is single-use and is not shared between sessions.
        let binding = format!(
            "{} {} {} {} {}\n",
            e.operation_id,
            e.session_id,
            e.claim_id,
            e.claim_epoch.get(),
            e.fence_epoch.get()
        );
        g.peer
            .set_read_timeout(Some(
                until
                    .checked_duration_since(Instant::now())
                    .ok_or(DENY)?
                    .min(Duration::from_secs(3)),
            ))
            .map_err(unavailable)?;
        g.peer.write_all(binding.as_bytes()).map_err(unavailable)?;
        let mut reply = vec![0; binding.len()];
        g.peer.read_exact(&mut reply).map_err(unavailable)?;
        if reply != binding.as_bytes() || g.child.try_wait().map_err(unavailable)?.is_some() {
            return Err(DENY);
        }
        g.peer.set_nonblocking(true).map_err(unavailable)?;
        Ok(g)
    }
    pub(super) fn stop_requested(&self) -> Result<bool, ErrorCode> {
        let mut b = [0];
        match (&self.peer).read(&mut b) {
            Ok(1) if b == *b"S" => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(false),
            _ => Err(ErrorCode::BrokerUnavailable),
        }
    }
    pub(super) fn pid(&self) -> u32 {
        self.child.id()
    }
    pub(super) fn notify(&self, byte: u8) {
        let _ = (&self.peer).write_all(&[byte]);
    }
    pub(super) fn dispatch_monitor(&self) -> Result<UnixStream, ErrorCode> {
        self.peer.try_clone().map_err(|_| DENY)
    }
}

pub fn client() -> Result<(), ErrorCode> {
    let fd = unsafe { dup(0) };
    if fd < 0 {
        return Err(DENY);
    }
    let mut peer = unsafe { UnixStream::from_raw_fd(fd) };
    let parent = unsafe { getppid() };
    #[cfg(test)]
    let parent = if tests::case("wrong-ui-peer") {
        parent.saturating_add(1)
    } else {
        parent
    };
    Caller {
        stream: peer.try_clone().map_err(|_| DENY)?,
        pid: parent,
        uid: unsafe { geteuid() },
        sid: unsafe { getsid(0) },
    }
    .verify()?;
    let mut bind = Vec::new();
    BufReader::with_capacity(1, &peer)
        .take(256)
        .read_until(b'\n', &mut bind)
        .map_err(|_| DENY)?;
    if bind.last() != Some(&b'\n') || bind.len() >= 256 {
        return Err(DENY);
    }
    #[cfg(not(test))]
    {
        unsafe extern "C" {
            fn mgo_stop_window(fd: i32, binding: *const u8, len: usize) -> i32;
        }
        if unsafe { mgo_stop_window(peer.as_raw_fd(), bind.as_ptr(), bind.len()) } != 1 {
            return Err(DENY);
        }
    }
    #[cfg(test)]
    tests::interactive_guard(&mut peer, &bind)?;
    peer.write_all(b"S").map_err(|_| DENY)?;
    #[cfg(test)]
    tests::guard_sent();
    let mut ack = [0];
    peer.read_exact(&mut ack).map_err(|_| DENY)?;

    Ok(())
}
