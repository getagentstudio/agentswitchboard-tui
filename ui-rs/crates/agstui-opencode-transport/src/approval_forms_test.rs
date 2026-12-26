use super::{form_answer, question_form};
use serde_json::json;

#[test]
fn a_question_form_shows_every_agent_text_whole_on_one_line() {
    let raw = "# \x1b]foo\nrm -rf ~\n# \x07ok";
    let shown = r"# \x1b]foo\nrm -rf ~\n# \x07ok";
    let item = serde_json::from_value(json!({
        "kind":"providerQuestion","requestId":"q","prompt":raw,
        "fields":[{"kind":"singleChoice","fieldId":1,"label":raw,"required":true,
            "options":[{"optionId":1,"label":raw}]}]
    }))
    .unwrap();
    let form = question_form("session", &item).unwrap();
    for value in [
        &form["title"],
        &form["fields"][0]["title"],
        &form["fields"][0]["options"][0]["label"],
    ] {
        assert_eq!(value, shown);
    }
}

#[test]
fn an_approval_has_no_form_and_takes_no_form_answer() {
    let item = serde_json::from_value(json!({
        "kind":"providerApproval","requestId":"r","title":"bash","subject":"make deploy",
        "options":[{"id":1,"effect":"allow","label":"Once","lasts":"thisRequest","allowAlways":false}]
    }))
    .unwrap();
    assert_eq!(question_form("session", &item), None);
    for input in [json!({"answer":{}}), json!({"decision":"once"})] {
        assert_eq!(form_answer(&item, &input), None);
    }
}
