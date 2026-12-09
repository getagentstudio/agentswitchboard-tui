//! The page reader's property campaigns over the whole contract domain: any
//! number of items, each of any size up to the 512 KiB Router frame (the
//! 384 KiB item limit and the frame limit always reachable) with bytes that
//! vary by position, and any number of parts the stream arrives in. Each
//! campaign owns a `ReachTracker` and fails unless every accepting,
//! refusing, whole, truncated and at-limit branch was decided.

use hegel::TestCase;
use hegel::generators as gs;

use super::*;
use crate::read_endings::{PageFailureReason, PageRefusalReason};
use crate::wire_frame_encoder::encode_link_frame;
use crate::wire_limits::{LENGTH_PREFIX_BYTES, MAX_ITEM_BYTES, MAX_ROUTER_FRAME_BYTES};
use crate::wire_messages::{LinkFrame, WireVersion};
use crate::wire_test_generators::{drawn_length, varied_frame};
use agentstudio_test_support::{ReachTracker, campaign_settings};

/// Every branch the room campaign must reach, each marked after its verdict
/// was checked against the oracle.
const ROOM_REACH: &[&str] = &[
    "a page read whole and checked",
    "a page refused at its room",
    "a page of more than six items read whole",
    "an item at the 384 KiB item limit read whole",
    "an item at the 512 KiB frame limit read whole",
    "an empty item read whole",
    "a page refused by an item at the 384 KiB item limit",
    "a page read in more than eight parts",
    "a frame split across parts",
];

/// Every branch the finish campaign must reach.
const FIN_REACH: &[&str] = &[
    "a whole page checked at its clean finish",
    "a named ending with no items checked at its clean finish",
    "a page of more than five items checked",
    "an item at the 384 KiB item limit checked",
    "an empty stream refused: missing ending",
    "a cut between frames refused: missing ending",
    "a cut inside a length prefix refused as truncated",
    "a cut inside an item's body refused as truncated",
    "a cut inside the ending frame refused as truncated",
    "a stream delivered in more than eight parts",
];

fn frame_bytes(message: LinkMessage) -> Vec<u8> {
    encode_link_frame(&LinkFrame {
        version: WireVersion(1),
        connection: ConnectionNumber(1),
        message,
    })
    .unwrap()
}

fn whole(item_count: usize) -> PageEnd {
    PageEnd::Whole {
        as_of: 42,
        item_count: u32::try_from(item_count).unwrap(),
    }
}

/// A page item for the room campaign: any size up to the frame limit, with
/// the item limit and the frame limit each drawn outright, and small items
/// beside them so a page holding one at a limit can still fit. Each limit
/// takes two draws: an item at either leaves little room beside it, so a
/// page holding one fits whole less often than any other.
#[hegel::composite]
fn room_items(tc: &TestCase) -> RouterFrame {
    let len = match tc.draw(gs::integers::<u8>().max_value(5)) {
        0 | 1 => MAX_ITEM_BYTES,
        2 | 3 => MAX_ROUTER_FRAME_BYTES,
        4 => tc.draw(gs::integers::<usize>().max_value(SMALL_ITEM_BYTES)),
        _ => drawn_length(tc, MAX_ROUTER_FRAME_BYTES),
    };
    varied_frame(tc, len)
}

/// The largest item of the small-item half of a campaign's domain.
const SMALL_ITEM_BYTES: usize = 4 * 1024;

/// A small page item: pages of many of them still fit the room, so long
/// multi-item histories are read whole as well as refused.
#[hegel::composite]
fn small_items(tc: &TestCase) -> RouterFrame {
    varied_frame(tc, drawn_length(tc, SMALL_ITEM_BYTES))
}

/// A page item for the finish campaign: any size up to the item limit.
#[hegel::composite]
fn page_items(tc: &TestCase) -> RouterFrame {
    varied_frame(tc, drawn_length(tc, MAX_ITEM_BYTES))
}

/// The room a frame's body may set aside and the room its item takes with
/// its slot, both against what the items before it hold.
fn fits_after(held: usize, frame_len: usize, item_len: Option<usize>) -> bool {
    held + frame_len - LENGTH_PREFIX_BYTES <= PAGE_ROOM_BYTES
        && item_len.is_none_or(|len| held + len + PAGE_ITEM_SLOT_BYTES <= PAGE_ROOM_BYTES)
}

/// The oracle: the index of the first frame the reader must refuse (the
/// ending's index is the item count), or `None` when the whole page fits.
fn first_refused_frame(items: &[RouterFrame], frames: &[Vec<u8>]) -> Option<usize> {
    let mut held = 0;
    for (index, (item, frame)) in items.iter().zip(frames).enumerate() {
        if !fits_after(held, frame.len(), Some(item.len())) {
            return Some(index);
        }
        held += item.len() + PAGE_ITEM_SLOT_BYTES;
    }
    let ending = frames.get(items.len())?;
    (!fits_after(held, ending.len(), None)).then_some(items.len())
}

/// Cut points for a stream of `len` bytes: drawn anywhere, or every `step`
/// bytes for a drawn step, so a stream can arrive in very many parts.
fn drawn_cuts(tc: &TestCase, len: usize) -> Vec<usize> {
    let mut cuts = if tc.draw(gs::booleans()) {
        tc.draw(gs::vecs(gs::integers::<usize>().max_value(len)))
    } else {
        let step = tc.draw(gs::integers::<usize>().min_value(1).max_value(len.max(1)));
        (step..len).step_by(step).collect()
    };
    cuts.extend([0, len]);
    cuts.sort_unstable();
    cuts.dedup();
    cuts
}

/// Whatever items arrive, in whatever parts, the reader never holds more
/// than the page's room plus one length prefix, and the page checks exactly
/// when the oracle says every frame fitted the room left when it began.
#[test]
fn a_page_never_holds_more_than_its_room() {
    let mut reach = ReachTracker::new(ROOM_REACH);
    hegel::Hegel::new(|tc| page_within_its_room(&tc, &mut reach))
        .settings(campaign_settings("page reader room", 600))
        .run();
    println!("page reader room reach: {reach:?}");
    reach.assert_all_reached();
}

fn page_within_its_room(tc: &TestCase, reach: &mut ReachTracker) {
    // Each page draws large items over the whole frame domain, or many small
    // ones: both halves of the domain, in one campaign.
    let items = if tc.draw(gs::booleans()) {
        tc.draw(gs::vecs(room_items()))
    } else {
        tc.draw(gs::vecs(small_items()))
    };
    let end = whole(items.len());
    let mut frames: Vec<Vec<u8>> = items
        .iter()
        .map(|item| frame_bytes(LinkMessage::PageItem(item.clone())))
        .collect();
    frames.push(frame_bytes(LinkMessage::PageEnd(end.clone())));
    let refused_at = first_refused_frame(&items, &frames);
    // The reader stops at the frame it refuses; nothing after it is read.
    let sent = refused_at.map_or(frames.len(), |index| index + 1);
    let bytes: Vec<u8> = frames.iter().take(sent).flatten().copied().collect();
    let cuts = drawn_cuts(tc, bytes.len());
    let mut reader = PageStreamReader::new(ConnectionNumber(1));
    let mut refused = None;
    let mut split_inside_a_frame = false;
    for window in cuts.windows(2) {
        if let Err(error) = reader.on_bytes(&bytes[window[0]..window[1]]) {
            refused = Some(error);
            break;
        }
        split_inside_a_frame |= reader.decoder.has_partial_frame();
        assert!(reader.tracked_bytes() <= PAGE_ROOM_BYTES + LENGTH_PREFIX_BYTES);
    }
    match (refused, refused_at) {
        (Some(error), Some(index)) => {
            assert!(
                matches!(error, FramingError::OverPageRoom { .. }),
                "{error:?}"
            );
            reach.mark("a page refused at its room");
            if items
                .get(index)
                .is_some_and(|item| item.len() == MAX_ITEM_BYTES)
            {
                reach.mark("a page refused by an item at the 384 KiB item limit");
            }
        }
        (None, None) => {
            assert_eq!(
                reader.on_fin().unwrap(),
                CheckedPage {
                    items: items.clone(),
                    end
                }
            );
            reach.mark("a page read whole and checked");
            let has_len = |len: usize| items.iter().any(|item| item.len() == len);
            if items.len() > 6 {
                reach.mark("a page of more than six items read whole");
            }
            if has_len(MAX_ITEM_BYTES) {
                reach.mark("an item at the 384 KiB item limit read whole");
            }
            if has_len(MAX_ROUTER_FRAME_BYTES) {
                reach.mark("an item at the 512 KiB frame limit read whole");
            }
            if has_len(0) {
                reach.mark("an empty item read whole");
            }
        }
        (Some(error), None) => panic!("a page within its room was refused: {error:?}"),
        (None, Some(index)) => panic!("a page past its room at frame {index} was read whole"),
    }
    if cuts.len() > 10 {
        reach.mark("a page read in more than eight parts");
    }
    if split_inside_a_frame {
        reach.mark("a frame split across parts");
    }
}

/// The longest prefix of `items` that, with a whole ending, fits the room:
/// the pages the finish campaign reads are valid until they are cut.
fn fitting_prefix(items: Vec<RouterFrame>) -> Vec<RouterFrame> {
    let mut held = 0;
    let mut kept = Vec::new();
    for item in items {
        let frame = frame_bytes(LinkMessage::PageItem(item.clone()));
        let ending = frame_bytes(LinkMessage::PageEnd(whole(kept.len() + 1)));
        let after = held + item.len() + PAGE_ITEM_SLOT_BYTES;
        if !fits_after(held, frame.len(), Some(item.len()))
            || !fits_after(after, ending.len(), None)
        {
            break;
        }
        held = after;
        kept.push(item);
    }
    kept
}

/// Every named ending other than whole, drawn from one flat choice.
fn named_ending(tc: &TestCase) -> PageEnd {
    let refused = |reason| PageEnd::Refused { reason };
    let failed = |reason| PageEnd::Failed { reason };
    match tc.draw(gs::integers::<u8>().max_value(8)) {
        0 => refused(PageRefusalReason::NotAdmitted),
        1 => refused(PageRefusalReason::UnknownSession),
        2 => refused(PageRefusalReason::BadRequest),
        3 => PageEnd::Expired,
        4 => PageEnd::Cancelled,
        5 => failed(PageFailureReason::RouterUnreachable),
        6 => failed(PageFailureReason::NoProgress),
        7 => failed(PageFailureReason::DeadlinePassed),
        _ => failed(PageFailureReason::BadFrame),
    }
}

/// Only a stream that carries its whole frames, then exactly one ending,
/// then a clean finish yields a page; any cut of those bytes, however it
/// arrived, yields the exact refusal for where it was cut.
#[test]
fn a_page_is_checked_only_when_every_byte_arrived_before_a_clean_finish() {
    let mut reach = ReachTracker::new(FIN_REACH);
    hegel::Hegel::new(|tc| page_checked_only_when_whole(&tc, &mut reach))
        .settings(campaign_settings("page reader finish", 300))
        .run();
    println!("page reader finish reach: {reach:?}");
    reach.assert_all_reached();
}

fn page_checked_only_when_whole(tc: &TestCase, reach: &mut ReachTracker) {
    // A whole page of items up to the item limit or of many small ones, or a
    // named ending with no items.
    let (items, end) = match tc.draw(gs::integers::<u8>().max_value(2)) {
        0 => (Vec::new(), named_ending(tc)),
        1 => {
            let items = fitting_prefix(tc.draw(gs::vecs(page_items())));
            let end = whole(items.len());
            (items, end)
        }
        _ => {
            let items = fitting_prefix(tc.draw(gs::vecs(small_items())));
            let end = whole(items.len());
            (items, end)
        }
    };
    let mut frames: Vec<Vec<u8>> = items
        .iter()
        .map(|item| frame_bytes(LinkMessage::PageItem(item.clone())))
        .collect();
    frames.push(frame_bytes(LinkMessage::PageEnd(end.clone())));
    let frame_lengths: Vec<usize> = frames.iter().map(Vec::len).collect();
    let starts: Vec<usize> = frame_lengths
        .iter()
        .scan(0, |start, len| {
            let this = *start;
            *start += len;
            Some(this)
        })
        .collect();
    let bytes: Vec<u8> = frames.concat();
    let frame_index = tc.draw(gs::integers::<usize>().max_value(starts.len() - 1));
    let delivered = match tc.draw(gs::integers::<u8>().max_value(3)) {
        0 => bytes.len(),
        1 => starts[frame_index],
        2 => starts[frame_index] + tc.draw(gs::integers::<usize>().min_value(1).max_value(3)),
        _ => tc.draw(gs::integers::<usize>().max_value(bytes.len())),
    };
    let cuts = drawn_cuts(tc, delivered);
    let mut reader = PageStreamReader::new(ConnectionNumber(1));
    for window in cuts.windows(2) {
        reader.on_bytes(&bytes[window[0]..window[1]]).unwrap();
    }
    let result = reader.on_fin();
    if delivered == bytes.len() {
        assert_eq!(
            result.unwrap(),
            CheckedPage {
                items: items.clone(),
                end: end.clone()
            }
        );
        reach.mark(match end {
            PageEnd::Whole { .. } => "a whole page checked at its clean finish",
            _ => "a named ending with no items checked at its clean finish",
        });
        if items.len() > 5 {
            reach.mark("a page of more than five items checked");
        }
        if items.iter().any(|item| item.len() == MAX_ITEM_BYTES) {
            reach.mark("an item at the 384 KiB item limit checked");
        }
    } else {
        let expected = cut_page_refusal(&frame_lengths, delivered);
        assert_eq!(
            result,
            Err(expected.clone()),
            "a page cut after {delivered} of {} bytes must never check",
            bytes.len()
        );
        let ending_start = starts[starts.len() - 1];
        reach.mark(match expected {
            _ if delivered == 0 => "an empty stream refused: missing ending",
            FramingError::MissingEnding => "a cut between frames refused: missing ending",
            _ if delivered > ending_start => "a cut inside the ending frame refused as truncated",
            FramingError::TruncatedFrame { expected, .. } if expected == LENGTH_PREFIX_BYTES => {
                "a cut inside a length prefix refused as truncated"
            }
            _ => "a cut inside an item's body refused as truncated",
        });
    }
    if cuts.len() > 10 {
        reach.mark("a stream delivered in more than eight parts");
    }
}

/// The exact refusal for a page whose stream finished after `delivered`
/// bytes of frames with these encoded lengths: no ending if it stopped
/// between frames, otherwise the frame it stopped inside, truncated in its
/// length prefix or in its body.
fn cut_page_refusal(frame_lengths: &[usize], delivered: usize) -> FramingError {
    let mut frame_start = 0;
    for &frame_len in frame_lengths {
        if delivered == frame_start {
            return FramingError::MissingEnding;
        }
        if delivered < frame_start + frame_len {
            let into_frame = delivered - frame_start;
            return if into_frame < LENGTH_PREFIX_BYTES {
                FramingError::TruncatedFrame {
                    received: into_frame,
                    expected: LENGTH_PREFIX_BYTES,
                }
            } else {
                FramingError::TruncatedFrame {
                    received: into_frame - LENGTH_PREFIX_BYTES,
                    expected: frame_len - LENGTH_PREFIX_BYTES,
                }
            };
        }
        frame_start += frame_len;
    }
    FramingError::MissingEnding
}
