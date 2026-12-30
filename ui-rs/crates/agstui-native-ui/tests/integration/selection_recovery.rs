//! Selection refusals and retry through the real editor and FD 3.
use super::relay_server::{self, WORKSPACE};
use super::selection_relay::{Choice, Peer};
use agentstudio_test_support::ManualLinkClock;
use agstui_native_ui::{CliOptions, run_with_stream};
use opentui::{
    app::App,
    input::{Event, KeyEvent},
};
use std::{cell::Cell, os::unix::net::UnixStream, rc::Rc, sync::Arc, time::Duration};

fn exercise(choice: Choice) {
    open_window(choice, false);
}

fn open_window(choice: Choice, reopen: bool) {
    open_at_width(choice, reopen, 120);
}
fn open_at_width(choice: Choice, reopen: bool, width: u16) {
    crate::shell_schedule::one_worker!();
    let app = App::headless(opentui::app::HeadlessOptions {
        width,
        height: 36,
        ..Default::default()
    })
    .unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let gate = (choice == Choice::Late).then(|| {
        super::list_order::ListGate::new(&app, super::list_order::Order::KeysFirst, false, None)
    });
    let sent = relay_server::prompt_count(&app);
    let proxy = app.proxy();
    let server_gate = gate.clone();
    let (ui, relay) = UnixStream::pair().unwrap();
    let server = std::thread::spawn(move || {
        let mut peer = Peer::new(choice, proxy);
        relay_server::serve_ordered(
            relay,
            Arc::default(),
            false,
            None,
            Some(&mut peer),
            server_gate,
        );
        peer
    });
    let observed = Rc::new(Cell::new(false));
    let done = observed.clone();
    let result = run_with_stream(
        app,
        ui,
        CliOptions {
            machine: None,
            session: reopen.then(|| relay_server::SESSION.parse().unwrap()),
            workspace: Some(WORKSPACE.parse().unwrap()),
        },
        Arc::new(ManualLinkClock::new()),
        None,
        |tui| {
            let weak = tui.weak();
            let mut phase = usize::from(reopen);
            tui.app.on_headless_frame(move |cx, frame| {
                let tui = weak.upgrade().unwrap();
                let screen = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
                let ready = (screen.contains("Claude · Code")
                    || (width == 38
                        && tui
                            .local
                            .agent()
                            .is_some_and(|a| a.id.as_str() == "Claude · Code")))
                    && screen.contains("Sonnet 4")
                    && screen.contains("high");
                let keys: &[&str] = match phase {
                    0 if screen.contains("Native test") => &["enter"],
                    1 if choice == Choice::Legacy && screen.contains("Native transcript") => {
                        phase += 1;
                        cx.app().defer(move |_| {
                            tui.keymap.dispatch("model.list", None);
                        });
                        return;
                    }
                    2 if choice == Choice::Legacy
                        && screen.contains("Restart Switchboard on this Mac") =>
                    {
                        &[]
                    }
                    1 if choice == Choice::ReportedDefault
                        && screen.contains("Claude · Code")
                        && screen.contains("Sonnet 4") =>
                    {
                        phase += 1;
                        cx.app().defer(move |_| {
                            assert_eq!(tui.local.variant(), None);
                            assert!(tui.local.variants().iter().any(|id| id == "default"));
                            tui.local.set_agent("Claude · Plan");
                            assert_eq!(tui.local.agent().unwrap().id.as_str(), "Claude · Plan");
                            let calls = Rc::new(Cell::new(0));
                            let count = calls.clone();
                            let _listener = tui.local.subscribe(move || count.set(count.get() + 1));
                            tui.keymap.dispatch("variant.cycle", None);
                            assert_eq!(tui.local.variant().as_deref(), Some("low"));
                            assert_eq!(calls.get(), 1);
                            for next in ["medium", "high", "xhigh", "max"] {
                                tui.keymap.dispatch("variant.cycle", None);
                                assert_eq!(tui.local.variant().as_deref(), Some(next));
                            }
                            assert_eq!(calls.get(), 5);
                            let before_default = calls.get();
                            tui.keymap.dispatch("variant.cycle", None);
                            tui.local.set_variant(None);
                            assert_eq!(tui.local.variant(), None);
                            assert_eq!(calls.get() - before_default, 2);
                            let mut model = tui.local.current().unwrap();
                            model.model_id = "opus-id".into();
                            tui.local.toggle_favorite(&model);
                            tui.keymap.dispatch("model.cycle_favorite", None);
                            assert_eq!(tui.local.current().unwrap(), model);
                            assert_eq!(tui.local.variant(), None);
                        });
                        return;
                    }
                    2 if choice == Choice::ReportedDefault
                        && screen.contains("Claude · Plan")
                        && screen.contains("Opus") =>
                    {
                        &[]
                    }
                    1 if gate.as_ref().is_some_and(|g| g.arrived())
                        && screen.contains("Native transcript") =>
                    {
                        let release = gate.clone().unwrap();
                        phase += 1;
                        cx.app().defer(move |_| {
                            tui.keymap.dispatch("variant.list", None);
                            release.release();
                        });
                        return;
                    }
                    1 if choice == Choice::Unlisted && screen.contains("Sonnet 4")
                        || choice == Choice::Open && ready =>
                    {
                        assert_eq!(
                            tui.local.variant().as_deref(),
                            (choice == Choice::Open).then_some("high")
                        );
                        phase += 1;
                        cx.app().defer(move |_| {
                            tui.keymap.dispatch("variant.list", None);
                        });
                        return;
                    }
                    1 if ready && choice == Choice::SecondDraft => {
                        phase = 9;
                        &["g", "o", "enter"]
                    }
                    10 if sent.get() == 1
                        && ready
                        && (!screen.contains("esc interrupt") && !screen.contains("Ready")) =>
                    {
                        phase = 2;
                        cx.app().defer(move |_| {
                            tui.keymap.dispatch("variant.list", None);
                        });
                        return;
                    }
                    1 if ready => {
                        phase += 1;
                        cx.app().defer(move |_| match choice {
                            Choice::AmbiguousAgent => tui.local.set_agent("Claude · Plan"),
                            Choice::Mode => {
                                tui.keymap.dispatch("agent.list", None);
                            }
                            Choice::Model | Choice::Unsupported => {
                                tui.keymap.dispatch("model.list", None);
                            }
                            Choice::Default
                            | Choice::OfferedDefault
                            | Choice::DefaultModel
                            | Choice::DefaultMode
                            | Choice::PickAgain
                            | Choice::Effort => {
                                assert_eq!(tui.local.variant().as_deref(), Some("high"));
                                if choice == Choice::Default {
                                    for next in ["xhigh", "max", "low", "medium", "high"] {
                                        tui.keymap.dispatch("variant.cycle", None);
                                        assert_eq!(tui.local.variant().as_deref(), Some(next));
                                    }
                                }
                                tui.keymap.dispatch("variant.list", None);
                            }
                            Choice::Unlisted
                            | Choice::Open
                            | Choice::Late
                            | Choice::SecondDraft => {
                                panic!("unexpected opening")
                            }
                            Choice::ReportedDefault => {
                                panic!("default effort unexpectedly shown as high")
                            }
                            Choice::Legacy => panic!("legacy gateway offered a model"),
                        });
                        return;
                    }
                    2 if screen.contains("Select variant") && screen.contains("Default") => {
                        match choice {
                            Choice::Effort | Choice::SecondDraft => &["up", "up", "enter"],
                            Choice::Open | Choice::Late | Choice::Unlisted => &["escape"],
                            _ => &["up", "up", "up", "enter"],
                        }
                    }
                    3 if matches!(
                        choice,
                        Choice::DefaultMode | Choice::DefaultModel | Choice::PickAgain
                    ) && !tui.dialogs.is_open() =>
                    {
                        assert_eq!(tui.local.variant(), None);

                        cx.app().defer(move |_| {
                            tui.keymap.dispatch(
                                match choice {
                                    Choice::DefaultMode => "agent.list",
                                    Choice::DefaultModel => "model.list",
                                    _ => "variant.list",
                                },
                                None,
                            );
                        });
                        // Use a separate phase for the second dialog.
                        phase = 6;
                        return;
                    }
                    2 | 6 if screen.contains("Search models") && screen.contains("Opus") => {
                        phase = 6;
                        &["o", "p", "u", "s", "enter"]
                    }
                    2 | 6
                        if screen.contains("Search agents") && screen.contains("Claude · Plan") =>
                    {
                        phase = 6;
                        &["p", "l", "a", "n", "enter"]
                    }
                    6 if choice == Choice::PickAgain && screen.contains("Select variant") => {
                        &["down", "enter"]
                    }
                    7 if screen.contains("Select variant")
                        && matches!(choice, Choice::DefaultModel | Choice::Unsupported) =>
                    {
                        phase = 6;
                        &["escape"]
                    }
                    3 if matches!(
                        choice,
                        Choice::Default
                            | Choice::OfferedDefault
                            | Choice::Open
                            | Choice::Late
                            | Choice::Unlisted
                    ) && !tui.dialogs.is_open() =>
                    {
                        assert_eq!(
                            tui.local.variant().as_deref(),
                            matches!(choice, Choice::Default | Choice::Open | Choice::Late)
                                .then_some("high")
                        );
                        &["g", "o", "enter"]
                    }
                    4 if matches!(
                        choice,
                        Choice::Default
                            | Choice::OfferedDefault
                            | Choice::Open
                            | Choice::Late
                            | Choice::Unlisted
                    ) && sent.get() == 1
                        && (!screen.contains("esc interrupt") && !screen.contains("Ready")) =>
                    {
                        assert_eq!(
                            screen.contains("high"),
                            matches!(choice, Choice::Default | Choice::Open | Choice::Late),
                            "{screen}"
                        );
                        println!("effort after picker: {screen}");
                        &[]
                    }
                    2 | 3 | 7
                        if !tui.dialogs.is_open()
                            && ((width == 38
                                && tui
                                    .local
                                    .agent()
                                    .is_some_and(|a| a.id.as_str() == "Claude · Plan"))
                                || screen.contains(match choice {
                                    Choice::Mode | Choice::DefaultMode | Choice::AmbiguousAgent => {
                                        "Claude · Plan"
                                    }
                                    Choice::Model | Choice::DefaultModel | Choice::Unsupported => {
                                        "Opus"
                                    }
                                    Choice::Effort | Choice::PickAgain | Choice::SecondDraft => {
                                        "low"
                                    }
                                    _ => return,
                                })) =>
                    {
                        let expected = match choice {
                            Choice::Effort | Choice::PickAgain | Choice::SecondDraft => Some("low"),
                            Choice::Unsupported | Choice::DefaultMode | Choice::DefaultModel => {
                                None
                            }
                            _ => Some("high"),
                        };
                        assert_eq!(tui.local.variant().as_deref(), expected, "{screen}");
                        assert_eq!(
                            screen.contains("high"),
                            expected == Some("high"),
                            "{screen}"
                        );
                        phase = 7;
                        &["g", "o", "enter"]
                    }
                    8 if sent.get() == 1
                        && choice == Choice::Unsupported
                        && (!screen.contains("esc interrupt") && !screen.contains("Ready"))
                        && screen.contains("Claude · Code · Opus Claude · medium") =>
                    {
                        // The transcript names the new effort before the composer updates.
                        // Check the composer row and the editor’s own input gate.
                        let Some(selection) = opencode_tui::dialogs::model::prompt_selection(&tui)
                        else {
                            eprintln!("labels retained while the editor reloads its catalog");
                            return;
                        };
                        assert_eq!(
                            selection.model.unwrap().variant.as_deref(),
                            Some("medium"),
                            "{screen}"
                        );
                        assert_eq!(tui.local.variant().as_deref(), Some("medium"));
                        println!("accepted composer frame {screen}");
                        phase = 11;
                        cx.app().defer(move |_| {
                            tui.keymap.dispatch("variant.list", None);
                        });
                        return;
                    }
                    11 if screen.contains("Select variant") => &["up", "enter"],
                    12 if !tui.dialogs.is_open() && screen.contains("Opus") => {
                        // Up from medium is low. Up from an empty selection wraps to medium.
                        assert_eq!(tui.local.variant().as_deref(), Some("low"), "{screen}");
                        assert!(
                            screen.contains("Claude · Code · Opus Claude · low"),
                            "{screen}"
                        );
                        &[]
                    }
                    8 if ready && screen.contains("Not changed") && screen.contains("go") => {
                        let message = tui.toasts.current().unwrap().message;
                        if choice == Choice::AmbiguousAgent {
                            assert_eq!(
                                message,
                                "This agent no longer offers that. The list is up to date now."
                            );
                        } else {
                            let kept = match choice {
                                Choice::Mode | Choice::DefaultMode => "Code",
                                Choice::Model | Choice::DefaultModel | Choice::Unsupported => {
                                    "Sonnet 4"
                                }
                                _ => "high",
                            };
                            assert_eq!(
                                message,
                                format!(r#"The agent refused the change. It keeps "{kept}"."#)
                            );
                        }
                        if choice == Choice::Mode {
                            phase = 20;
                            cx.app().defer(move |_| tui.toasts.dismiss());
                            return;
                        }
                        &["enter"]
                    }
                    20 if tui.toasts.current().is_none() => {
                        assert!(
                            screen
                                .split_whitespace()
                                .collect::<String>()
                                .contains(r#"Theagentrefusedthechange."#),
                            "{screen}"
                        );
                        phase = 8;
                        &["enter"]
                    }
                    9 if sent.get() == 1 + usize::from(choice == Choice::SecondDraft)
                        && !screen.contains("Not changed")
                        && (!screen.contains("esc interrupt") && !screen.contains("Ready")) =>
                    {
                        &[]
                    }
                    _ => return,
                };
                phase += 1;
                if keys.is_empty() {
                    done.set(true);
                    cx.quit();
                    return;
                }
                cx.app().defer(move |cx| {
                    for key in keys {
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                    }
                });
            });
            let _watchdog = tui.app.set_timeout(Duration::from_secs(5), |cx| {
                let frame = cx.app().capture().unwrap();
                for row in 0..frame.height {
                    eprintln!("{}", frame.row(row));
                }
                cx.quit()
            });
        },
    );
    assert_eq!(result, Ok(()));
    let peer = server.join().unwrap();
    assert!(
        observed.get(),
        "{choice:?}, {} changes, {} prompts",
        peer.settings,
        peer.prompts
    );
    assert_eq!(
        peer.settings,
        usize::from(!matches!(
            choice,
            Choice::Default
                | Choice::ReportedDefault
                | Choice::Legacy
                | Choice::AmbiguousAgent
                | Choice::Open
                | Choice::Late
                | Choice::Unlisted
        ))
    );
    assert_eq!(
        peer.prompts,
        usize::from(choice == Choice::SecondDraft)
            + usize::from(!matches!(choice, Choice::Legacy | Choice::ReportedDefault))
    );
}

#[test]
fn ambiguous_agent_reverts_before_retry() {
    exercise(Choice::AmbiguousAgent);
}
#[test]
fn mode_reverts_before_retry() {
    exercise(Choice::Mode);
    open_at_width(Choice::Mode, false, 38);
}
#[test]
fn model_reverts_before_retry() {
    exercise(Choice::Model);
}
#[test]
fn effort_reverts_before_retry() {
    exercise(Choice::Effort);
}
#[test]
fn default_cannot_clear_existing_effort() {
    exercise(Choice::Default);
}
#[test]
fn original_gateway_capabilities_explain_restart() {
    exercise(Choice::Legacy);
}

#[test]
fn reported_default_survives_switching_agent_model_and_effort() {
    exercise(Choice::ReportedDefault);
}
#[test]
fn reported_default_survives_reopening() {
    open_window(Choice::ReportedDefault, true);
}

#[test]
fn high_to_offered_default_sends_one_change() {
    exercise(Choice::OfferedDefault);
}

#[test]
fn unlisted_effort_is_not_a_default_pick() {
    exercise(Choice::Unlisted);
}
#[test]
fn opening_and_dismissing_the_effort_list_keeps_high() {
    exercise(Choice::Open);
}
#[test]
fn reopening_and_dismissing_the_effort_list_keeps_high() {
    open_window(Choice::Open, true);
}
#[test]
fn late_list_is_not_a_pick() {
    exercise(Choice::Late);
}
#[test]
fn incompatible_model_hides_high_without_changing_it() {
    exercise(Choice::Unsupported);
}
#[test]
fn default_survives_an_offering_model_until_refusal() {
    exercise(Choice::DefaultModel);
}
#[test]
fn default_survives_a_mode_until_refusal() {
    exercise(Choice::DefaultMode);
}
#[test]
fn picking_again_replaces_default() {
    exercise(Choice::PickAgain);
}

#[test]
fn first_effort_pick_after_an_unchanged_send_is_still_a_pick() {
    exercise(Choice::SecondDraft);
}
