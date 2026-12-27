use super::*;
use serde_json::json;
fn capabilities() -> SessionCapabilities {
    serde_json::from_value(json!({"agentProgram":"claude","state":"loaded","current":{"mode":"plan"},"models":[],"modes":[],"skills":[{"name":"review","description":"Review"}],"commands":[{"name":"diff","description":"Diff"}],"attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},"can":{"changeSettings":{"yes":true},"attach":{"no":"agentCannot"},"findFiles":{"yes":true},"fork":{"yes":true},"compact":{"yes":true}}})).unwrap()
}
#[test]
fn removes_only_the_marked_mention_and_preserves_the_other_occurrence() {
    let caps = capabilities();
    let skill = SkillInput {
        id: "review".into(),
        mention: Some(Mention {
            start: 0,
            end: 7,
            text: "@review".into(),
        }),
    };
    assert_eq!(
        prompt_text("@review check @review".into(), None, &[skill], Some(&caps)).unwrap(),
        "/review check @review"
    );
    assert_eq!(
        prompt_text("today".into(), Some("diff"), &[], Some(&caps)).unwrap(),
        "/diff today"
    );
}
#[test]
fn conflicting_selections_and_stale_mentions_never_become_prompts() {
    let skill = || SkillInput {
        id: "review".into(),
        mention: None,
    };
    let caps = capabilities();
    assert!(prompt_text("go".into(), Some("diff"), &[skill()], Some(&caps)).is_err());
    assert!(prompt_text("go".into(), None, &[skill(), skill()], Some(&caps)).is_err());
    assert!(prompt_text("go".into(), Some("absent"), &[], Some(&caps)).is_err());
    let marked = SkillInput {
        id: "review".into(),
        mention: Some(Mention {
            start: 0,
            end: 2,
            text: "@review".into(),
        }),
    };
    assert!(prompt_text("go".into(), None, &[marked], Some(&caps)).is_err());
}

#[test]
fn repeated_wide_mentions_fail_without_removing_either() {
    let mut caps = capabilities();
    caps.skills[0].name = "確認".into();
    let skill = SkillInput {
        id: "確認".into(),
        mention: Some(Mention {
            start: 0,
            end: 5,
            text: "@確認".into(),
        }),
    };
    assert_eq!(
        prompt_text("@確認 check @確認".into(), None, &[skill], Some(&caps)),
        Err("This mention isn't clear. Remove it and pick it again.")
    );
}
