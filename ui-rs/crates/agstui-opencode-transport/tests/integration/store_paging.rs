use crate::relay_fixture::Fixture;
use adapter_api::generated::SessionID;
use agentstudio_test_support::ManualLinkClock;
use agstui_opencode_transport::{ProjectionStoreBridge, SwitchboardTransport};
use agstui_projection::ProjectionLimits;
use std::sync::{Arc, atomic::Ordering};

#[tokio::test]
async fn fifty_pages_are_contiguous_bounded_and_evicted_on_switch() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let fixture = Fixture::start().await;
            let limits =
                ProjectionLimits::new(400, 4 * 1024 * 1024, 100, 400 * 1024, 600, 256 * 1024)
                    .unwrap();
            let transport = Arc::new(
                SwitchboardTransport::new(
                    fixture.backend.clone(),
                    Arc::new(ManualLinkClock::new()),
                    Arc::new(|| panic!("unexpected command")),
                    limits,
                )
                .unwrap(),
            );
            let mut bridge = ProjectionStoreBridge::local(transport.clone()).unwrap();
            let listed = bridge
                .data()
                .client()
                .session_list(&Default::default())
                .await
                .unwrap();
            assert_eq!(listed.data.len(), 2);
            let id = SessionID::from("ses_one");
            bridge.open(id.clone()).await.unwrap();
            for page in 1..=50 {
                if page > 1 {
                    bridge.older(0..20).await.unwrap()
                }
                assert_eq!(fixture.pages.load(Ordering::SeqCst), page);
                let first = 5001 - page * 100;
                let count = (page * 100).min(400);
                bridge.data().read(|state| {
                    let rows = state.messages(&id);
                    assert_eq!(rows.len(), count, "store page {page}");
                    for (offset, row) in rows.iter().enumerate() {
                        assert_eq!(row.id(), format!("saved:book:item:m{}", first + offset));
                    }
                });
                assert_eq!(
                    transport.with_projection(|p| p.messages().len()),
                    Some(count)
                );
            }
            use agentstudio_gateway_contract::session_read_wire::{DecimalPosition, SearchHitRef};
            use agstui_opencode_transport::SearchJump;
            let hit = SearchHitRef {
                history_id: "book".into(),
                item_id: "m2500".into(),
                place: DecimalPosition(2500),
                revision: DecimalPosition(1),
            };
            bridge.jump(SearchJump::Around(hit.clone())).await.unwrap();
            assert_eq!(
                bridge.data().state().messages(&id)[49].id(),
                "saved:book:item:m2500"
            );
            assert_eq!(fixture.pages.load(Ordering::SeqCst), 51);
            bridge
                .jump(SearchJump::NewestThroughHit(hit))
                .await
                .unwrap();
            assert_eq!(
                bridge.data().state().messages(&id)[0].id(),
                "saved:book:item:m2500"
            );
            assert_eq!(fixture.pages.load(Ordering::SeqCst), 52);
            let other = SessionID::from("ses_two");
            bridge.open(other.clone()).await.unwrap();
            assert_eq!(bridge.data().state().messages(&id).len(), 0);
            assert_eq!(bridge.data().state().messages(&other).len(), 100);
            bridge.detach();
            assert_eq!(bridge.data().state().messages(&other).len(), 0);
            assert!(transport.with_projection(|_| ()).is_none());
            drop(bridge);
            drop(transport);
            fixture.shutdown().await;
        })
        .await;
}
