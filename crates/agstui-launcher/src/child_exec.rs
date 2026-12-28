use crate::byte_relay;
#[cfg(target_os = "macos")]
use local_peer_auth::spawn_verified_with_fd3;
use local_peer_auth::{PeerPolicy, VerifiedChild, VerifiedSpawn, current_user_home};
#[cfg(not(target_os = "macos"))]
fn spawn_verified_with_fd3(
    _spec: &VerifiedSpawn<'_>,
    _fd: OwnedFd,
    _policy: &PeerPolicy<'_>,
) -> io::Result<VerifiedChild> {
    Err(io::ErrorKind::Unsupported.into())
}
use std::ffi::{CString, OsString};
use std::os::fd::OwnedFd;
use std::os::unix::{ffi::OsStringExt, net::UnixStream};
use std::{env, io, time::Duration};
pub(crate) const FORWARDED_ENV: &str = "TERM COLORTERM LANG LC_ALL LC_CTYPE COLUMNS LINES NO_COLOR FORCE_COLOR \
        VISUAL EDITOR TERM_PROGRAM TERM_PROGRAM_VERSION TERMINFO TERMINFO_DIRS OSC7577_TOKEN";
pub fn spawn_ui_and_relay(mut args: Vec<OsString>, clock: impl Fn() -> Duration) -> io::Result<()> {
    let launcher = env::current_exe()?.canonicalize()?;
    let ui = launcher.with_file_name("agstui-ui");
    // The suspended child must still match its on-disk CDHash; no build-time pin.
    let policy = PeerPolicy {
        identifier: if cfg!(debug_assertions) {
            "dev.shravansunder.agstui-ui.debug"
        } else {
            "dev.shravansunder.agstui-ui"
        },
        team_id: "974QD84WVC",
        require_empty_entitlements: true,
        require_hardened_runtime: true,
        allowed_entitlements: &[],
        allowed_cdhashes: None,
    };
    let encode = |s: OsString| CString::new(s.into_vec()).map_err(io::Error::other);
    args.insert(0, ui.into_os_string());
    let argv: Vec<_> = args.into_iter().map(encode).collect::<io::Result<_>>()?;
    let mut home = OsString::from("HOME=");
    home.push(current_user_home().map_err(io::Error::other)?);
    let mut environment = vec![encode(home)?];
    // Terminal settings, plus Rex's OSC 7577 resume token, which agstui-ui takes and unsets.
    for key in FORWARDED_ENV.split_ascii_whitespace() {
        if let Some(value) = env::var_os(key) {
            let mut entry = OsString::from(format!("{key}="));
            entry.push(value);
            environment.push(encode(entry)?);
        }
    }
    // The UI reports its launch directory for OSC 7577; "/" only when it has none.
    let cwd = env::current_dir().map(|dir| encode(dir.into_os_string()));
    let cwd = cwd.ok().and_then(Result::ok).unwrap_or_else(|| c"/".into());
    let (parent, child) = UnixStream::pair()?;
    let spec = VerifiedSpawn {
        argv: &argv,
        environment: &environment,
        cwd: &cwd,
    };
    let process = spawn_verified_with_fd3(&spec, child.into(), &policy)?;
    supervise(process, parent, byte_relay::connect_gateway, clock)
}
pub trait UiProcess {
    fn try_exited(&mut self) -> io::Result<bool>;
    fn kill(&mut self) -> io::Result<()>;
    fn wait_success(&mut self) -> io::Result<bool>;
}
impl UiProcess for VerifiedChild {
    fn try_exited(&mut self) -> io::Result<bool> {
        VerifiedChild::try_exited(self)
    }
    fn kill(&mut self) -> io::Result<()> {
        VerifiedChild::kill(self)
    }
    fn wait_success(&mut self) -> io::Result<bool> {
        VerifiedChild::wait_success(self)
    }
}
pub fn supervise(
    mut child: impl UiProcess,
    parent: UnixStream,
    connect: impl FnMut() -> io::Result<OwnedFd>,
    clock: impl Fn() -> Duration,
) -> io::Result<()> {
    let result = byte_relay::run_byte_relay(parent, connect, clock, || child.try_exited());
    if result.is_err() {
        let _ = child.kill();
    }
    let success = child.wait_success()?;
    result?;
    let error = || io::Error::other("UI failed");
    success.then_some(()).ok_or_else(error)
}
