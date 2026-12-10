use super::*;

#[test]
fn a_follow_after_a_page_names_the_pages_history_and_after_an_event_its_own_place() {
    let page = KnownPlace::PageHistory {
        history_id: "h1".to_owned(),
    };
    let run = KnownPlace::InMemoryRun {
        router_run_id: "r1".to_owned(),
    };

    let after_page = follow_start(Some(&page), EventNumber(20)).unwrap();
    let after_run = follow_start(Some(&run), EventNumber(21)).unwrap();
    let unknown = follow_start(None, EventNumber(21));

    assert_eq!(
        after_page,
        serde_json::json!({"kind": "afterPage", "historyId": "h1", "asOf": "20"})
    );
    assert_eq!(after_run["position"]["kind"], "inMemoryRun");
    assert_eq!(after_run["position"]["routerRunId"], "r1");
    assert_eq!(after_run["position"]["event"], "21");
    assert!(unknown.is_none(), "no known place: the follow starts again");
}

#[test]
fn saved_events_carry_their_place_and_text_is_an_unsaved_piece() {
    let event = sort_frame(
        r#"{"kind":"event","ordinal":"3","position":{"kind":"savedHistory","historyId":"h1","event":"42"},"record":{}}"#,
    );
    let addition = sort_frame(
        r#"{"kind":"textAddition","ordinal":"4","itemId":"i","partId":"p","partRevision":1,"fromByte":3,"text":"lo"}"#,
    );
    let open = sort_frame(
        r#"{"kind":"openText","ordinal":"5","itemId":"i","partId":"p","partRevision":1,"text":"hel"}"#,
    );

    assert_eq!(
        event,
        Some(SortedFrame::Saved {
            event: EventNumber(42),
            place: KnownPlace::SavedHistory {
                history_id: "h1".to_owned()
            },
        })
    );
    assert_eq!(addition, Some(SortedFrame::Piece));
    assert_eq!(open, Some(SortedFrame::Piece));
}

#[test]
fn each_router_ending_reaches_the_link_as_its_own_ending() {
    let end =
        |ending: &str| sort_frame(&format!(r#"{{"kind":"end","ordinal":"9","end":{ending}}}"#));

    assert_eq!(
        end(r#"{"kind":"refused"}"#),
        Some(SortedFrame::End(FollowEnd::NotAdmitted))
    );
    assert_eq!(
        end(
            r#"{"kind":"ended","ending":{"kind":"startAgain","reason":"runRestarted"},"lastPosition":null}"#
        ),
        Some(SortedFrame::End(FollowEnd::StartAgain))
    );
    assert_eq!(
        end(r#"{"kind":"ended","ending":{"kind":"cancelledOrTimedOut"},"lastPosition":null}"#),
        Some(SortedFrame::End(FollowEnd::Continue))
    );
    assert_eq!(
        end(r#"{"kind":"ended","ending":{"kind":"success"},"lastPosition":null}"#),
        Some(SortedFrame::End(FollowEnd::Stop))
    );
    assert_eq!(
        pre_target_end(r#"{"kind":"preTargetEnding","ending":{"kind":"unavailable"}}"#),
        FollowEnd::Continue
    );
    assert_eq!(sort_frame("{}"), None);
}
