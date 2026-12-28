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
        "empty", "new", "replaced", "unseen", "early", "typing", "armed", "decided",
    ]);
    let mut counts = [0usize; 8];
    Hegel::new(|case|{
        let empty=case.draw(draw::booleans());
        let replace_offer=case.draw(draw::booleans());
        let read=case.draw(draw::booleans());
        let age=case.draw(draw::integers::<u64>().max_value(1400));
        let letter=if case.draw(draw::booleans()){"a"}else{"d"};
        let fixture=fixture_for(offer("first"));
        let mut mark=|n:usize,label:&'static str|{counts[n]+=1;reach.mark(label);};
        if empty{
            replace(&fixture,vec![]);
            fixture.view_now(NAME,(80,30));
            replace(&fixture,vec![offer("first")]);
            mark(0,"empty");
        }
        fixture.key(NAME,letter);
        assert!(fixture.actions.try_recv().is_err());
        mark(3,"unseen");
        assert!(text(&fixture.view_now(NAME,(80,30))).contains("Read first"));
        mark(1,"new");
        let current=if replace_offer{
            fixture.now.fetch_add(800,Ordering::SeqCst);
            replace(&fixture,vec![offer("next")]);
            fixture.key(NAME,letter);
            assert!(fixture.actions.try_recv().is_err());
            fixture.key(NAME,"right");
            assert!(text(&fixture.view_now(NAME,(80,30))).contains("Read next"));
            mark(2,"replaced");
            "next"
        }else{"first"};
        if read {fixture.key(NAME,"down");mark(6,"armed");}
        fixture.now.fetch_add(age,Ordering::SeqCst);
        if age<700 {mark(4,"early");}
        if empty && !read && !replace_offer{
            for c in ["d","o"," ","a"]{
                fixture.event(NAME,json!({"type":"key","key":c,"text":c}));
                assert!(fixture.actions.try_recv().is_err());
            }
            mark(5,"typing");
        }else{
            fixture.key(NAME,letter);
            if age>=700{
                assert!(matches!(fixture.actions.try_recv(),Ok(PluginAction::Decide{key,..}) if key.request_id==current));
                mark(7,"decided");
            }else{assert!(fixture.actions.try_recv().is_err());}
        }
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
fn explicit_f7_while_loading_needs_only_the_read_interval() {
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
    f.key(NAME, "d");
    assert!(f.actions.try_recv().is_err());
    f.now.store(700, Ordering::SeqCst);
    f.key(NAME, "d");
    assert!(
        matches!(f.actions.try_recv(),Ok(PluginAction::Decide{key,..}) if key.request_id=="arrived")
    );
}
