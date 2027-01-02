#![expect(clippy::disallowed_methods, reason = "T-0368")]
//! A UDP relay on loopback between the gateway and the daemon: it can slow
//! the path (a rate and a one-way delay per direction, the "phone" path of
//! V8: 256 KiB/s and 150 ms round trip) and black it out (V13's fence case).
//! The relay is test infrastructure; it changes nothing in either end.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::sync::{Mutex, mpsc};
use tokio::time::Instant;

/// One direction's slowing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    pub bytes_per_second: u64,
    pub one_way_delay: Duration,
}

/// V8's slowed path: 256 KiB/s with 150 ms of round-trip delay.
pub const PHONE_PATH: Shape = Shape {
    bytes_per_second: 256 * 1024,
    one_way_delay: Duration::from_millis(75),
};

/// Most bytes queued in one direction before the tail is dropped.
const QUEUE_LIMIT_BYTES: usize = 256 * 1024;

pub struct Relay {
    pub local_addr: SocketAddr,
    blackout: Arc<AtomicBool>,
    delivered_toward_gateway: Arc<AtomicU64>,
    /// Datagrams from the daemon the relay took in toward the gateway.
    taken_toward_gateway: Arc<AtomicU64>,
    /// Of those, the ones settled: sent to the gateway, or dropped.
    settled_toward_gateway: Arc<AtomicU64>,
    /// Of those sent, the ones that reached the gateway's address.
    datagrams_to_gateway: Arc<AtomicU64>,
}

impl Relay {
    /// Starts a relay that forwards to `daemon`, slowed by `shape` if any.
    pub async fn start(daemon: SocketAddr, shape: Option<Shape>) -> Self {
        let front = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let back = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        back.connect(daemon).await.unwrap();
        let local_addr = front.local_addr().unwrap();
        let blackout = Arc::new(AtomicBool::new(false));
        let delivered_toward_gateway = Arc::new(AtomicU64::new(0));
        let taken_toward_gateway = Arc::new(AtomicU64::new(0));
        let settled_toward_gateway = Arc::new(AtomicU64::new(0));
        let datagrams_to_gateway = Arc::new(AtomicU64::new(0));
        let gateway_addr: Arc<Mutex<Option<SocketAddr>>> = Arc::new(Mutex::new(None));

        let up = direction(shape, {
            let back = back.clone();
            move |datagram: Vec<u8>| {
                let back = back.clone();
                async move {
                    let _ = back.send(&datagram).await;
                }
            }
        });
        let down = direction(shape, {
            let front = front.clone();
            let gateway_addr = gateway_addr.clone();
            let delivered = delivered_toward_gateway.clone();
            let settled = settled_toward_gateway.clone();
            let datagrams = datagrams_to_gateway.clone();
            move |datagram: Vec<u8>| {
                let front = front.clone();
                let gateway_addr = gateway_addr.clone();
                let delivered = delivered.clone();
                let settled = settled.clone();
                let datagrams = datagrams.clone();
                async move {
                    if let Some(addr) = *gateway_addr.lock().await
                        && front.send_to(&datagram, addr).await.is_ok()
                    {
                        delivered.fetch_add(datagram.len() as u64, Ordering::SeqCst);
                        datagrams.fetch_add(1, Ordering::SeqCst);
                    }
                    settled.fetch_add(1, Ordering::SeqCst);
                }
            }
        });

        {
            let blackout = blackout.clone();
            tokio::spawn(async move {
                let mut buffer = vec![0u8; 65_536];
                while let Ok((len, from)) = front.recv_from(&mut buffer).await {
                    *gateway_addr.lock().await = Some(from);
                    if !blackout.load(Ordering::SeqCst) {
                        up.send(buffer[..len].to_vec());
                    }
                }
            });
        }
        {
            let blackout = blackout.clone();
            let taken = taken_toward_gateway.clone();
            let settled = settled_toward_gateway.clone();
            tokio::spawn(async move {
                let mut buffer = vec![0u8; 65_536];
                while let Ok(len) = back.recv(&mut buffer).await {
                    // Counted as taken before the blackout is read, so a
                    // datagram past this point is either sent and settled
                    // later or dropped and settled now: `in_flight` never
                    // misses one.
                    taken.fetch_add(1, Ordering::SeqCst);
                    if blackout.load(Ordering::SeqCst) || !down.send(buffer[..len].to_vec()) {
                        settled.fetch_add(1, Ordering::SeqCst);
                    }
                }
            });
        }
        Self {
            local_addr,
            blackout,
            delivered_toward_gateway,
            taken_toward_gateway,
            settled_toward_gateway,
            datagrams_to_gateway,
        }
    }

    /// Datagrams from the daemon the relay took in and has not yet sent to
    /// the gateway or dropped. Zero during a blackout means nothing more
    /// from the daemon can reach the gateway until `restore`.
    pub fn in_flight_toward_gateway(&self) -> u64 {
        self.taken_toward_gateway.load(Ordering::SeqCst)
            - self.settled_toward_gateway.load(Ordering::SeqCst)
    }

    /// Datagrams the relay has sent to the gateway's address so far.
    pub fn datagrams_to_gateway(&self) -> u64 {
        self.datagrams_to_gateway.load(Ordering::SeqCst)
    }

    /// Drops every datagram in both directions until `restore`.
    pub fn black_out(&self) {
        self.blackout.store(true, Ordering::SeqCst);
    }

    pub fn restore(&self) {
        self.blackout.store(false, Ordering::SeqCst);
    }

    /// Bytes this relay has delivered to the gateway's address so far.
    pub fn bytes_toward_gateway(&self) -> u64 {
        self.delivered_toward_gateway.load(Ordering::SeqCst)
    }
}

/// One direction: datagrams leave in order, no faster than the rate, each
/// after the one-way delay.
struct Direction {
    queue: mpsc::UnboundedSender<Vec<u8>>,
    queued: Arc<std::sync::atomic::AtomicUsize>,
}

impl Direction {
    /// Queues a datagram; false when it was dropped (queue full or closed).
    fn send(&self, datagram: Vec<u8>) -> bool {
        let len = datagram.len();
        if self.queued.load(Ordering::SeqCst) + len > QUEUE_LIMIT_BYTES {
            return false;
        }
        self.queued.fetch_add(len, Ordering::SeqCst);
        self.queue.send(datagram).is_ok()
    }
}

fn direction<F, Fut>(shape: Option<Shape>, deliver: F) -> Direction
where
    F: Fn(Vec<u8>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let (queue, mut datagrams) = mpsc::unbounded_channel::<Vec<u8>>();
    let queued = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = queued.clone();
    let (timed, mut leaving) = mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
    tokio::spawn(async move {
        let mut next_free = Instant::now();
        while let Some(datagram) = datagrams.recv().await {
            let now = Instant::now();
            let depart = match shape {
                Some(shape) => {
                    let start = next_free.max(now);
                    let serialise = Duration::from_secs_f64(
                        datagram.len() as f64 / shape.bytes_per_second as f64,
                    );
                    next_free = start + serialise;
                    next_free
                }
                None => now,
            };
            // Leaving the queue frees its room; the delay is propagation.
            let _ = timed.send((depart, datagram));
        }
    });
    tokio::spawn(async move {
        while let Some((depart, datagram)) = leaving.recv().await {
            tokio::time::sleep_until(depart).await;
            counter.fetch_sub(datagram.len(), Ordering::SeqCst);
            let arrive = depart + shape.map_or(Duration::ZERO, |shape| shape.one_way_delay);
            let delivery = deliver(datagram);
            tokio::spawn(async move {
                tokio::time::sleep_until(arrive).await;
                delivery.await;
            });
        }
    });
    Direction { queue, queued }
}
