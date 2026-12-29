use agentstudio_gateway_contract::{
    session_contract::SessionRef, session_list_wire::ListedSession,
};
use agstui_driving_core::{ApprovalListState, TabMark};
use agstui_projection::SanitizedText;
use agstui_switchboard_plugin::ScreenSnapshot;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Filter {
    #[default]
    All,
    Waiting,
    Archived,
}

impl Filter {
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Waiting,
            Self::Waiting => Self::Archived,
            Self::Archived => Self::All,
        }
    }
}

pub(super) struct Row {
    pub session: ListedSession,
    pub title: String,
    pub details: String,
    pub age: String,
    pub waiting: bool,
    pub archived: bool,
    search: String,
}

pub(super) fn clean(text: &str) -> String {
    SanitizedText::sanitize(text)
        .as_str()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn age(now: u64, time: Option<u64>) -> String {
    let Some(time) = time.filter(|n| *n > 0) else {
        return String::new();
    };
    match now.saturating_sub(time) / 60000 {
        0 => "now".into(),
        m @ 1..60 => format!("{m}m"),
        m @ 60..1440 => format!("{}h", m / 60),
        m => format!("{}d", m / 1440),
    }
}

impl Row {
    pub fn matches(&self, filter: Filter, query: &str) -> bool {
        let in_tab = match filter {
            Filter::All => !self.archived,
            Filter::Waiting => self.waiting && !self.archived,
            Filter::Archived => self.archived,
        };
        in_tab && self.search.contains(query)
    }
    pub fn new(
        session: &ListedSession,
        screen: &ScreenSnapshot,
        info: agstui_opencode_transport::PickerDetails,
        now: u64,
    ) -> Self {
        let title = clean(&session.title);
        let title = if title.is_empty() {
            SanitizedText::short_id(&session.session_id).unwrap_or_default()
        } else {
            title
        };
        let target = session.endpoint.clone().map(|endpoint| SessionRef {
            endpoint,
            session_id: session.session_id.clone(),
        });
        let harness = match session.endpoint.as_ref().map(|e| e.endpoint_id.as_str()) {
            Some("claude-local") => "Claude",
            Some("codex-local") => "Codex",
            Some("antigravity-local") => "Antigravity",
            Some("cursor-local") => "Cursor",
            _ => "",
        };
        let mac = clean(session.machine_label.as_deref().unwrap_or_default());
        let mac = mac.strip_suffix(".local").unwrap_or(&mac);
        let remote = if info.local
            || matches!(
                mac,
                "this Mac" | "this-mac" | "another Mac" | "on another Mac"
            ) {
            ""
        } else {
            mac
        };
        let active = screen
            .active
            .as_ref()
            .filter(|a| Some(&a.target) == target.as_ref());
        let mark = target.as_ref().and_then(|id| screen.background.get(id));
        let archived = info.archived
            || session.session_state.as_deref() == Some("ended")
            || active.is_some_and(|a| a.archived);
        let count = active.map_or(0, |a| a.waiting_prompts.len());
        let approval = mark == Some(&TabMark::Waiting)
            || active.is_some_and(|a| {
                !a.approvals_paused()
                && a.approvals.as_ref().is_some_and(
                    |s| matches!(&s.state,ApprovalListState::Ready{items,..} if !items.is_empty()),
                )
            });
        let running =
            mark == Some(&TabMark::Running) || active.is_some_and(|a| a.running_turn_id.is_some());
        let waiting = approval || count > 0;
        let workspace = clean(info.workspace.as_deref().unwrap_or_default());
        let folder = clean(info.folder.as_deref().unwrap_or_default());
        let status: String = if archived {
            "Archived".into()
        } else if approval {
            "Needs approval".into()
        } else if count > 0 {
            format!("{count} waiting")
        } else if running {
            "Running".into()
        } else if info.closed || active.is_some_and(|a| a.closed) {
            "Closed".into()
        } else if matches!(mark, Some(TabMark::Unknown | TabMark::Elsewhere))
            || (mark.is_none() && session.session_state.as_deref() == Some("active"))
        {
            "Activity unknown".into()
        } else {
            (if folder.is_empty() {
                &workspace
            } else {
                &folder
            })
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .into()
        };
        let details = [harness, remote, &status]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        let mut search = format!(
            "{title} {details} {workspace} {folder} {mac} {} {} {}",
            session.session_id,
            clean(info.machine.as_deref().unwrap_or_default()),
            session.session_state.as_deref().unwrap_or_default()
        )
        .to_lowercase();
        if harness == "Antigravity" {
            search.push_str(" agy");
        }
        if waiting {
            search.push_str(" waiting");
        }
        if running {
            search.push_str(" running");
        }
        if archived {
            search.push_str(" ended archived");
        }
        Self {
            session: session.clone(),
            title,
            details,
            age: age(now, session.registered_at_ms),
            waiting,
            archived,
            search,
        }
    }
}
