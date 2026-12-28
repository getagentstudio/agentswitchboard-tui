use super::ModelDraft;

#[test]
fn a_delayed_catalog_does_not_turn_the_visible_model_into_a_pick() {
    let mut draft = ModelDraft::default();
    assert_eq!(draft.display(Some("a"), |_| true), Some("a"));
    for _ in 0..3 {
        assert_eq!(draft.display(Some("b"), |_| true), Some("b"));
        assert!(draft.picked.is_none());
    }
    assert_eq!(draft.display(Some("b"), |_| true), Some("b"));
    assert!(draft.take_change("a", Some("b")).is_none());
}

#[test]
fn picking_the_previous_model_before_the_store_catches_up_survives_mode_changes() {
    let mut draft = ModelDraft::default();
    draft.display(Some("a"), |_| true);
    draft.display(Some("b"), |_| true);
    draft.pick("a");
    assert_eq!(draft.display(Some("b"), |_| true), Some("a"));
    assert_eq!(draft.display(Some("b"), |id| id == "b"), Some("b"));
    assert_eq!(draft.display(Some("b"), |_| true), Some("a"));
    assert_eq!(draft.take_change("a", Some("b")).as_deref(), Some("a"));
}
