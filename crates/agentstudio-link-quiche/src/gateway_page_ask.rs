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
    pub(super) fn requires_v2(&self) -> bool {
        match self {
            Self::Session(r) => r.query.requires_v2(),
            Self::Start(..) => true,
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
