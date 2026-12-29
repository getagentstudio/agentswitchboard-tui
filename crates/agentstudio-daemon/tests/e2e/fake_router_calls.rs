//! How the fake Router answers one `/mcp/session` call: it reads the caller's
//! reader id and `SwitchboardTicket`, verifies the ticket itself (R2), and
//! answers a page or search as one JSON-RPC result, or a follow as an event
//! stream. A call whose connection goes before it is answered is counted
//! (M10, R9); a page or a search can be held until the case releases it.

use std::convert::Infallible;
use std::sync::Arc;

use agentstudio_link_wire::WorkspaceTicketBytes;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::{Request, Response, header};
use serde::Deserialize;
use serde_json::value::RawValue;
use switchboard_session_calls::{
    FollowRequest, HitMatch, InspectRequest, PageRequest, PageResponse, PageSelector,
    SearchRequest, SearchSelector, SessionCallResponse, SessionTargetError, StartAgainReason,
};
use tokio::sync::{mpsc, watch};
use workspace_ids::SessionReadAddress;

use crate::central_ticket_fixture::v7_text;
use crate::fake_router_sessions::{
    FakeSession, FollowFrom, PageWindow, cut_page, end_frame, event_frame, follow_from,
    inspect_reply, page_reply, refused_reply, search_refused_reply, search_reply, start_again_end,
    start_again_reply, too_large_reply,
};
use crate::fake_session_router::{
    Follower, Pin, RouterBody, RouterCall, RouterSnapshot, RouterState, Shared,
};

const FOLLOW_FRAME_NOTIFICATION: &str = "notifications/switchboard/session_follow_frame";

/// One follow frame as the Router's notification event.
pub fn notification(frame: &str) -> Bytes {
    Bytes::from(format!(
        "data: {{\"jsonrpc\":\"2.0\",\"method\":\"{FOLLOW_FRAME_NOTIFICATION}\",\"params\":{{\"frame\":{frame}}}}}\n\n"
    ))
}

fn result_text(reply: &str) -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"content\":[],\"structuredContent\":{reply}}}}}"
    )
}

fn unary(reply: &str) -> Response<RouterBody> {
    let mut response = Response::new(Full::new(Bytes::from(result_text(reply))).boxed());
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    response
}

/// Counts a call whose connection went before the Router answered it.
struct UnansweredCall {
    shared: Arc<Shared>,
    answered: bool,
}

impl Drop for UnansweredCall {
    fn drop(&mut self) {
        if !self.answered {
            self.shared.with(|state| state.seen.dropped_calls += 1);
        }
    }
}

#[derive(Deserialize)]
struct RpcCall {
    params: RpcParams,
}

#[derive(Deserialize)]
struct RpcParams {
    name: String,
    arguments: Box<RawValue>,
}

/// Waits while `hold` is on, counting the call in `holding` meanwhile.
async fn wait_while_held(
    shared: &Shared,
    hold: &watch::Sender<bool>,
    holding: impl Fn(&mut RouterSnapshot) -> &mut u64,
) {
    let mut held = hold.subscribe();
    if *held.borrow_and_update() {
        shared.with(|state| *holding(&mut state.seen) += 1);
        while *held.borrow_and_update() {
            held.changed().await.unwrap();
        }
        shared.with(|state| *holding(&mut state.seen) -= 1);
    }
}

/// The fake Router's answer to one call.
pub async fn answer(shared: Arc<Shared>, request: Request<Incoming>) -> Response<RouterBody> {
    let header_text = |name: &str| {
        request
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let reader = header_text("mcp-session-id").unwrap_or_default();
    let ticket = header_text("authorization")
        .and_then(|value| value.strip_prefix("SwitchboardTicket ").map(str::to_owned))
        .and_then(|token| WorkspaceTicketBytes::new(token.into_bytes()).ok());
    if request.method() == hyper::Method::DELETE && request.uri().path() == "/mcp/session" {
        shared.with(|state| {
            state.pins.retain(|_, pin| {
                pin.reader != reader
                    || !state
                        .sessions
                        .get(&pin.session_id)
                        .and_then(|session| session.workspace)
                        .zip(ticket.as_ref())
                        .is_some_and(|(workspace, ticket)| state.checks.admits(ticket, workspace))
            });
        });
        return Response::builder()
            .status(204)
            .body(Full::new(Bytes::new()).boxed())
            .unwrap();
    }
    // The whole request is read first, so the connection is watched for its
    // close while the answer is held.
    let body = request.into_body().collect().await.unwrap().to_bytes();
    if serde_json::from_slice::<serde_json::Value>(&body).unwrap()["method"] == "tools/list" {
        let first = shared.with(|state| {
            state.seen.catalog_requests += 1;
            state.faults.first_catalog
        });
        if first {
            return Response::new(Full::new(Bytes::from_static(br#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"session_command_submit"}]}}"#)).boxed());
        }
        return Response::new(
            Full::new(Bytes::from_static(
                br#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"session_capabilities"}]}}"#,
            ))
            .boxed(),
        );
    }
    let call: RpcCall = serde_json::from_slice(&body).unwrap();
    let mut unanswered = UnansweredCall {
        shared: shared.clone(),
        answered: false,
    };
    let arguments = call.params.arguments.get();
    let response = match call.params.name.as_str() {
        "session_read_page" => {
            wait_while_held(&shared, &shared.hold, |seen| &mut seen.holding_pages).await;
            unary(&shared.with(|state| state.page(&reader, ticket.as_ref(), arguments)))
        }
        "session_read_search" => {
            wait_while_held(&shared, &shared.hold_search, |seen| {
                &mut seen.holding_searches
            })
            .await;
            unary(&shared.with(|state| state.search(&reader, ticket.as_ref(), arguments)))
        }
        "session_read_inspect" => {
            unary(&shared.with(|state| state.inspect(&reader, ticket.as_ref(), arguments)))
        }
        name @ ("session_command_stage_begin"
        | "session_command_stage_append"
        | "session_command_stage_finalize") => {
            let args: serde_json::Value = serde_json::from_str(arguments).unwrap();
            let address = serde_json::from_value(args["address"].clone()).unwrap();
            let reply = shared.with(|state| {
                assert!(state.admitted(&address, ticket.as_ref()));
                state
                    .seen
                    .upload
                    .answer(name, &args, state.faults.append_loss)
            });
            if let Some(value) = reply {
                unary(&value.to_string())
            } else {
                let mut response = unary("{}");
                *response.status_mut() = hyper::StatusCode::SERVICE_UNAVAILABLE;
                response
            }
        }
        "session_command_status" => {
            shared.with(|state| state.seen.status_requests += 1);
            unary(&refused_reply())
        }
        "session_command_submit" => {
            unary(&shared.with(|state| state.submit(&reader, ticket.as_ref(), arguments)))
        }
        "session_read_follow" => follow(&shared, &reader, ticket.as_ref(), arguments),
        _ => unary(&refused_reply()),
    };
    unanswered.answered = true;
    response
}

impl RouterState {
    fn record(
        &mut self,
        tool: &str,
        reader: &str,
        session_id: Option<&str>,
        admitted: bool,
        arguments: &str,
    ) {
        self.seen.calls.push(RouterCall {
            tool: tool.to_owned(),
            reader: reader.to_owned(),
            session_id: session_id.map(str::to_owned),
            admitted,
            arguments: arguments.to_owned(),
        });
    }

    /// The session `address` names, if `ticket` admits reading it.
    fn admitted(
        &self,
        address: &SessionReadAddress,
        ticket: Option<&WorkspaceTicketBytes>,
    ) -> bool {
        let workspace = self
            .sessions
            .get(address.session_id.as_str())
            .and_then(|session| session.workspace);
        match (workspace, ticket) {
            (Some(workspace), Some(ticket)) => self.checks.admits(ticket, workspace),
            _ => false,
        }
    }

    fn fresh_name(&mut self, tag: u8) -> String {
        self.next_name += 1;
        v7_text(tag, self.next_name)
    }

    fn page(
        &mut self,
        reader: &str,
        ticket: Option<&WorkspaceTicketBytes>,
        arguments: &str,
    ) -> String {
        let Ok(request) = serde_json::from_str::<PageRequest>(arguments) else {
            self.record("page", reader, None, false, arguments);
            return refused_reply();
        };
        let address = request.address.clone();
        let session_id = address.session_id.as_str().to_owned();
        let admitted = self.admitted(&address, ticket);
        self.record("page", reader, Some(&session_id), admitted, arguments);
        if !admitted {
            return refused_reply();
        }
        let session = self.sessions[&session_id].clone();
        let (pin_text, as_of, window, hit) = match &request.selector {
            PageSelector::Newest => (
                self.fresh_name(0x50),
                session.newest(),
                PageWindow::Newest,
                None,
            ),
            PageSelector::OlderThan { pin_id, before } => {
                let Some(pin) = self.pins.get(pin_id.as_str()).filter(|pin| {
                    pin.reader == reader
                        && pin.session_id == session_id
                        && pin.history_id == session.history_id
                }) else {
                    return start_again_reply(address, StartAgainReason::PinExpired);
                };
                (
                    pin_id.to_string(),
                    pin.as_of,
                    PageWindow::OlderThan(before.get()),
                    None,
                )
            }
            PageSelector::NewerThan { .. } => {
                return start_again_reply(address, StartAgainReason::PositionUnknown);
            }
            PageSelector::Around { target } => {
                let place = target.place.get();
                if target.history_id != session.history_id || session.item(place).is_none() {
                    let reply: PageResponse = SessionCallResponse::TargetError {
                        address,
                        error: SessionTargetError::HitExpired,
                    };
                    return serde_json::to_string(&reply).unwrap();
                }
                let hit = if target.revision.get() == place {
                    HitMatch::Unchanged
                } else {
                    HitMatch::Changed
                };
                (
                    self.fresh_name(0x50),
                    session.newest(),
                    PageWindow::Around(place),
                    Some(hit),
                )
            }
        };
        self.pins.insert(
            pin_text.clone(),
            Pin {
                reader: reader.to_owned(),
                session_id: session_id.clone(),
                history_id: session.history_id.clone(),
                as_of,
            },
        );
        match cut_page(
            &session.items,
            as_of,
            window,
            request.limit.get(),
            request.max_bytes.get(),
            self.faults.whole_history_pages,
        ) {
            Ok(cut) => page_reply(
                address,
                pin_text.parse().unwrap(),
                session.history_id.clone(),
                as_of,
                cut,
                hit,
            ),
            Err(needed) => too_large_reply(address, needed),
        }
    }

    fn inspect(
        &mut self,
        reader: &str,
        ticket: Option<&WorkspaceTicketBytes>,
        arguments: &str,
    ) -> String {
        let Ok(request) = serde_json::from_str::<InspectRequest>(arguments) else {
            self.record("inspect", reader, None, false, arguments);
            return refused_reply();
        };
        let session_id = request.address.session_id.as_str().to_owned();
        let admitted = self.admitted(&request.address, ticket);
        self.record("inspect", reader, Some(&session_id), admitted, arguments);
        if !admitted {
            return refused_reply();
        }
        inspect_reply(request.address, &self.sessions[&session_id])
    }

    /// Takes a command the ticket admits on record; anything else is refused.
    fn submit(
        &mut self,
        reader: &str,
        ticket: Option<&WorkspaceTicketBytes>,
        arguments: &str,
    ) -> String {
        #[derive(Deserialize)]
        struct Addressed {
            address: SessionReadAddress,
        }
        let address = serde_json::from_str::<Addressed>(arguments)
            .ok()
            .map(|call| call.address);
        let session_id = address.as_ref().map(|address| address.session_id.as_str());
        let admitted = address
            .as_ref()
            .is_some_and(|address| self.admitted(address, ticket));
        self.record("submit", reader, session_id, admitted, arguments);
        if admitted {
            r#"{"kind":"answered","ending":{"kind":"received","eventNumber":42}}"#.to_owned()
        } else {
            refused_reply()
        }
    }

    fn search(
        &mut self,
        reader: &str,
        ticket: Option<&WorkspaceTicketBytes>,
        arguments: &str,
    ) -> String {
        let request = serde_json::from_str::<SearchRequest>(arguments).ok();
        let verified = ticket.is_some_and(|ticket| self.checks.verifies(ticket));
        self.record(
            "search",
            reader,
            None,
            verified && request.is_some(),
            arguments,
        );
        let (Some(request), Some(ticket), true) = (request, ticket, verified) else {
            return search_refused_reply();
        };
        let SearchSelector::Words { words } = &request.selector else {
            return search_refused_reply();
        };
        let admitted: Vec<&FakeSession> = self
            .sessions
            .values()
            .filter(|session| {
                session
                    .workspace
                    .is_some_and(|workspace| self.checks.admits(ticket, workspace))
            })
            .collect();
        let index = self.next_name + 1;
        let reply = search_reply(index, &self.machine_id, &admitted, words.as_str());
        self.next_name = index;
        reply
    }
}

/// Ends the follow when its stream goes before the Router ended it.
struct OpenFollow {
    shared: Arc<Shared>,
    id: u64,
}

impl Drop for OpenFollow {
    fn drop(&mut self) {
        let id = self.id;
        self.shared.with(|state| {
            let before = state.follows.len();
            state.follows.retain(|follower| follower.id != id);
            if state.follows.len() < before {
                state.seen.follows_dropped += 1;
            }
        });
    }
}

fn follow(
    shared: &Arc<Shared>,
    reader: &str,
    ticket: Option<&WorkspaceTicketBytes>,
    arguments: &str,
) -> Response<RouterBody> {
    let (sink, frames) = mpsc::unbounded_channel::<Bytes>();
    let id = shared.with(|state| {
        let request = serde_json::from_str::<FollowRequest>(arguments).ok();
        let address = request.as_ref().map(|request| request.address.clone());
        let session_id = address
            .as_ref()
            .map(|address| address.session_id.as_str().to_owned());
        let admitted = address
            .as_ref()
            .is_some_and(|address| state.admitted(address, ticket));
        state.record("follow", reader, session_id.as_deref(), admitted, arguments);
        let (Some(request), Some(address), Some(session_id), true) =
            (request, address, session_id, admitted)
        else {
            let end = end_frame(1, switchboard_session_calls::FollowEnd::Refused);
            let _ = sink.send(Bytes::from(format!("data: {}\n\n", result_text(&end))));
            return None;
        };
        let session = state.sessions[&session_id].clone();
        let from = follow_from(
            &session,
            &request.start,
            state.restarts > 0,
            state.faults.restart_starts_again,
        );
        match from {
            FollowFrom::StartAgain(reason) => {
                let end = end_frame(1, start_again_end(address, reason));
                let _ = sink.send(Bytes::from(format!("data: {}\n\n", result_text(&end))));
                None
            }
            FollowFrom::After(after) => {
                let mut next_ordinal = 1;
                for item in session.items.iter().filter(|item| item.order.get() > after) {
                    let _ = sink.send(notification(&event_frame(next_ordinal, &session, item)));
                    next_ordinal += 1;
                }
                let id = state.next_follow;
                state.next_follow += 1;
                state.follows.push(Follower {
                    id,
                    session_id,
                    next_ordinal,
                    sink,
                });
                Some(id)
            }
        }
    });
    let open = id.map(|id| OpenFollow {
        shared: shared.clone(),
        id,
    });
    let stream = futures_util::stream::unfold((frames, open), |(mut frames, open)| async move {
        frames
            .recv()
            .await
            .map(|bytes| (Ok::<_, Infallible>(Frame::data(bytes)), (frames, open)))
    });
    let mut response = Response::new(StreamBody::new(stream).boxed());
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/event-stream"),
    );
    response
}
