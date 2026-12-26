use super::{ProjectedInputValue as Input, recorded_input};
use crate::SanitizedText;

fn input(value: &str) -> Input {
    recorded_input(&format!(
        r#"{{"id":"i","body":{{"kind":"assistant","body":{{"kind":"toolCall","call":{{"action":{{"kind":"other","input":{{"kind":"value","value":{value}}}}}}}}}}}}}"#
    ))
    .unwrap()
}

/// Catches a number read through a float or any fixed-width integer.
#[test]
fn a_number_keeps_its_recorded_digits() {
    for digits in [
        "0",
        "-7",
        "9007199254740991",
        "9007199254740993",
        "18446744073709551615",
        "123456789012345678901234567890",
        "0.10",
        "1E+2",
        "-0.0",
    ] {
        assert_eq!(input(digits), Input::Number(digits.into()));
        assert_eq!(
            input(&format!(r#"{{"at":[{digits}]}}"#)),
            Input::Fields(vec![(
                SanitizedText::sanitize("at"),
                Input::List(vec![Input::Number(digits.into())])
            )])
        );
    }
}

/// Catches fields sorted by name, and control sequences that survive in a name or a value.
#[test]
fn fields_keep_their_order_and_every_text_is_sanitized() {
    let text = |value: &str| Input::Text(SanitizedText::sanitize(value));
    assert_eq!(
        input(r#"{"z\u001b[31m":"red\u001b[0m\u202e","a":[true,null,{"b":"c"}]}"#),
        Input::Fields(vec![
            (SanitizedText::sanitize("z"), text("red")),
            (
                SanitizedText::sanitize("a"),
                Input::List(vec![
                    Input::Bool(true),
                    Input::Null,
                    Input::Fields(vec![(SanitizedText::sanitize("b"), text("c"))]),
                ])
            ),
        ])
    );
}
