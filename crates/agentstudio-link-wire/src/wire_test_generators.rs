//! Generators the wire crate's property campaigns share: lengths over a
//! limit's whole domain with the limit itself always reachable, and byte
//! payloads that vary by position, cheap to draw even at 512 KiB.

use hegel::TestCase;
use hegel::generators as gs;

use crate::wire_messages::{RouterFrame, WorkspaceTicketBytes};

/// Payloads up to this many bytes are drawn byte by byte; longer ones are
/// expanded from a drawn seed, so drawing stays fast up to 512 KiB.
const DRAWN_PAYLOAD_BYTES: usize = 4096;

/// A length over the whole contract domain `0..=max`: small, exactly at the
/// limit, or anywhere up to it, so the limit itself is always reachable.
pub(crate) fn drawn_length(tc: &TestCase, max: usize) -> usize {
    match tc.draw(gs::integers::<u8>().max_value(2)) {
        0 => tc.draw(gs::integers::<usize>().max_value(64.min(max))),
        1 => max,
        _ => tc.draw(gs::integers::<usize>().max_value(max)),
    }
}

/// `len` bytes that differ by position, expanded from `seed` (splitmix64),
/// so a reordering or a repeated chunk anywhere in the payload is visible.
pub(crate) fn seeded_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed;
    let mut bytes = Vec::with_capacity(len);
    while bytes.len() < len {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = state;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^= mixed >> 31;
        let wanted = (len - bytes.len()).min(8);
        bytes.extend(mixed.to_le_bytes().into_iter().take(wanted));
    }
    bytes
}

/// `len` varied bytes: drawn one by one when short, from a drawn seed when long.
pub(crate) fn varied_bytes(tc: &TestCase, len: usize) -> Vec<u8> {
    if len <= DRAWN_PAYLOAD_BYTES {
        tc.draw(gs::binary().min_size(len).max_size(len))
    } else {
        seeded_bytes(tc.draw(gs::integers::<u64>()), len)
    }
}

/// A Router frame of `len` varied bytes; `len` must be within the frame limit.
pub(crate) fn varied_frame(tc: &TestCase, len: usize) -> RouterFrame {
    RouterFrame::new(varied_bytes(tc, len)).unwrap()
}

/// A workspace ticket of `len` varied bytes; `len` must be `1..=16 KiB`.
pub(crate) fn varied_ticket(tc: &TestCase, len: usize) -> WorkspaceTicketBytes {
    WorkspaceTicketBytes::new(varied_bytes(tc, len)).unwrap()
}

/// True when the bytes are not all one value.
pub(crate) fn is_varied(bytes: &[u8]) -> bool {
    bytes
        .first()
        .is_some_and(|first| bytes.iter().any(|byte| byte != first))
}
