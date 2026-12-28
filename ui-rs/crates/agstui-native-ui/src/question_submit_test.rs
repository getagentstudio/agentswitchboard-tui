use super::{TabCalls, key, shell, type_text};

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
            ui.app.on_headless_frame(move |cx, frame| {
                let shown = frame.text();
                assert!(!shown.contains("Review answers"));
                if !opened && shown.contains("Review requests") {
                    opened = true;
                    cx.app().defer(move |cx|{
                        if choice {
                            key(cx.app(),"ctrl+p");
                            type_text(cx.app(),"Review requests");
                            key(cx.app(),"enter");
                        }else{
                            crate::shell_schedule::tap_word(cx.app(),"Review requests");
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
