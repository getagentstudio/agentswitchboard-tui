use crate::central_authority_feed::{CentralAuthorityFeed, FeedOutcome, fail_closed};
use agentstudio_link_quiche::DaemonAuthority;
use agentstudio_router_broker::{
    broker_wire::{AuthorityBrokerFrame as Frame, BrokerOpeningRequest, read_feed, write_control},
    fresh_id,
    peer_transport::BrokerEndpoint,
};
use central_link_protocol::ticket_authority_feed::TicketAuthorityFeedFrame as AuthorityFrame;
use std::{io, time::Duration};
use uuid::Uuid;

pub struct DaemonMachineLinkAuthorityClient {
    pub endpoint: BrokerEndpoint,
    pub machine_id: Uuid,
    pub authority: DaemonAuthority,
}
struct Fence<'a>(&'a DaemonAuthority);
impl Drop for Fence<'_> {
    fn drop(&mut self) {
        fail_closed(self.0);
    }
}
impl DaemonMachineLinkAuthorityClient {
    pub async fn subscribe_once(&self) -> io::Result<()> {
        fail_closed(&self.authority);
        let _fence = Fence(&self.authority);
        let clock = self.authority.clock();
        let sync_id = fresh_id(clock.now_unix_ms())
            .to_string()
            .parse::<workspace_ids::TicketAuthoritySyncId>()
            .map_err(|_| io::ErrorKind::InvalidData)?;
        let mut feed = CentralAuthorityFeed::subscribed(sync_id.clone());
        let opening = async {
            let mut socket = self.endpoint.connect().await?;
            write_control(
                &mut socket,
                &BrokerOpeningRequest::SubscribePersonOnMachineAuthority {
                    protocol_version: 1,
                    machine_id: self.machine_id,
                    sync_id,
                },
            )
            .await?;
            Ok::<_, io::Error>(socket)
        };
        let mut socket = tokio::select! {
        result=opening=>result?,
        ()=clock.sleep_until(clock.now().after(Duration::from_secs(5)))=>return Err(io::ErrorKind::TimedOut.into())
        };
        loop {
            let frame = match read_feed(&mut socket).await? {
                Frame::SyncChunk { frame } => AuthorityFrame::SyncChunk(frame),
                Frame::Ready { frame } => AuthorityFrame::Ready(frame),
                Frame::Push { frame } => AuthorityFrame::Push(frame),
                Frame::Refused { frame } => AuthorityFrame::Refused(frame),
            };
            match feed.apply(frame) {
                FeedOutcome::Pending => {}
                FeedOutcome::Publish { authority, .. } => authority.install_into(&self.authority),
                FeedOutcome::FailClosed(_) => return Err(io::ErrorKind::InvalidData.into()),
            }
        }
    }
    pub async fn run(&self) {
        let mut delay = 1;
        let clock = self.authority.clock();
        loop {
            let _loss = self.subscribe_once().await;
            clock
                .sleep_until(clock.now().after(Duration::from_secs(delay)))
                .await;
            delay = (delay * 2).min(30);
        }
    }
}
