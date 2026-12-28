use super::{
    CliProcessScene, FORTY, ObservationEvents, QUIET, baseline, item_bytes, item_of, message_item,
    router_items, target_json,
};
use serde_json::Value;

async fn independent_observers(count: usize, same: bool) {
    let scene = CliProcessScene::serving().await;
    let mut clients = Vec::new();
    for index in 0..count {
        let name = if same || index % 2 == 0 { FORTY } else { QUIET };
        let mut events = ObservationEvents::open(&scene.socket, target_json(name)).await;
        assert_eq!(
            baseline(&scene, &mut events).await,
            router_items(&scene, name)
        );
        clients.push((name, events));
        scene
            .router
            .wait_for("each observer reached the Router", |seen| {
                seen.calls_of("follow").len() > index
            })
            .await;
    }
    for round in ["first", "after one leaves"] {
        for name in [FORTY, QUIET] {
            if clients.iter().any(|(chat, _)| *chat == name) {
                let order = u64::try_from(router_items(&scene, name).len()).unwrap() + 1;
                scene.router.append(name, message_item(order, round));
            }
        }
        for (name, events) in &mut clients {
            let event = scene
                .bounded("a message on each original watch", events.next())
                .await
                .expect("an app displaced another app");
            assert_eq!(event.name, "item", "{event:?}");
            let order = u64::try_from(router_items(&scene, name).len()).unwrap();
            let expected: Value =
                serde_json::from_str(&item_bytes(&message_item(order, round))).unwrap();
            assert_eq!(item_of(&event), expected);
        }
        assert_eq!(scene.router.snapshot().calls_of("follow").len(), count);
        if round == "first" {
            drop(clients.remove(0));
            scene
                .router
                .wait_for("only the departing observer closes", |seen| {
                    seen.open_follows.len() == count - 1
                })
                .await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_observers_same_chat() {
    independent_observers(2, true).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_observers_different_chats() {
    independent_observers(2, false).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn six_observers_same_chat() {
    independent_observers(6, true).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn six_observers_different_chats() {
    independent_observers(6, false).await;
}
