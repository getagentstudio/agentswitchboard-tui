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
        3 if status.attention.is_some() && screen.contains("needs you · F6") => {
            assert!(!tui.dialogs.is_open());
        }
        4 if status.attention.is_none() && !screen.contains("needs you · F6") && status.runs() => {
            app.defer(move |_| tui.show_session(FIRST.into()));
        }
        5 if screen.contains("Transcript ses_one") && screen.contains("Ready") => {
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
