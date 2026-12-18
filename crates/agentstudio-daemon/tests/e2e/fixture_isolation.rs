use agentstudio_daemon::daemon_cli_config::DaemonCliConfig;
use std::path::Path;

pub fn isolated_path(path: &Path) {
    assert!(path.is_absolute());
    assert!(
        !path
            .components()
            .any(|part| part.as_os_str() == ".codex-router")
    );
    if let Ok(real) = path.canonicalize() {
        assert!(
            !real
                .components()
                .any(|part| part.as_os_str() == ".codex-router")
        );
    }
}

pub fn isolated_config(config: &DaemonCliConfig) {
    assert!(config.router_broker.is_none());
    let router = config.router.unwrap();
    assert!(router.ip().is_loopback());
    assert_ne!(router.port(), 19742);
    for path in [
        &config.cert_pem_path,
        &config.key_pem_path,
        &config.peer_public_key_out,
    ]
    .into_iter()
    .flatten()
    {
        isolated_path(path);
    }
    if let Some(path) = &config.session_log_path {
        isolated_path(path)
    }
    if let Some(path) = config
        .central_person_authority_link
        .as_ref()
        .and_then(|link| link.bearer_file.as_ref())
    {
        isolated_path(path)
    }
}
