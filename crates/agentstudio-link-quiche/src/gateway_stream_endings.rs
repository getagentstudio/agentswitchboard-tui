//! How the gateway link takes each stream's end, a reset or a finish: a
//! page is checked and published or ended (R17, R18), a follow with no
//! ending is a lost connection (R17), and a command stream with no reply
//! hands its call back as cut (M4). A child of `gateway_link`, so it works on
//! the link's own state.

use agentstudio_link_core::StreamRef;
use agentstudio_link_wire::ConnectionNumber;

use super::{GatewayLink, GatewayStream};
use crate::shim_messages::{GatewayCommand, GatewayOutput};

impl GatewayLink {
    pub(super) fn stream_reset(&mut self, number: ConnectionNumber, stream_id: u64) {
        let removed = self
            .connections
            .get_mut(&number)
            .and_then(|streams| streams.streams.remove(&stream_id));
        let stream = StreamRef {
            connection: number,
            stream_id,
        };
        match removed {
            Some(GatewayStream::Page { reader, .. }) => {
                let now = self.now();
                let effects = self
                    .pages
                    .stream_finished(stream, Err(reader.on_reset()), now);
                self.page_effects(number, effects);
            }
            Some(GatewayStream::Abandoned) => {
                self.pages.stream_gone(stream);
            }
            Some(GatewayStream::Follow { ended: false, .. }) => {
                // A follow stream that closes with no ending is a lost
                // connection, never a follow ending (R17).
                self.push_command(GatewayCommand::AbandonConnection);
            }
            Some(GatewayStream::Command {
                request, answered, ..
            }) => self.command_stream_ended(number, request, answered),
            Some(GatewayStream::Follow { ended: true, .. })
            | Some(GatewayStream::Control(_) | GatewayStream::RetiredCommand)
            | None => {}
        }
    }

    pub(super) fn stream_finished(&mut self, number: ConnectionNumber, stream_id: u64) {
        let removed = self
            .connections
            .get_mut(&number)
            .and_then(|streams| streams.streams.remove(&stream_id));
        let stream = StreamRef {
            connection: number,
            stream_id,
        };
        match removed {
            Some(GatewayStream::Page { request, reader }) => {
                let checked = reader.on_fin();
                if self.connection.current() != Some(number) {
                    // Only a build without the fence gets here: it publishes
                    // the old connection's completion a second time.
                    if let Ok(page) = checked {
                        self.count_publication(request);
                        self.emit(GatewayOutput::PagePublished {
                            request,
                            connection: number,
                            page,
                        });
                    }
                    return;
                }
                // The completion decision reads the clock: an answer that
                // became readable at or after the deadline is never shown,
                // even before this turn's tick (R18).
                let now = self.now();
                let effects = self.pages.stream_finished(stream, checked, now);
                self.page_effects(number, effects);
                if self.pages.checked_page_bytes(request).is_some() {
                    self.awaiting_hand_over.push_back(request);
                }
                self.hand_over_waiting_pages(number);
            }
            Some(GatewayStream::Abandoned) => {
                self.pages.stream_gone(stream);
            }
            Some(GatewayStream::Follow { ended: false, .. }) => {
                // Finished with no ending: a lost connection (R17).
                self.push_command(GatewayCommand::AbandonConnection);
            }
            Some(GatewayStream::Command {
                request, answered, ..
            }) => self.command_stream_ended(number, request, answered),
            Some(GatewayStream::Follow { ended: true, .. })
            | Some(GatewayStream::Control(_) | GatewayStream::RetiredCommand)
            | None => {}
        }
    }
}
