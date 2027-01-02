//! The session on screen: its live window, its first page, and the one page read on its way.
use crate::{
    answer_labels::AnswerLabels,
    approval_reads::ApprovalTrigger,
    execution_record::ReplayedEnd,
    first_window::{FirstPageWalk, FirstWindow},
    opencode_route_table::json_response,
    page_cursors::PageCursors,
    page_in_flight::{PageOnItsWay, PagePurpose, PageRequest},
    transcript_rows::transcript_rows,
};
use adapter_api::transport::Response;
use agentstudio_gateway_contract::{
    session_contract::SessionRef, session_read_wire::ReadPageArguments,
};
use agstui_projection::{PageTicket, ProjectedMessage, SessionProjection};
use serde_json::{Value, json};

type ReturnOptions = agstui_driving_core::account_switch_machine::AccountReply<
    Box<agentstudio_gateway_contract::session_commands_ext_wire::SessionAccountOptions>,
>;

pub(crate) struct Attachment {
    pub return_options: std::sync::Arc<tokio::sync::OnceCell<ReturnOptions>>,
    pub target: SessionRef,
    pub labels: AnswerLabels,
    pub projection: SessionProjection,
    pub cursors: PageCursors,
    pub page_on_its_way: Option<PageOnItsWay>,
    /// The first page the store last asked for, and what followed it. The store can keep
    /// showing these messages after it returned to the live tail.
    pub first_window: Option<FirstWindow>,
    pub walks: u64,
    /// The window holds a search hit's page that no request has carried to the store yet.
    pub jump_published: bool,
    /// The newest page replaced a trimmed search window awaiting UI layout.
    pub reattached_tail: bool,
    pub fork_row: Option<Value>,
    pub replace_history: bool,
    pub live_during_page: bool,
    pub started_live_messages: std::collections::HashSet<String>,
    pub removed_from_directory: bool,
    pub unavailable_reason: Option<String>,
    /// When this attachment opened: the time shown for saved rows that report none.
    pub opened_at_ms: u64,
    pub approval_slow: bool,
    /// One queued wake behind any in-flight read. Installed at the follow cut.
    pub approval_wake: Option<std::sync::Weak<tokio::sync::Notify>>,
    pub pending_approval_read: Option<ApprovalTrigger>,
    /// How the newest turn replayed before the snapshot ended, if one ended there.
    pub replayed_end: Option<ReplayedEnd>,
}

impl Attachment {
    pub(crate) fn remember_displayed_page(&mut self) {
        self.walks += 1;
        let open_id = u64::MAX - self.walks;
        self.first_window = self
            .projection
            .reading_window(open_id)
            .map(|messages| FirstWindow { open_id, messages });
    }

    pub(crate) fn queue_approval_refresh(&mut self) {
        if let Some(wake) = self
            .approval_wake
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
        {
            self.pending_approval_read
                .get_or_insert(ApprovalTrigger::Refresh);
            wake.notify_one();
        }
    }

    pub(crate) fn new(
        target: SessionRef,
        projection: SessionProjection,
        opened_at_ms: u64,
    ) -> Self {
        Self {
            labels: AnswerLabels::new(
                crate::client_selection::endpoint_program(&target.endpoint)
                    .map_or("Agent", |agent| crate::client_selection::program(agent).1),
            ),
            target,
            projection,
            return_options: Default::default(),
            cursors: PageCursors::default(),
            page_on_its_way: None,
            first_window: None,
            walks: 0,
            jump_published: false,
            reattached_tail: false,
            fork_row: None,
            replace_history: false,
            live_during_page: false,
            started_live_messages: Default::default(),
            removed_from_directory: false,
            unavailable_reason: None,
            opened_at_ms,
            approval_slow: false,
            approval_wake: None,
            pending_approval_read: None,
            replayed_end: None,
        }
    }
}

/// Rows newest first, with the turn markers OpenCode needs between kept turns.
pub(crate) fn window_rows(
    window: &SessionProjection,
    labels: &AnswerLabels,
    opened_at_ms: u64,
    keep: impl Fn(usize, &ProjectedMessage) -> bool,
) -> Vec<Value> {
    let settled = !window.newer_trimmed() && window.running_turn_id().is_none();
    transcript_rows(window.messages(), labels, opened_at_ms, settled, keep)
}

impl Attachment {
    pub(crate) fn rows(&self, keep: impl Fn(usize, &ProjectedMessage) -> bool) -> Vec<Value> {
        window_rows(&self.projection, &self.labels, self.opened_at_ms, keep)
    }

    pub(crate) fn unavailable_page(&self, reason: &str) -> Response {
        let mut rows = self.rows(|_, _| true);
        let created = self.opened_at_ms;
        rows.insert(0, json!({"type":"system", "id":"switchboard:unavailable", "description":reason, "text":reason, "time":{"created":created}}));
        json_response(
            200,
            json!({"data":rows,"cursor":{"next":null,"previous":null},"newerTrimmed":false}),
        )
    }
}

impl Attachment {
    /// Makes this the page on its way. The one before it, if any, ends.
    pub(crate) fn send_page(
        &mut self,
        read: (PageTicket, ReadPageArguments),
        purpose: PagePurpose,
    ) -> PageRequest {
        if matches!(purpose, PagePurpose::Jump) {
            self.reattached_tail = false;
        }
        self.live_during_page = false;
        let (request, on_its_way) = PageRequest::new(read, purpose);
        self.page_on_its_way = Some(on_its_way);
        request
    }

    /// Ends the page on its way: the reader no longer wants it.
    pub(crate) fn abandon_page(&mut self) {
        if let Some(ticket) = self.projection.in_flight().cloned() {
            self.projection.cancel_in_flight(ticket);
        }
        self.page_on_its_way = None;
    }

    /// Ends a jump on its way, since the reader moved on from where it started.
    pub(crate) fn abandon_jump(&mut self) {
        if self
            .page_on_its_way
            .as_ref()
            .is_some_and(|page| !matches!(page.purpose, PagePurpose::Transcript))
        {
            self.abandon_page();
        }
    }

    pub(crate) fn walk_window_mut(&mut self) -> Option<&mut FirstWindow> {
        match &mut self.page_on_its_way.as_mut()?.purpose {
            PagePurpose::FirstPage(walk) => Some(&mut walk.window),
            PagePurpose::Transcript | PagePurpose::Jump => None,
        }
    }

    /// Takes the walk that waits for `ticket` out of the slot.
    pub(crate) fn take_walk(&mut self, ticket: &PageTicket) -> Option<Box<FirstPageWalk>> {
        if self.walk_window_mut()?.messages.in_flight() != Some(ticket) {
            return None;
        }
        match self.page_on_its_way.take()?.purpose {
            PagePurpose::FirstPage(walk) => Some(walk),
            PagePurpose::Transcript | PagePurpose::Jump => None,
        }
    }

    /// The projection drops a page that live events overtook. Its read ends too.
    pub(crate) fn release_settled_page(&mut self) {
        if self.projection.in_flight().is_none() && self.walk_window_mut().is_none() {
            self.page_on_its_way = None;
        }
    }
}
