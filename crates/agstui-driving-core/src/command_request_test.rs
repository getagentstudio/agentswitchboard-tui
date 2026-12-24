use super::*;
use serde_json::json;

#[test]
fn long_session_actions_leave_five_seconds_of_transport_slack() {
    use crate::backend_port::LONG_COMMAND_CLIENT_BUDGET;
    use agentstudio_link_core::command_call_machine::LONG_COMMAND_GATEWAY_BUDGET;
    assert_eq!(LONG_COMMAND_GATEWAY_BUDGET.as_secs(), 65);
    assert_eq!(LONG_COMMAND_CLIENT_BUDGET.as_secs(), 70);
    assert!(LONG_COMMAND_CLIENT_BUDGET > LONG_COMMAND_GATEWAY_BUDGET);
}

#[test]
fn side_question_rejects_carriage_return_but_accepts_line_feed_and_tab() {
    let parse = |question: &str| {
        let wire = json!({"requestId":"request","action":{"kind":"sideChat","question":question}});
        ValidatedCommandRequest::parse(serde_json::from_value(wire).unwrap())
    };
    assert_eq!(
        parse("before\rafter"),
        Err(CommandValidationError::InvalidSessionAction)
    );
    assert!(parse("before\nafter\tmore").is_ok());
}

#[test]
fn session_commands_reject_extra_fields_and_bound_the_question_and_thread() {
    let accepts = |action: Value| {
        let wire = json!({"requestId":"request","action":action});
        ValidatedCommandRequest::parse(serde_json::from_value(wire).unwrap()).is_ok()
    };
    for action in ["compactSession", "closeSession", "archiveSession"] {
        assert!(accepts(json!({"kind":action})));
        assert!(!accepts(json!({"kind":action, "question":"unexpected"})));
    }
    let question = |text: &str| json!({"kind":"sideChat","question":text});
    assert!(accepts(question(&"é".repeat(16384))));
    assert!(accepts(question("a\nb\tc")));
    for byte in 0..=31u8 {
        assert_eq!(
            accepts(question(&format!("a{}b", char::from(byte)))),
            matches!(byte, 9 | 10)
        );
    }
    for text in ["", " ", "a\x7fb", "a\0b", &"é".repeat(16385)] {
        assert!(!accepts(question(text)));
    }
    assert!(!accepts(json!({"kind":"sideChat"})));
    assert!(!accepts(json!({"kind":"closeSideChat"})));
    for mut action in [question("hello"), json!({"kind":"closeSideChat"})] {
        for id in [
            json!(""),
            json!(" "),
            json!("bad\t"),
            json!("bad id"),
            json!("é".repeat(129)),
            json!(null),
            json!(7),
        ] {
            action["sideChatId"] = id;
            assert!(!accepts(action.clone()));
        }
        action["sideChatId"] = json!("é".repeat(128));
        assert!(accepts(action.clone()));
        action["extra"] = json!(true);
        assert!(!accepts(action));
    }
}
