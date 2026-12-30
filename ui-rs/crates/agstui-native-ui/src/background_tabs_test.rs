use agentstudio_link_core::LinkClock;
use agentstudio_test_support::ManualLinkClock;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

#[derive(Debug, Clone, Copy)]
pub(super) enum Timeline {
    Turn,
    InitiallyUnknown,
}

pub(super) struct ActivityScript {
    pub clock: Arc<ManualLinkClock>,
    timeline: Timeline,
    pub reads: usize,
}
impl std::fmt::Debug for ActivityScript {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActivityScript")
            .field("timeline", &self.timeline)
            .field("reads", &self.reads)
            .field("ms", &self.clock.now().as_millis())
            .finish()
    }
}
impl ActivityScript {
    pub fn new(clock: Arc<ManualLinkClock>, timeline: Timeline) -> Self {
        Self {
            clock,
            timeline,
            reads: 0,
        }
    }
    // A tab change can trigger multiple requests before the next paint.
    // Only the scenario clock advances the peer's turn.
    pub fn sample(&mut self) -> Value {
        self.reads += 1;
        let tick = self.clock.now().as_millis() / 4000;
        match (self.timeline, tick) {
            (Timeline::Turn, 0) => json!({"state":"running","turnId":"t","waiting":0}),
            (Timeline::Turn, 1) => json!({"state":"idle"}),
            (Timeline::InitiallyUnknown, 0) => json!({"state":"unknown"}),
            (Timeline::Turn, 2) | (Timeline::InitiallyUnknown, _) => {
                json!({"state":"running","turnId":"next","waiting":1})
            }
            _ => json!({"state":"running","turnId":"next","waiting":0}),
        }
    }
}

#[test]
fn a_second_read_before_the_paint_never_consumes_the_next_turn() {
    for timeline in [Timeline::Turn, Timeline::InitiallyUnknown] {
        let clock = Arc::new(ManualLinkClock::new());
        let mut peer = ActivityScript::new(clock.clone(), timeline);
        for phase in 0..4 {
            let expected = peer.sample();
            assert_eq!(peer.sample(), expected);
            clock.advance(Duration::from_millis(3999));
            assert_eq!(peer.sample(), expected);
            clock.advance(Duration::from_millis(1));
            if phase == 0 {
                assert_ne!(peer.sample(), expected);
            }
        }
    }
}
use super::FIRST;
pub(super) fn advance(
    app: &opentui::app::App,
    tui: std::rc::Rc<opencode_tui::Tui>,
    screen: &str,
    phase: &mut usize,
    timer: &agentstudio_test_support::ManualLinkClock,
) -> bool {
    let status = tui.tabs.status(&tui, FIRST);
    match *phase {
        0 if screen.contains("Transcript ses_one") => {
            app.defer(move |_| tui.show_session(super::SECOND.into()));
        }
        1 if screen.contains("Transcript ses_two") && status.runs() => {}
        2 if status.unread.is_some() && !status.runs() => {}
        3 if status.attention.is_some() && !screen.contains("needs you") => {
            assert!(!tui.dialogs.is_open());
        }
        4 if status.attention.is_none() && !screen.contains("needs you") && status.runs() => {
            app.defer(move |_| tui.show_session(FIRST.into()));
        }
        5 if screen.contains("Transcript ses_one")
            && (!screen.contains("esc interrupt") && !screen.contains("Ready")) =>
        {
            assert!(!screen.contains("esc interrupt"));
            assert!(!status.runs());
            assert!(status.unread.is_none() && status.attention.is_none());
            return true;
        }
        _ => return false,
    }

    *phase += 1;
    if (2..=4).contains(phase) {
        timer.advance(std::time::Duration::from_secs(4));
    }
    false
}
