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
