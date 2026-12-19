//! Symmetric WebSocket links and scoped HTTP audio requests.

use std::{
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::extract::ws::{Message as ServerFrame, WebSocket};
use futures_util::{SinkExt, StreamExt};
use tokio::{net::TcpStream, time};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Message as ClientFrame, protocol::WebSocketConfig},
};
use tokio_util::sync::CancellationToken;

use crate::music::{EngineError, ErrorCode};

use super::{
    Group,
    group::Observation,
    protocol::{MAX_FRAME_BYTES, Media, Message, Stamp, track_id},
    sync::{ClockEstimator, now_us},
};

#[derive(Clone)]
pub(crate) struct RoomAudioRequest {
    pub(crate) media: Arc<Media>,
    selection: String,
    address: SocketAddr,
    token: String,
}

impl RoomAudioRequest {
    pub(crate) fn new(
        media: Arc<Media>,
        stamp: &Stamp,
        address: SocketAddr,
        token: String,
    ) -> Self {
        Self {
            media,
            selection: stamp.relay_key(),
            address,
            token,
        }
    }

    pub(crate) fn open_audio(
        &self,
        timeout: Duration,
    ) -> Result<(String, ureq::http::Response<ureq::Body>), EngineError> {
        use ureq::{config::Config, http::header, unversioned::transport::DefaultConnector};

        let id = track_id(&self.media.track.uri)
            .ok_or_else(|| EngineError::new(ErrorCode::Shape, "无效的音乐房歌曲 ID"))?;
        let authority = SocketAddr::new(self.address.ip(), self.address.port());
        let url = format!("http://{authority}/audio/{id}");
        let config = Config::builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_connect(Some(timeout))
            .timeout_recv_response(Some(timeout))
            .timeout_per_read(Some(Duration::from_secs(10)))
            .build();
        // The scope ID is a property of the connected interface, not part of an HTTP authority.
        let agent =
            ureq::Agent::with_parts(config, DefaultConnector::default(), Endpoint(self.address));
        let response = agent
            .get(&url)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .header("x-nsh-selection", &self.selection)
            .header(header::RANGE, "bytes=0-")
            .header(header::ACCEPT_ENCODING, "identity")
            .call()
            .map_err(|_| EngineError::new(ErrorCode::Internal, "无法从音频来源读取音频"))?;
        match response.status().as_u16() {
            200 => {}
            206 if complete_range(response.headers()) => {}
            404 => {
                return Err(EngineError::new(
                    ErrorCode::NotFound,
                    "音频来源当前音频不可用",
                ));
            }
            _ => {
                return Err(EngineError::new(
                    ErrorCode::Internal,
                    "音频来源返回了无效的音频范围",
                ));
            }
        }
        Ok((url, response))
    }
}

#[derive(Debug)]
struct Endpoint(SocketAddr);

impl ureq::unversioned::resolver::Resolver for Endpoint {
    fn resolve(
        &self,
        _: &ureq::http::Uri,
        _: &ureq::config::Config,
        _: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let mut addresses = self.empty();
        addresses.push(self.0);
        Ok(addresses)
    }
}

fn complete_range(headers: &ureq::http::HeaderMap) -> bool {
    use ureq::http::header::{CONTENT_LENGTH, CONTENT_RANGE};

    let Some((last, total)) = headers
        .get(CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("bytes 0-"))
        .and_then(|value| value.split_once('/'))
    else {
        return false;
    };
    let Ok(total) = total.parse::<u64>() else {
        return false;
    };
    last.parse::<u64>()
        .ok()
        .and_then(|last| last.checked_add(1))
        == Some(total)
        && headers
            .get(CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse().ok())
            == Some(total)
}

pub(crate) enum Link {
    Inbound(WebSocket),
    Outbound(WebSocketStream<TcpStream>),
}

impl Link {
    async fn send(&mut self, message: Message) -> Option<()> {
        let frame = serde_json::to_string(&message).ok()?;
        time::timeout(Duration::from_secs(2), async {
            match self {
                Self::Inbound(socket) => socket.send(ServerFrame::Text(frame.into())).await.ok(),
                Self::Outbound(socket) => socket.send(ClientFrame::Text(frame.into())).await.ok(),
            }
        })
        .await
        .ok()?
    }

    async fn recv(&mut self) -> Option<Message> {
        loop {
            match self {
                Self::Inbound(socket) => match socket.recv().await?.ok()? {
                    ServerFrame::Text(text) => return serde_json::from_str(&text).ok(),
                    ServerFrame::Close(_) | ServerFrame::Binary(_) => return None,
                    _ => {}
                },
                Self::Outbound(socket) => match socket.next().await?.ok()? {
                    ClientFrame::Text(text) => return serde_json::from_str(&text).ok(),
                    ClientFrame::Close(_) | ClientFrame::Binary(_) => return None,
                    _ => {}
                },
            }
        }
    }
}

pub(crate) async fn dial(
    group: Arc<Group>,
    port: u16,
    expected_id: &str,
    endpoint: SocketAddr,
    stop: &CancellationToken,
) {
    let connect = async {
        let stream = TcpStream::connect(endpoint).await.ok()?;
        let _ = stream.set_nodelay(true);
        let config = WebSocketConfig::default()
            .max_frame_size(Some(MAX_FRAME_BYTES))
            .max_message_size(Some(MAX_FRAME_BYTES));
        let authority = SocketAddr::new(endpoint.ip(), endpoint.port());
        let (socket, _) =
            client_async_with_config(format!("ws://{authority}/ws"), stream, Some(config))
                .await
                .ok()?;
        Some(Link::Outbound(socket))
    };
    let Ok(Some(link)) = time::timeout(Duration::from_millis(900), connect).await else {
        return;
    };
    run_link(link, group, port, endpoint, Some(expected_id), stop).await;
}

pub(crate) async fn run_link(
    mut link: Link,
    group: Arc<Group>,
    port: u16,
    address: SocketAddr,
    expected_id: Option<&str>,
    stop: &CancellationToken,
) {
    let run = async {
        let exchange = async {
            let hello = group.hello(port).ok()?;
            let token = hello.audio_token.clone();
            link.send(Message::Hello(hello)).await?;
            let Message::Hello(remote) = link.recv().await? else {
                return None;
            };
            // A one-sided discovery may reverse the usual dialing order.
            // Group::join still rejects self-links and duplicate peer IDs.
            if expected_id.is_some_and(|id| remote.device.id != id) {
                return None;
            }
            group.join(remote, address, token)
        };
        let handshake = tokio::select! {
            _ = stop.cancelled() => return None,
            result = time::timeout(Duration::from_secs(3), exchange) => result,
        };
        let Ok(Some(peer)) = handshake else {
            return None;
        };
        let mut replica = group.replica.subscribe();
        let mut name = group.name.subscribe();
        let mut anchor = group.anchor.subscribe();
        replica.mark_changed();
        name.mark_changed();
        anchor.mark_changed();
        let mut clock = ClockEstimator::default();
        let mut last_pong = Instant::now();
        let mut next_ping = time::Instant::now();
        let mut pings = 0;
        let mut outstanding = None;
        let mut clock_timeout = time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                _ = peer.closed.cancelled() => break,
                Ok(()) = name.changed() => {
                    let name = name.borrow_and_update().clone();
                    link.send(Message::Name { name }).await?;
                }
                Ok(()) = replica.changed() => {
                    let snapshot = replica.borrow_and_update().clone();
                    link.send(Message::Snapshot(snapshot)).await?;
                }
                Ok(()) = anchor.changed() => {
                    let sample = anchor.borrow_and_update().clone();
                    if let Some(sample) = sample {
                        link.send(Message::Anchor(sample)).await?;
                    }
                }
                message = link.recv() => match message? {
                    Message::Snapshot(replica) => group.merge(replica),
                    Message::Name { name } => group.rename_peer(&peer.key, name),
                    Message::Anchor(packet) => {
                        let (offset_us, rtt_us) = clock.estimate().map_or((None, 0), |(offset, rtt)| (Some(offset), rtt));
                        let observation = Observation {
                            anchor: packet.anchor,
                            start_at_us: packet.start_at_us.filter(|&t| t <= packet.anchor.source_time_us.saturating_add(2_000_000)),
                            offset_us,
                            rtt_us,
                            received: Instant::now(),
                        };
                        group.observe(&peer.key, packet, observation);
                    }
                    Message::Ping { sent_us } => {
                        let received_us = now_us();
                        link.send(Message::Pong { sent_us, received_us, returned_us: now_us() }).await?;
                    }
                    Message::Pong { sent_us, received_us, returned_us } if outstanding == Some(sent_us) => {
                        if clock.observe(sent_us, received_us, returned_us, now_us()) {
                            last_pong = Instant::now();
                        }
                        outstanding = None;
                    }
                    Message::Pong { .. } => {}
                    Message::Hello(_) => break,
                },
                _ = time::sleep_until(next_ping) => {
                    let sent_us = now_us();
                    link.send(Message::Ping { sent_us }).await?;
                    outstanding = Some(sent_us);
                    pings += u64::from(pings < 8);
                    next_ping = time::Instant::now() + if pings < 8 {
                        Duration::from_millis(40)
                    } else if group.state.borrow().playing {
                        Duration::from_millis(500)
                    } else {
                        Duration::from_secs(1)
                    };
                }
                _ = clock_timeout.tick() => {
                    if last_pong.elapsed() > Duration::from_secs(5) { break; }
                }
            }
        }
        Some(())
    };
    // A DNS record expiring or gaining another address does not mean the
    // connected peer went away. Let the live socket and heartbeat decide.
    tokio::select! {
        _ = group.closed.cancelled() => {}
        _ = run => {}
    }
}
