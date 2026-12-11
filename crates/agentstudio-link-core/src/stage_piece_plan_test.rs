//! The piece plan of a text body against the Router's append (R50): every
//! piece is whole text of at most 16 KiB, the pieces cover the body in
//! order, and each is as long as the piece size allows, over generated
//! bodies of one- to four-byte characters whose cuts land anywhere.

use hegel::TestCase;
use hegel::generators as gs;

use super::*;
use agentstudio_test_support::{ReachTracker, campaign_settings};

const PLAN_REACH: &[&str] = &[
    "a cut stepped back off a character",
    "a cut exactly at the piece size",
    "a body in one piece",
    "a body in many pieces",
];

/// Characters one to four bytes long.
const WIDTHS: [char; 4] = ['a', 'é', '€', '🦀'];

/// A body of up to six runs, each one character repeated.
fn drawn_text(tc: &TestCase) -> String {
    let runs = tc.draw(gs::integers::<usize>().min_value(1).max_value(6));
    let mut text = String::new();
    for _ in 0..runs {
        let character = tc.draw(gs::sampled_from(WIDTHS.to_vec()));
        let repeat = tc.draw(gs::integers::<usize>().min_value(1).max_value(12_000));
        text.extend(std::iter::repeat_n(character, repeat));
    }
    text
}

fn plan_cuts_text_into_whole_pieces(tc: &TestCase, reach: &mut ReachTracker) {
    let text = drawn_text(tc);
    let plan = StagePiecePlan::for_text(&text);
    assert_eq!(plan.body_bytes(), text.len());
    let mut offset = 0;
    let mut pieces = 0;
    let mut rebuilt = String::new();
    while let Some(len) = plan.piece_at(offset) {
        assert!(
            len > 0 && len <= STAGE_PIECE_MAX_BYTES,
            "piece of {len} bytes"
        );
        let end = offset + len;
        let piece = text
            .get(offset..end)
            .unwrap_or_else(|| panic!("piece {offset}..{end} splits a character"));
        rebuilt.push_str(piece);
        if let Some(next) = text.get(end..).and_then(|rest| rest.chars().next()) {
            // As long as allowed: the next character would not have fit.
            assert!(len + next.len_utf8() > STAGE_PIECE_MAX_BYTES);
            if len < STAGE_PIECE_MAX_BYTES {
                reach.mark("a cut stepped back off a character");
            } else {
                reach.mark("a cut exactly at the piece size");
            }
        }
        offset = end;
        pieces += 1;
    }
    assert_eq!(rebuilt, text, "the pieces cover the body in order");
    if pieces == 1 {
        reach.mark("a body in one piece");
    } else {
        reach.mark("a body in many pieces");
    }
}

#[test]
fn a_text_body_is_cut_into_whole_pieces_of_at_most_16_kib() {
    let mut reach = ReachTracker::new(PLAN_REACH);
    hegel::Hegel::new(|tc| plan_cuts_text_into_whole_pieces(&tc, &mut reach))
        .settings(campaign_settings("stage piece plan", 200))
        .run();
    reach.assert_all_reached();
}

#[test]
fn a_fixed_plan_cuts_every_16_kib_and_the_last_takes_the_rest() {
    let plan = StagePiecePlan::Fixed {
        body_bytes: 2 * STAGE_PIECE_MAX_BYTES + 3,
    };
    assert_eq!(plan.piece_at(0), Some(STAGE_PIECE_MAX_BYTES));
    assert_eq!(plan.piece_at(2 * STAGE_PIECE_MAX_BYTES), Some(3));
    assert_eq!(plan.piece_at(2 * STAGE_PIECE_MAX_BYTES + 3), None);
    assert_eq!(plan.tracked_bytes(), 0);
}
