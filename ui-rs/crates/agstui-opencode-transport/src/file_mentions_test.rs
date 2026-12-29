use crate::{
    Fd3GatewayBackend, Fd3HttpClient, Fd3MuxClient,
    opencode_transport::tests::{open, send, setup},
};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn skill_submission_has_a_stream_even_when_every_prefix_is_still_waiting() {
    let (mut client, _) = setup();
    open(&client).await;
    let (io, _peer) = tokio::io::duplex(65536);
    let (mux, _driver) = Fd3MuxClient::new(io);
    // Follow and an outstanding approval lookup share this same FD.
    let _follow = mux.request(&[]).await.unwrap();
    let _approval = mux.request(&[]).await.unwrap();
    client.backend = Arc::new(Fd3GatewayBackend::new(Arc::new(Fd3HttpClient::new(mux))));
    let paths = ["", "a", "au", "aud", "audi", "audit"].map(|term| format!("fs/find?query={term}"));
    let mut searches: Vec<_> = paths
        .iter()
        .map(|path| Box::pin(send(&client, path, None)))
        .collect();
    for search in &mut searches {
        assert!(futures_util::poll!(search.as_mut()).is_pending());
    }
    for search in searches.iter_mut().take(5) {
        assert_eq!(search.await.status, 200);
    }
    assert!(futures_util::poll!(searches.last_mut().unwrap().as_mut()).is_pending());
    let mut submit = std::pin::pin!(send(
        &client,
        "session/ses_demo/prompt",
        Some(json!({"text":"/audit check"}))
    ));
    assert!(
        futures_util::poll!(&mut submit).is_pending(),
        "refused before the relay read a byte"
    );
}
