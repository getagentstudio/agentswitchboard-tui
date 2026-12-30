#![expect(clippy::disallowed_methods, reason = "T-0368")]
//! The gateway end of V8's signed real-socket pair, as its own process. It
//! dials the daemon peer, asks for a page holding one 384 KiB item and checks
//! it byte for byte, then asks for forty pages one after another on the same
//! connection. It prints `RECEIPT`, `ITEM_EQUAL`, `SERVED`, `TRACKED_PEAK`
//! and `DONE`, then waits for its standard input to close (so the launching
//! test can read its native memory) and exits.
//!
//! `link-gateway-peer --daemon 127.0.0.1:PORT --profile narrow`

use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;

use agentstudio_link_quiche::scripted_peer::{argument, parse_profile, scripted_page};
use agentstudio_link_quiche::{
    GatewayCommand, GatewayHandle, GatewayOutput, GatewayOutputs, NegativeControls,
    SystemLinkClock, connect_gateway,
};
use agentstudio_link_wire::wire_limits::MAX_ITEM_BYTES;
use agentstudio_link_wire::{
    CheckedPage, PageQuery, PageRange, PageRequest, RequestId, ScreenFocus, SessionRef,
    SwitchNumber,
};

const OUTCOME_LIMIT: Duration = Duration::from_secs(20);

fn request(id: u64, session_id: String) -> PageRequest {
    let session = SessionRef {
        session_id,
        history: 1,
    };
    PageRequest {
        request_id: RequestId(id),
        session: session.clone(),
        query: PageQuery::History {
            range: PageRange::Newest { max_items: 64 },
        },
        focus: ScreenFocus {
            switch_number: SwitchNumber(1),
            session,
        },
    }
}

async fn published(outputs: &mut GatewayOutputs, id: RequestId) -> Option<CheckedPage> {
    let deadline = tokio::time::Instant::now() + OUTCOME_LIMIT;
    loop {
        match tokio::time::timeout_at(deadline, outputs.recv())
            .await
            .ok()??
        {
            GatewayOutput::PagePublished { request, page, .. } if request == id => {
                return Some(page);
            }
            _ => {}
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arguments: Vec<String> = std::env::args().collect();
    let daemon = argument(&arguments, "--daemon")
        .ok_or("--daemon")?
        .parse()?;
    let profile = parse_profile(&argument(&arguments, "--profile").unwrap_or_default())
        .ok_or("--profile narrow|wide|tight-shared")?;
    let (gateway, mut outputs) = GatewayHandle::new(
        Arc::new(SystemLinkClock::starting_now()),
        NegativeControls::none(),
    );
    let (_, receipt) = connect_gateway(&gateway, daemon, profile).await?;
    let mut stdout = std::io::stdout();
    writeln!(stdout, "RECEIPT {}", receipt.summary())?;

    let large = format!("items:1x{MAX_ITEM_BYTES}");
    let first = request(1, large.clone());
    gateway.send(GatewayCommand::RequestPage(first.clone()));
    let page = published(&mut outputs, RequestId(1)).await;
    let expected = scripted_page(RequestId(1), &first.session);
    let item_equal =
        matches!((&page, &expected), (Some(page), Some(expected)) if &page.items == expected);
    writeln!(stdout, "ITEM_EQUAL {item_equal}")?;

    let mut served = 0;
    for id in 2..=41 {
        gateway.send(GatewayCommand::RequestPage(request(
            id,
            "items:2x4000".to_owned(),
        )));
        if published(&mut outputs, RequestId(id)).await.is_some() {
            served += 1;
        }
    }
    writeln!(stdout, "SERVED {served}")?;
    writeln!(
        stdout,
        "TRACKED_PEAK {}",
        gateway.stats().peak_tracked_bytes
    )?;
    writeln!(stdout, "DONE")?;
    stdout.flush()?;
    tokio::task::spawn_blocking(|| {
        let mut sink = Vec::new();
        std::io::stdin().read_to_end(&mut sink)
    })
    .await??;
    Ok(())
}
