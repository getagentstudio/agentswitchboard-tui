//! Return and remove queued files in the native composer.
use super::*;

#[test]
fn take_back_shows_files_until_the_deadline_and_removal_keeps_the_text() {
    take_back(Case::TakeBack, Default::default(), false);
}

#[test]
fn search_covers_a_confirmed_pull_until_the_editor_returns() {
    take_back(Case::TakeBack, Default::default(), true);
}

#[test]
fn expired_file_shows_the_removal_action_at_48_columns_without_advancing_time() {
    take_back(
        Case::ExpiredReturn,
        opentui::app::HeadlessOptions {
            width: 48,
            height: 24,
            ..Default::default()
        },
        false,
    );
}

fn take_back(case: Case, options: opentui::app::HeadlessOptions, cover: bool) {
    crate::shell_schedule::one_worker!();
    let app = App::headless(options).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let (ui, relay) = UnixStream::pair().unwrap();
    let server = std::thread::spawn(move || {
        let mut peer = Peer::new(case);
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut peer));
        peer
    });
    let clock = Arc::new(ManualLinkClock::new());
    let done = Rc::new(Cell::new(false));
    let seen = done.clone();
    let result = run_with_stream(
        app,
        ui,
        CliOptions {
            machine: None,
            session: None,
            workspace: Some(WORKSPACE.parse().unwrap()),
        },
        clock.clone(),
        None,
        |tui| {
            let weak = tui.weak();
            let mut phase = 0;
            let mut closed_search = false;
            tui.app.on_headless_frame(move |cx, frame| {
                let tui = weak.upgrade().unwrap();
                let screen = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
                let draft = tui
                    .textarea
                    .borrow()
                    .as_ref()
                    .map(|a| a.text())
                    .unwrap_or_default();
                match phase {
                    0 if screen.contains("Native test") => cx.app().defer(|cx| {
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()))
                    }),
                    1 if screen.contains("1 waiting") => cx.app().defer(move |_| {
                        assert_eq!(
                            tui.keymap.dispatch("switchboard.queue_pull_back", None),
                            opentui::keymap::RunResult::Ok,
                            "visible queue must accept pull-back immediately"
                        );
                        if cover {
                            tui.keymap.dispatch("switchboard.search", None);
                        }
                    }),
                    2 if cover && tui.dialogs.is_open() && screen.contains("1 file: one.png") => {
                        assert!(screen.contains("Search sessions"), "{screen}");
                        assert_eq!(draft, "", "the search must not receive a pull-back");
                        cx.app().defer(|cx| {
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("escape").unwrap()))
                        });
                        phase = 20;
                        return;
                    }
                    20 if !tui.dialogs.is_open() && draft == "recovered text" => {
                        phase = 2;
                        closed_search = true;
                        cx.app().request_redraw();
                        return;
                    }
                    2 if (!cover || closed_search)
                        && case == Case::TakeBack
                        && screen.contains("1 file: one.png")
                        && draft == "recovered text" =>
                    {
                        clock.advance(Duration::from_secs(600));
                    }
                    2 | 3 if screen.contains("expired") && draft == "recovered text" => {
                        assert_eq!(phase, if case == Case::ExpiredReturn { 2 } else { 3 });
                        assert!(!screen.contains("Remove files"));
                        phase = 3;
                        cx.app().defer(move |cx| {
                            assert_eq!(
                                tui.keymap.dispatch("switchboard.remove_files", None),
                                opentui::keymap::RunResult::Ok
                            );
                            assert!(!tui.dialogs.is_open());
                            for key in ["end", "x", "y", "z"] {
                                cx.app()
                                    .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                            }
                            assert_eq!(
                                tui.textarea.borrow().as_ref().unwrap().text(),
                                "recovered textxyz"
                            );
                        })
                    }
                    4 if !screen.contains("expired")
                        && !screen.contains("one.png")
                        && draft == "recovered textxyz" =>
                    {
                        seen.set(true);
                        cx.quit();
                    }
                    _ => return,
                }
                phase += 1;
                eprintln!("completed file return phase {phase}");
            });
            let _watchdog = tui.app.set_timeout(Duration::from_secs(5), |cx| cx.quit());
        },
    );
    assert_eq!(result, Ok(()));
    let peer = server.join().unwrap();
    assert_eq!(peer.submits, 1);
    assert!(peer.begins.is_empty());
    assert!(done.get());
}
