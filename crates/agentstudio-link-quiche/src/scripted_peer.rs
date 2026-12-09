//! The scripted source and scenario shared by the two signed peer programs
//! (`link-daemon-peer`, `link-gateway-peer`) that V8 launches as separate
//! processes. A session id names its page: `items:<count>x<bytes>`. Item
//! bytes are a pure function of request, index and length, so the gateway
//! process checks byte equality without seeing the daemon's memory.

use agentstudio_link_wire::{
    EventNumber, PageEnd, PageRequest, RequestId, RouterFrame, SessionRef,
};

use crate::daemon_link::{ScriptedSource, SourceEvent, SourcePage};
use crate::transport_settings::WindowProfile;

/// The deterministic item at `index` of `request`'s page.
pub fn scripted_item(request: RequestId, index: usize, len: usize) -> Option<RouterFrame> {
    let seed = request
        .0
        .wrapping_mul(31)
        .wrapping_add((index as u64).wrapping_mul(7));
    RouterFrame::new(
        (0..len as u64)
            .map(|offset| u8::try_from(seed.wrapping_add(offset) % 251).unwrap_or_default())
            .collect(),
    )
    .ok()
}

/// Reads `items:<count>x<bytes>` from a session id.
pub fn page_shape(session: &SessionRef) -> Option<(usize, usize)> {
    let shape = session.session_id.strip_prefix("items:")?;
    let (count, bytes) = shape.split_once('x')?;
    Some((count.parse().ok()?, bytes.parse().ok()?))
}

/// The items a scripted page holds.
pub fn scripted_page(request: RequestId, session: &SessionRef) -> Option<Vec<RouterFrame>> {
    let (count, bytes) = page_shape(session)?;
    (0..count)
        .map(|index| scripted_item(request, index, bytes))
        .collect()
}

/// The daemon peer's source.
#[derive(Debug, Default)]
pub struct PeerSource {
    pub reads: u64,
    pub cancelled: u64,
}

impl ScriptedSource for PeerSource {
    fn read_page(&mut self, request: &PageRequest) -> SourcePage {
        self.reads += 1;
        match scripted_page(request.request_id, &request.session) {
            Some(items) => SourcePage::whole(items, 1),
            None => SourcePage::ending(PageEnd::Refused {
                reason: agentstudio_link_wire::PageRefusalReason::UnknownSession,
            }),
        }
    }

    fn cancel_read(&mut self, _request: RequestId) {
        self.cancelled += 1;
    }

    fn follow_from(&mut self, _session: &SessionRef, _after: EventNumber) -> Vec<SourceEvent> {
        Vec::new()
    }
}

/// Parses a window profile name as the peers take it on their command line.
pub fn parse_profile(name: &str) -> Option<WindowProfile> {
    match name {
        "narrow" => Some(WindowProfile::Narrow),
        "wide" => Some(WindowProfile::Wide),
        "tight-shared" => Some(WindowProfile::TightShared),
        _ => None,
    }
}

/// The value after `--name` in an argument list.
pub fn argument(arguments: &[String], name: &str) -> Option<String> {
    arguments
        .iter()
        .position(|argument| argument == name)
        .and_then(|at| arguments.get(at + 1))
        .cloned()
}
