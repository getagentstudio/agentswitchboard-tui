use agentstudio_daemon::daemon_cli_config::DaemonCliConfig;
use std::path::Path;

pub fn isolated_path(path: &Path) {
    let is_router_profile = |part: std::path::Component<'_>| {
        let name = part.as_os_str();
        name.eq_ignore_ascii_case(".codex-router")
            || name.eq_ignore_ascii_case(".codex-router-debug")
    };
    assert!(path.is_absolute());
    assert!(!path.components().any(is_router_profile));
    if let Ok(real) = path.canonicalize() {
        assert!(!real.components().any(is_router_profile));
    }
}

pub fn isolated_config(config: &DaemonCliConfig) {
    if config.router_broker.is_some() {
        assert!(config.router.is_none());
        #[cfg(debug_assertions)]
        {
            let root = config
                .router_broker
                .as_ref()
                .and_then(|broker| broker.router_root.as_ref())
                .expect("test router_broker must set isolated router_root");
            isolated_path(root);
        }
        #[cfg(not(debug_assertions))]
        panic!("release builds cannot isolate router_root");
    } else {
        let router = config.router.unwrap();
        assert!(router.ip().is_loopback());
        assert_ne!(router.port(), 19742);
    }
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
