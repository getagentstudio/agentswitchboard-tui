use super::{StartupError, check_environment_names};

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
            assert_eq!(
                check_environment_names([name.as_str()].into_iter().map(Into::into)),
                Err(StartupError::Environment),
                "{name}"
            );
        }
    }
}

#[test]
fn shell_rejects_mixed_case_overrides_before_mount() {
    for name in [
        "Http_Proxy",
        "Opencode_Drive",
        "XdG_Data_Home",
        "SslKeyLogFile",
        "aLL_pROXY",
        "Https_proxy",
    ] {
        assert_eq!(
            check_environment_names(["TERM", name].into_iter().map(Into::into)),
            Err(StartupError::Environment),
            "{name}"
        );
    }
    assert_eq!(
        check_environment_names(
            ["NO_PROXY", "no_proxy", "No_Proxy"]
                .into_iter()
                .map(Into::into)
        ),
        Ok(())
    );
}
