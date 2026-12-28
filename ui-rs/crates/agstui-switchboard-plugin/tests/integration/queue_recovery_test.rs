use super::*;

#[test]
fn covered_pull_back_waits_for_a_confirmed_editor_write() {
    for hidden in [false, true] {
        let mut pull = PendingPullBack::submit();
        pull.host.editor_hidden.set(hidden);
        pull.host.discard_edit.set(!hidden);
        pull.confirm(Origin::Submit);
        pull.reply(Ok(
            json!({"data":{"command_id":PULL_ID,"text":"full draft"}}),
        ));
        pull.wake();
        assert!(pull.host.edits.borrow().is_empty());
        pull.host.editor_hidden.set(false);
        pull.host.discard_edit.set(false);
        pull.wake();
        pull.wake();
        assert_eq!(*pull.host.edits.borrow(), ["full draft"]);
        assert_eq!(pull.host.composer.borrow().as_deref(), Some("full draft"));
        pull.registry.dispose(Some(&pull.host));
    }
}

#[test]
fn occupied_composer_keeps_the_pull_back_offered_until_the_editor_is_free() {
    let mut pull = PendingPullBack::submit();
    pull.host.composer.replace(Some("typing".into()));
    pull.confirm(Origin::Submit);
    pull.refresh_status_before_wake();
    assert_eq!(pull.host.command(&pull.registry, RESTORE), Handled::Consume);
    assert!(pull.host.edits.borrow().is_empty());
    assert_eq!(pull.host.composer.borrow().as_deref(), Some("typing"));
    assert!(pull.host.command_enabled(RESTORE));
    pull.host.composer.take();
    pull.wake();
    assert_eq!(*pull.host.edits.borrow(), ["full draft"]);
    assert!(!pull.host.command_enabled(RESTORE));
    assert_eq!(pull.invoke_restore(), Handled::Pass);
    pull.wake();
    pull.reply(Ok(
        json!({"data":{"command_id":PULL_ID,"text":"full draft"}}),
    ));
    assert_eq!(*pull.host.edits.borrow(), ["full draft"]);
    pull.registry.dispose(Some(&pull.host));
}

#[test]
fn acknowledged_pull_back_is_neither_missing_nor_offered_again() {
    use agstui_driving_core::writing_book::Destination;
    let mut pull = PendingPullBack::submit();
    pull.confirm(Origin::Submit);
    let dest = Destination::Chat(pull.owner.clone());
    let mut core = pull.core.lock().unwrap();
    let book = core.writing_mut();
    let rev = book
        .offer(dest.clone(), PULL_ID.into(), "full draft".into(), None)
        .unwrap();
    assert!(book.confirm(&dest, rev, "full draft"));
    drop(core);
    pull.host.toasts.replace(Some(vec![]));
    pull.wake();
    assert!(pull.host.toasts.borrow().as_ref().unwrap().is_empty());
    assert!(pull.host.edits.borrow().is_empty());
    assert!(!pull.host.command_enabled(RESTORE));
    pull.registry.dispose(Some(&pull.host));
}
