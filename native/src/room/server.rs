//! HTTP audio relay and WebSocket service on a single LAN port.

use std::{
    io,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{ConnectInfo, Path, State, ws::WebSocketUpgrade},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
    serve::ListenerExt,
};
use futures_util::stream;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt},
    net::TcpListener,
    sync::OwnedSemaphorePermit,
};

use crate::music::netease::client::StreamCancelHandle;

use super::{
    Group,
    client::{Link, run_link},
    discovery::on_link,
    protocol::MAX_FRAME_BYTES,
};

const AUDIO_CHUNK: usize = 64 * 1024;

#[derive(Clone)]
struct Server {
    group: Arc<Group>,
    port: u16,
}

pub(crate) fn start(group: Arc<Group>) -> io::Result<u16> {
    let socket = listen(SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)))
        .or_else(|_| listen(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))))?;
    let listener = TcpListener::from_std(socket.into())?;
    let port = listener.local_addr()?.port();
    let closed = group.closed.clone();
    let app = Router::new()
        .route("/ws", get(upgrade))
        .route("/audio/{track_id}", get(audio))
        .with_state(Server { group, port });
    tokio::spawn(async move {
        if let Err(error) = axum::serve(
            listener.tap_io(|stream| {
                let _ = stream.set_nodelay(true);
            }),
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(closed.clone().cancelled_owned())
        .await
        {
            log::warn!("music room server: {error}");
            closed.cancel();
        }
    });
    Ok(port)
}

fn listen(address: SocketAddr) -> io::Result<Socket> {
    let socket = Socket::new(
        Domain::for_address(address),
        Type::STREAM,
        Some(Protocol::TCP),
    )?;
    if address.is_ipv6() {
        socket.set_only_v6(false)?;
    }
    socket.bind(&address.into())?;
    socket.listen(128)?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

async fn upgrade(
    State(server): State<Server>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    upgrade: WebSocketUpgrade,
) -> Response {
    if server.group.closed.is_cancelled() || !on_link(address.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(permit) = Arc::clone(&server.group.connections).try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    upgrade
        .max_frame_size(MAX_FRAME_BYTES)
        .max_message_size(MAX_FRAME_BYTES)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            let stop = server.group.closed.clone();
            run_link(
                Link::Inbound(socket),
                server.group,
                server.port,
                address,
                None,
                &stop,
            )
            .await;
        })
}

enum AudioReader {
    Cached(tokio::fs::File),
    Progressive(StreamCancelHandle),
}

async fn audio(
    State(server): State<Server>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|header| header.to_str().ok())
        .and_then(|header| header.strip_prefix("Bearer "))
        .filter(|token| super::valid_token(token, 32))
    else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let selection = headers
        .get("x-nsh-selection")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if !on_link(address.ip()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let group = &server.group;
    let Some((media, relay, peer)) = group.relay(token, &id, selection) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Ok(permit) = Arc::clone(&group.audio_requests).try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    // Relay the exact bytes being decoded when the source opened a progressive stream.
    let (mut reader, total, mime) = if let Some(relay) = relay {
        let total = relay.room_audio_len();
        let mime = relay.room_audio_mime().to_owned();
        (AudioReader::Progressive(relay), total, mime)
    } else {
        let cache = Arc::clone(&group.cache);
        let Ok(Some(cached)) =
            tokio::task::spawn_blocking(move || cache.lookup_audio(&id, media.quality)).await
        else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let Ok(file) = tokio::fs::File::open(cached.path).await else {
            return StatusCode::NOT_FOUND.into_response();
        };
        (
            AudioReader::Cached(file),
            Some(cached.byte_len),
            cached.mime_type,
        )
    };

    let range_header = headers.get(header::RANGE);
    let range = match (range_header, total) {
        (Some(requested), Some(len)) => {
            let range = requested
                .to_str()
                .ok()
                .and_then(|value| parse_range(value, len));
            if range.is_none() || headers.get_all(header::RANGE).iter().count() > 1 {
                return (
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    [(header::CONTENT_RANGE, format!("bytes */{len}"))],
                )
                    .into_response();
            }
            range
        }
        // The progressive source may not provide an upstream Content-Length.
        // A full request can still start immediately with chunked transfer encoding.
        (Some(requested), None) if requested != "bytes=0-" => {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        _ => None,
    };
    let start = range.map_or(0, |(start, _)| start);
    let length = range.map(|(start, end)| end - start + 1).or(total);
    if let AudioReader::Cached(file) = &mut reader
        && file.seek(io::SeekFrom::Start(start)).await.is_err()
    {
        return StatusCode::NOT_FOUND.into_response();
    }

    let mime = header::HeaderValue::from_str(&mime)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| header::HeaderValue::from_static("application/octet-stream"));
    let mut builder = Response::builder()
        .status(if range.is_some() {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        })
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "private, no-store");
    if total.is_some() {
        builder = builder.header(header::ACCEPT_RANGES, "bytes");
    }
    if let Some((start, end)) = range {
        builder = builder.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{}", total.unwrap()),
        );
    }
    if let Some(length) = length {
        builder = builder.header(header::CONTENT_LENGTH, length);
    }

    let cancel = group.closed.clone();
    let permit = Arc::new(permit);
    let body = stream::try_unfold(
        (reader, start, length, permit, cancel, peer),
        |(mut reader, pos, left, permit, closed, peer)| async move {
            let capacity = left.map_or(AUDIO_CHUNK, |left| left.min(AUDIO_CHUNK as u64) as usize);
            if capacity == 0 {
                return Ok(None);
            }
            let chunk = tokio::select! {
                biased;
                _ = closed.cancelled() => return Err(io::Error::other("room closed")),
                _ = peer.cancelled() => return Err(io::Error::other("member disconnected")),
                chunk = read_chunk(&mut reader, pos, capacity, &permit) => chunk?,
            };
            if chunk.is_empty() {
                if left.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "room audio ended early",
                    ));
                }
                return Ok(None);
            }
            let n = chunk.len() as u64;
            Ok(Some((
                Bytes::from(chunk),
                (
                    reader,
                    pos + n,
                    left.map(|left| left - n),
                    permit,
                    closed,
                    peer,
                ),
            )))
        },
    );
    builder.body(Body::from_stream(body)).unwrap()
}

async fn read_chunk(
    reader: &mut AudioReader,
    pos: u64,
    capacity: usize,
    permit: &Arc<OwnedSemaphorePermit>,
) -> io::Result<Vec<u8>> {
    let mut buf = vec![0; capacity];
    let n = match reader {
        AudioReader::Cached(file) => file.read(&mut buf).await?,
        AudioReader::Progressive(relay) => {
            let relay = relay.clone();
            let permit = Arc::clone(permit);
            return tokio::task::spawn_blocking(move || {
                // Retain the admission slot if the HTTP peer disconnects while this read is waiting.
                let _permit = permit;
                let n = relay.read_room_audio(pos, &mut buf)?;
                buf.truncate(n);
                Ok(buf)
            })
            .await
            .map_err(io::Error::other)?;
        }
    };
    buf.truncate(n);
    Ok(buf)
}

fn parse_range(header: &str, len: u64) -> Option<(u64, u64)> {
    let (unit, range) = header.split_once('=')?;
    if len == 0 || !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let parse = |value: &str| {
        (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| value.parse::<u64>().ok())
            .flatten()
    };
    let (start, end) = range.split_once('-')?;
    if start.is_empty() {
        let suffix = parse(end)?;
        return (suffix != 0).then_some((len.saturating_sub(suffix), len - 1));
    }
    let start = parse(start)?;
    let end = if end.is_empty() {
        len - 1
    } else {
        parse(end)?.min(len - 1)
    };
    (start <= end).then_some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_rfc_byte_ranges() {
        for (range, result) in [
            ("bytes=0-", Some((0, 9))),
            ("bytes=0-0", Some((0, 0))),
            ("bytes=8-12", Some((8, 9))),
            ("bytes=-2", Some((8, 9))),
            ("bytes=-100", Some((0, 9))),
            ("bytes=9-0", None),
            ("bytes=10-", None),
            ("bytes=-0", None),
            ("bytes=0-2,4-6", None),
            ("items=0-2", None),
            ("bytes=+1-2", None),
            ("bytes=0-18446744073709551616", None),
        ] {
            assert_eq!(parse_range(range, 10), result, "{range}");
        }
    }
}
