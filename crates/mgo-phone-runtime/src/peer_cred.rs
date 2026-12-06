//! OS peer-credential evidence for local IPC.
//!
//! The only input is the kernel's own record of the peer at the other end of an
//! already-accepted local socket: `SO_PEERCRED` on Linux/Android (documented in
//! `unix(7)`) and `getpeereid(3)` on macOS/BSD. The uid is read from the socket,
//! never from an argument, so an IPC caller cannot claim another identity.

use std::io;

#[cfg(unix)]
use std::os::fd::AsRawFd;

/// Return the effective uid of the process connected to `stream`.
///
/// This is kernel evidence. A caller can influence it only by actually running
/// as a different uid, which the platform's sandbox decides.
#[cfg(unix)]
pub fn peer_uid(stream: &std::os::unix::net::UnixStream) -> io::Result<u32> {
    imp::peer_uid(stream.as_raw_fd())
}

/// Return this process's effective uid.
#[cfg(unix)]
pub fn current_uid() -> io::Result<u32> {
    imp::current_uid()
}

#[cfg(unix)]
mod imp {
    use std::io;

    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub(super) fn peer_uid(fd: i32) -> io::Result<u32> {
        #[repr(C)]
        struct UCred {
            pid: i32,
            uid: u32,
            gid: u32,
        }

        const SOL_SOCKET: i32 = 1;
        const SO_PEERCRED: i32 = 17;

        unsafe extern "C" {
            fn getsockopt(
                fd: i32,
                level: i32,
                optname: i32,
                optval: *mut core::ffi::c_void,
                optlen: *mut u32,
            ) -> i32;
        }

        let mut credential = UCred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut length = core::mem::size_of::<UCred>() as u32;
        // SAFETY: `credential` is a live, correctly sized `ucred` and `length`
        // describes it. The kernel writes at most `length` bytes into it.
        let result = unsafe {
            getsockopt(
                fd,
                SOL_SOCKET,
                SO_PEERCRED,
                (&mut credential as *mut UCred).cast(),
                &mut length,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        if length as usize != core::mem::size_of::<UCred>() {
            return Err(io::Error::other("peer credential size mismatch"));
        }
        Ok(credential.uid)
    }

    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    pub(super) fn peer_uid(fd: i32) -> io::Result<u32> {
        unsafe extern "C" {
            fn getpeereid(fd: i32, euid: *mut u32, egid: *mut u32) -> i32;
        }

        let mut uid = 0u32;
        let mut gid = 0u32;
        // SAFETY: both pointers refer to live `uid_t`/`gid_t` values.
        let result = unsafe { getpeereid(fd, &mut uid, &mut gid) };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(uid)
    }

    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    )))]
    pub(super) fn peer_uid(_fd: i32) -> io::Result<u32> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "peer credentials are unavailable on this platform",
        ))
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    pub(super) fn current_uid() -> io::Result<u32> {
        unsafe extern "C" {
            fn getuid() -> u32;
        }
        // SAFETY: `getuid` takes no arguments and cannot fail.
        Ok(unsafe { getuid() })
    }

    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    )))]
    pub(super) fn current_uid() -> io::Result<u32> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the current uid is unavailable on this platform",
        ))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[test]
    fn socket_pair_reports_the_same_process_uid() {
        let (left, _right) = UnixStream::pair().expect("socket pair");
        let own = current_uid().expect("current uid");
        assert_eq!(peer_uid(&left).expect("peer uid"), own);
    }
}
