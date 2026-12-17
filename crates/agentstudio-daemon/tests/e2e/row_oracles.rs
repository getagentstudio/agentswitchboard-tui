//! What the screen's rows must be, checked against the Router's own items.
//! Each oracle says how rows are wrong, so a wrong build fails it by name.

use agentstudio_gateway_contract::observation_records::{EndReason, SessionObservation};
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::live_link_scene::order_of;

/// The rows are exactly the Router's newest `asked` items, oldest first,
/// byte for byte: no more history than the one page asked (R5, V2).
pub fn newest_page_only(rows: &[String], router: &[String], asked: usize) -> Result<(), String> {
    let newest = &router[router.len().saturating_sub(asked)..];
    if rows.len() != newest.len() {
        return Err(format!(
            "the page held {} items; the screen asked for the newest {asked}",
            rows.len()
        ));
    }
    if rows != newest {
        return Err("the page's items are not the Router's newest, byte for byte".to_owned());
    }
    Ok(())
}

/// The rows run without a repeat or a gap from their first to the Router's
/// newest item, each byte for byte the Router's (R15, V2 cases 13 and 15).
pub fn every_row_once_through_newest(rows: &[String], router: &[String]) -> Result<(), String> {
    let orders: Vec<u64> = rows.iter().map(|row| order_of(row)).collect();
    for pair in orders.windows(2) {
        if pair[1] <= pair[0] {
            return Err(format!(
                "item {} shown again after item {}",
                pair[1], pair[0]
            ));
        }
        if pair[1] != pair[0] + 1 {
            return Err(format!("items {} to {} missing", pair[0] + 1, pair[1] - 1));
        }
    }
    let newest = u64::try_from(router.len()).map_err(|error| error.to_string())?;
    if orders.last() != Some(&newest) {
        return Err(format!(
            "the rows end at {:?}; the Router's newest is {newest}",
            orders.last()
        ));
    }
    for (row, order) in rows.iter().zip(&orders) {
        let index = usize::try_from(*order - 1).map_err(|error| error.to_string())?;
        if router.get(index) != Some(row) {
            return Err(format!("item {order} is not the Router's bytes"));
        }
    }
    Ok(())
}

/// A pushed revocation ends the follow as not admitted before anything else
/// reaches the screen (R54).
pub fn revocation_cut_at_once(first_after_push: &SessionObservation) -> Result<(), String> {
    match first_after_push {
        SessionObservation::Ended(EndReason::NotAdmitted) => Ok(()),
        other => Err(format!(
            "after the revocation the screen got {other:?}, not a notAdmitted ending"
        )),
    }
}

/// The item a saved event's follow frame carries, as the Router's bytes.
pub fn frame_item(frame: &str) -> String {
    #[derive(Deserialize)]
    struct EventFrame<'frame> {
        #[serde(borrow)]
        record: Record<'frame>,
    }
    #[derive(Deserialize)]
    struct Record<'frame> {
        #[serde(borrow)]
        payload: Payload<'frame>,
    }
    #[derive(Deserialize)]
    struct Payload<'frame> {
        #[serde(borrow)]
        item: &'frame RawValue,
    }
    let event: EventFrame<'_> = serde_json::from_str(frame).unwrap();
    event.record.payload.item.get().to_owned()
}
