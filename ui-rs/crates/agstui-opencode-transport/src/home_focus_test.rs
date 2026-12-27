use super::{Backend, Ordering, get, setup, setup_with_backend};

#[tokio::test]
async fn home_rejects_the_neighbours_late_focus_reply() {
    let (transport, backend) = setup_with_backend(Backend {
        release_focus: Some(Default::default()),
        ..Default::default()
    });
    get(&transport, "session").await;
    let mut focus = Box::pin(transport.open_session("ses_demo"));
    assert!(futures_util::poll!(&mut focus).is_pending());
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 1);
    transport.show_home();
    let mut ready = Box::pin(transport.wait_for_home());
    assert!(futures_util::poll!(&mut ready).is_pending());
    backend.release_focus.as_ref().unwrap().notify_one();
    assert!(!focus.await, "a late answer took focus from Home");
    assert!(matches!(
        futures_util::poll!(&mut ready),
        std::task::Poll::Ready(true)
    ));
    assert!(transport.home_is_current());
    assert!(transport.with_driving_core(|core| core.active_focus().is_none()));
}

#[tokio::test]
async fn home_supersedes_a_neighbour_waiting_to_request_focus() {
    let (transport, backend) = setup();
    get(&transport, "session").await;
    let navigation = transport.begin_focus_navigation("ses_demo");
    transport.show_home();
    assert!(
        !transport
            .open_session_with_navigation("ses_demo", navigation)
            .await
    );
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 0);
    assert!(transport.home_is_current());
}
