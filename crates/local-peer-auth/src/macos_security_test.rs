#[test]
fn developer_id_requirement_rejects_interpolated_syntax() {
    let mut rule = super::PeerPolicy {
        identifier: "dev.shravansunder.test.agstui",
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
    for status in [0x10000, 0x10021, 0x10010001] {
        for hardened in [true, false] {
            assert!(!flags_allowed(0x10000, Some(status), hardened));
        }
    }
}
