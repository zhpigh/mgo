//! Explicitly configured ADB binary trust checks for the B1 USB lane.
//!
//! This is a *developer/test* configuration path, not a production fallback.
//! The fixed system path `/Library/Android/sdk/platform-tools/adb` remains the
//! only production identity; this module exists so an operator can point the
//! launcher at a user-owned SDK copy that has been pinned by digest and
//! version. Nothing here consults `PATH`, `HOME`, `MGO_ADB_PATH`, or an ADB
//! server selected by a caller, and nothing here writes to the filesystem.

use sha2::Digest;
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

/// The only production ADB identity. A staging path is never a substitute.
pub const TRUSTED_SYSTEM_ADB: &str = "/Library/Android/sdk/platform-tools/adb";

/// Why an explicitly configured ADB path was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdbTrustError {
    /// The path is empty, relative, or not absolute.
    NotAbsolute,
    /// The file or an ancestor does not exist.
    Missing,
    /// The leaf is not a regular file, or is not executable.
    NotExecutable,
    /// The leaf or an ancestor is owned by another user than the owner.
    WrongOwner,
    /// The leaf or an ancestor is group- or world-writable.
    Writable,
    /// An ancestor is not a directory, or the leaf is a symbolic link.
    NotRegular,
    /// The measured SHA-256 does not match the configured digest.
    DigestMismatch,
    /// The measured `adb version` does not match the configured version.
    VersionMismatch,
    /// The binary could not be read or executed.
    Unreadable,
}

impl std::fmt::Display for AdbTrustError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::NotAbsolute => "the configured adb path must be absolute",
            Self::Missing => "the configured adb path or one of its ancestors does not exist",
            Self::NotExecutable => "the configured adb path is not an executable regular file",
            Self::WrongOwner => {
                "the configured adb path or an ancestor is not owned by the invoking user"
            }
            Self::Writable => "the configured adb path or an ancestor is group- or world-writable",
            Self::NotRegular => {
                "the configured adb path is a symbolic link or has a non-directory ancestor"
            }
            Self::DigestMismatch => {
                "the configured adb path does not match the pinned SHA-256 digest"
            }
            Self::VersionMismatch => {
                "the configured adb path does not match the pinned vendor version"
            }
            Self::Unreadable => "the configured adb path could not be read or executed",
        };
        formatter.write_str(text)
    }
}

/// The verified identity of one explicitly configured ADB binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedAdb {
    pub path: PathBuf,
    pub sha256: String,
    pub version: String,
}

/// Verify an explicitly configured ADB binary.
///
/// The checks are, in order: absolute path; the leaf is a regular file (not a
/// symbolic link); the leaf is executable; the leaf and every ancestor
/// directory are owned by the invoking user; no ancestor or the leaf is
/// group- or world-writable; the measured SHA-256 equals the pinned digest;
/// the measured `adb version` equals the pinned version.
pub fn verify_configured_adb(
    path: &str,
    expected_sha256: &str,
    expected_version: &str,
    owner_uid: u32,
) -> Result<VerifiedAdb, AdbTrustError> {
    let candidate = Path::new(path);
    if !candidate.is_absolute() {
        return Err(AdbTrustError::NotAbsolute);
    }
    let expected = expected_sha256.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(AdbTrustError::DigestMismatch);
    }
    // The leaf must be reached without a final symbolic link. A symlinked
    // leaf could otherwise point at a different program after verification.
    let leaf_link = fs::symlink_metadata(candidate).map_err(|_| AdbTrustError::Missing)?;
    if leaf_link.file_type().is_symlink() {
        return Err(AdbTrustError::NotRegular);
    }
    // Resolve the directory chain. The host commonly resolves an ancestor
    // (`/var` -> `/private/var`); the resolved chain is what is executed and
    // what is verified, so a substituted ancestor cannot survive the digest.
    let resolved = fs::canonicalize(candidate).map_err(|_| AdbTrustError::Missing)?;
    let leaf = fs::symlink_metadata(&resolved).map_err(|_| AdbTrustError::Missing)?;
    if leaf.file_type().is_symlink() || !leaf.is_file() {
        return Err(AdbTrustError::NotRegular);
    }
    if leaf.mode() & 0o111 == 0 {
        return Err(AdbTrustError::NotExecutable);
    }
    // Every ancestor of the resolved path must be a real directory owned by
    // the invoking user or by root, and not writable by group or other. A
    // user-owned SDK under $HOME satisfies this; a shared or world-writable
    // directory does not.
    for ancestor in resolved.ancestors() {
        let metadata = fs::symlink_metadata(ancestor).map_err(|_| AdbTrustError::Missing)?;
        if metadata.file_type().is_symlink() {
            return Err(AdbTrustError::NotRegular);
        }
        if ancestor == resolved {
            continue;
        }
        if !metadata.is_dir() {
            return Err(AdbTrustError::NotRegular);
        }
        if metadata.uid() != owner_uid && metadata.uid() != 0 {
            return Err(AdbTrustError::WrongOwner);
        }
        if metadata.mode() & 0o022 != 0 {
            return Err(AdbTrustError::Writable);
        }
    }
    if leaf.uid() != owner_uid {
        return Err(AdbTrustError::WrongOwner);
    }
    if leaf.mode() & 0o022 != 0 {
        return Err(AdbTrustError::Writable);
    }
    let bytes = fs::read(&resolved).map_err(|_| AdbTrustError::Unreadable)?;
    let digest = hex(&sha256(&bytes));
    if digest != expected {
        return Err(AdbTrustError::DigestMismatch);
    }
    let version = measure_version(&resolved)?;
    if version != expected_version.trim() {
        return Err(AdbTrustError::VersionMismatch);
    }
    Ok(VerifiedAdb {
        path: resolved,
        sha256: digest,
        version,
    })
}

/// Measure the vendor version string of one ADB binary.
///
/// `adb version` prints two version lines. The second line is the platform
/// build (`Version 37.0.1-15733141`); the first line carries the bridge
/// version. The pinned value must match the build line exactly.
fn measure_version(path: &Path) -> Result<String, AdbTrustError> {
    let output = std::process::Command::new(path)
        .arg("version")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|_| AdbTrustError::Unreadable)?;
    if !output.status.success() {
        return Err(AdbTrustError::Unreadable);
    }
    let text = String::from_utf8(output.stdout).map_err(|_| AdbTrustError::Unreadable)?;
    let version = text
        .lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix("Version "))
        .ok_or(AdbTrustError::Unreadable)?;
    if version.is_empty() || version.len() > 64 {
        return Err(AdbTrustError::Unreadable);
    }
    Ok(version.to_string())
}

fn hex(bytes: &[u8; 32]) -> String {
    let mut output = String::with_capacity(64);
    for byte in bytes {
        output.push_str(&format!("{byte:02x}"));
    }
    output
}

/// SHA-256 of the configured ADB binary.
///
/// This uses the `sha2` crate that the workspace already depends on (it is a
/// transitive dependency through `mgo-core`, and `sha2 = "0.10"` is declared
/// in the root manifest), so this path adds no new dependency to the tree.
/// The earlier hand-written primitive ran at 6.8-9.5 MB/s in release and
/// 0.8 MB/s in a debug build; the crate runs at 28.5 MB/s in release. That
/// matters because this hash sits on the daemon's startup path, before the
/// loopback HTTP listener is bound, so a slow hash delays the moment the
/// daemon becomes reachable.
pub fn sha256(input: &[u8]) -> [u8; 32] {
    let digest = sha2::Sha256::digest(input);
    let mut output = [0u8; 32];
    output.copy_from_slice(&digest);
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn temp_dir(name: &str) -> PathBuf {
        let base =
            std::env::temp_dir().join(format!("mgo-adb-trust-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        base
    }

    fn write_script(path: &Path, body: &str) {
        fs::write(path, body).unwrap();
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(path, permissions).unwrap();
    }

    #[test]
    fn sha256_matches_the_known_empty_digest() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn a_user_owned_executable_with_a_matching_digest_is_accepted() {
        let base = temp_dir("accept");
        let binary = base.join("adb");
        write_script(
            &binary,
            "#!/bin/sh\necho 'Android Debug Bridge version 1.0.41'\necho 'Version 37.0.1-15733141'\n",
        );
        let digest = hex(&sha256(&fs::read(&binary).unwrap()));
        let owner = unsafe { libc_geteuid() };
        let verified =
            verify_configured_adb(binary.to_str().unwrap(), &digest, "37.0.1-15733141", owner)
                .unwrap();
        assert_eq!(verified.sha256, digest);
        assert_eq!(verified.version, "37.0.1-15733141");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_relative_path_is_refused_before_any_read() {
        assert_eq!(
            verify_configured_adb("adb", &"0".repeat(64), "1", 0).unwrap_err(),
            AdbTrustError::NotAbsolute
        );
    }

    #[test]
    fn a_wrong_digest_is_refused() {
        let base = temp_dir("digest");
        let binary = base.join("adb");
        write_script(&binary, "#!/bin/sh\necho 'Version 37.0.1-15733141'\n");
        let owner = unsafe { libc_geteuid() };
        assert_eq!(
            verify_configured_adb(
                binary.to_str().unwrap(),
                &"0".repeat(64),
                "37.0.1-15733141",
                owner
            )
            .unwrap_err(),
            AdbTrustError::DigestMismatch
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_wrong_version_is_refused() {
        let base = temp_dir("version");
        let binary = base.join("adb");
        write_script(&binary, "#!/bin/sh\necho 'Version 37.0.1-15733141'\n");
        let digest = hex(&sha256(&fs::read(&binary).unwrap()));
        let owner = unsafe { libc_geteuid() };
        assert_eq!(
            verify_configured_adb(binary.to_str().unwrap(), &digest, "99.0.0", owner).unwrap_err(),
            AdbTrustError::VersionMismatch
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_non_executable_file_is_refused() {
        let base = temp_dir("not-exec");
        let binary = base.join("adb");
        fs::write(&binary, b"not executable").unwrap();
        let owner = unsafe { libc_geteuid() };
        assert_eq!(
            verify_configured_adb(binary.to_str().unwrap(), &"0".repeat(64), "1", owner)
                .unwrap_err(),
            AdbTrustError::NotExecutable
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_world_writable_ancestor_is_refused() {
        let base = temp_dir("writable");
        let nested = base.join("nested");
        fs::create_dir_all(&nested).unwrap();
        let binary = nested.join("adb");
        write_script(&binary, "#!/bin/sh\necho 'Version 37.0.1-15733141'\n");
        let mut permissions = fs::metadata(&nested).unwrap().permissions();
        permissions.set_mode(0o777);
        fs::set_permissions(&nested, permissions).unwrap();
        let owner = unsafe { libc_geteuid() };
        assert_eq!(
            verify_configured_adb(binary.to_str().unwrap(), &"0".repeat(64), "1", owner)
                .unwrap_err(),
            AdbTrustError::Writable
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn an_absolute_path_under_a_different_owner_is_refused() {
        let base = temp_dir("owner");
        let binary = base.join("adb");
        write_script(&binary, "#!/bin/sh\necho 'Version 37.0.1-15733141'\n");
        // Use an owner id that is not the invoking user's.
        let other = unsafe { libc_geteuid() } + 1;
        assert_eq!(
            verify_configured_adb(binary.to_str().unwrap(), &"0".repeat(64), "1", other)
                .unwrap_err(),
            AdbTrustError::WrongOwner
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_symbolic_link_leaf_is_refused() {
        let base = temp_dir("symlink");
        let real = base.join("real-adb");
        write_script(&real, "#!/bin/sh\necho 'Version 37.0.1-15733141'\n");
        let link = base.join("adb");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let owner = unsafe { libc_geteuid() };
        assert_eq!(
            verify_configured_adb(link.to_str().unwrap(), &"0".repeat(64), "1", owner).unwrap_err(),
            AdbTrustError::NotRegular
        );
        let _ = fs::remove_dir_all(&base);
    }

    unsafe extern "C" {
        #[link_name = "geteuid"]
        fn libc_geteuid() -> u32;
    }
}
