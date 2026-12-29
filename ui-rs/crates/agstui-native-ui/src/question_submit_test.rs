use super::{TabCalls, key, shell, type_text};

#[derive(Clone, Copy)]
enum Arrival {
    Palette,
    Opening,
    Chats,
    Send,
    Escape,
}

#[test]
fn question_during_palette_filter() {
    arrival(Arrival::Palette);
}
#[test]
fn palette_requested_as_question_mounts() {
    arrival(Arrival::Opening);
}
#[test]
fn question_behind_chat_list() {
    arrival(Arrival::Chats);
}
#[test]
fn composer_enter_does_not_answer() {
    arrival(Arrival::Send);
}
#[test]
fn early_escape_does_not_refuse() {
    arrival(Arrival::Escape);
}

fn arrival(case: Arrival) {
    shell(
        TabCalls {
            no_approvals: true,
            question_fields: Some(
                serde_json::json!([{"kind":"text","fieldId":1,"label":"Release name","required":false}]),
            ),
            ..Default::default()
        },
        move |ui, _, calls, clock| {
            // Force the key between mode installation and first paint. Even a
            // long stall before that paint cannot count as time on screen.
            let window = ui.weak();
            let before = clock.clone();
            let sent = std::cell::Cell::new(false);
            let arrival_key = ui.keymap.keymap().on_state(move || {
                let Some(ui) = window.upgrade() else { return };
                if !matches!(case, Arrival::Send | Arrival::Escape)
                    || ui.keymap.mode() != opencode_tui::routes::session::form::FORM_MODE
                    || sent.replace(true)
                {
                    return;
                }
                let frame = ui.app.frame_number();
                before.advance(std::time::Duration::from_millis(700));
                ui.app.defer(move |cx| {
                    assert_eq!(cx.app().frame_number(), frame);
                    key(
                        cx.app(),
                        if matches!(case, Arrival::Send) {
                            "enter"
                        } else {
                            "escape"
                        },
                    );
                });
            });
            let weak = ui.weak();
            let mut stage = 0;
            ui.app.on_headless_frame(move |cx, frame| {
                let _listener = &arrival_key;
                let ui = weak.upgrade().unwrap();
                let text = frame.text();
                assert!(
                    stage >= 4 || calls.lock().unwrap().answers.is_empty(),
                    "{text}"
                );
                match stage {
                    0 if text.contains("Transcript ses_one") && ui.textarea.borrow().is_some() => {
                        cx.app().defer(move |cx| {
                            match case {
                                Arrival::Palette => {
                                    key(cx.app(), "ctrl+p");
                                    type_text(cx.app(), "Appro");
                                }
                                Arrival::Chats => {
                                    ui.keymap.dispatch("switchboard.sessions", None);
                                }
                                Arrival::Send => type_text(cx.app(), "go"),
                                _ => {}
                            }
                            cx.app().request_redraw();
                        });
                    }
                    1 => {
                        if matches!(case, Arrival::Chats) && !text.contains("ses_two") {
                            return;
                        }
                        if matches!(case, Arrival::Palette) && !text.contains("Appro") {
                            return;
                        }
                        calls.lock().unwrap().question_reads = Some(0);
                        ui.data.set_online(false);
                        ui.data.set_online(true);
                        let location = ui.data.read(|s| s.default_location().clone());
                        drop(ui.data.form_sync(&location));
                    }
                    2 if ui.data.read(|s| !s.forms(super::FIRST, None).is_empty())
                        && (text.contains("Which release?") || ui.dialogs.is_open()) =>
                    {
                        clock.advance(std::time::Duration::from_millis(699));
                        cx.app().defer(move |cx| {
                            match case {
                                Arrival::Palette => type_text(cx.app(), "vals"),
                                Arrival::Opening => {
                                    key(cx.app(), "ctrl+p");
                                    type_text(cx.app(), "Approvals");
                                }
                                Arrival::Chats => key(cx.app(), "down"),
                                Arrival::Escape | Arrival::Send => {}
                            }
                            key(
                                cx.app(),
                                if matches!(case, Arrival::Escape) {
                                    "escape"
                                } else {
                                    "enter"
                                },
                            );
                            cx.app().request_redraw();
                        });
                    }
                    3 => match case {
                        Arrival::Chats if text.contains("Transcript ses_two") => cx.quit(),
                        Arrival::Palette | Arrival::Opening if text.contains("Question 1 of 1") => {
                            cx.quit()
                        }
                        Arrival::Send | Arrival::Escape => {
                            assert!(
                                text.contains("Which release?") && !text.contains("enter submit"),
                                "{text}"
                            );
                            clock.advance(std::time::Duration::from_millis(1));
                            cx.app().defer(|cx| {
                                type_text(cx.app(), "later");
                                key(cx.app(), "enter");
                                key(cx.app(), "enter");
                            });
                        }
                        _ => return,
                    },
                    4 if !calls.lock().unwrap().answers.is_empty() => {
                        let peer = calls.lock().unwrap();
                        assert_eq!(peer.answers.len(), 1);
                        assert!(peer.answers[0].to_string().contains("later"));
                        assert_eq!(
                            super::draft(&ui),
                            if matches!(case, Arrival::Send) {
                                "go"
                            } else {
                                ""
                            }
                        );
                        cx.quit();
                    }
                    _ => return,
                }
                stage += 1;
            });
        },
    );
}

#[test]
fn one_question_takes_one_enter() {
    exercise(false);
    exercise(true);
}

fn exercise(choice: bool) {
    shell(
        TabCalls {
            question_reads: Some(0),
            question_fields: choice.then(|| serde_json::json!([
                {"kind":"singleChoice","fieldId":1,"label":"Tree","required":false,"options":[{"optionId":7,"label":"Maple"}]},
                {"kind":"text","fieldId":2,"label":"Other","required":false}
            ])),
            ..Default::default()
        },
        move |ui, _, calls, clock| {
            let mut opened = false;
            let mut enters = 0;
            let mut tried_empty = false;
            let window=ui.weak();
            ui.app.on_headless_frame(move |cx, frame| {
                let shown = frame.text();
                assert!(!shown.contains("Review answers"));
                if !opened && (shown.contains("asks:")||shown.contains("Which release?")) {
                    opened = true;
                    let ui=window.upgrade().unwrap();
                    cx.app().defer(move |cx|{
                        if choice {
                            key(cx.app(),"ctrl+p");
                            type_text(cx.app(),"Approvals");
                            key(cx.app(),"enter");
                        }else{
                            ui.keymap.dispatch("switchboard.approvals",None);
                        }
                    });
                } else if shown.contains("Question 1 of 1") && enters == 0 {
                    clock.advance(std::time::Duration::from_millis(700));
                    if !tried_empty {
                        tried_empty=true;
                        cx.app().defer(|cx| key(cx.app(),"enter"));
                        return;
                    }
                    assert!(calls.lock().unwrap().answers.is_empty());
                    if !shown.contains(if choice {"Choose an answer first."} else {"Write an answer first."}) { return; }
                    enters += 1;
                    cx.app().defer(move |cx| {
                        if choice {
                            key(cx.app(), "right");
                        } else {
                            type_text(cx.app(), "Maple");
                        }
                        key(cx.app(), "enter");
                    });
                } else if !calls.lock().unwrap().answers.is_empty() {
                    let peer = calls.lock().unwrap();
                    assert_eq!(enters, 1);
                    assert_eq!(peer.answers.len(), 1);
                    let expected = if choice { r#""selectedOptionIds":[7]"# } else { "Maple" };
                    assert!(peer.answers[0].to_string().contains(expected));
                    cx.quit();
                }
            });
        },
    );
}
