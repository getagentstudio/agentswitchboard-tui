use super::*;

fn reading(order: u64, turn: Option<&str>, metric: &str, amount: Value) -> RawRouterItem {
    let mut item = json!({"id":format!("usage{order}"),"order":order.to_string(),"firstSeenAtMs":10,
        "body":{"kind":"session","body":{"kind":"usage","reading":{"scope":"session","metric":{"kind":metric},"amount":amount}}}});
    if let Some(turn) = turn {
        item["turn"] = turn.into();
    }
    serde_json::from_value(item).unwrap()
}

fn context(order: u64, turn: Option<&str>, value: u64) -> RawRouterItem {
    reading(
        order,
        turn,
        "contextUsed",
        json!({"kind":"count","value":value.to_string(),"capacity":"200000"}),
    )
}

pub(super) async fn check_provider_report(turn: Option<&str>, late: bool) {
    let mut items = vec![
        context(2, turn, 26345),
        reading(
            3,
            turn,
            "cost",
            json!({"kind":"money","amount":"0.125","currency":"USD"}),
        ),
    ];
    let order = if late { 1 } else { 4 };
    let mut answer: Value =
        serde_json::from_str(message_item(order, Some(1), "answer").as_str()).unwrap();
    if let Some(turn) = turn {
        answer["turn"] = turn.into();
    }
    let answer = serde_json::from_value(answer).unwrap();
    items.insert(if late { 0 } else { 2 }, answer);
    let observations = (61..)
        .zip(items)
        .map(|(seq, item)| live_item(seq, item))
        .collect();
    let (transport, mut events) = observe_loaded_page(vec![], observations).await;
    let mut step = None;
    let mut updated = false;
    while let Some(Some(chunk)) = events.body.next().now_or_never() {
        let bytes = chunk.unwrap();
        let raw = std::str::from_utf8(&bytes)
            .unwrap()
            .strip_prefix("data: ")
            .unwrap();
        let value: Value = serde_json::from_str(raw).unwrap();
        match value["type"].as_str() {
            Some("session.step.ended") => {
                serde_json::from_str::<V2Event>(raw).unwrap();
                step = Some(value["data"].clone());
            }
            Some("model.updated") => {
                serde_json::from_str::<V2Event>(raw).unwrap();
                updated = true;
            }
            _ => {}
        }
    }
    let info = get(&transport, "session/ses_demo").await;
    let row = get(&transport, &format!("{PAGE}/saved%3Ah%3Agroup%3Ag1")).await;
    let step = step.unwrap();
    assert_eq!(step["assistantMessageID"], row["data"]["id"]);
    for value in [&info["data"], &row["data"], &step] {
        assert_eq!(
            value["tokens"],
            json!({"input":26345,"output":0,"reasoning":0,"cache":{"read":0,"write":0}}),
            "{value}"
        );
        assert_eq!(value["cost"], 0.125);
    }
    let catalog = get(&transport, "model").await;
    assert!(
        catalog["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == row["data"]["model"]["id"] && m["limit"]["context"] == 200000)
    );
    assert!(updated);
}

#[tokio::test]
async fn zero_session_context_is_absent_and_categories_override_context() {
    for breakdown in [false, true] {
        let mut events = vec![live_item(
            61,
            context(1, None, if breakdown { 26345 } else { 0 }),
        )];
        if breakdown {
            events.push(live_item(
                62,
                reading(
                    2,
                    None,
                    "outputTokens",
                    json!({"kind":"count","value":"42"}),
                ),
            ));
        }
        events.push(live_item(
            if breakdown { 63 } else { 62 },
            message_item(3, Some(3), "answer"),
        ));
        let (transport, mut stream) = observe_loaded_page(vec![], events).await;
        while let Some(Some(frame)) = stream.body.next().now_or_never() {
            frame.unwrap();
        }
        let row = get(&transport, &format!("{PAGE}/saved%3Ah%3Agroup%3Ag3")).await;
        assert_eq!(row["data"]["type"], "assistant");
        if breakdown {
            assert_eq!(
                row["data"]["tokens"],
                json!({"input":0,"output":42,"reasoning":0,"cache":{"read":0,"write":0}})
            );
        } else {
            assert!(row["data"].get("tokens").is_none());
        }
    }
}

#[tokio::test]
async fn late_session_usage_updates_the_existing_store_message_without_reload() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (transport, backend) = setup();
            let transport = Arc::new(transport);
            let mut bridge = crate::ProjectionStoreBridge::local(transport.clone()).unwrap();
            assert!(transport.refresh_sessions().await);
            let id = adapter_api::generated::SessionID::from("ses_demo");
            bridge.open(id.clone()).await.unwrap();
            let observations = [
                live_item(1, message_item(1, Some(1), "answer")),
                live_item(2, context(2, None, 26345)),
                live_item(
                    3,
                    reading(
                        3,
                        None,
                        "cost",
                        json!({"kind":"money","amount":"0.125","currency":"USD"}),
                    ),
                ),
            ];
            *backend.observation.lock().unwrap() = Some(
                stream::iter(observations.into_iter().map(Ok))
                    .chain(stream::pending())
                    .boxed(),
            );
            let mut events = send(&transport, "event", None).await;
            event(&mut events, "server.connected").await;
            let data = bridge.data();
            apply_ready_frames(data, &mut events);
            let state = data.state();
            let Some(SessionMessageInfo::Assistant(answer)) =
                state.message(&id, "saved:h:group:g1")
            else {
                panic!("missing live answer")
            };
            assert_eq!(answer.tokens.as_ref().unwrap().input, 26345.0);
            assert_eq!(answer.cost, Some(0.125));
            assert_eq!(answer.content.len(), 1);
            assert_eq!(backend.page_calls.load(Ordering::SeqCst), 1);
        })
        .await;
}
