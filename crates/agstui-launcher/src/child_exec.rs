use crate::byte_relay;
use local_peer_auth::{PeerPolicy, current_user_home, spawn_with_fd3, verify_executable_on_disk};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command};
use std::{env, ffi::OsString, io, time::Duration};

pub fn spawn_ui_and_relay(args: Vec<OsString>, clock: impl Fn() -> Duration) -> io::Result<()> {
    let ui = env::current_exe()?
        .canonicalize()?
        .with_file_name("agstui-ui");
    let policy = PeerPolicy {
        identifier: if cfg!(debug_assertions) {
            "dev.shravansunder.agstui-ui.debug"
        } else {
            "dev.shravansunder.agstui-ui"
        },
        team_id: "974QD84WVC",
        require_empty_entitlements: false,
        require_hardened_runtime: true,
        allowed_entitlements: &["com.apple.security.cs.allow-jit"],
        allowed_cdhashes: None,
    };
    let hash = verify_executable_on_disk(&ui, &policy).map_err(io::Error::other)?;
    crate::require_release_hash(hash, option_env!("AGSTUI_UI_CDHASH"))?;
    let mut cmd = Command::new(ui);
    cmd.args(args).current_dir("/").env_clear();
    cmd.env("HOME", current_user_home().map_err(io::Error::other)?);
    let terminal = "TERM COLORTERM LANG LC_ALL LC_CTYPE COLUMNS LINES NO_COLOR FORCE_COLOR \
        TERM_PROGRAM TERM_PROGRAM_VERSION";
    for key in terminal.split_ascii_whitespace() {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    let (parent, child) = UnixStream::pair()?;
    let process = spawn_with_fd3(&mut cmd, child.into())?;
    drop(cmd);
    supervise(process, parent, byte_relay::connect_gateway, clock)
}

pub fn supervise(
    mut child: Child,
    parent: UnixStream,
    connect: impl FnMut() -> io::Result<std::os::fd::OwnedFd>,
    clock: impl Fn() -> Duration,
) -> io::Result<()> {
    let result =
        byte_relay::run_byte_relay(parent, connect, clock, || Ok(child.try_wait()?.is_some()));
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    result?;
    status
        .success()
        .then_some(())
        .ok_or_else(|| io::Error::other("UI failed"))
}
