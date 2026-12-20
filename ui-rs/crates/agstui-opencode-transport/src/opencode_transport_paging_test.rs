use super::{Arc, Backend, Ordering, SwitchboardTransport, Value, get, json, send, setup};
use crate::SearchJump;
use agentstudio_gateway_contract::session_read_wire::{DecimalPosition, SearchHitRef};

const PAGE: &str = "session/ses_demo/message";

async fn first_older_page() -> (SwitchboardTransport, Arc<Backend>, String, String) {
    let (t, backend) = setup();
    backend.newest_order.store(10, Ordering::SeqCst);
    get(&t, "session").await;
    assert!(t.open_session("ses_demo").await);
    let head = get(&t, PAGE).await;
    let next = head["cursor"]["next"].as_str().unwrap();
    let older = get(&t, &format!("{PAGE}?cursor={next}")).await;
    assert_eq!(older["data"][1]["id"], "saved:h:item:m7");
    let previous = older["cursor"]["previous"].as_str().unwrap();
    assert_eq!(previous, format!("latest-{next}"));
    (
        t,
        backend,
        older["cursor"]["next"].as_str().unwrap().into(),
        previous.into(),
    )
}

async fn assert_stale(t: &SwitchboardTransport, cursor: &str) {
    let reply = send(t, &format!("{PAGE}?cursor={cursor}"), None).await;
    assert_eq!(reply.status, 409);
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.bytes().await.unwrap()).unwrap(),
        json!({"error":"stale cursor"})
    );
}

#[tokio::test]
async fn issued_reverse_cursor_survives_head_refresh_without_gateway_reads() {
    let (t, backend, _, previous) = first_older_page().await;
    for expected_calls in [2, 3] {
        if expected_calls == 3 {
            get(&t, PAGE).await;
        }
        let newer = get(&t, &format!("{PAGE}?cursor={previous}")).await;
        assert_eq!(
            newer,
            json!({
                "data":[], "cursor":{"next":null,"previous":null}, "newerTrimmed":false
            })
        );
        assert_stale(&t, "latest-bogus").await;
        assert_stale(&t, "bogus").await;
        assert_eq!(backend.page_calls.load(Ordering::SeqCst), expected_calls);
    }
}

#[tokio::test]
async fn retained_boundary_excludes_overlap_and_reuses_rows_already_loaded() {
    for (newest, expected) in [
        (10, vec!["saved:h:item:m6", "saved:h:item:m5"]),
        (11, vec!["saved:h:item:m6"]),
    ] {
        let (t, backend, cursor, _) = first_older_page().await;
        backend.newest_order.store(newest, Ordering::SeqCst);
        get(&t, PAGE).await;
        let path = format!("{PAGE}?cursor={cursor}");
        let page = get(&t, &path).await;
        let ids: Vec<_> = page["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, expected);
        assert_eq!(page["cursor"]["previous"], format!("latest-{cursor}"));
        assert_eq!(page["cursor"]["next"], "1-2-5");
        assert_eq!(get(&t, &path).await, page);
        assert_eq!(backend.page_calls.load(Ordering::SeqCst), 5);
    }
}

#[tokio::test]
async fn attachment_changes_search_and_expired_pins_retire_both_directions() {
    for reset in ["reopen", "around", "through", "expired"] {
        let (t, backend, next, previous) = first_older_page().await;
        match reset {
            "reopen" => {
                t.detach();
                assert!(t.open_session("ses_demo").await);
                assert_stale(&t, &next).await;
                assert_stale(&t, &previous).await;
                get(&t, PAGE).await;
            }
            "expired" => {
                get(&t, PAGE).await;
                backend.expire_pin.store(true, Ordering::SeqCst);
                let response = send(&t, &format!("{PAGE}?cursor={next}"), None).await;
                assert_eq!(response.status, 409);
                assert_eq!(
                    serde_json::from_slice::<Value>(&response.bytes().await.unwrap()).unwrap(),
                    json!({"error":"StartAgain { reason: PinExpired }"})
                );
            }
            _ => {
                let hit = SearchHitRef {
                    history_id: "h".into(),
                    item_id: "m10".into(),
                    place: DecimalPosition(10),
                    revision: DecimalPosition(1),
                };
                let jump = if reset == "around" {
                    SearchJump::Around(hit)
                } else {
                    SearchJump::NewestThroughHit(hit)
                };
                assert!(t.set_jump(&t.listed("ses_demo").unwrap().0, Some(jump)));
                get(&t, PAGE).await;
            }
        }
        let calls = backend.page_calls.load(Ordering::SeqCst);
        assert_stale(&t, &next).await;
        assert_stale(&t, &previous).await;
        assert_eq!(backend.page_calls.load(Ordering::SeqCst), calls);
    }
}

#[tokio::test]
async fn retained_cursor_stops_after_eight_reads_or_exhausted_history() {
    let (t, backend, next, _) = first_older_page().await;
    backend.newest_order.store(26, Ordering::SeqCst);
    get(&t, PAGE).await;
    assert_stale(&t, &next).await;
    assert_eq!(backend.page_calls.load(Ordering::SeqCst), 11);

    let (t, backend, last, _) = first_older_page().await;
    backend.newest_order.store(0, Ordering::SeqCst);
    get(&t, PAGE).await;
    let reads = backend.page_calls.load(Ordering::SeqCst);
    let end = get(&t, &format!("{PAGE}?cursor={last}")).await;
    assert_eq!(end["data"], json!([]));
    assert_eq!(end["cursor"]["previous"], format!("latest-{last}"));
    assert_eq!(end["cursor"]["next"], Value::Null);
    assert_eq!(backend.page_calls.load(Ordering::SeqCst), reads);
}

#[tokio::test]
async fn only_the_last_sixty_four_edges_in_each_direction_remain_valid() {
    let (t, backend) = setup();
    backend.newest_order.store(150, Ordering::SeqCst);
    get(&t, "session").await;
    assert!(t.open_session("ses_demo").await);
    let mut page = get(&t, PAGE).await;
    let mut older = Vec::new();
    let mut newer = Vec::new();
    for _ in 0..65 {
        let cursor = page["cursor"]["next"].as_str().unwrap().to_owned();
        page = get(&t, &format!("{PAGE}?cursor={cursor}")).await;
        older.push(cursor);
        newer.push(page["cursor"]["previous"].as_str().unwrap().to_owned());
    }
    assert_stale(&t, &older[1]).await;
    assert_stale(&t, &newer[0]).await;
    let reverse = get(&t, &format!("{PAGE}?cursor={}", newer[1])).await;
    assert_eq!(reverse["data"], json!([]));
    let cached = get(&t, &format!("{PAGE}?cursor={}", older[2])).await;
    assert_eq!(cached["data"][0]["id"], "saved:h:item:m144");
    assert_eq!(backend.page_calls.load(Ordering::SeqCst), 66);
}

#[tokio::test]
async fn stream_reset_retires_edges_and_revocation_refuses_access() {
    use agentstudio_gateway_contract::observation_records::{EndReason, SessionObservation};
    use futures_util::{StreamExt, stream};

    for reason in [EndReason::StartAgain, EndReason::NotAdmitted] {
        let (t, backend, next, previous) = first_older_page().await;
        *backend.observation.lock().unwrap() =
            Some(stream::iter([Ok(SessionObservation::Ended(reason))]).boxed());
        let mut events = send(&t, "event", None).await;
        super::event(&mut events, "server.connected").await;
        super::event(&mut events, "switchboard.observation.ended").await;
        for cursor in [&next, &previous] {
            if reason == EndReason::NotAdmitted {
                let response = send(&t, &format!("{PAGE}?cursor={cursor}"), None).await;
                assert_eq!(response.status, 403);
            } else {
                assert_stale(&t, cursor).await;
            }
        }
        assert_eq!(backend.page_calls.load(Ordering::SeqCst), 2);
    }
}
