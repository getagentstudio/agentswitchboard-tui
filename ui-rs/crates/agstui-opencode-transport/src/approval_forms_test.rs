use super::{Answer, answer};
use serde_json::json;

#[test]
fn reject_prefers_short_decline_then_short_abort() {
    for (lasts, fallback, expected) in [
        ("keptUntilChanged", false, None),
        ("notVerified", false, None),
        ("thisSession", true, Some(1)),
        ("notVerified", true, Some(2)),
        ("absent", true, Some(2)),
    ] {
        let mut options =
            vec![json!({"id":1,"effect":"decline","label":"No","lasts":lasts,"allowAlways":false})];
        if lasts == "absent" {
            options.clear();
        }
        if fallback {
            options.push(json!({"id":2,"effect":"abort","label":"Stop","lasts":"thisTurn","allowAlways":false}));
        }
        let item = serde_json::from_value(
            json!({"kind":"providerApproval","requestId":"r","title":"Read","options":options}),
        )
        .unwrap();
        assert_eq!(
            answer(&item, false, &json!({"decision":"reject"})),
            expected.map(|option_id| Answer::Approval { option_id })
        );
    }
}

#[test]
fn bridge_fields_show_the_entire_command_on_one_line() {
    let raw = "# \x1b]foo\nrm -rf ~\n# \x07ok";
    let item = serde_json::from_value(
        json!({"kind":"providerApproval","requestId":"r","title":raw,"subject":raw,"options":[]}),
    )
    .unwrap();
    let (_, row) = super::describe("session", &item);
    for value in [&row["action"], &row["resources"][0]] {
        assert_eq!(value, r"# \x1b]foo\nrm -rf ~\n# \x07ok");
        assert!(!value.as_str().unwrap().contains(['\n', '\x1b']));
    }
}
