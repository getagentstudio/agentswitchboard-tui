use super::super::tab_relay::ForkAnswer;
use super::*;
#[test]
fn the_router_only_supports_the_whole_chat() {
    exercise(false);
}
#[test]
fn delayed_fork_refusal_names_the_problem_on_the_parent() {
    exercise(true);
}
fn exercise(refuse: bool) {
    let (sent, seen) = tokio::sync::oneshot::channel();
    let (release, wait) = tokio::sync::oneshot::channel();
    shell(
        TabCalls {
            fork_history: Some(if refuse {
                ForkAnswer::Refused
            } else {
                ForkAnswer::Created
            }),
            hold_fork: refuse.then_some((sent, wait)),
            no_approvals: true,
            ..Default::default()
        },
        move |ui, _, calls, _| {
            let mut release = Some(release);
            let pending = Rc::new(Cell::new(false));
            if refuse {
                let ready = pending.clone();
                ui.app.spawn(seen, move |cx, result| {
                    result.unwrap();
                    ready.set(true);
                    cx.app().request_redraw();
                });
            }
            let mut phase = 0;
            let owner = ui.weak();
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = owner.upgrade().unwrap();
                let shown = frame.text();
                match phase {
                    0 if shown.contains("last own message") && ui.local.catalog_ready() => {
                        assert!(
                            shown.contains("first own message")
                                && shown.contains("middle own message")
                        );
                        phase = 1;
                        cx.app().defer(|cx| {
                            type_text(cx.app(), "/fork");
                            key(cx.app(), "enter");
                        });
                    }
                    1 | 5 if ui.dialogs.is_open() && shown.contains("Fork session") => {
                        assert!(!shown.contains("Search"), "{shown}");
                        assert!(shown.contains("Create a new session"), "{shown}");
                        assert!(shown.contains("earlier message"), "{shown}");
                        assert!(shown.contains("Cancel"), "{shown}");
                        assert!(calls.lock().unwrap().actions.is_empty());
                        let cancel = phase == 1;
                        phase = if cancel { 4 } else { 2 };
                        cx.app().defer(move |cx| {
                            key(cx.app(), if cancel { "escape" } else { "enter" })
                        });
                    }
                    4 if !ui.dialogs.is_open() && shown.contains("last own message") => {
                        assert!(calls.lock().unwrap().actions.is_empty());
                        assert_eq!(ui.tabs.open_ids(&ui), [FIRST]);
                        phase = 5;
                        cx.app().defer(|cx| {
                            type_text(cx.app(), "/fork");
                            key(cx.app(), "enter");
                        });
                    }
                    2 if refuse && pending.get() && shown.contains("Forking session") => {
                        phase = 3;
                        release.take().unwrap().send(()).unwrap();
                    }
                    3 if shown.contains("This agent can't copy a session.") => {
                        assert_eq!(ui.tabs.open_ids(&ui), [FIRST]);
                        assert_eq!(
                            calls.lock().unwrap().actions,
                            [serde_json::json!({"kind":"forkSession"})]
                        );
                        cx.quit();
                    }
                    2 if !refuse && shown.contains("Transcript ses_two") => {
                        let peer = calls.lock().unwrap();
                        assert_eq!(peer.actions, [serde_json::json!({"kind":"forkSession"})]);
                        assert_eq!(peer.action_targets, [FIRST]);
                        assert_eq!(ui.tabs.current(&ui).as_deref(), Some(super::super::SECOND));
                        cx.quit();
                    }
                    _ => {}
                }
            });
        },
    );
}
