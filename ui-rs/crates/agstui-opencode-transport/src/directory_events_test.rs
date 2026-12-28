use super::*;
#[tokio::test]
async fn directory_refresh_does_not_lose_a_turn() {
    let (source, _) = setup_with_backend(Backend {
        extra_sessions: 83,
        ..Default::default()
    });
    let mut rx = source.events.subscribe();
    source.emit(
        "session.execution.succeeded",
        serde_json::json!({"sessionID":"ses_demo"}),
    );
    assert!(source.refresh_sessions().await);
    assert!(
        String::from_utf8_lossy(&rx.try_recv().unwrap()).contains("session.execution.succeeded")
    );
    assert!(String::from_utf8_lossy(&rx.try_recv().unwrap()).contains("ses_83"));
    assert!(rx.is_empty());
}
#[tokio::test]
async fn lag_reloads_the_current_view_without_a_reconnect() {
    let (source, b) = setup_with_backend(Backend {
        observation: std::sync::Mutex::new(Some(futures_util::stream::pending().boxed())),
        ..Default::default()
    });
    open(&source).await;
    let mut events = send(&source, "event", None).await;
    event(&mut events, "server.connected").await;
    for i in 0..70 {
        source.emit("session.text.delta", serde_json::json!({"delta":i}));
    }
    let lag = event(&mut events, "switchboard.events.lagged").await;
    assert_eq!(lag["data"]["skipped"], 6);
    assert!(source.connection().live());
    assert!(source.take_history_replacement("ses_demo"));
    assert!(b.observation.lock().unwrap().is_none());
}

#[tokio::test]
async fn renamed_directory_still_fits_in_one_update() {
    let (source, _) = setup_with_backend(Backend {
        extra_sessions: 83,
        ..Default::default()
    });
    assert!(source.refresh_sessions().await);
    let rx = source.events.subscribe();
    let mut state = source.lock();
    let agstui_driving_core::SessionListViewState::Loaded { sessions, .. } =
        state.core.session_list()
    else {
        panic!()
    };
    let mut list = sessions.clone();
    for row in &mut list {
        row.title = "Replacement".to_owned();
    }
    source.name_list(&mut state, &mut list);
    assert!(rx.is_empty());
}
#[tokio::test]
async fn recovery_invalidates_already_completed_reads() {
    tokio::task::LocalSet::new().run_until(async {
    let (source,b)=setup();
    b.newest_order.store(2,Ordering::SeqCst);
    let source=Arc::new(source);
    assert!(source.refresh_sessions().await);
    let mut bridge=crate::ProjectionStoreBridge::local(source.clone()).unwrap();
    bridge.open("ses_demo".into()).await.unwrap();
    let store=bridge.data();
    store.set_online(true);
    let location=store.read(|s|s.default_location().clone());
    let id="ses_demo".into();
    let generation=source.lock().generation;
    source.apply_event(generation,agentstudio_gateway_contract::observation_records::SessionObservation::SnapshotEnd(agentstudio_gateway_contract::observation_records::Cursor{epoch:9,sequence:1})).unwrap();
    store.form_sync(&location).await.unwrap();
    store.pending_sync(&id).await.unwrap();
    let before=b.approval_calls.load(Ordering::SeqCst);
    assert!(before>0);
    source.store_lagged();
    source.restore_store(store,"ses_demo",true);
    store.form_sync(&location).await.unwrap();
    assert!(b.approval_calls.load(Ordering::SeqCst)>before);
    assert_eq!(store.read(|s|s.status(&id)),opencode_store::SessionStatus::Running);
    }).await;
}
