use super::{ApprovalListState, NAME, Offer, PluginAction, tests::fixture_for};
use crate::fixture::{Fixture, text};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::{Hegel, generators as draw};
use serde_json::json;
use std::sync::atomic::Ordering;

fn offer(id: &str) -> Offer {
    serde_json::from_value(json!({"kind":"providerApproval","requestId":id,"title":format!("Read {id}"),
        "options":[{"id":1,"effect":"allow","label":"Once","lasts":"thisRequest","allowAlways":false},
        {"id":2,"effect":"decline","label":"No","lasts":"thisRequest","allowAlways":false}]})).unwrap()
}
fn replace(f: &Fixture, items: Vec<Offer>) {
    let mut snap = f.screen.lock().unwrap();
    let slot = snap.active.as_mut().unwrap().approvals.as_mut().unwrap();
    slot.latest_generation += 1;
    slot.state = ApprovalListState::Ready {
        generation: slot.latest_generation,
        items: items.into(),
    };
}
#[test]
fn prose_and_decisions_across_empty_and_replaced_requests() {
    let mut reach = ReachTracker::new(&[
        "empty",
        "new",
        "replaced",
        "unseen",
        "early",
        "typing",
        "refresh",
        "decided",
        "failed",
        "draft",
        "changed",
        "withdrawn pending",
    ]);
    let mut counts = [0usize; 12];
    Hegel::new(|case|{
        let empty=case.draw(draw::booleans());
        let replace_offer=case.draw(draw::booleans());
        let failed=case.draw(draw::booleans());
        let age=case.draw(draw::integers::<u64>().max_value(1400));
        let choice=if case.draw(draw::booleans()){"once"}else{"decline"};
        let fixture=fixture_for(offer("first"));
        let mut mark=|n:usize,label:&'static str|{counts[n]+=1;reach.mark(label);};
        if empty{
            replace(&fixture,vec![]);
            fixture.view_now(NAME,(80,30));
            replace(&fixture,vec![offer("first")]);
            mark(0,"empty");
        }
        fixture.tap_and_confirm(NAME,choice);
        assert!(fixture.actions.try_recv().is_err());
        mark(3,"unseen");
        assert!(text(&fixture.view_now(NAME,(80,30))).contains("Read first"));
        mark(1,"new");
        let current=if replace_offer{
            fixture.now.fetch_add(800,Ordering::SeqCst);
            replace(&fixture,vec![offer("next")]);
            fixture.tap_and_confirm(NAME,choice);
            assert!(fixture.actions.try_recv().is_err());

            assert!(text(&fixture.view_now(NAME,(80,30))).contains("Read next"));
            mark(2,"replaced");
            "next"
        }else{"first"};
        let mut visible=offer(current);
        if case.draw(draw::booleans()){
            fixture.now.fetch_add(700,Ordering::SeqCst);
            if let Offer::ProviderApproval{title,..}=&mut visible{*title="New terms".into();}
            replace(&fixture,vec![visible.clone()]);
            fixture.view_now(NAME,(80,30));
            mark(10,"changed");
        }
        let case_slow=case.draw(draw::booleans());
        let interrupt=|f:&Fixture|{
            let mut snap=f.screen.lock().unwrap();
            let session=snap.active.as_mut().unwrap();
            session.approvals_slow=case_slow;
            let slot=session.approvals.as_mut().unwrap();
            slot.latest_generation+=1;
            if failed{slot.state=ApprovalListState::Unavailable{approvals_unreadable_since_ms:None,generation:slot.latest_generation,reason:"offline".into()};}
        };
        interrupt(&fixture);
        if failed{mark(8,"failed")}else{mark(6,"refresh")}
        let frame=text(&fixture.view_now(NAME,(80,30)));
        assert!(frame.contains("New terms")||frame.contains("Read "));
        for c in ["d","o"," ","a"]{
            fixture.event(NAME,json!({"type":"key","key":c,"text":c}));
            assert!(fixture.actions.try_recv().is_err());
        }
        mark(5,"typing");
        replace(&fixture,vec![visible]);
        fixture.screen.lock().unwrap().active.as_mut().unwrap().approvals_slow=false;
        fixture.view_now(NAME,(80,30));
        fixture.now.fetch_add(age,Ordering::SeqCst);
        if age<700{
            fixture.tap_and_confirm(NAME,choice);
            assert!(fixture.actions.try_recv().is_err());
            mark(4,"early");
            fixture.now.fetch_add(700-age,Ordering::SeqCst);
        }
        fixture.tap_and_confirm(NAME,choice);
        let Ok(PluginAction::Decide{key,answer})=fixture.actions.try_recv() else{panic!("missing decision")};
        assert_eq!(key.request_id,current);
        mark(7,"decided");
        if case.draw(draw::booleans()){
            let mut snap=fixture.screen.lock().unwrap();
            let session=snap.active.as_mut().unwrap();
            session.pending.push(agstui_driving_core::PendingDecision{
                key,answer,
                operation_id:"unconfirmed".into(),attempt:1,in_flight:false,last_error:Some("unavailable".into()),
            });
            drop(snap);
            assert!(text(&fixture.view_now(NAME,(80,30))).contains("Retry decision"));
            replace(&fixture,vec![offer("replacement")]);
            let next=text(&fixture.view_now(NAME,(80,30)));
            assert!(next.contains("Read replacement")&&next.contains("Your answer to the last request isn't confirmed.")&&!next.contains("Retry decision"),"{next}");
            fixture.now.fetch_add(699,Ordering::SeqCst);
            fixture.tap_and_confirm(NAME, "retry");fixture.tap_and_confirm(NAME, "once");
            assert!(fixture.actions.try_recv().is_err());
            fixture.now.fetch_add(1,Ordering::SeqCst);
            fixture.tap_and_confirm(NAME, "once");
            assert!(matches!(fixture.actions.try_recv(),Ok(PluginAction::Decide{key,..}) if key.request_id=="replacement"));
            mark(11,"withdrawn pending");
        }
        let question:Offer=serde_json::from_value(json!({"kind":"providerQuestion","requestId":"Q","prompt":"name","fields":[{"kind":"text","fieldId":1,"label":"Name","required":true}]})).unwrap();
        let f=fixture_for(question.clone());
        f.view_now(NAME,(80,30));
        f.event(NAME,json!({"type":"change","node":"answer","text":"half written"}));
        interrupt(&f);
        assert!(text(&f.view_now(NAME,(80,30))).contains("half written"));
        replace(&f,vec![question]);
        assert!(text(&f.view_now(NAME,(80,30))).contains("half written"));
        mark(9,"draft");
    }).settings(campaign_settings("approval arrival",500)).run();
    eprintln!("arrival campaign {counts:?}");
    reach.assert_all_reached();
    assert!(counts.into_iter().all(|n| n >= 5));
}

#[test]
fn refusal_is_still_visible_after_the_request_disappears() {
    use agentstudio_gateway_contract::local_approval_wire::ApprovalDecideReply;
    use agstui_driving_core::DecisionKey;
    let f = fixture_for(offer("first"));
    f.view_now(NAME, (80, 30));
    let target = f
        .screen
        .lock()
        .unwrap()
        .active
        .as_ref()
        .unwrap()
        .target
        .clone();
    f.handle.state().finish_decision(
        DecisionKey {
            target,
            request_id: "first".into(),
        },
        &ApprovalDecideReply::NotVisible {
            reason: "Another client answered".into(),
        },
    );
    replace(&f, vec![]);
    for _ in 0..2 {
        assert!(text(&f.view_now(NAME, (80, 30))).contains("Another client answered"));
    }
}

#[test]
fn modifiers_are_not_composer_text() {
    for key in ["ctrl+d", "alt+d", "cmd+d", "super+d", "meta+d"] {
        let event = serde_json::from_value(json!({"type":"key","key":key,"text":"d"})).unwrap();
        assert!(crate::approval_visibility::printable(&event).is_none());
    }
}

#[test]
fn explicit_requests_while_loading_needs_only_the_read_interval() {
    let f = fixture_for(offer("first"));
    let target = f
        .screen
        .lock()
        .unwrap()
        .active
        .as_ref()
        .unwrap()
        .target
        .clone();
    f.handle.state().interaction().checking_approvals = Some(target.clone());
    replace(&f, vec![]);
    f.view_now(NAME, (80, 30));
    replace(&f, vec![offer("arrived")]);
    f.handle.state().finish_approval_check(&target);
    assert!(text(&f.view_now(NAME, (80, 30))).contains("Read arrived"));
    f.now.store(699, Ordering::SeqCst);
    f.tap_and_confirm(NAME, "decline");
    assert!(f.actions.try_recv().is_err());
    f.now.store(700, Ordering::SeqCst);
    f.tap_and_confirm(NAME, "decline");
    assert!(
        matches!(f.actions.try_recv(),Ok(PluginAction::Decide{key,..}) if key.request_id=="arrived")
    );
}

#[test]
fn a_visible_offer_cannot_be_answered_until_repainted_after_return() {
    use agstui_driving_core::{ChatConnection, LossCause};
    let f = fixture_for(offer("held"));
    let frame = || text(&f.view_now(NAME, (80, 30)));
    assert!(frame().contains("Allow"));
    f.now.store(3000, Ordering::SeqCst);
    for connection in [
        ChatConnection::Lost {
            since: 1,
            cause: LossCause::Link,
        },
        ChatConnection::Returning { since: 1 },
    ] {
        f.screen.lock().unwrap().active.as_mut().unwrap().connection = connection;
        let paused = frame();
        assert!(
            paused.contains("Read held")
                && !paused.contains("Allow once")
                && !paused.contains("Decline"),
            "{paused}"
        );
        if matches!(connection, ChatConnection::Returning { .. }) {
            assert!(
                paused.contains(crate::connection_notice::RETURNING) && !paused.contains("lost")
            );
        }
        f.tap_and_confirm(NAME, "once");
        assert!(f.actions.try_recv().is_err());
    }
    {
        let mut screen = f.screen.lock().unwrap();
        let active = screen.active.as_mut().unwrap();
        active.connection = ChatConnection::Live;
        active.live_revision += 1;
    }
    f.tap_and_confirm(NAME, "once");
    assert!(f.actions.try_recv().is_err());
    assert!(frame().contains("Read held"));
    f.now.fetch_add(699, Ordering::SeqCst);
    f.tap_and_confirm(NAME, "once");
    assert!(f.actions.try_recv().is_err());
    f.now.fetch_add(1, Ordering::SeqCst);
    f.tap_and_confirm(NAME, "once");
    assert!(
        matches!(f.actions.try_recv(),Ok(PluginAction::Decide{key,..}) if key.request_id=="held")
    );
}
