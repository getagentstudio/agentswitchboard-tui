use std::io;

use agentstudio_gateway_contract::{
    local_approval_wire::{
        ApprovalDecideArguments, ApprovalDecideReply, SessionApprovalsArguments,
        SessionApprovalsReply,
    },
    local_gateway_wire::{
        EndedFrame, EnvelopeRefusal, GapFrame, HeartbeatFrame, ItemFrame, LivePieceFrame,
        PluginApprovalState, PluginDrivingState, PluginInterruptRequest, PluginInterruptResponse,
        PluginLinkState, PluginSessionDriving, PluginStaleEvent, PluginStatusRequest,
        PluginStatusResponse, PluginWitnessAckRequest, PluginWitnessAckResponse,
        PluginWitnessAnswerRequest, PluginWitnessAnswerResponse, PluginWitnessBeginEvent,
        PluginWitnessCheckEvent, ProtocolErrorFrame, SnapshotEndFrame,
    },
    plugin_search_wire::{
        PluginHitContextRequest, PluginHitContextResponse, PluginOpenHitRequest,
        PluginOpenHitResponse, PluginSearchOpenEvent, PluginSearchRequest, PluginSearchResponse,
    },
    session_command_wire::{
        SessionBodyRangeArguments, SessionCommandArguments, SessionCommandResult,
        SessionCommandStatusArguments,
    },
    session_commands_ext_wire::{
        ClientTool, CommandResponse, Routed, SessionCapabilitiesArguments, SessionCreateArguments,
        SessionCreateReply, SideDispose, SideFork, SideKeep, StageResponse, client, side_question,
    },
    session_contract::InspectResult,
    session_focus_wire::{
        PluginFocusRequest, PluginFocusResponse, SessionFocusArguments, SessionFocusResult,
    },
    session_list_wire::{SessionListArguments, SessionListReply},
    session_read_wire::{
        GatewayCounters, GatewayStatsArguments, ReadPageArguments, ReadPageReply, SearchArguments,
        SearchReply,
    },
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
    live_piece: LivePieceFrame,
    protocol_error: ProtocolErrorFrame,
    inspect_result: InspectResult,
    session_create_arguments: SessionCreateArguments,
    session_create_reply: SessionCreateReply,
    session_capabilities_arguments: SessionCapabilitiesArguments,
    session_capabilities_reply: Routed<client::CapabilitiesResponse>,
    client_tool: ClientTool,
    session_side_question: Routed<side_question::SideQuestionResponse>,
    session_side_question_cancel: Routed<side_question::SideQuestionResponse>,
    session_side_question_status: Routed<side_question::SideQuestionResponse>,
    session_side_fork: Routed<client::ClientReply<SideFork>>,
    session_side_keep: Routed<client::ClientReply<SideKeep>>,
    session_side_dispose: Routed<client::ClientReply<SideDispose>>,
    session_start_options: Routed<client::StartOptionsResponse>,
    session_files_find: Routed<client::FilesFindResponse>,
    session_settings_change: Routed<client::SettingsChangeResponse>,
    session_attachment_stage: Routed<StageResponse>,
    session_attachment_finalize: Routed<CommandResponse>,
    recovery_observation: agentstudio_gateway_contract::session_read_wire::RecoveryObservation,
    session_list_arguments: SessionListArguments,
    session_list_reply: SessionListReply,
    read_page_arguments: ReadPageArguments,
    read_page_reply: ReadPageReply,
    search_arguments: SearchArguments,
    search_reply: SearchReply,
    gateway_stats_arguments: GatewayStatsArguments,
    gateway_counters: GatewayCounters,
    plugin_link_state: PluginLinkState,
    plugin_approval_state: PluginApprovalState,
    plugin_status_request: PluginStatusRequest,
    plugin_status_response: PluginStatusResponse,
    plugin_session_driving: PluginSessionDriving,
    plugin_driving_state: PluginDrivingState,
    plugin_interrupt_request: PluginInterruptRequest,
    plugin_interrupt_response: PluginInterruptResponse,
    plugin_stale_event: PluginStaleEvent,
    plugin_witness_begin_event: PluginWitnessBeginEvent,
    plugin_witness_ack_request: PluginWitnessAckRequest,
    plugin_witness_ack_response: PluginWitnessAckResponse,
    plugin_witness_check_event: PluginWitnessCheckEvent,
    plugin_witness_answer_request: PluginWitnessAnswerRequest,
    plugin_witness_answer_response: PluginWitnessAnswerResponse,
    plugin_search_request: PluginSearchRequest,
    plugin_search_response: PluginSearchResponse,
    plugin_hit_context_request: PluginHitContextRequest,
    plugin_hit_context_response: PluginHitContextResponse,
    plugin_open_hit_request: PluginOpenHitRequest,
    plugin_open_hit_response: PluginOpenHitResponse,
    plugin_search_open_event: PluginSearchOpenEvent,
    session_focus_arguments: SessionFocusArguments,
    session_focus_result: SessionFocusResult,
    plugin_focus_request: PluginFocusRequest,
    plugin_focus_response: PluginFocusResponse,
    session_command_arguments: SessionCommandArguments,
    session_command_status_arguments: SessionCommandStatusArguments,
    session_body_range_arguments: SessionBodyRangeArguments,
    session_command_result: SessionCommandResult,
    session_approvals_arguments: SessionApprovalsArguments,
    session_approvals_reply: SessionApprovalsReply,
    approval_decide_arguments: ApprovalDecideArguments,
    approval_decide_reply: ApprovalDecideReply,
}

fn main() -> Result<(), serde_json::Error> {
    serde_json::to_writer_pretty(io::stdout().lock(), &schema_for!(LocalFrameSchemas))
}
