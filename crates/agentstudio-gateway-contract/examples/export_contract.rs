use std::io;

use agentstudio_gateway_contract::local_gateway_wire::{
    EndedFrame, EnvelopeRefusal, GapFrame, HeartbeatFrame, ItemFrame, PluginApprovalState,
    PluginLinkState, PluginStaleEvent, PluginStatusRequest, PluginStatusResponse,
    PluginWitnessAckRequest, PluginWitnessAckResponse, PluginWitnessAnswerRequest,
    PluginWitnessAnswerResponse, PluginWitnessBeginEvent, PluginWitnessCheckEvent,
    ProtocolErrorFrame, ReadPageArguments, ReadPageResult, SnapshotEndFrame,
};
use schemars::{JsonSchema, schema_for};

#[derive(JsonSchema)]
#[expect(
    dead_code,
    reason = "fields exist only to name each frame in the exported schema; nothing reads them"
)]
struct LocalFrameSchemas {
    envelope_refusal: EnvelopeRefusal,
    item: ItemFrame,
    snapshot_end: SnapshotEndFrame,
    heartbeat: HeartbeatFrame,
    gap: GapFrame,
    ended: EndedFrame,
    protocol_error: ProtocolErrorFrame,
    read_page_arguments: ReadPageArguments,
    read_page_result: ReadPageResult,
    plugin_link_state: PluginLinkState,
    plugin_approval_state: PluginApprovalState,
    plugin_status_request: PluginStatusRequest,
    plugin_status_response: PluginStatusResponse,
    plugin_stale_event: PluginStaleEvent,
    plugin_witness_begin_event: PluginWitnessBeginEvent,
    plugin_witness_ack_request: PluginWitnessAckRequest,
    plugin_witness_ack_response: PluginWitnessAckResponse,
    plugin_witness_check_event: PluginWitnessCheckEvent,
    plugin_witness_answer_request: PluginWitnessAnswerRequest,
    plugin_witness_answer_response: PluginWitnessAnswerResponse,
}

fn main() -> Result<(), serde_json::Error> {
    serde_json::to_writer_pretty(io::stdout().lock(), &schema_for!(LocalFrameSchemas))
}
