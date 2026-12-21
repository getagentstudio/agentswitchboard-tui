//! Together with agstui-launcher, this crate must remain a strict thin loader.
//! Limit audited OS operations to peer verification, FD 3 handoff and adoption,
//! and the planned SEC-OPUS-01 suspended-spawn verification.
//! Keep libc as the only production dependency. No business logic, async work,
//! UI, HTTP or protocol handling belongs here.

use std::ffi::{CStr, OsStr};
#[cfg(target_os = "linux")]
use std::os::fd::BorrowedFd;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::{io, ptr};
type Check<T> = Result<T, PeerAuthError>;
#[cfg(target_os = "macos")]
mod macos_security;
#[cfg(target_os = "macos")]
pub use macos_security::verify_connected_peer;
pub struct PeerPolicy<'a> {
    pub identifier: &'a str,
    pub team_id: &'a str,
    pub allowed_cdhashes: Option<&'a [[u8; 20]]>,
    pub require_hardened_runtime: bool,
    pub require_empty_entitlements: bool,
    pub allowed_entitlements: &'a [&'a str],
}
#[derive(Debug)]
pub struct VerifiedPeer {
    pub euid: u32,
    pub ruid: u32,
    pub cdhash: [u8; 20],
}
#[derive(Debug)]
pub enum PeerAuthError {
    UnsupportedPlatform,
    Rejected,
    HomeUnavailable,
}
impl std::fmt::Display for PeerAuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for PeerAuthError {}
use PeerAuthError::{HomeUnavailable, Rejected};
#[cfg(target_os = "linux")]
pub fn verify_connected_peer(_: BorrowedFd<'_>, _: &PeerPolicy<'_>) -> Check<VerifiedPeer> {
    Err(PeerAuthError::UnsupportedPlatform)
}
pub fn verify_executable_on_disk(path: &Path, policy: &PeerPolicy<'_>) -> Check<[u8; 20]> {
    let file = path.symlink_metadata().map_err(|_| Rejected)?;
    if !file.is_file() || file.mode() & 0o022 != 0 {
        return Err(Rejected);
    }
    #[cfg(target_os = "macos")]
    return macos_security::verify_file(path.as_os_str().as_bytes(), policy);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = policy;
        Err(PeerAuthError::UnsupportedPlatform)
    }
}
pub fn current_user_home() -> Result<PathBuf, PeerAuthError> {
    let mut buf = vec![0; 16384];
    let mut pwd = std::mem::MaybeUninit::uninit();
    let mut out = ptr::null_mut();
    #[expect(unsafe_code, reason = "copy pw_dir before buffer drops")]
    unsafe {
        let dst = pwd.as_mut_ptr();
        let rc = libc::getpwuid_r(libc::geteuid(), dst, buf.as_mut_ptr(), buf.len(), &mut out);
        if rc != 0 || out.is_null() || (*out).pw_dir.is_null() {
            return Err(HomeUnavailable);
        }
        let path = PathBuf::from(OsStr::from_bytes(CStr::from_ptr((*out).pw_dir).to_bytes()));
        path.is_absolute().then_some(path).ok_or(HomeUnavailable)
    }
}
pub fn spawn_with_fd3(command: &mut Command, child_fd: OwnedFd) -> io::Result<Child> {
    #[expect(unsafe_code, reason = "async-signal-safe fd edits")]
    unsafe {
        command.pre_exec(move || {
            let fd = child_fd.as_raw_fd();
            if libc::dup2(fd, 3) < 0 {
                return Err(io::Error::last_os_error());
            }
            if fd != 3 {
                libc::close(fd);
            }
            if libc::fcntl(3, libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn()
}

/// Duplicate the launcher's socket once at process entry without taking ownership of FD 3.
pub fn adopt_fd3_socket() -> io::Result<std::os::unix::net::UnixStream> {
    use std::os::{fd::FromRawFd, unix::net::UnixStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    static CLAIMED: AtomicBool = AtomicBool::new(false);
    if CLAIMED.swap(true, Ordering::AcqRel) {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    #[expect(unsafe_code, reason = "duplicate FD 3 atomically")]
    let raw = unsafe { libc::fcntl(3, libc::F_DUPFD_CLOEXEC, 4) };
    if raw < 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    #[expect(
        unsafe_code,
        reason = "F_DUPFD_CLOEXEC returned a freshly allocated exclusively owned descriptor"
    )]
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let num = fd.as_raw_fd();
    let mut address_len = size_of::<libc::sockaddr_storage>()
        .try_into()
        .map_err(io::Error::other)?;
    let mut type_len = size_of::<libc::c_int>()
        .try_into()
        .map_err(io::Error::other)?;
    let mut kind: libc::c_int = 0;
    #[expect(unsafe_code, reason = "sized outputs, checked flags")]
    unsafe {
        let mut stat: libc::stat = std::mem::zeroed();
        let mut address: libc::sockaddr_storage = std::mem::zeroed();
        let value = ptr::from_mut(&mut kind).cast();
        if libc::fstat(num, &mut stat) != 0
            || stat.st_mode & libc::S_IFMT != libc::S_IFSOCK
            || libc::getsockname(num, ptr::from_mut(&mut address).cast(), &mut address_len) != 0
            || i32::from(address.ss_family) != libc::AF_UNIX
            || libc::getsockopt(num, libc::SOL_SOCKET, libc::SO_TYPE, value, &mut type_len) != 0
            || kind != libc::SOCK_STREAM
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if libc::fcntl(3, libc::F_SETFD, libc::FD_CLOEXEC) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    let stream = UnixStream::from(fd);
    stream.set_nonblocking(true)?;
    Ok(stream)
}
#[cfg(test)]
#[path = "lib_test.rs"]
mod tests;
