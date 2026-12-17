/**
 * Every adopted case of gw/DEL-08's V15 and of pq-cryptography's V3 (with
 * R4/R5), each named by the exact tests that prove it. A case passes only
 * when each of its tests was listed and passed alone; a journey with some
 * passing test is not enough. Tests are named as nextest lists them:
 * `<binary id> <module path>::<test>`.
 */

/** One adopted case and the tests that prove it. */
export interface RequiredCase {
  readonly id: string;
  readonly tests: readonly string[];
}

const wire = "agentstudio-link-wire";
const core = "agentstudio-link-core";
const e2e = "agentstudio-link-quiche::e2e";
const ticketFrame = `${wire} wire_frame_decoder::wire_ticket_frame_test`;
const introduction = `${e2e} v15_introduction_core`;
const negative = `${e2e} v15_negative_controls`;
const barriers = `${e2e} v15_release_barriers`;
const interleaving = `${e2e} v15_release_interleaving`;
const replacement = `${e2e} v15_replacement_refresh`;

export const introductionRequiredCases: readonly RequiredCase[] = [
  {
    id: "V15 ready record, ML-DSA-65 CertificateVerify, ticket and read on one connection",
    tests: [
      `${introduction}::v15_the_proved_key_the_160_workspace_ticket_and_the_read_share_one_connection`,
    ],
  },
  {
    id: "V15 read before PresentWorkspaceTicket refused TicketRequired, never queued or replayed",
    tests: [`${negative}::v15_page_and_follow_streams_before_any_ticket_are_refused_and_never_replayed`],
  },
  {
    id: "V15 PresentWorkspaceTicket over 16 KiB refused at the frame boundary",
    tests: [
      `${negative}::v15_a_ticket_one_byte_over_16_kib_is_refused_at_the_frame_boundary`,
      `${ticketFrame}::a_ticket_one_byte_over_the_limit_is_refused_at_the_frame_boundary`,
      `${ticketFrame}::the_ticket_bound_holds_over_every_payload_length`,
    ],
  },
  {
    id: "V15 wrong ML-DSA-65 key refused in the handshake",
    tests: [`${introduction}::v15_a_reached_far_end_with_another_key_is_refused_bad_certificate`],
  },
  {
    id: "V15 superseded, expired or syncing identity refused before dial",
    tests: [
      `${introduction}::v15_no_snapshot_and_a_record_at_its_not_after_are_not_dialled`,
      `${introduction}::v15_gaps_malformed_rows_and_stale_generations_hold_the_machine_syncing`,
      `${introduction}::v15_a_replacement_between_pin_selection_and_presentation_sends_nothing`,
      `${core} peer_directory::peer_directory_test::the_directory_dials_only_a_ready_current_unexpired_record`,
    ],
  },
  {
    id: "V15 live identity replacement cuts the follow at release; next dial without restart",
    tests: [
      `${replacement}::v15_a_live_replacement_cuts_the_follow_at_release_and_the_next_dial_reaches_it`,
      `${barriers}::v15_the_daemons_own_identity_replacement_closes_its_old_connection`,
    ],
  },
  {
    id: "V15 stale address refused; an unintroduced machine not dialled",
    tests: [
      `${introduction}::v15_a_stale_address_is_refused_and_the_current_one_is_reached`,
      `${introduction}::v15_a_machine_central_never_introduced_is_not_dialled`,
    ],
  },
  {
    id: "V15 wrong build trusting the gateway's claim fails the oracle",
    tests: [`${negative}::v15_wrong_build_trusting_the_gateways_claim_fails_the_oracle`],
  },
  {
    id: "V15 another workspace refused with no hint and no Router read",
    tests: [`${introduction}::v15_ungranted_unknown_and_local_only_sessions_end_alike_with_no_router_read`],
  },
  {
    id: "V15 stale membership generation or revoked kid refused at admission and release",
    tests: [
      `${barriers}::v15_an_organization_revision_advance_cuts_the_quiet_follow`,
      `${barriers}::v15_a_person_revision_advance_cuts_the_quiet_follow`,
      `${barriers}::v15_a_workspace_auth_epoch_advance_cuts_the_quiet_follow`,
      `${barriers}::v15_an_allowance_generation_advance_cuts_the_quiet_follow`,
      `${barriers}::v15_a_revoked_kid_cuts_the_quiet_follow`,
      `${barriers}::v15_the_authority_feed_going_unavailable_cuts_the_quiet_follow`,
      `${barriers}::v15_a_new_authority_feed_epoch_cuts_the_quiet_follow`,
      `${barriers}::v15_a_page_prepared_behind_a_full_window_releases_nothing_after_a_cut`,
      `${barriers}::v15_a_follow_event_partway_through_a_frame_releases_nothing_after_a_cut`,
      `${core} connection_grant::connection_grant_campaign_test::reads_follow_the_grant_and_the_fences_at_admission_and_release`,
    ],
  },
  {
    id: "V15 authority change committed between the release sweep and a write's or finish's hand-over releases nothing",
    tests: [
      `${interleaving}::v15_a_change_committed_between_the_sweep_and_a_page_writes_hand_over_releases_nothing`,
      `${interleaving}::v15_a_change_committed_between_the_sweep_and_a_follow_writes_hand_over_releases_nothing`,
      `${interleaving}::v15_a_change_committed_just_before_a_pages_finish_publishes_nothing`,
    ],
  },
  {
    id: "V15 altered ticket fails its ML-DSA-65 signature",
    tests: [`${negative}::v15_an_altered_ticket_fails_its_ml_dsa_65_signature_and_no_read_is_asked`],
  },
  {
    id: "PQ-V3 ticket carried after the envelope up to 16 KiB; never inside a request envelope",
    tests: [
      `${ticketFrame}::a_ticket_at_the_16_kib_limit_round_trips_after_the_envelope`,
      `${ticketFrame}::a_ticket_carried_inside_a_request_envelope_is_refused_as_oversized`,
      `${ticketFrame}::payload_bytes_after_a_ticket_answer_are_refused`,
      `${negative}::v15_a_ticket_on_a_page_stream_is_never_verified_or_installed`,
      `${negative}::v15_a_ticket_on_an_admitted_page_or_follow_stream_is_never_verified_or_installed`,
    ],
  },
  {
    id: "PQ-V3 ticket expiry cuts the open follow at release on the injected clock",
    tests: [
      `${barriers}::v15_ticket_expiry_cuts_the_quiet_follow_on_the_clocks_own_wake`,
      `${replacement}::v15_a_follow_held_under_grant_a_is_cut_at_as_expiry_while_grant_b_serves_new_reads`,
    ],
  },
  {
    id: "PQ-R4 refresh for another person, organization or machine refused; reads keep their grant",
    tests: [
      `${replacement}::v15_a_refresh_for_another_person_or_machine_is_refused_and_changes_no_grant`,
      `${core} connection_grant::connection_grant_test::a_refresh_naming_another_person_organization_or_machine_is_refused_alone`,
      `${core} connection_grant::connection_grant_test::a_read_held_under_grant_a_is_cut_at_as_expiry_while_grant_b_admits_new_reads`,
    ],
  },
];

/** The problems of each required case: a test not listed, or without a lone PASS. */
export function requiredCaseProblems(
  cases: readonly RequiredCase[],
  listedKeys: ReadonlySet<string>,
  statuses: ReadonlyMap<string, ReadonlySet<string>>,
): readonly string[] {
  const problems: string[] = [];
  for (const requiredCase of cases) {
    if (requiredCase.tests.length === 0) problems.push(`${requiredCase.id}: names no test`);
    for (const key of requiredCase.tests) {
      const seen = [...(statuses.get(key) ?? [])];
      if (!listedKeys.has(key)) problems.push(`${requiredCase.id}: ${key} not listed`);
      else if (seen.length !== 1 || seen[0] !== "PASS") {
        problems.push(`${requiredCase.id}: ${key} ${seen.length === 0 ? "no result" : seen.join(", ")}`);
      }
    }
  }
  return problems;
}

/** One outcome line per required case, for a run that passed. */
export function requiredCaseOutcomes(cases: readonly RequiredCase[]): readonly string[] {
  return cases.map((requiredCase) => `${requiredCase.id}: ${requiredCase.tests.length}/${requiredCase.tests.length} tests passed`);
}
