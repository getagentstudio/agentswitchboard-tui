//! Deliberately no directory or approval authority in this call's inputs.
use super::{
    GatewayCallOutcome,
    tool_json_encoding::{encode_tool_response, refusal},
};
use crate::session::{gateway_scope::GatewayScope, session_source::SessionSource};
use agentstudio_gateway_contract::{
    local_gateway_wire::{EnvelopeCode, RequestId},
    session_activity::{Activity, ActivityQuery, ActivityReply, ActivityRow, MAX_ACTIVITY_TARGETS},
};
use agentstudio_link_core::LinkClock;
use futures_util::{StreamExt, stream};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
pub(super) async fn answer_activity(
    source: &impl SessionSource,
    scope: &GatewayScope,
    local: bool,
    clock: &dyn LinkClock,
    id: RequestId,
    args: &str,
    cancel: CancellationToken,
) -> GatewayCallOutcome {
    let Ok(ActivityQuery { targets }) = serde_json::from_str(args) else {
        return refusal(EnvelopeCode::InvalidFrame);
    };
    if targets.is_empty() || targets.len() > MAX_ACTIVITY_TARGETS {
        return refusal(EnvelopeCode::InvalidFrame);
    }
    let mut rows = targets
        .iter()
        .map(|target| ActivityRow {
            target: target.clone(),
            activity: Activity::Unknown,
        })
        .collect::<Vec<_>>();
    let timeout = clock.sleep_until(clock.now().after(Duration::from_secs(5)));
    tokio::pin!(timeout);
    let reads = stream::iter(targets.into_iter().enumerate())
        .map(|(index, target)| {
            let stop = cancel.child_token();
            async move {
                let activity = if local && target.is_valid() && scope.allows(&target) {
                    source.local_activity(target, stop).await.checked()
                } else {
                    Activity::Unknown
                };
                (index, activity)
            }
        })
        .buffer_unordered(2);
    tokio::pin!(reads);
    loop {
        tokio::select! {
            biased;
            ()=cancel.cancelled()=>break,
            ()=&mut timeout=>break,
            item=reads.next()=>match item{
                Some((index,activity))=>if let Some(row)=rows.get_mut(index){row.activity=activity},
                None=>break
            }
        }
    }
    encode_tool_response(id, ActivityReply { rows }, false)
}
