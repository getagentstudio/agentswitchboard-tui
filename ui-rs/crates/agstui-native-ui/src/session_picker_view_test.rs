use crate::session_picker_rows::{Filter, Row, age};
use agstui_switchboard_plugin::ScreenSnapshot;
#[test]
fn searchable_metadata_does_not_consume_the_title() {
    let session=serde_json::from_value(serde_json::json!({"sessionId":"ses_12345678","title":"Build\nnotes","machineId":"m","machineLabel":"studio.local","endpoint":{"endpointId":"antigravity-local","serviceId":"svc"},"sessionState":"ended"})).unwrap();
    let row = Row::new(
        &session,
        &ScreenSnapshot::default(),
        agstui_opencode_transport::PickerDetails {
            workspace: Some("/home/project".into()),
            ..Default::default()
        },
        0,
    );
    assert_eq!(row.title, "Build notes");
    assert_eq!(row.details, "Antigravity · studio · Archived");
    for word in [
        "agy",
        "antigravity",
        "studio",
        "project",
        "build notes",
        "archived",
        "ended",
    ] {
        assert!(row.matches(Filter::Archived, word));
    }
    assert!(!row.matches(Filter::All, ""));
    assert!(!row.matches(Filter::Waiting, ""));
    for (minutes, expected) in [(0, "now"), (3, "3m"), (60, "1h"), (2880, "2d")] {
        assert_eq!(age(minutes * 60000 + 1, Some(1)), expected);
    }
    assert_eq!(age(42, None), "");
    assert_eq!(age(42, Some(0)), "");
}

#[test]
fn local_name_is_searchable_but_only_remote_names_are_printed() {
    use agentstudio_gateway_contract::session_contract::SessionRef;
    use agstui_driving_core::TabMark;
    use agstui_opencode_transport::PickerDetails;
    let session:agentstudio_gateway_contract::session_list_wire::ListedSession=serde_json::from_value(serde_json::json!({
        "sessionId":"session-12345678","title":"\u{001b}[31m   ","machineId":"local","machineLabel":"studio.local",
        "endpoint":{"endpointId":"claude-local","serviceId":"service"}
    })).unwrap();
    let target = SessionRef {
        endpoint: session.endpoint.clone().unwrap(),
        session_id: session.session_id.clone(),
    };
    let mut screen = ScreenSnapshot::default();
    for (mark, expected) in [
        (TabMark::Running, "Running"),
        (TabMark::Waiting, "Needs approval"),
        (TabMark::Idle, "client"),
        (TabMark::Unknown, "Activity unknown"),
        (TabMark::Elsewhere, "Activity unknown"),
    ] {
        screen.background.insert(target.clone(), mark);
        let row = Row::new(
            &session,
            &screen,
            PickerDetails {
                local: true,
                machine: Some("Studio.local".into()),
                folder: Some("/work/client".into()),
                ..Default::default()
            },
            0,
        );
        assert_eq!(row.title, "12345678");
        assert_eq!(row.details, format!("Claude · {expected}"));
        assert!(row.matches(Filter::All, "studio"));
        assert!(row.matches(Filter::All, "/work/client"));
        assert_eq!(
            row.matches(Filter::Waiting, "approval"),
            mark == TabMark::Waiting
        );
    }
}

#[test]
fn remote_active_sessions_without_activity_are_unknown_across_pages() {
    for index in 0..=agentstudio_gateway_contract::session_activity::MAX_ACTIVITY_TARGETS {
        let session=serde_json::from_value(serde_json::json!({
            "sessionId":format!("ses_{index}"),"title":"Build","machineId":"remote",
            "machineLabel":"studio-mac.local","endpoint":{"endpointId":"claude-local","serviceId":"svc"},
            "sessionState":"active"
        })).unwrap();
        let row = Row::new(
            &session,
            &ScreenSnapshot::default(),
            agstui_opencode_transport::PickerDetails {
                local: false,
                ..Default::default()
            },
            0,
        );
        assert_eq!(row.details, "Claude · studio-mac · Activity unknown");
        assert!(row.matches(Filter::All, &format!("ses_{index}")));
    }
}

#[test]
fn scrolling_and_search_cancel_previous_reads_and_only_sample_uncached_visible_macs() {
    use super::{TabMark, ViewportActivity};
    use opentui::app::App;
    use std::rc::Rc;
    let app = App::headless(Default::default()).unwrap();
    let mut activity = ViewportActivity::default();
    let mut rows = ["local-mac","remote-mac","local-mac","remote-mac"].into_iter().enumerate().map(|(i,machine)| {
        let session = serde_json::from_value(serde_json::json!({
            "sessionId":format!("ses_{i}"), "title":"Build", "machineId":machine,
            "machineLabel":machine, "sessionState":"active",
            "endpoint":{"endpointId":"claude-local","serviceId":format!("00000000-0000-0000-0000-00000000000{i}")}
        })).unwrap();
        Row::new(&session, &ScreenSnapshot::default(), agstui_opencode_transport::PickerDetails {
            local: machine == "local-mac", ..Default::default()
        }, 0)
    }).collect::<Vec<_>>();
    // OpenTUI removes the completion handler synchronously on abort.
    let held_read =
        |completion: Rc<()>| app.spawn(std::future::pending::<()>(), move |_, ()| drop(completion));
    let first = Rc::new(());
    activity.update(&rows, 0, 2, |targets| {
        assert_eq!(
            targets
                .iter()
                .map(|s| s.session_id.as_str())
                .collect::<Vec<_>>(),
            ["ses_0", "ses_1"]
        );
        held_read(first.clone())
    });
    activity.update(&rows, 0, 2, |_| panic!("duplicate read"));
    assert_eq!(Rc::strong_count(&first), 2);
    let second = Rc::new(());
    activity.update(&rows, 2, 2, |targets| {
        assert_eq!(
            targets
                .iter()
                .map(|s| s.session_id.as_str())
                .collect::<Vec<_>>(),
            ["ses_2", "ses_3"]
        );
        held_read(second.clone())
    });
    assert_eq!(Rc::strong_count(&first), 1);
    assert_eq!(Rc::strong_count(&second), 2);
    rows.retain(|row| row.matches(Filter::All, "remote-mac"));
    let filtered = Rc::new(());
    activity.update(&rows, 0, 2, |targets| {
        assert_eq!(
            targets
                .iter()
                .map(|s| s.session_id.as_str())
                .collect::<Vec<_>>(),
            ["ses_1", "ses_3"]
        );
        held_read(filtered.clone())
    });
    assert_eq!(Rc::strong_count(&second), 1);
    assert_eq!(Rc::strong_count(&filtered), 2);
    activity.cancel();
    assert_eq!(Rc::strong_count(&filtered), 1);
    activity
        .marks
        .insert(activity.visible[0].clone(), TabMark::Running);
    activity.update(&rows, 0, 1, |_| panic!("cached remote was queried again"));
    activity.update(&rows, 0, 2, |targets| {
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].session_id, "ses_3");
        held_read(filtered.clone())
    });
    assert_eq!(Rc::strong_count(&filtered), 2);
    drop(activity);
    assert_eq!(Rc::strong_count(&filtered), 1);
}

fn desktop_rows() -> Vec<Row> {
    (0..12).map(|i| {
        let session = serde_json::from_value(serde_json::json!({
            "sessionId":format!("ses_{i}"), "title":"Desktop", "machineId":"remote",
            "sessionState":"active",
            "endpoint":{"endpointId":"claude-local","serviceId":"00000000-0000-0000-0000-000000000002"}
        })).unwrap();
        Row::new(&session, &ScreenSnapshot::default(), Default::default(), 0)
    }).collect()
}

#[test]
fn desktop_picker_drains_ten_visible_rows_without_retrying_omitted_or_unknown_answers() {
    use super::{MAX_ACTIVITY_TARGETS, TabMark, ViewportActivity};
    use opentui::app::App;
    let app = App::headless(Default::default()).unwrap();
    let rows = desktop_rows();
    for empty_first in [false, true] {
        let mut activity = ViewportActivity::default();
        let mut batches = Vec::new();
        for _ in 0..3 {
            let mut batch = Vec::new();
            activity.update(&rows, 0, 10, |targets| {
                batch = targets;
                app.spawn(std::future::pending::<()>(), |_, ()| {})
            });
            if batch.is_empty() {
                break;
            }
            assert!(batch.len() <= MAX_ACTIVITY_TARGETS);
            batches.push(
                batch
                    .iter()
                    .map(|target| target.session_id.clone())
                    .collect::<Vec<_>>(),
            );
            let marks = batch
                .iter()
                .filter(|target| {
                    target.session_id != "ses_0" && !(empty_first && batches.len() == 1)
                })
                .map(|target| {
                    let mark = if target.session_id == "ses_1" {
                        TabMark::Unknown
                    } else {
                        TabMark::Running
                    };
                    (target.clone(), mark)
                })
                .collect::<std::collections::HashMap<_, _>>();
            activity.task.as_ref().unwrap().abort();
            activity.finish_batch(batch, marks);
        }
        assert_eq!(batches.iter().map(Vec::len).collect::<Vec<_>>(), [8, 2]);
        assert_eq!(
            batches.concat(),
            (0..10).map(|i| format!("ses_{i}")).collect::<Vec<_>>()
        );
        assert_eq!(activity.marks.len(), if empty_first { 2 } else { 9 });
        activity.update(&rows, 0, 10, |_| panic!("completed viewport was retried"));
    }
}

#[test]
fn scrolling_cancels_the_second_desktop_batch_and_allows_revisiting_it() {
    use super::{TabMark, ViewportActivity};
    use opentui::app::App;
    use std::rc::Rc;
    let app = App::headless(Default::default()).unwrap();
    let rows = desktop_rows();
    let mut activity = ViewportActivity::default();
    let mut first = Vec::new();
    activity.update(&rows, 0, 10, |targets| {
        first = targets;
        app.spawn(std::future::pending::<()>(), |_, ()| {})
    });
    activity.task.as_ref().unwrap().abort();
    let marks = first
        .iter()
        .cloned()
        .map(|target| (target, TabMark::Idle))
        .collect();
    activity.finish_batch(first, marks);
    let completion = Rc::new(());
    activity.update(&rows, 0, 10, |targets| {
        assert_eq!(targets.len(), 2);
        let retained = completion.clone();
        app.spawn(std::future::pending::<()>(), move |_, ()| drop(retained))
    });
    assert_eq!(
        Rc::strong_count(&completion),
        2,
        "second batch did not start"
    );
    activity.update(&rows, 10, 10, |targets| {
        assert_eq!(targets[0].session_id, "ses_10");
        app.spawn(std::future::pending::<()>(), |_, ()| {})
    });
    assert_eq!(Rc::strong_count(&completion), 1);
    let mut revisited = Vec::new();
    activity.update(&rows, 0, 10, |targets| {
        revisited = targets;
        app.spawn(std::future::pending::<()>(), |_, ()| {})
    });
    assert_eq!(
        revisited
            .iter()
            .map(|s| s.session_id.as_str())
            .collect::<Vec<_>>(),
        ["ses_8", "ses_9"]
    );
}
