//! Use a child test process so environment overrides never race other tests.
use super::*;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, Issuer, KeyPair,
};
use rustls::{
    ClientConfig, RootCertStore, ServerConfig,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::{TlsAcceptor, TlsConnector};

#[test]
fn platform_ignores_untrusted_environment_ca() {
    if let Ok(root) = std::env::var("AGSTUI_TLS_PROBE_DIR") {
        let root = std::path::PathBuf::from(root);
        assert_eq!(
            std::env::var_os("SSL_CERT_FILE").unwrap(),
            root.join("ca.pem").as_os_str()
        );
        assert_eq!(std::env::var_os("SSL_CERT_DIR").unwrap(), root.as_os_str());
        tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .unwrap()
            .block_on(check_handshakes(&root));
        println!("verified rejection and explicit trust");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["platform_ignores_untrusted_environment_ca", "--nocapture"])
        .env("AGSTUI_TLS_PROBE_DIR", dir.path())
        .env("SSL_CERT_FILE", dir.path().join("ca.pem"))
        .env("SSL_CERT_DIR", dir.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("verified rejection and explicit trust")
    );
}
async fn check_handshakes(root: &std::path::Path) {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::default();
    params.distinguished_name = DistinguishedName::new();
    params
        .distinguished_name
        .push(DnType::CommonName, "Isolated broker test CA");
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = params.self_signed(&key).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(root.join("ca.pem"))
        .and_then(|mut file| std::io::Write::write_all(&mut file, ca.pem().as_bytes()))
        .unwrap();
    let issuer = Issuer::new(params, key);
    let leaf_key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["localhost".into()])
        .unwrap()
        .signed_by(&leaf_key, &issuer)
        .unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let server = ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(leaf.der().to_vec())],
            PrivatePkcs8KeyDer::from(leaf_key.serialize_der()).into(),
        )
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(server));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let Connector::Rustls(platform) = central_tls_connector().unwrap() else {
        panic!("missing TLS")
    };
    let mut roots = RootCertStore::empty();
    roots.add(ca.der().clone()).unwrap();
    let trusting = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    for (config, expected) in [(platform, false), (Arc::new(trusting), true)] {
        let socket = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (peer, _) = listener.accept().await.unwrap();
        let connector = TlsConnector::from(config);
        let (client, server) = tokio::join!(
            connector.connect("localhost".try_into().unwrap(), socket),
            acceptor.accept(peer)
        );
        if expected {
            let mut client = client.unwrap();
            let mut server = server.unwrap();
            server.write_u8(42).await.unwrap();
            assert_eq!(client.read_u8().await.unwrap(), 42);
        } else {
            let err = client.unwrap_err();
            assert!(
                matches!(
                    err.get_ref()
                        .and_then(|e| e.downcast_ref::<rustls::Error>()),
                    Some(rustls::Error::InvalidCertificate(_))
                ),
                "{err:?}"
            );
            assert!(server.is_err());
        }
    }
}
