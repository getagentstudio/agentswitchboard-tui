use agentstudio_link_wire::{PageQuery, PageRequest, RequestId};
#[derive(Clone, Debug)]
pub(super) enum PageAsk {
    Session(PageRequest),
    Start(RequestId, agentstudio_link_wire::RouterCallArguments),
}
impl PageAsk {
    pub(super) fn id(&self) -> RequestId {
        match self {
            Self::Session(r) => r.request_id,
            Self::Start(id, _) => *id,
        }
    }
    pub(super) fn min_wire_version(&self) -> agentstudio_link_wire::WireVersion {
        match self {
            Self::Session(r) => r.query.min_wire_version(),
            Self::Start(..) => agentstudio_link_wire::WireVersion(2),
        }
    }
}
/// A kept request body's tracked memory: its entry and its strings.
pub(super) fn request_body_bytes(ask: &PageAsk) -> usize {
    let request = match ask {
        PageAsk::Session(request) => request,
        PageAsk::Start(_, args) => {
            return 2 * (std::mem::size_of::<RequestId>() + std::mem::size_of::<PageAsk>())
                + args.as_bytes().len();
        }
    };
    let search = match &request.query {
        PageQuery::Search { text } => text.len(),
        PageQuery::RouterCall { arguments, .. } => arguments.as_bytes().len(),
        PageQuery::History { .. } | PageQuery::Inspect { .. } => 0,
    };
    2 * (std::mem::size_of::<RequestId>() + std::mem::size_of::<PageAsk>())
        + request.session.session_id.len()
        + request.focus.session.session_id.len()
        + search
}
