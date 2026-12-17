//! Deliberate wrong builds for V6's forced wrong resumes and V9's and V13's
//! negative controls. Only the `test-support` feature can turn one on; a product
//! build always runs with every guard in place.

/// Which guards a run removes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NegativeControls {
    /// Read only when a packet arrives: room returning locally wakes nothing
    /// (removes A11's own wake).
    pub without_local_wake: bool,
    /// Write a whole page in one go instead of 16 KiB pieces.
    pub whole_page_writes: bool,
    /// Keep the old connection and publish its completions (removes R33's
    /// fence).
    pub without_reconnect_fence: bool,
    /// After a reconnect, resume the follow from what the daemon delivered
    /// (the last event handed on) instead of a new witnessed baseline.
    pub resume_from_daemon_position: bool,
    /// After a reconnect, resume the follow from the position witnessed
    /// before the loss instead of a new witnessed baseline.
    pub resume_from_pre_loss_witness: bool,
    /// The daemon trusts whatever identity the gateway claims: no workspace
    /// ticket is required or checked before a read (V15's wrong build).
    pub trust_gateway_claimed_identity: bool,
    /// Rank each stream once, when it opens, and never again: a switch
    /// neither re-ranks the offers nor re-sets quiche urgency on open
    /// streams (V9 case 7's wrong build).
    pub rank_streams_once_at_open: bool,
}

impl NegativeControls {
    /// Every guard in place.
    pub const fn none() -> Self {
        Self {
            without_local_wake: false,
            whole_page_writes: false,
            without_reconnect_fence: false,
            resume_from_daemon_position: false,
            resume_from_pre_loss_witness: false,
            trust_gateway_claimed_identity: false,
            rank_streams_once_at_open: false,
        }
    }

    /// The controls a build may run with. Without `test-support` this is
    /// always `none()`, whatever was asked for.
    pub fn effective(self) -> Self {
        if cfg!(feature = "test-support") {
            self
        } else {
            Self::none()
        }
    }
}
