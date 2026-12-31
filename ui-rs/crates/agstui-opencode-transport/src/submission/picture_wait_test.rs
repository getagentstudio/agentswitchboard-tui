use super::{
    Duration, Ordering, PROMPT, PictureStart, Poll, SessionChoicesState, picture, picture_denied,
    send,
};

async fn assert_read_resumes(start: &PictureStart, reads: usize) {
    start.counts(reads, 0, 0);
    let retry = {
        let mut screen = start.client.lock();
        assert_eq!(
            screen.selection.choices.state(),
            SessionChoicesState::AdmissionPending(1)
        );
        screen
            .selection
            .choices_retry
            .take()
            .expect("background read was not resumed")
    };
    start.allow_images();
    start.clock.advance(Duration::from_millis(999));
    tokio::task::yield_now().await;
    start.counts(reads, 0, 0);
    start.clock.advance(Duration::from_millis(1));
    retry.await.unwrap();
    start.counts(reads + 1, 0, 0);
    let screen = start.client.lock();
    assert_eq!(
        screen.selection.choices.state(),
        SessionChoicesState::Loaded
    );
    assert_eq!(
        screen.selection.current.as_ref().unwrap().0.session_id,
        "ses_1"
    );
}

enum CancelAt {
    Delay,
    InFlight,
    HeldDraft,
}

async fn cancel_picture(at: CancelAt) {
    let start = PictureStart::open(true, true).await;
    let _ready = matches!(at, CancelAt::HeldDraft).then(|| {
        let ready = start.client.hold_for_draft("ses_1".into());
        ready.send_replace(true);
        ready
    });
    let mut submit = std::pin::pin!(send(&start.client, PROMPT, Some(picture())));
    assert!(futures_util::poll!(&mut submit).is_pending());
    let reads = if matches!(at, CancelAt::InFlight) {
        start.peer.stall_catalog.store(true, Ordering::SeqCst);
        start.clock.advance(Duration::from_millis(150));
        assert!(futures_util::poll!(&mut submit).is_pending());
        start.counts(2, 0, 0);
        2
    } else {
        1
    };
    assert!(start.client.cancel_upload());
    let Poll::Ready(response) = futures_util::poll!(&mut submit) else {
        panic!("cancel needed a clock advance or an RPC reply")
    };
    picture_denied(response, crate::UPLOAD_CANCELLED).await;
    start.peer.stall_catalog.store(false, Ordering::SeqCst);
    assert_read_resumes(&start, reads).await;
    assert!(!start.client.cancel_upload());
}

#[tokio::test]
async fn cancel_during_first_delay_preserves_background_read() {
    cancel_picture(CancelAt::Delay).await;
}

#[tokio::test]
async fn cancel_interrupts_in_flight_capabilities() {
    cancel_picture(CancelAt::InFlight).await;
}

#[tokio::test]
async fn cancelling_a_held_draft_restores_the_background_read() {
    cancel_picture(CancelAt::HeldDraft).await;
}

#[tokio::test]
async fn replacing_the_held_draft_cancels_only_the_old_wait() {
    let start = PictureStart::open(true, true).await;
    let ready = start.client.hold_for_draft("ses_1".into());
    ready.send_replace(true);
    let mut submit = std::pin::pin!(send(&start.client, PROMPT, Some(picture())));
    assert!(futures_util::poll!(&mut submit).is_pending());
    let replacement = start.client.hold_for_draft("ses_1".into());
    start.clock.advance(Duration::from_millis(150));
    let Poll::Ready(response) = futures_util::poll!(&mut submit) else {
        panic!("wait survived draft replacement")
    };
    picture_denied(response, crate::UPLOAD_CANCELLED).await;
    assert_read_resumes(&start, 1).await;
    assert!(replacement.send(true).is_ok());
    assert!(start.client.cancel_upload());
}

#[tokio::test]
async fn dropping_a_picture_wait_returns_the_read_to_the_focused_chat() {
    let start = PictureStart::open(true, true).await;
    {
        let mut submit = std::pin::pin!(send(&start.client, PROMPT, Some(picture())));
        assert!(futures_util::poll!(&mut submit).is_pending());
        assert!(start.client.lock().selection.choices_retry.is_none());
    }
    assert!(!start.client.cancel_upload());
    assert_read_resumes(&start, 1).await;
}
