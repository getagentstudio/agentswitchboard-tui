#[test]
fn proxy_and_tls_names_are_refused_regardless_of_ascii_case() {
    use std::ffi::OsString;
    for name in [
        "ssl_cert_file",
        "ssl_cert_dir",
        "sslkeylogfile",
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "Ssl_CeRt_Dir",
        "hTTps_Proxy",
    ] {
        assert_eq!(
            super::refuse_forbidden_env([OsString::from("PATH"), OsString::from(name)]),
            Err(format!("forbidden environment variable {name}"))
        );
    }
    assert_eq!(
        super::refuse_forbidden_env(
            ["NO_PROXY", "no_proxy", "HTTPS_PROXY_EXTRA"].map(OsString::from)
        ),
        Ok(())
    );
}
