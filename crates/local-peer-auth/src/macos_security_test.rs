#[test]
fn developer_id_requirement_rejects_interpolated_syntax() {
    let mut rule = super::PeerPolicy {
        identifier: "dev.shravansunder.agstui.debug",
        team_id: "974QD84WVC",
        allowed_cdhashes: None,
        require_hardened_runtime: true,
        require_empty_entitlements: true,
        allowed_entitlements: &[],
    };
    assert!(super::requirement(&rule).is_ok());
    for team in ["", "974qd84wvc", "974QD84WV ", "974QD84WVCX"] {
        rule.team_id = team;
        assert!(super::requirement(&rule).is_err());
    }
    rule.team_id = "974QD84WVC";
    for id in ["", "x\" or true or \"x", "a\0b", "a b"] {
        rule.identifier = id;
        assert!(super::requirement(&rule).is_err());
    }
}
#[repr(C)]
#[derive(Clone, Copy)]
struct AuditToken {
    val: [u32; 8],
}

#[link(name = "bsm")]
#[expect(unsafe_code, reason = "Darwin bsm/libbsm.h audit token accessors")]
unsafe extern "C" {
    fn audit_token_to_euid(token: AuditToken) -> u32;
    fn audit_token_to_ruid(token: AuditToken) -> u32;
}

#[test]
fn token_layout_matches_lib_bsm_with_distinct_ids() {
    let token = AuditToken {
        val: [10, 11, 12, 13, 14, 15, 16, 17],
    };
    #[expect(unsafe_code, reason = "repr(C) eight-word token passed by value")]
    let ids = unsafe { (audit_token_to_euid(token), audit_token_to_ruid(token)) };
    assert_eq!(ids, (11, 13));
    assert!(matches!(
        super::check_token_uids(token.val, ids.0),
        Err(super::Rejected)
    ));
    assert!(matches!(
        super::check_token_uids(token.val, ids.1),
        Err(super::Rejected)
    ));
}
#[test]
fn both_uids_must_match_the_effective_user() {
    for (euid, ruid) in [(502, 501), (501, 502), (502, 502)] {
        assert!(matches!(
            super::check_token_uids([0, euid, 0, ruid, 0, 0, 0, 0], 501),
            Err(super::Rejected)
        ));
    }
    assert_eq!(
        super::check_token_uids([0, 501, 0, 501, 0, 0, 0, 0], 501).unwrap(),
        (501, 501)
    );
}

#[test]
fn signature_flags_and_live_status_must_both_pass() {
    use super::flags_allowed;
    // A valid, hardened live status says nothing about the signer.
    assert!(!flags_allowed(0x10002, Some(0x10001), true));
    assert!(!flags_allowed(0x10002, None, true));
    assert!(flags_allowed(0x10000, None, true));
    assert!(flags_allowed(0x10000, Some(0x10001), true));
    assert!(!flags_allowed(0, Some(0x10001), true));
    assert!(!flags_allowed(0x10000, Some(1), true));
    assert!(!flags_allowed(0, None, true));
    assert!(flags_allowed(0, Some(1), false));
    assert!(flags_allowed(0, None, false));
    assert!(!flags_allowed(2, Some(1), false));
    assert!(flags_allowed(0x10300, Some(0x10301), true));
    assert!(!flags_allowed(0x30000, None, true));
    for status in [0x10005, 0x10003, 0x30001, 0x10000, 0x10021, 0x10010001] {
        for hardened in [true, false] {
            assert!(!flags_allowed(0x10000, Some(status), hardened));
        }
    }
}

#[test]
fn signed_runner_and_live_guest_have_runtime_hard_and_kill() {
    use super::*;
    let output = std::process::Command::new("codesign")
        .arg("-dvvv")
        .arg(std::env::current_exe().unwrap())
        .output()
        .unwrap();
    assert!(output.status.success());
    let details = String::from_utf8(output.stderr).unwrap();
    let directory = details
        .lines()
        .find(|line| line.starts_with("CodeDirectory "))
        .unwrap();
    assert!(directory.contains("(hard,kill,runtime)"));
    #[expect(
        unsafe_code,
        reason = "read the retained signing dictionary for this test process"
    )]
    unsafe {
        let code = copied(|out| SecCodeCopySelf(0, out)).unwrap();
        let info = copied(|out| SecCodeCopySigningInformation(code.0, 2 | 8, out)).unwrap();
        let word = |key| {
            let value = CFDictionaryGetValue(info.0, key);
            let mut bits = 0;
            assert!(!value.is_null());
            assert_ne!(CFNumberGetValue(value, 4, &mut bits), 0);
            bits
        };
        let (signature, status) = (word(kSecCodeInfoFlags), word(kSecCodeInfoStatus));
        eprintln!("{directory} signature={signature:#x} status={status:#x}");
        assert_eq!(signature & 0x10300, 0x10300);
        assert_eq!(status & 0x10300, 0x10300);
        assert_eq!(current_process_cdhash().unwrap(), code_hash(&info).unwrap());
    }
}

// Exercise the Apple anchor independently of the OID predicates. The test signer
// uses an ephemeral key directly, without importing it into a login keychain.
mod untrusted_signer {
    use super::super::*;
    use std::{
        os::unix::{ffi::OsStrExt, net::UnixStream},
        path::Path,
        process::Command,
    };

    // Apple libclosure Block_layout with one borrowed SecKeyRef capture.
    #[repr(C)]
    struct SigningBlock {
        isa: Ref,
        flags: i32,
        reserved: i32,
        invoke: extern "C" fn(*const SigningBlock, Ref, u32, Ref) -> Ref,
        descriptor: *const [usize; 2],
        key: Ref,
    }
    #[expect(
        unsafe_code,
        reason = "test-only Security.framework signer and CoreFoundation ABI"
    )]
    unsafe extern "C" {
        static _NSConcreteStackBlock: u8;
        static kSecAttrKeyType: Ref;
        static kSecAttrKeyTypeRSA: Ref;
        static kSecAttrKeyClass: Ref;
        static kSecAttrKeyClassPrivate: Ref;
        static kSecCodeSignerIdentifier: Ref;
        static kSecCodeSignerFlags: Ref;
        fn SecCertificateCreateWithData(allocator: Ref, data: Ref) -> Ref;
        fn SecKeyCreateWithData(data: Ref, attributes: Ref, error: Output) -> Ref;
        fn SecKeyCreateSignature(key: Ref, algorithm: Ref, digest: Ref, error: Output) -> Ref;
        fn CFArrayCreate(allocator: Ref, values: *const Ref, n: isize, callbacks: Ref) -> Ref;
        fn SecCodeSignerRemoteCreate(
            parameters: Ref,
            chain: Ref,
            flags: u32,
            signer: Output,
            error: Output,
        ) -> i32;
        fn SecCodeSignerRemoteAddSignature(
            signer: Ref,
            code: Ref,
            flags: u32,
            block: *const SigningBlock,
            error: Output,
        ) -> i32;
    }
    extern "C" fn sign_digest(
        block: *const SigningBlock,
        digest: Ref,
        _kind: u32,
        algorithm: Ref,
    ) -> Ref {
        #[expect(
            unsafe_code,
            reason = "synchronous signer supplies digest and algorithm; CMS owns returned CFData"
        )]
        unsafe {
            SecKeyCreateSignature((*block).key, algorithm, digest, null_mut())
        }
    }
    fn data(path: &Path) -> Owned {
        let bytes = std::fs::read(path).unwrap();
        #[expect(unsafe_code, reason = "CFData copies the byte slice")]
        unsafe {
            owned(CFDataCreate(
                null(),
                bytes.as_ptr(),
                bytes.len().try_into().unwrap(),
            ))
            .unwrap()
        }
    }
    fn make_chain(dir: &Path) {
        let openssl = |args: &[&str]| {
            let result = Command::new("/usr/bin/openssl")
                .current_dir(dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "fixture generation failed: {:?}",
                args[0]
            );
        };
        std::fs::write(
            dir.join("fixture.cnf"),
            r#"[req]
distinguished_name=dn
[dn]
[issuer]
basicConstraints=critical,CA:true
keyUsage=critical,keyCertSign
1.2.840.113635.100.6.2.6=DER:05:00
[leaf]
basicConstraints=critical,CA:false
keyUsage=critical,digitalSignature
extendedKeyUsage=codeSigning
1.2.840.113635.100.6.1.13=DER:05:00
"#,
        )
        .unwrap();
        openssl(&[
            "req",
            "-config",
            "fixture.cnf",
            "-new",
            "-x509",
            "-nodes",
            "-newkey",
            "rsa:2048",
            "-subj",
            "/CN=Untrusted test issuer",
            "-days",
            "1",
            "-extensions",
            "issuer",
            "-keyout",
            "issuer.key",
            "-out",
            "issuer.pem",
        ]);
        openssl(&[
            "req",
            "-config",
            "fixture.cnf",
            "-new",
            "-nodes",
            "-newkey",
            "rsa:2048",
            "-subj",
            "/CN=Test only/OU=974QD84WVC",
            "-keyout",
            "leaf.key",
            "-out",
            "leaf.csr",
        ]);
        openssl(&[
            "x509",
            "-req",
            "-in",
            "leaf.csr",
            "-CA",
            "issuer.pem",
            "-CAkey",
            "issuer.key",
            "-set_serial",
            "2",
            "-days",
            "1",
            "-extfile",
            "fixture.cnf",
            "-extensions",
            "leaf",
            "-outform",
            "DER",
            "-out",
            "leaf.der",
        ]);
        openssl(&[
            "x509",
            "-in",
            "issuer.pem",
            "-outform",
            "DER",
            "-out",
            "issuer.der",
        ]);
        openssl(&[
            "rsa", "-in", "leaf.key", "-outform", "DER", "-out", "key.der",
        ]);
    }
    fn sign_fixture(dir: &Path, path: &Path, id: &str) {
        make_chain(dir);
        let identifier = string(id).unwrap();
        let bytes = path.as_os_str().as_bytes();
        #[expect(
            unsafe_code,
            reason = "all borrowed attributes, key and block outlive synchronous signing"
        )]
        unsafe {
            let leaf = owned(SecCertificateCreateWithData(
                null(),
                data(&dir.join("leaf.der")).0,
            ))
            .unwrap();
            let issuer = owned(SecCertificateCreateWithData(
                null(),
                data(&dir.join("issuer.der")).0,
            ))
            .unwrap();
            let chain = owned(CFArrayCreate(
                null(),
                [leaf.0, issuer.0].as_ptr(),
                2,
                null(),
            ))
            .unwrap();
            let attrs = owned(CFDictionaryCreate(
                null(),
                [kSecAttrKeyType, kSecAttrKeyClass].as_ptr(),
                [kSecAttrKeyTypeRSA, kSecAttrKeyClassPrivate].as_ptr(),
                2,
                null(),
                null(),
            ))
            .unwrap();
            let key = owned(SecKeyCreateWithData(
                data(&dir.join("key.der")).0,
                attrs.0,
                null_mut(),
            ))
            .unwrap();
            let flags = owned(CFNumberCreate(null(), 3, &0x10300)).unwrap();
            let parameters = owned(CFDictionaryCreate(
                null(),
                [kSecCodeSignerIdentifier, kSecCodeSignerFlags].as_ptr(),
                [identifier.0, flags.0].as_ptr(),
                2,
                null(),
                null(),
            ))
            .unwrap();
            let url = owned(CFURLCreateFromFileSystemRepresentation(
                null(),
                bytes.as_ptr(),
                bytes.len().try_into().unwrap(),
                0,
            ))
            .unwrap();
            let code = copied(|out| SecStaticCodeCreateWithPath(url.0, 0, out)).unwrap();
            let signer =
                copied(|out| SecCodeSignerRemoteCreate(parameters.0, chain.0, 0, out, null_mut()))
                    .unwrap();
            let block = SigningBlock {
                isa: (&raw const _NSConcreteStackBlock).cast(),
                flags: 0,
                reserved: 0,
                invoke: sign_digest,
                descriptor: &[0, size_of::<SigningBlock>()],
                key: key.0,
            };
            assert_eq!(
                SecCodeSignerRemoteAddSignature(signer.0, code.0, 0, &block, null_mut()),
                0
            );
        }
    }
    #[test]
    fn matching_oids_and_team_without_apple_anchor_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture");
        std::fs::copy("/usr/bin/true", &path).unwrap();
        let rule = PeerPolicy {
            identifier: "dev.shravansunder.test.untrusted",
            team_id: "974QD84WVC",
            allowed_cdhashes: None,
            require_empty_entitlements: true,
            require_hardened_runtime: true,
            allowed_entitlements: &[],
        };
        sign_fixture(dir.path(), &path, rule.identifier);
        let predicates = format!(
            r#"=identifier "{}" and certificate leaf[subject.OU] = "{}" and certificate 1[field.1.2.840.113635.100.6.2.6] and certificate leaf[field.1.2.840.113635.100.6.1.13]"#,
            rule.identifier, rule.team_id
        );
        assert!(
            Command::new("codesign")
                .args(["--verify", "-R", &predicates])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let bytes = path.as_os_str().as_bytes();
        assert!(matches!(verify_file(bytes, &rule), Err(Rejected)));
        let argv = [std::ffi::CString::new(bytes).unwrap()];
        let spec = crate::VerifiedSpawn {
            argv: &argv,
            environment: &[],
            cwd: c"/",
        };
        let (_peer, fd) = UnixStream::pair().unwrap();
        let child = crate::spawn_suspended(&spec, fd.as_raw_fd()).unwrap();
        assert!(matches!(verify_pid(child.pid, &rule), Err(Rejected)));
        drop(child);
        let result = crate::spawn_verified_with_fd3(&spec, fd.into(), &rule);
        assert_eq!(
            result.err().unwrap().kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }
}
