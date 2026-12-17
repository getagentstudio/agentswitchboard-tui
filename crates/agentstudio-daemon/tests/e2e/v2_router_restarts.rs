//! V2 case 6 at the link: a Router restart drops the daemon's follow; the
//! link's certified follow opens again after the position the screen
//! witnessed, which the daemon names in the history or run it came from. A
//! saved history resumes on the same follow; an in-memory run is told to
//! start again (R15: never a silent jump).
//!
//! Driven on the gateway end itself, with the screen's witness answers:
//! `LinkSessionSource` sends no witness, so through it every Router cut is a
//! `continue` and a new baseline (named as a gap in the handback).

use agentstudio_link_quiche::GatewayOutput;
use agentstudio_link_wire::{FollowEnd, RouterReadTool};

use crate::fake_router_sessions::message_item;
use crate::fake_session_router::RouterFaults;
use crate::live_link_scene::{FORTY, IN_MEMORY, LiveLinkScene, SceneClock};
use crate::v2_live_link::{NEWEST_TWENTY, follow_open};

/// What the follow did across one Router restart.
#[derive(Debug)]
struct RestartRun {
    /// How the follow on the restarted Router first ended.
    first_end: FollowEnd,
    /// The start the daemon asked the restarted Router for.
    second_start: serde_json::Value,
    /// The live event after the restart, when the follow resumed.
    resumed_event: Option<u64>,
    /// How the reopened follow ended, when it did.
    final_end: Option<FollowEnd>,
}

/// Follows `name` after its newest page, has one live event shown and
/// witnessed, restarts the Router, and sees how the follow carries on.
async fn restart_while_following(name: &str, faults: RouterFaults) -> RestartRun {
    let mut scene = LiveLinkScene::start(faults, SceneClock::Manual).await;
    scene.connect().await;
    let reply: serde_json::Value = serde_json::from_str(
        &scene
            .raw_call(1, name, RouterReadTool::Page, NEWEST_TWENTY)
            .await
            .reply(),
    )
    .unwrap();
    let as_of: u64 = reply["body"]["asOf"].as_str().unwrap().parse().unwrap();
    scene.open_follow(name, as_of);
    follow_open(&scene, name).await;
    scene
        .router
        .append(name, message_item(as_of + 1, "before the restart"));
    let (shown, _) = scene.next_live_event().await;
    assert_eq!(shown, as_of + 1);
    scene.witness(shown);
    // The gateway runs its commands in the order sent, so a call answered
    // after the witness proves the follow holds it before the Router cuts.
    // An inspect, not a newest page: a newest page would become the
    // daemon's new place to follow after.
    scene
        .raw_call(2, name, RouterReadTool::Inspect, "{}")
        .await
        .reply();

    scene.router.restart().await;
    let first_end = scene
        .expect("the follow's ending", |output| match output {
            GatewayOutput::FollowEnded(end) => Some(*end),
            _ => None,
        })
        .await;
    scene
        .router
        .wait_for("the follow asked again", |seen| {
            seen.calls_of("follow").len() == 2
        })
        .await;
    let seen = scene.router.snapshot();
    let second: serde_json::Value =
        serde_json::from_str(&seen.calls_of("follow")[1].arguments).unwrap();
    let resumed = seen.open_follows.iter().any(|open| open == name);
    let (resumed_event, final_end) = if resumed {
        scene
            .router
            .append(name, message_item(as_of + 2, "after the restart"));
        (Some(scene.next_live_event().await.0), None)
    } else {
        let end = scene
            .expect("the reopened follow's ending", |output| match output {
                GatewayOutput::FollowEnded(end) => Some(*end),
                _ => None,
            })
            .await;
        (None, Some(end))
    };
    RestartRun {
        first_end,
        second_start: second["start"].clone(),
        resumed_event,
        final_end,
    }
}

/// A saved history resumes after the witnessed event, on the same follow,
/// with nothing repeated, missed or started again.
fn saved_history_resumed(run: &RestartRun, witnessed: u64) -> Result<(), String> {
    if run.first_end != FollowEnd::Continue {
        return Err(format!(
            "the cut follow ended {:?}, not continue",
            run.first_end
        ));
    }
    if let Some(end) = run.final_end {
        return Err(format!("the resumed follow ended {end:?}"));
    }
    if run.resumed_event != Some(witnessed + 1) {
        return Err(format!(
            "after the restart the screen got {:?}, not event {}",
            run.resumed_event,
            witnessed + 1
        ));
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_a_router_restart_resumes_a_saved_history() {
    // Arrange, Act
    let run = restart_while_following(FORTY, RouterFaults::default()).await;

    // Assert: resumed after the witnessed saved position, nothing else.
    saved_history_resumed(&run, 41).unwrap();
    assert_eq!(run.second_start["kind"], "afterPosition");
    assert_eq!(run.second_start["position"]["kind"], "savedHistory");
    assert_eq!(run.second_start["position"]["event"], "41");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_a_router_restart_starts_an_in_memory_run_again() {
    // Arrange, Act
    let run = restart_while_following(IN_MEMORY, RouterFaults::default()).await;

    // Assert: the run's position is not honoured by the new run: the
    // screen is told to start again, never shown a silent jump.
    assert_eq!(run.first_end, FollowEnd::Continue);
    assert_eq!(run.second_start["position"]["kind"], "inMemoryRun");
    assert_eq!(run.final_end, Some(FollowEnd::StartAgain));
    assert_eq!(run.resumed_event, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_wrong_build_every_restart_starting_again_fails_the_resume_oracle() {
    // Arrange: a read path that answers every restart with start-again.
    let faults = RouterFaults {
        restart_starts_again: true,
        ..RouterFaults::default()
    };

    // Act
    let run = restart_while_following(FORTY, faults).await;

    // Assert: the oracle the right build passes catches it.
    let verdict = saved_history_resumed(&run, 41);
    assert!(
        verdict
            .as_ref()
            .is_err_and(|why| why.contains("StartAgain")),
        "{verdict:?}"
    );
}
