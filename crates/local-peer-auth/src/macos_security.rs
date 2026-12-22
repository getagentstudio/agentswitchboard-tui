use super::{Check, PeerPolicy, Rejected, VerifiedPeer};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::ptr::{null, null_mut};
type Ref = *const std::ffi::c_void;
type Output = *mut Ref;
type Hash = [u8; 20];
#[link(name = "Security", kind = "framework")]
#[expect(unsafe_code, reason = "SecCode.h ABI")]
unsafe extern "C" {
    static kSecGuestAttributeAudit: Ref;
    static kSecGuestAttributePid: Ref;
    static kSecCodeInfoEntitlements: Ref;
    fn SecCodeCopySelf(flags: u32, out: Output) -> i32;
    static kSecCodeInfoStatus: Ref;
    static kSecCodeInfoFlags: Ref;
    fn SecRequirementCreateWithString(text: Ref, flags: u32, out: Output) -> i32;
    static kSecCodeInfoUnique: Ref;
    static kSecCodeInfoEntitlementsDict: Ref;
    fn SecCodeCopyGuestWithAttributes(host: Ref, attrs: Ref, flags: u32, out: Output) -> i32;
    fn SecCodeCheckValidityWithErrors(code: Ref, flags: u32, req: Ref, error: Output) -> i32;
    fn SecStaticCodeCreateWithPath(url: Ref, flags: u32, out: Output) -> i32;
    fn SecStaticCodeCheckValidity(code: Ref, flags: u32, req: Ref) -> i32;
    fn SecCodeCopySigningInformation(code: Ref, flags: u32, out: Output) -> i32;
}
#[link(name = "CoreFoundation", kind = "framework")]
#[expect(unsafe_code, reason = "CoreFoundation ABI")]
unsafe extern "C" {
    fn CFRelease(value: Ref);
    fn CFDataCreate(a: Ref, p: *const u8, n: isize) -> Ref;
    fn CFURLCreateFromFileSystemRepresentation(a: Ref, p: *const u8, n: isize, dir: u8) -> Ref;
    fn CFStringCreateWithCString(a: Ref, p: *const std::ffi::c_char, enc: u32) -> Ref;
    fn CFDictionaryCreate(a: Ref, k: *const Ref, v: *const Ref, n: isize, kc: Ref, vc: Ref) -> Ref;
    fn CFDictionaryGetValue(d: Ref, k: Ref) -> Ref;
    fn CFDictionaryGetCount(d: Ref) -> isize;
    fn CFNumberGetValue(n: Ref, kind: isize, out: *mut i64) -> u8;
    fn CFNumberCreate(a: Ref, kind: isize, value: *const i32) -> Ref;
    fn CFDataGetLength(d: Ref) -> isize;
    fn CFDataGetBytePtr(d: Ref) -> *const Hash;
}
struct Owned(Ref);
impl Drop for Owned {
    fn drop(&mut self) {
        #[expect(unsafe_code, reason = "one retain per Create or Copy")]
        unsafe {
            CFRelease(self.0)
        }
    }
}
fn owned(value: Ref) -> Check<Owned> {
    (!value.is_null()).then(|| Owned(value)).ok_or(Rejected)
}
fn copied(call: impl FnOnce(Output) -> i32) -> Check<Owned> {
    let mut out = null();
    require(call(&mut out) == 0)?;
    owned(out)
}
fn require(valid: bool) -> Check<()> {
    valid.then_some(()).ok_or(Rejected)
}
fn string(text: &str) -> Check<Owned> {
    #[expect(unsafe_code, reason = "copies UTF-8 slice")]
    unsafe {
        let key = std::ffi::CString::new(text).map_err(|_| Rejected)?;
        owned(CFStringCreateWithCString(null(), key.as_ptr(), 0x08000100))
    }
}
fn requirement(rule: &PeerPolicy<'_>) -> Check<Owned> {
    let (id, team) = (rule.identifier, rule.team_id);
    let valid_id = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-');
    let valid_team = |b: u8| b.is_ascii_uppercase() || b.is_ascii_digit();
    require(!id.is_empty() && id.bytes().all(valid_id))?;
    require(team.len() == 10 && team.bytes().all(valid_team))?;
    let text = string(&format!(
        r#"anchor apple generic and identifier "{id}" and certificate leaf[subject.OU] = "{team}" and certificate 1[field.1.2.840.113635.100.6.2.6] and certificate leaf[field.1.2.840.113635.100.6.1.13]"#
    ))?;
    #[expect(unsafe_code, reason = "text held through Security.framework Create")]
    copied(|out| unsafe { SecRequirementCreateWithString(text.0, 0, out) })
}
pub fn verify_file(path: &[u8], rule: &PeerPolicy<'_>) -> Check<Hash> {
    #[expect(unsafe_code, reason = "URL and code held through check")]
    unsafe {
        let (bytes, n) = (path.as_ptr(), path.len().cast_signed());
        let url = owned(CFURLCreateFromFileSystemRepresentation(null(), bytes, n, 0))?;
        let code = copied(|out| SecStaticCodeCreateWithPath(url.0, 0, out))?;
        const ALL_ARCHITECTURES: u32 = 1;
        require(SecStaticCodeCheckValidity(code.0, ALL_ARCHITECTURES, requirement(rule)?.0) == 0)?;
        signing_identity(&code, false, rule)
    }
}
fn check_token_uids([_, e, _, r, ..]: [u32; 8], uid: u32) -> Check<(u32, u32)> {
    (e == uid && r == uid).then_some((e, r)).ok_or(Rejected)
}
pub fn verify_connected_peer(fd: BorrowedFd<'_>, rule: &PeerPolicy<'_>) -> Check<VerifiedPeer> {
    let mut token = [0u32; 8];
    let mut len = size_of_val(&token).try_into().map_err(|_| Rejected)?;
    #[expect(unsafe_code, reason = "fixed token and live CF inputs")]
    unsafe {
        use libc::{LOCAL_PEERTOKEN, SOL_LOCAL, getsockopt};
        let buf = token.as_mut_ptr().cast();
        let rc = getsockopt(fd.as_raw_fd(), SOL_LOCAL, LOCAL_PEERTOKEN, buf, &mut len);
        require(rc == 0 && usize::try_from(len) == Ok(size_of_val(&token)))?;
        let (euid, ruid) = check_token_uids(token, libc::geteuid())?;
        let data = owned(CFDataCreate(null(), token.as_ptr().cast(), 32))?;
        let cdhash = verify_guest(&kSecGuestAttributeAudit, &data, rule)?;
        Ok(VerifiedPeer { euid, ruid, cdhash })
    }
}
pub fn verify_pid(pid: i32, rule: &PeerPolicy<'_>) -> Check<Hash> {
    #[expect(unsafe_code, reason = "CFNumber copies a kCFNumberSInt32Type")]
    unsafe {
        let number = owned(CFNumberCreate(null(), 3, &raw const pid))?;
        verify_guest(&kSecGuestAttributePid, &number, rule)
    }
}
fn verify_guest(key: &Ref, value: &Owned, rule: &PeerPolicy<'_>) -> Check<Hash> {
    #[expect(unsafe_code, reason = "borrowed guest attributes outlive the query")]
    unsafe {
        let attrs = owned(CFDictionaryCreate(null(), key, &value.0, 1, null(), null()))?;
        let guest = copied(|out| SecCodeCopyGuestWithAttributes(null(), attrs.0, 0, out))?;
        require(SecCodeCheckValidityWithErrors(guest.0, 0, requirement(rule)?.0, null_mut()) == 0)?;
        signing_identity(&guest, true, rule)
    }
}
const CS_RUNTIME: i64 = 0x10000;
const REQUIRED_HARDENED: i64 = CS_RUNTIME;
const CS_GET_TASK_ALLOW: i64 = 4;
const FORBIDDEN_SIG: i64 = 2 | 0x20000; // ad hoc or linker signed
const FORBIDDEN_STATUS: i64 = FORBIDDEN_SIG | CS_GET_TASK_ALLOW | 0x20 | 0x10000000;
fn flags_allowed(signature: i64, status: Option<i64>, hardened: bool) -> bool {
    let runtime = |word: i64| !hardened || word & REQUIRED_HARDENED == REQUIRED_HARDENED;
    signature & FORBIDDEN_SIG == 0
        && runtime(signature)
        && status.is_none_or(|s| s & (1 | FORBIDDEN_STATUS) == 1 && runtime(s))
}
pub fn current_process_cdhash() -> Check<Hash> {
    #[expect(unsafe_code, reason = "SecCode and info retained through hash copy")]
    unsafe {
        let code = copied(|out| SecCodeCopySelf(0, out))?;
        let info = copied(|out| SecCodeCopySigningInformation(code.0, 2 | 8, out))?;
        code_hash(&info)
    }
}
fn code_hash(info: &Owned) -> Check<Hash> {
    #[expect(unsafe_code, reason = "copy 20 bytes from retained signing info")]
    unsafe {
        let digest = CFDictionaryGetValue(info.0, kSecCodeInfoUnique);
        require(!digest.is_null() && CFDataGetLength(digest) == 20)?;
        CFDataGetBytePtr(digest).as_ref().copied().ok_or(Rejected)
    }
}
fn signing_identity(code: &Owned, live: bool, rule: &PeerPolicy<'_>) -> Check<Hash> {
    let options = if live { 2 | 8 } else { 2 };
    #[expect(unsafe_code, reason = "SecCode.h types owned by info")]
    unsafe {
        let info = copied(|out| SecCodeCopySigningInformation(code.0, options, out))?;
        let get = |key| CFDictionaryGetValue(info.0, key);
        let number = |key| -> Check<i64> {
            let value = get(key);
            let mut bits = 0;
            require(!value.is_null() && CFNumberGetValue(value, 4, &mut bits) != 0)?;
            Ok(bits)
        };
        let sig = number(kSecCodeInfoFlags)?;
        let status = live.then(|| number(kSecCodeInfoStatus)).transpose()?;
        require(flags_allowed(sig, status, rule.require_hardened_runtime))?;
        let ent = get(kSecCodeInfoEntitlementsDict);
        if ent.is_null() {
            let raw = get(kSecCodeInfoEntitlements);
            require(raw.is_null() || CFDataGetLength(raw) == 0)?;
        } else {
            let mut remaining = CFDictionaryGetCount(ent);
            require(remaining >= 0)?;
            require(!rule.require_empty_entitlements || remaining == 0)?;
            let keys = rule.allowed_entitlements;
            for (i, key) in keys.iter().enumerate() {
                if !keys.iter().take(i).any(|k| k == key) {
                    remaining -= isize::from(!CFDictionaryGetValue(ent, string(key)?.0).is_null());
                }
            }
            require(remaining == 0)?;
        }
        let hash = code_hash(&info)?;
        let pins = rule.allowed_cdhashes;
        require(pins.is_none_or(|set| set.contains(&hash)))?;
        Ok(hash)
    }
}
#[cfg(test)]
#[path = "macos_security_test.rs"]
mod tests;
