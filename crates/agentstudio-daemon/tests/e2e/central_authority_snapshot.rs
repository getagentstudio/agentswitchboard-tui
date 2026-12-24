//! What Central publishes of its ticket authority: its signing key and every floor of
//! `Central::fence`, as a feed's first snapshot carries them.
use crate::central_ticket_fixture::Central;
use base64::Engine as _;
use central_link_protocol::ticket_authority_feed::{
    AuthorityFloor, PublishedKeyState, PublishedTicketKey,
};

fn ids<T: std::str::FromStr>(text: impl ToString) -> T
where
    T::Err: std::fmt::Debug,
{
    text.to_string().parse().unwrap()
}

pub fn published_keys(central: &Central) -> Vec<PublishedTicketKey> {
    vec![PublishedTicketKey {
        kid: ids(central.kid),
        lifecycle: PublishedKeyState::Active,
        public_key: base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(central.signing_public_key()),
    }]
}

pub fn published_floors(central: &Central) -> Vec<AuthorityFloor> {
    let fence = central.fence(1);
    let organization = AuthorityFloor::Organization {
        revision: 1,
        admits: true,
    };
    let persons = fence
        .person_revisions
        .iter()
        .map(|(person, revision)| AuthorityFloor::Person {
            person_id: ids(person),
            revision: *revision,
            admits: true,
        });
    let memberships = fence
        .workspace_auth_epochs
        .iter()
        .map(|((person, workspace), epoch)| AuthorityFloor::Membership {
            person_id: ids(person),
            workspace_id: ids(workspace),
            workspace_auth_epoch: *epoch,
            reads_sessions: true,
        });
    let allowances = fence
        .allowance_generations
        .iter()
        .map(|(workspace, generation)| AuthorityFloor::Allowance {
            workspace_id: ids(workspace),
            allowance_generation: *generation,
            active: true,
        });
    std::iter::once(organization)
        .chain(persons)
        .chain(memberships)
        .chain(allowances)
        .collect()
}
