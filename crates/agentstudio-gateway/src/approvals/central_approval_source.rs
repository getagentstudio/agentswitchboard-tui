pub type CentralPersonLinkApprovalSource =
    agentstudio_gateway_core::approvals::central_approval_source::CentralPersonLinkApprovalSource<
        crate::remote::person_link_settings::PersonLinkUrl,
    >;
#[cfg(test)]
#[path = "central_approval_source_test.rs"]
mod tests;
