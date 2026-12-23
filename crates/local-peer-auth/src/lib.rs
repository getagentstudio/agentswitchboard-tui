//! Thin loader OS boundary only: peer verification, suspended spawn and FD 3 handoff.
use std::ffi::{CStr, CString, OsStr};
use std::io::{Error, ErrorKind as Kind, Result as Io};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt, net::UnixStream, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
type Check<T> = Result<T, PeerAuthError>;
#[cfg(target_os = "macos")]
mod macos_security;
#[cfg(target_os = "macos")]
pub use macos_security::{current_process_cdhash, verify_connected_peer};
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
pub fn verify_connected_peer(_: std::os::fd::BorrowedFd, _: &PeerPolicy) -> Check<VerifiedPeer> {
    Err(PeerAuthError::UnsupportedPlatform)
}
pub fn verify_executable_on_disk(path: &Path, _policy: &PeerPolicy<'_>) -> Check<[u8; 20]> {
    let file = path.symlink_metadata().map_err(|_| Rejected)?;
    if !file.is_file() || file.mode() & 0o022 != 0 {
        return Err(Rejected);
    }
    #[cfg(target_os = "macos")]
    let result = macos_security::verify_file(path.as_os_str().as_bytes(), _policy);
    #[cfg(not(target_os = "macos"))]
    let result = Err(PeerAuthError::UnsupportedPlatform);
    result
}
pub fn current_user_home() -> Check<PathBuf> {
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
fn os_result(rc: i32) -> Io<()> {
    (rc >= 0).then_some(()).ok_or_else(Error::last_os_error)
}
pub fn spawn_with_fd3(command: &mut Command, child_fd: OwnedFd) -> Io<Child> {
    #[expect(unsafe_code, reason = "async-signal-safe fd edits")]
    unsafe {
        command.pre_exec(move || {
            let fd = child_fd.as_raw_fd();
            os_result(libc::dup2(fd, 3))?;
            if fd != 3 {
                libc::close(fd);
            }
            os_result(libc::fcntl(3, libc::F_SETFD, 0))
        });
    }
    command.spawn()
}
/// Copy, then unset, one variable. Call only at single-threaded process entry.
pub fn take_env_var(name: &CStr) -> Option<String> {
    #[expect(unsafe_code, reason = "copy getenv before unsetenv at entry")]
    unsafe {
        let raw = libc::getenv(name.as_ptr());
        let copy = raw.as_ref().map(|p| CStr::from_ptr(p).to_owned());
        (libc::unsetenv(name.as_ptr()) == 0).then_some(())?;
        copy?.into_string().ok().filter(|value| !value.is_empty())
    }
}
/// Duplicate the launcher's socket once at process entry without taking ownership of FD 3.
pub fn adopt_fd3_socket() -> Io<UnixStream> {
    static CLAIMED: AtomicBool = AtomicBool::new(false);
    if CLAIMED.swap(true, Ordering::AcqRel) {
        return Err(Kind::AlreadyExists.into());
    }
    #[expect(unsafe_code, reason = "duplicate FD 3 atomically")]
    let raw = unsafe { libc::fcntl(3, libc::F_DUPFD_CLOEXEC, 4) };
    os_result(raw).map_err(|_| Error::from(Kind::InvalidInput))?;
    #[expect(unsafe_code, reason = "raw is a new descriptor from F_DUPFD_CLOEXEC")]
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let num = fd.as_raw_fd();
    let size = |n| libc::socklen_t::try_from(n).map_err(Error::other);
    let mut address_len = size(size_of::<libc::sockaddr_storage>())?;
    let mut type_len = size(size_of::<libc::c_int>())?;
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
            return Err(Kind::InvalidInput.into());
        }
        os_result(libc::fcntl(3, libc::F_SETFD, libc::FD_CLOEXEC))?;
    }
    let stream = UnixStream::from(fd);
    stream.set_nonblocking(true)?;
    Ok(stream)
}
pub struct VerifiedSpawn<'a> {
    pub argv: &'a [CString],
    pub environment: &'a [CString],
    pub cwd: &'a CStr,
}
pub struct VerifiedChild {
    pid: i32,
    success: Option<bool>,
}
impl VerifiedChild {
    fn signal(&self, signal: i32) -> Io<()> {
        #[expect(unsafe_code, reason = "only signal our unreaped child")]
        self.success.map_or_else(
            || os_result(unsafe { libc::kill(self.pid, signal) }),
            |_| Ok(()),
        )
    }
    pub fn kill(&self) -> Io<()> {
        self.signal(libc::SIGKILL)
    }
    fn reap(&mut self, flags: i32) -> Io<Option<bool>> {
        while self.success.is_none() {
            let mut status = 0;
            #[expect(unsafe_code, reason = "wait only for our child; status is writable")]
            match unsafe { libc::waitpid(self.pid, &mut status, flags) } {
                0 => break,
                -1 => match Error::last_os_error() {
                    e if e.kind() == Kind::Interrupted => continue,
                    e if e.raw_os_error() == Some(libc::ECHILD) => self.success = Some(false),
                    e => return Err(e),
                },
                _ => self.success = Some(status == 0),
            }
        }
        Ok(self.success)
    }
    pub fn try_exited(&mut self) -> Io<bool> {
        Ok(self.reap(libc::WNOHANG)?.is_some())
    }
    pub fn wait_success(&mut self) -> Io<bool> {
        Ok(self.reap(0)? == Some(true))
    }
}
impl Drop for VerifiedChild {
    fn drop(&mut self) {
        let _ = self.kill();
        let _ = self.wait_success();
    }
}
#[cfg(target_os = "macos")]
pub fn spawn_verified_with_fd3(
    spec: &VerifiedSpawn<'_>,
    child_fd: OwnedFd,
    policy: &PeerPolicy<'_>,
) -> Io<VerifiedChild> {
    let mut child = spawn_suspended(spec, child_fd.as_raw_fd())?;
    drop(child_fd);
    let file = spec.argv.first().ok_or(Kind::InvalidInput)?;
    let path = Path::new(OsStr::from_bytes(file.as_bytes()));
    let denied = Kind::PermissionDenied;
    let hash = macos_security::verify_pid(child.pid, policy).map_err(|_| denied)?;
    if verify_executable_on_disk(path, policy).map_err(|_| denied)? != hash || child.try_exited()? {
        return Err(denied.into());
    }
    child.signal(libc::SIGCONT)?;
    Ok(child)
}
#[cfg(target_os = "macos")]
fn spawn_suspended(spec: &VerifiedSpawn<'_>, fd: i32) -> Io<VerifiedChild> {
    use libc::{posix_spawn_file_actions_t as Actions, posix_spawnattr_t as Attr};
    #[expect(unsafe_code, reason = "Darwin spawn.h file actions")]
    unsafe extern "C" {
        fn posix_spawn_file_actions_addinherit_np(a: *mut Actions, fd: i32) -> i32;
        fn posix_spawn_file_actions_addchdir_np(a: *mut Actions, path: *const libc::c_char) -> i32;
    }
    let check = |rc| (rc == 0).then_some(()).ok_or(Error::from_raw_os_error(rc));
    let pointers = |values: &[CString]| {
        let mut v: Vec<_> = values.iter().map(|s| s.as_ptr().cast_mut()).collect();
        v.push(ptr::null_mut());
        v
    };
    let path = spec.argv.first().ok_or(Kind::InvalidInput)?.as_ptr();
    let (argv, env) = (pointers(spec.argv), pointers(spec.environment));
    let (mut a, mut attr, mut pid) = (Actions::default(), Attr::default(), 0);
    #[expect(unsafe_code, reason = "live C strings and Darwin spawn attributes")]
    unsafe {
        (fd >= 3).then_some(()).ok_or(Kind::InvalidInput)?;
        let mut current: libc::sigaction = std::mem::zeroed();
        os_result(libc::sigaction(libc::SIGCHLD, ptr::null(), &mut current))?;
        if current.sa_sigaction == libc::SIG_IGN || current.sa_flags & libc::SA_NOCLDWAIT != 0 {
            let why = "SIGCHLD ignored or SA_NOCLDWAIT set";
            return Err(Error::new(Kind::PermissionDenied, why));
        }
        check(libc::posix_spawnattr_init(&mut attr))?;
        let result = (|| {
            let flags = libc::POSIX_SPAWN_START_SUSPENDED
                | libc::POSIX_SPAWN_CLOEXEC_DEFAULT
                | libc::POSIX_SPAWN_SETSIGDEF
                | libc::POSIX_SPAWN_SETSIGMASK;
            let flags = i16::try_from(flags).map_err(Error::other)?;
            let pipe = 1 << (libc::SIGPIPE - 1);
            check(libc::posix_spawnattr_setflags(&mut attr, flags))?;
            check(libc::posix_spawnattr_setsigmask(&mut attr, &0))?;
            check(libc::posix_spawnattr_setsigdefault(&mut attr, &pipe))?;
            check(libc::posix_spawn_file_actions_init(&mut a))?;
            for n in 0..=if fd == 3 { 3 } else { 2 } {
                check(posix_spawn_file_actions_addinherit_np(&mut a, n))?;
            }
            if fd != 3 {
                check(libc::posix_spawn_file_actions_adddup2(&mut a, fd, 3))?;
            }
            let cwd = spec.cwd.as_ptr();
            check(posix_spawn_file_actions_addchdir_np(&mut a, cwd))?;
            let (args, envp) = (argv.as_ptr(), env.as_ptr());
            check(libc::posix_spawn(&mut pid, path, &a, &attr, args, envp))?;
            Ok(VerifiedChild { pid, success: None })
        })();
        if !a.is_null() {
            libc::posix_spawn_file_actions_destroy(&mut a);
        }
        libc::posix_spawnattr_destroy(&mut attr);
        result
    }
}
#[cfg(test)]
#[path = "lib_test.rs"]
mod tests;
