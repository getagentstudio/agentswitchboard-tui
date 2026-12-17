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
    assert_eq!(super::token_uids(token.val), ids);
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
