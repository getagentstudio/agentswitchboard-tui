//! Independent record of daemon upgrades, separate from the gateway RPC socket.
use super::{
    AUTHORIZATION, Central, ErrorResponse, ORIGIN, PERSON_BEARER, PERSON_BEARER_V2, Request,
    RevocationSyncChunk, Route, SEC_WEBSOCKET_PROTOCOL, StatusCode,
};

use central_link_protocol::ticket_authority_feed::AuthorityFloor;

pub const TOKENS: [&str; 3] = [
    "synthetic.authority.alpha",
    "synthetic.authority.beta",
    "synthetic.authority.gamma",
];
#[derive(Default)]
pub struct AuthorityRecord {
    pub attempts: Vec<usize>,
    pub machine: usize,
    pub replays: usize,
    pub wrong_scope: bool,
    pub reject_next: bool,
    pub throttle: bool,
}

impl AuthorityRecord {
    pub(super) fn gate(
        &mut self,
        request: &Request,
        route: &mut Route,
    ) -> Option<Result<(), ErrorResponse>> {
        if request.uri().path().ends_with("/link") {
            self.machine += 1;
            return None;
        }
        let headers = request.headers();
        let protocol = headers.get(SEC_WEBSOCKET_PROTOCOL)?.to_str().ok()?;
        let token = protocol.strip_prefix("switchboard.v1, bearer.")?;
        if token == PERSON_BEARER || token == PERSON_BEARER_V2 {
            return None;
        }
        let mut error = ErrorResponse::new(None);
        *error.status_mut() = StatusCode::UNAUTHORIZED;
        let Some(id) = TOKENS.iter().position(|value| *value == token) else {
            return Some(Err(error));
        };
        if self.attempts.contains(&id) {
            self.replays += 1;
            return Some(Err(error));
        }
        self.attempts.push(id);
        if !request.uri().path().ends_with("/ws/cli")
            || headers.get_all(SEC_WEBSOCKET_PROTOCOL).iter().count() != 1
            || headers.contains_key(ORIGIN)
            || headers.contains_key(AUTHORIZATION)
            || headers.contains_key("dpop")
        {
            return Some(Err(error));
        }
        if self.throttle && id < 2 {
            *error.status_mut() = if id == 0 {
                StatusCode::SERVICE_UNAVAILABLE
            } else {
                StatusCode::TOO_MANY_REQUESTS
            };
            if id == 1 {
                error
                    .headers_mut()
                    .insert("retry-after", hyper::header::HeaderValue::from_static("60"));
            }
            return Some(Err(error));
        }
        *route = Route::Authority;
        Some(Ok(()))
    }

    pub(super) fn scope(
        &mut self,
        mut chunk: RevocationSyncChunk,
        central: &Central,
    ) -> RevocationSyncChunk {
        let expected =
            central.persons[usize::from(std::mem::take(&mut self.wrong_scope))].to_string();
        chunk.floors.retain(|floor| match floor {
            AuthorityFloor::Person { person_id, .. }
            | AuthorityFloor::Membership { person_id, .. } => person_id.as_str() == expected,
            _ => true,
        });
        chunk
    }
}
