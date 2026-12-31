use super::{Arc, EndReason, Event, answer, follow, open, setup};

#[tokio::test]
async fn a_new_router_run_explains_a_vanished_request_only_when_the_turn_stopped() {
    for (run, running, expected) in [
        ("first", false, false),
        ("second", false, true),
        ("second", true, false),
    ] {
        let (source, b) = setup();
        *b.router_run.lock().unwrap() = Some("first".into());
        open(&source).await;
        let target = source.lock().focused.clone().unwrap();
        let generation = source.lock().generation;
        b.approval_replies
            .lock()
            .unwrap()
            .push_back(Some(answer(true)));
        source
            .apply_event(generation, Event::Ended(EndReason::Lost))
            .unwrap();
        let (_tx, mut stream) = follow(true);
        source
            .restore_follow(generation, &target, &mut stream, &Arc::default(), None)
            .await
            .unwrap();
        assert_eq!(
            source
                .lock()
                .core
                .approvals(&target)
                .unwrap()
                .fresh_items()
                .unwrap()
                .len(),
            1
        );
        source
            .apply_event(generation, Event::Ended(EndReason::Lost))
            .unwrap();
        *b.router_run.lock().unwrap() = Some(run.into());
        b.approval_replies
            .lock()
            .unwrap()
            .push_back(Some(answer(false)));
        let (_tx, mut stream) = follow(running);
        source
            .restore_follow(generation, &target, &mut stream, &Arc::default(), None)
            .await
            .unwrap();
        assert_eq!(
            source.recovery_notice().as_deref()
                == Some("The Router was restarted. This command stopped; ask again."),
            expected
        );
    }
}
