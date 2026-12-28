use super::{Case, exercise};
pub(super) fn exercise_internal_fork(
    ui: &opencode_tui::Tui,
    target: agentstudio_gateway_contract::session_contract::SessionRef,
) {
    use opentui::keymap::{CommandQuery, Visibility};
    let commands = ui
        .keymap
        .keymap()
        .commands(&CommandQuery::visibility(Visibility::Registered));
    let internal = commands
        .iter()
        .filter_map(|cmd| cmd.data_as::<opencode_tui_ui::keymap::TuiCommand>())
        .any(|cmd| cmd.id.as_deref() == Some("switchboard.btw") && cmd.slash.is_some());
    assert!(!internal);
    crate::desktop_actions::exercise_question(ui, target);
}
#[test]
fn a_side_question_forks_once_and_sends_only_in_the_child() {
    exercise(Case::Question)
}
#[test]
fn enter_reopens_a_closed_chat_before_submitting_the_draft_once() {
    exercise(Case::Reopen)
}
#[test]
fn refused_reopen_keeps_the_draft_without_an_extra_prompt() {
    exercise(Case::Refused);
}
#[test]
fn switch_to_home_while_forking_still_sends_once_to_the_child() {
    exercise(Case::Background)
}
#[test]
fn archive_closes_only_the_confirmed_child_and_returns_to_the_parent() {
    exercise(Case::Archive)
}
#[test]
fn the_source_command_returns_to_the_parent() {
    exercise(Case::Source)
}
#[test]
fn an_uncertain_side_question_waits_for_the_status_and_returns_to_its_own_chat() {
    exercise(Case::Uncertain)
}
#[test]
fn ordinary_full_fork_also_shows_the_source() {
    exercise(Case::Full)
}
#[test]
fn archive_the_last_chat_returns_home() {
    exercise(Case::Last)
}
#[test]
fn palette_search_cannot_close_an_open_chat_then_reopens_a_closed_one() {
    exercise(Case::Menu)
}
#[test]
fn a_close_elsewhere_can_be_reopened_with_an_empty_enter() {
    exercise(Case::Elsewhere)
}
#[test]
fn a_skill_after_close_reopens_before_submit() {
    exercise(Case::Skill)
}
#[test]
fn search_accepts_letters_immediately_from_the_composer() {
    exercise(Case::Search)
}
#[test]
fn native_background_turn_ends_then_needs_attention_and_is_answered() {
    exercise(Case::Activity)
}
#[test]
fn lost_fork_never_reinserts_the_question_in_the_parent() {
    exercise(Case::LostFork)
}
#[test]
fn hidden_child_keeps_the_question_out_of_the_parent() {
    exercise(Case::Hidden)
}

#[test]
fn typing_during_side_chat_leaves_it_behind() {
    exercise(Case::Typing)
}
#[test]
fn erasing_a_later_draft_does_not_invite_a_tab_switch() {
    exercise(Case::Erased)
}

#[test]
fn edit_and_erase_during_full_fork_keeps_parent() {
    exercise(Case::ForkEdit)
}
#[test]
fn edit_and_erase_during_reopen_does_not_submit() {
    exercise(Case::ReopenEdit)
}

use super::{FIRST, TabCalls, json};
pub(super) fn assert_calls(calls: &TabCalls, case: Case, reopen: bool, refuse_reopen: bool) {
    if matches!(case, Case::LostFork | Case::Hidden) {
        assert_eq!(calls.actions.len(), 1);
        return;
    }
    if matches!(case, Case::Search | Case::Activity) {
        assert!(calls.actions.is_empty());
        return;
    }
    if matches!(case, Case::Full | Case::ForkEdit | Case::Last) {
        assert_eq!(calls.actions.len(), 1);
        assert_eq!(
            calls.actions[0]["kind"],
            if matches!(case, Case::Full | Case::ForkEdit) {
                "forkSession"
            } else {
                "archiveSession"
            }
        );
        return;
    }
    if refuse_reopen || case == Case::ReopenEdit {
        assert_eq!(
            calls.actions,
            vec![
                json!({"kind":"closeSession"}),
                json!({"kind":"reopenSession"})
            ]
        );
        return;
    }
    assert_eq!(
        calls.actions.len(),
        if case == Case::Archive { 4 } else { 3 }
    );
    if reopen {
        assert_eq!(
            calls.actions[0]["kind"],
            if case == Case::Elsewhere {
                "autoPrompt"
            } else {
                "closeSession"
            }
        );
        assert!(calls.pages.len() >= 2 && calls.observations.len() >= 2);
        assert_eq!(calls.actions[1]["kind"], "reopenSession");
        assert_eq!(calls.actions[2]["kind"], "autoPrompt");
        assert_eq!(
            calls.actions[2]["parts"][0]["text"],
            if case == Case::Skill {
                "/echo-tag continue here"
            } else {
                "continue here"
            }
        );
        return;
    }
    assert_eq!(calls.action_targets[..3], [FIRST, "ses_two", "ses_two"]);
    assert_eq!(calls.actions[0], json!({"kind":"forkSession"}));
    assert_eq!(
        calls.actions[1],
        json!({"kind":"renameSession","title":"btw: quick question"})
    );
    assert_eq!(calls.actions[2]["kind"], "autoPrompt");
    assert!(calls.actions[2].to_string().contains("quick question"));
}

#[test]
fn reopening_waits_for_the_return_page_before_replaying_enter() {
    exercise(Case::ReopenPage);
}
