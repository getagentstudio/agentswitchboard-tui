use super::ModelDraft;

#[test]
fn a_delayed_catalog_does_not_turn_the_visible_model_into_a_pick() {
    let mut draft = ModelDraft::default();
    assert_eq!(draft.observe("code", "a", Some("a")), "a");
    for _ in 0..3 {
        assert_eq!(draft.observe("code", "a", Some("b")), "b");
        assert!(draft.picked.is_none());
    }
    assert_eq!(draft.observe("code", "b", Some("b")), "b");
    assert!(draft.take_change("a", Some("b")).is_none());
}

#[test]
fn picking_the_previous_model_before_the_store_catches_up_survives_mode_changes() {
    let mut draft = ModelDraft::default();
    draft.observe("code", "a", Some("a"));
    draft.observe("code", "b", Some("b"));
    assert_eq!(draft.observe("code", "a", Some("b")), "a");
    assert_eq!(draft.observe("plan", "b", Some("b")), "a");
    assert_eq!(draft.take_change("a", Some("b")).as_deref(), Some("a"));
}
