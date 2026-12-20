use super::check_forbidden_env;
#[test]
fn filters_proxy_tls_and_configuration_overrides() {
    for key in [
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "SSLKEYLOGFILE",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "OPENCODE_PLUGIN",
        "XDG_DATA_HOME",
    ] {
        for name in [key.to_owned(), key.to_lowercase()] {
            assert!(
                check_forbidden_env(|k| k
                    .strip_suffix('*')
                    .map_or(k == name, |prefix| name.starts_with(prefix)))
                .is_err(),
                "{name}"
            );
        }
    }
    assert!(check_forbidden_env(|k| matches!(k, "NO_PROXY" | "no_proxy")).is_ok());
}
