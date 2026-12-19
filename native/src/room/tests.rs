use std::{
    io::Read,
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    thread::JoinHandle,
    time::{Duration, Instant},
};

use tokio::{
    sync::{oneshot, watch},
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;

use crate::music::{
    AudioQuality, Collection, Session, Snapshot, Track,
    cache::{CacheStore, CommitAudioRequest, MetaKind, SIGNED_OUT_SCOPE, now_epoch_ms},
    command::Command,
    paths::Paths,
};

use super::{
    Anchor, DeviceChange, Group, Media, PlayerRequest, RoomChannel,
    discovery::{self, SERVICE_TYPE},
    exports::load_device_id,
    protocol::{Message, VERSION},
    server,
    sync::{ClockEstimator, DriftAction, DriftController, MAX_SPEED, target_position_us},
};

const WAIT: Duration = Duration::from_secs(8);
const A: &str = "aaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbb";
const C: &str = "cccccccccccccccccccccc";

fn media(id: u64) -> Media {
    Media {
        track: Track {
            uri: format!("netease:track:{id}"),
            name: format!("Room test track {id}"),
            duration_ms: 15_000.0,
            playable: true,
            ..Track::default()
        },
        quality: AudioQuality::Exhigh,
        context: String::new(),
        playlist: vec![(id, true)],
    }
}

pub(crate) fn silence_wav() -> Vec<u8> {
    let samples = 8_000 * 15;
    let len = samples * 2;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(len + 36_u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&8_000_u32.to_le_bytes());
    wav.extend_from_slice(&16_000_u32.to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&len.to_le_bytes());
    wav.resize(44 + len as usize, 0);
    wav
}

fn cache_audio(cache: &Arc<CacheStore>, id: &str) {
    let data = silence_wav();
    let quality = AudioQuality::Exhigh;
    let part = cache.begin_audio_part(id, quality, "room-test").unwrap();
    let part_path = part.path().to_path_buf();
    std::fs::write(&part_path, &data).unwrap();
    cache
        .commit_audio(
            part,
            CommitAudioRequest {
                track_id: id.into(),
                requested_quality: quality,
                actual_tier: quality.as_str().into(),
                ext: "wav".into(),
                mime_type: "audio/wav".into(),
                part_path,
                byte_len: data.len() as u64,
                clear_gen: cache.audio_clear_gen(),
            },
        )
        .unwrap();
}

struct Node {
    group: Arc<Group>,
    port: u16,
}

impl Node {
    fn new(id: &str, cache: Arc<CacheStore>) -> Self {
        let group = Group::new(
            id.into(),
            format!("Device {}", &id[..1]),
            cache,
            CancellationToken::new(),
        )
        .unwrap();
        let port = server::start(Arc::clone(&group)).unwrap();
        Self { group, port }
    }

    fn connect(&self, other: &Self) {
        let (a, b) = if self.group.key.id < other.group.key.id {
            (self, other)
        } else {
            (other, self)
        };
        // Feed a resolved Bonjour record into the same endpoint parser used by discovery.
        let record = mdns_sd::ServiceInfo::new(
            SERVICE_TYPE,
            &b.group.key.id,
            "nsh-room-test.local.",
            "127.0.0.1",
            b.port,
            &[
                ("deviceId", b.group.key.id.as_str()),
                ("deviceName", "Discovered"),
                ("version", "2"),
            ][..],
        )
        .unwrap()
        .as_resolved_service();
        let (id, addresses) = discovery::endpoints(&record).unwrap();
        let port = a.port;
        let group = Arc::clone(&a.group);
        tokio::spawn(async move {
            discovery::reconnect(group.clone(), port, id, addresses, group.closed.clone()).await;
        });
    }

    async fn devices(&self, count: usize) {
        timeout(
            WAIT,
            self.group
                .state
                .subscribe()
                .wait_for(|state| state.devices.len() == count),
        )
        .await
        .unwrap()
        .unwrap();
    }

    async fn track(&self, id: u64) {
        timeout(
            WAIT,
            self.group.state.subscribe().wait_for(|state| {
                state
                    .track
                    .as_ref()
                    .is_some_and(|track| track.uri == format!("netease:track:{id}"))
            }),
        )
        .await
        .unwrap()
        .unwrap();
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.group.closed.cancel();
    }
}

struct PlayerNode {
    node: Node,
    session: Session,
    snapshots: watch::Receiver<Snapshot>,
    worker: Option<JoinHandle<()>>,
    _dir: tempfile::TempDir,
}

impl PlayerNode {
    async fn new(id: &str, audio: &[&str]) -> Self {
        let player = Self::local(id, audio);
        // Prime the in-memory metadata from the fixture so PlayTrack never
        // has to contact NetEase for track details.
        player
            .command(Command::Playlist {
                uri: "netease:playlist:1".into(),
                force: false,
            })
            .await;
        player.enable().await;
        player
    }

    fn local(id: &str, audio: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_root(dir.path());
        let cache = CacheStore::open(&paths.cache);
        for id in audio {
            cache_audio(&cache, id);
        }
        cache.put_meta(
            None,
            SIGNED_OUT_SCOPE,
            MetaKind::Playlist,
            "netease:playlist:1",
            &Collection {
                tracks: vec![media(42).track, media(43).track],
                ..Collection::default()
            },
            now_epoch_ms(),
        );
        let node = Node::new(id, Arc::clone(&cache));
        let (session, snapshots, worker) = Session::start(paths, cache);
        Self {
            node,
            session,
            snapshots,
            worker: Some(worker),
            _dir: dir,
        }
    }

    async fn enable(&self) {
        let (reply, answer) = oneshot::channel();
        self.session.send_room(PlayerRequest::Enable {
            group: Arc::clone(&self.node.group),
            reply,
        });
        timeout(WAIT, answer).await.unwrap().unwrap().unwrap();
    }

    async fn command(&self, command: Command) {
        timeout(WAIT, self.session.command(command))
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    async fn wait_for(&self, predicate: impl Fn(&Snapshot) -> bool) {
        let mut snapshots = self.snapshots.clone();
        assert!(
            timeout(WAIT, snapshots.wait_for(predicate))
                .await
                .is_ok_and(|result| result.is_ok()),
            "device {}, last snapshot: {:?}",
            self.node.group.key.id,
            *snapshots.borrow()
        );
    }
}

impl Drop for PlayerNode {
    fn drop(&mut self) {
        self.node.group.closed.cancel();
        assert!(self.session.shutdown(WAIT));
        self.worker.take().unwrap().join().unwrap();
    }
}

async fn eventually(mut predicate: impl FnMut() -> bool) {
    let start = Instant::now();
    while !predicate() {
        assert!(start.elapsed() < WAIT, "condition did not become true");
        sleep(Duration::from_millis(20)).await;
    }
}

#[test]
fn identity_is_stable_across_controllers_and_first_writes() {
    let dir = tempfile::tempdir().unwrap();
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| load_device_id(dir.path()).unwrap()))
            .collect();
        let id = load_device_id(dir.path()).unwrap();
        assert_eq!(id.len(), 22);
        for worker in workers {
            assert_eq!(worker.join().unwrap(), id);
        }
        assert_eq!(load_device_id(dir.path()).unwrap(), id);
    });
}

#[tokio::test]
async fn one_sided_discovery_can_connect_from_the_larger_id_and_survive_mdns_loss() {
    let a = Node::new(A, CacheStore::open_in_memory());
    let b = Node::new(B, CacheStore::open_in_memory());
    let stop = b.group.closed.child_token();
    tokio::spawn(discovery::reconnect(
        b.group.clone(),
        b.port,
        A.into(),
        vec![SocketAddr::from((Ipv4Addr::LOCALHOST, a.port))],
        stop.clone(),
    ));
    a.devices(2).await;
    b.devices(2).await;
    stop.cancel(); // mDNS record expired, but the TCP session is still healthy.
    let id = a.group.select(true, 0);
    a.group.ready(&id, media(42), None);
    b.track(42).await;
    assert_eq!(b.group.coordinator(), A);
    a.group.closed.cancel();
    b.devices(1).await;
}

#[tokio::test]
async fn both_dialers_recover_after_a_peer_restarts_with_a_new_port() {
    let a = Node::new(A, CacheStore::open_in_memory());
    let b = Node::new(B, CacheStore::open_in_memory());
    let reverse = |peer: &Node| {
        tokio::spawn(discovery::reconnect(
            a.group.clone(),
            a.port,
            B.into(),
            vec![SocketAddr::from((Ipv4Addr::LOCALHOST, peer.port))],
            a.group.closed.child_token(),
        ))
    };
    let first = reverse(&b);
    a.devices(2).await;
    b.group.closed.cancel();
    a.devices(1).await;
    first.abort();
    let b = Node::new(B, CacheStore::open_in_memory());
    reverse(&b);
    tokio::spawn(discovery::reconnect(
        b.group.clone(),
        b.port,
        A.into(),
        vec![SocketAddr::from((Ipv4Addr::LOCALHOST, a.port))],
        b.group.closed.child_token(),
    ));
    b.devices(2).await;
    a.devices(2).await;
    sleep(Duration::from_millis(1700)).await;
    assert_eq!(a.group.state.borrow().devices.len(), 2);
    assert_eq!(b.group.state.borrow().devices.len(), 2);
}

#[tokio::test]
async fn automatic_links_elect_and_re_elect_without_resetting_playback() {
    let a = Node::new(A, CacheStore::open_in_memory());
    let b = Node::new(B, CacheStore::open_in_memory());
    let c = Node::new(C, CacheStore::open_in_memory());
    c.connect(&b);
    b.connect(&a);
    c.connect(&a);
    a.devices(3).await;
    b.devices(3).await;
    c.devices(3).await;
    for node in [&a, &b, &c] {
        assert_eq!(node.group.coordinator(), A);
    }
    let id = b.group.select(true, 0);
    b.group.ready(&id, media(42), None);
    a.track(42).await;
    c.track(42).await;
    a.group.closed.cancel();
    c.devices(2).await;
    b.devices(2).await;
    assert_eq!(b.group.coordinator(), B);
    assert_eq!(c.group.coordinator(), B);
    assert_eq!(c.group.playback().unwrap().id, id);
    let rejoined = Node::new(A, CacheStore::open_in_memory());
    rejoined.connect(&b);
    rejoined.connect(&c);
    rejoined.devices(3).await;
    rejoined.track(42).await;
    assert_eq!(rejoined.group.coordinator(), A);
}

#[tokio::test]
async fn concurrent_selections_and_controls_converge_and_reject_stale_packets() {
    let a = Node::new(A, CacheStore::open_in_memory());
    let b = Node::new(B, CacheStore::open_in_memory());
    let stale = a.group.select(true, 0);
    let stale_replica = a.group.replica.borrow().clone();
    // A later claim wins even when it is made while the devices are disconnected.
    sleep(Duration::from_millis(2)).await;
    let winning = b.group.select(true, 0);
    b.group.ready(&winning, media(43), None);
    a.connect(&b);
    a.track(43).await;
    assert_eq!(a.group.playback().unwrap().id, winning);
    a.group.ready(&stale, media(42), None);
    b.group.merge(stale_replica);
    assert_eq!(b.group.playback().unwrap().id, winning);
    assert!(a.group.control(Some(false), None));
    eventually(|| !b.group.playback().unwrap().playing.value).await;
    assert!(b.group.control(Some(true), Some(4_100_000)));
    eventually(|| {
        a.group
            .playback()
            .is_some_and(|p| p.playing.value && p.seek.value == 4_100_000)
    })
    .await;
}

#[tokio::test]
async fn peers_arm_the_same_start_after_loading_and_seeking() {
    let a = PlayerNode::new(A, &["42"]).await;
    let b = PlayerNode::new(B, &[]).await;
    assert!(!a.node.group.has_remote_output());
    a.node.connect(&b.node);
    a.node.devices(2).await;
    b.node.devices(2).await;
    assert!(a.node.group.has_remote_output());
    a.command(Command::PlayTrack("netease:track:42".into()))
        .await;
    let mut anchors = a.node.group.anchor.subscribe();
    let start = timeout(
        WAIT,
        anchors.wait_for(|a| a.as_ref().is_some_and(|a| a.start_at_us.is_some())),
    )
    .await
    .unwrap()
    .unwrap()
    .clone()
    .unwrap();
    assert!(!start.anchor.playing);
    assert_eq!(start.anchor.position_us, 0);
    assert!(start.start_at_us.unwrap() > start.anchor.source_time_us);
    b.wait_for(|state| state.player.playing && !state.player.buffering)
        .await;
    a.wait_for(|state| state.player.playing && !state.player.buffering)
        .await;
    b.command(Command::Seek(3_500.0)).await;
    let seek = timeout(
        WAIT,
        anchors.wait_for(|a| {
            a.as_ref().is_some_and(|a| {
                a.start_at_us.is_some() && a.seek != start.seek && a.anchor.position_us == 3_500_000
            })
        }),
    )
    .await
    .unwrap()
    .unwrap()
    .clone()
    .unwrap();
    assert!(seek.start_at_us.unwrap() > seek.anchor.source_time_us);
    for peer in [&a, &b] {
        peer.wait_for(|state| {
            state.player.playing && !state.player.buffering && state.player.position_ms >= 3_499.0
        })
        .await;
    }
    eventually(|| {
        b.node
            .group
            .metrics
            .borrow()
            .as_ref()
            .is_some_and(|m| !m.hard_seek && m.drift_ms.abs() < 3.0)
    })
    .await;
    b.command(Command::Pause).await;
    a.wait_for(|state| !state.player.playing).await;
    b.command(Command::Play).await;
    let resume = timeout(
        WAIT,
        anchors.wait_for(|a| {
            a.as_ref()
                .is_some_and(|a| a.start_at_us.is_some() && a.playing != seek.playing)
        }),
    )
    .await
    .unwrap()
    .unwrap()
    .clone()
    .unwrap();
    assert_eq!(resume.seek, seek.seek);
    assert!(resume.anchor.position_us >= 3_499_000);
    a.node
        .group
        .update_device(B, DeviceChange::Enabled(false))
        .unwrap();
    assert!(!a.node.group.has_remote_output());
}

#[tokio::test]
async fn native_peers_select_seek_pause_resume_and_navigate_the_same_playlist() {
    let a = PlayerNode::new(A, &["42", "43"]).await;
    let b = PlayerNode::new(B, &["42", "43"]).await;
    let c = PlayerNode::new(C, &[]).await;
    a.node.connect(&b.node);
    a.node.connect(&c.node);
    b.node.connect(&c.node);
    for node in [&a, &b, &c] {
        node.node.devices(3).await;
    }

    a.command(Command::PlayContext {
        uri: "netease:playlist:1".into(),
        track_uri: Some("netease:track:42".into()),
    })
    .await;
    c.node.track(42).await;
    c.wait_for(|state| state.player.track_uri == "netease:track:42" && state.player.playing)
        .await;
    c.command(Command::Pause).await;
    c.command(Command::Seek(1_450.0)).await;
    for peer in [&a, &b, &c] {
        peer.wait_for(|state| {
            !state.player.playing && (state.player.position_ms - 1450.0).abs() < 20.0
        })
        .await;
    }
    b.command(Command::Play).await;
    c.wait_for(|state| state.player.playing).await;

    // Next originates on a non-coordinator. Track 43 is relayed by that device.
    b.command(Command::Next).await;
    c.node.track(43).await;
    assert_eq!(c.node.group.playback().unwrap().id.author.id, B);
    c.wait_for(|state| state.player.track_uri == "netease:track:43" && state.player.playing)
        .await;
    let playback = c.node.group.playback().unwrap();
    let (audio, _) = c.node.group.source(&playback).unwrap();
    let bytes = tokio::task::spawn_blocking(move || {
        let (_, mut response) = audio.unwrap().open_audio(WAIT).unwrap();
        response.body_mut().read_to_vec().unwrap()
    })
    .await
    .unwrap();
    assert_eq!(bytes, silence_wav());
    a.command(Command::Previous).await;
    b.node.track(42).await;
    assert_eq!(b.node.group.playback().unwrap().id.author.id, A);
    b.command(Command::PlayTrack("netease:track:43".into()))
        .await;
    a.node.track(43).await;
    assert_eq!(a.node.group.playback().unwrap().id.author.id, B);
}

#[tokio::test]
async fn a_failed_selection_does_not_leave_peers_waiting_for_audio() {
    let source = PlayerNode::new(A, &["42", "43"]).await;
    let listener = PlayerNode::new(B, &[]).await;
    source.node.connect(&listener.node);
    source.node.devices(2).await;
    source
        .command(Command::PlayContext {
            uri: "netease:playlist:1".into(),
            track_uri: None,
        })
        .await;
    listener
        .wait_for(|s| s.player.playing && !s.player.buffering)
        .await;

    // An unsupported context returns an empty track list without using the network.
    let result = source
        .session
        .command(Command::PlayContext {
            uri: "netease:unknown:1".into(),
            track_uri: None,
        })
        .await
        .unwrap();
    assert!(result.is_err());
    assert!(source.node.group.playback().is_none());
    listener
        .wait_for(|s| !s.player.playing && !s.player.buffering && s.player.track_uri.is_empty())
        .await;
    source
        .command(Command::PlayContext {
            uri: "netease:playlist:1".into(),
            track_uri: Some("netease:track:43".into()),
        })
        .await;
    listener.node.track(43).await;
}

#[tokio::test]
async fn signing_out_withdraws_only_the_local_sources_selection() {
    let source = PlayerNode::new(A, &["42", "43"]).await;
    let listener = PlayerNode::new(B, &["42", "43"]).await;
    source.node.connect(&listener.node);
    source.node.devices(2).await;
    listener.node.devices(2).await;
    source
        .command(Command::PlayContext {
            uri: "netease:playlist:1".into(),
            track_uri: None,
        })
        .await;
    listener
        .wait_for(|s| s.player.playing && s.player.can_next)
        .await;
    let old = listener.node.group.replica.borrow().clone();

    listener.session.sign_out();
    listener.wait_for(|s| s.auth > 0).await;
    assert!(listener.snapshots.borrow().player.playing);
    assert_eq!(source.node.group.playback(), old.playback);

    source.session.sign_out();
    source
        .wait_for(|s| s.auth > 0 && s.player.track_uri.is_empty())
        .await;
    listener
        .wait_for(|s| s.player.track_uri.is_empty() && !s.player.buffering)
        .await;
    let clear = source.node.group.replica.borrow().clone();
    for peer in [&source, &listener] {
        peer.node.group.merge(old.clone());
        assert!(peer.node.group.playback().is_none());
        assert!(!peer.snapshots.borrow().player.can_next);
        assert!(peer.node.group.state.borrow().track.is_none());
    }

    listener
        .command(Command::PlayContext {
            uri: "netease:playlist:1".into(),
            track_uri: Some("netease:track:43".into()),
        })
        .await;
    source.node.track(43).await;
    source.node.group.merge(clear);
    assert_eq!(source.node.group.playback().unwrap().id.author.id, B);
}

#[tokio::test]
async fn explicit_mute_keeps_volume_and_settings_reset_for_a_new_incarnation() {
    let a = PlayerNode::new(A, &["42"]).await;
    let b = PlayerNode::new(B, &[]).await;
    let c = PlayerNode::new(C, &[]).await;
    a.node.connect(&b.node);
    a.node.connect(&c.node);
    b.node.connect(&c.node);
    for node in [&a, &b, &c] {
        node.node.devices(3).await;
        assert!(
            node.node
                .group
                .state
                .borrow()
                .devices
                .iter()
                .all(|d| d.output_enabled && d.volume == 1.0)
        );
    }
    a.command(Command::PlayTrack("netease:track:42".into()))
        .await;
    c.node.track(42).await;
    c.node
        .group
        .update_device(B, DeviceChange::Volume(0.35))
        .unwrap();
    eventually(|| {
        a.node
            .group
            .state
            .borrow()
            .devices
            .iter()
            .any(|d| d.device_id == B && d.volume == 0.35)
    })
    .await;
    a.node
        .group
        .update_device(B, DeviceChange::Enabled(false))
        .unwrap();
    b.node
        .group
        .update_device(B, DeviceChange::Channel(RoomChannel::Right))
        .unwrap();
    b.wait_for(|state| state.player.muted && state.player.volume == 0.35 && state.player.playing)
        .await;
    c.wait_for(|state| state.player.playing && !state.player.muted)
        .await;
    for peer in [&a, &b, &c] {
        eventually(|| {
            peer.node.group.state.borrow().devices.iter().any(|d| {
                d.device_id == B
                    && !d.output_enabled
                    && d.volume == 0.35
                    && d.channel == RoomChannel::Right
            })
        })
        .await;
    }
    let playback = b.node.group.playback().unwrap();
    let (audio, _) = b.node.group.source(&playback).unwrap();
    assert!(
        tokio::task::spawn_blocking(move || audio.unwrap().open_audio(WAIT).is_err())
            .await
            .unwrap()
    );
    b.command(Command::Pause).await;
    c.wait_for(|state| !state.player.playing).await;
    c.node
        .group
        .update_device(B, DeviceChange::Enabled(true))
        .unwrap();
    b.wait_for(|state| !state.player.muted && state.player.volume == 0.35)
        .await;
    b.command(Command::Play).await;
    b.wait_for(|state| !state.player.muted && state.player.playing)
        .await;

    b.node.group.closed.cancel();
    a.node.devices(2).await;
    c.node.devices(2).await;
    let rejoined = Node::new(B, CacheStore::open_in_memory());
    rejoined.connect(&a.node);
    rejoined.connect(&c.node);
    rejoined.devices(3).await;
    let output = rejoined.group.settings();
    assert!(output.enabled);
    assert_eq!(output.volume, 1.0);
    assert_eq!(output.channel, RoomChannel::Stereo);
}

#[tokio::test]
async fn enabling_a_room_respects_the_current_volume_and_mute() {
    let player = PlayerNode::local(A, &[]);
    player.command(Command::SetVolume(0.25)).await;
    player.command(Command::SetMuted(true)).await;
    player.enable().await;
    let output = player.node.group.settings();
    assert!(!output.enabled);
    assert_eq!(output.volume, 0.25);
    player.command(Command::SetMuted(false)).await;
    player
        .wait_for(|s| !s.player.muted && s.player.volume == 0.25)
        .await;
}

#[tokio::test]
async fn room_volume_mutes_without_stopping_and_raising_it_restores_output() {
    let a = PlayerNode::new(A, &["42"]).await;
    let b = PlayerNode::new(B, &["42"]).await;
    a.node.connect(&b.node);
    a.node.devices(2).await;
    b.node.devices(2).await;
    a.command(Command::PlayTrack("netease:track:42".into()))
        .await;
    b.wait_for(|s| s.player.playing && s.player.position_ms > 0.0)
        .await;

    let set_remote = |volume| {
        a.node
            .group
            .update_device(B, DeviceChange::Volume(volume))
            .unwrap()
    };
    set_remote(0.4);
    b.wait_for(|s| !s.player.muted && s.player.volume == 0.4)
        .await;
    let selection = b.node.group.playback().unwrap().id;
    set_remote(0.0);
    b.wait_for(|s| s.player.muted && s.player.volume == 0.0 && s.player.playing)
        .await;
    assert!(b.node.group.settings().enabled);
    assert!(!a.node.group.has_remote_output());
    a.wait_for(|s| !s.player.muted && s.player.volume == 1.0 && s.player.playing)
        .await;

    b.command(Command::SetMuted(false)).await;
    b.wait_for(|s| !s.player.muted && s.player.volume == 0.4)
        .await;
    eventually(|| a.node.group.has_remote_output()).await;
    b.command(Command::SetMuted(true)).await;
    eventually(|| !a.node.group.has_remote_output()).await;
    set_remote(0.23);
    b.wait_for(|s| !s.player.muted && s.player.volume == 0.23 && s.player.playing)
        .await;
    assert!(a.node.group.has_remote_output());
    assert_eq!(b.node.group.playback().unwrap().id, selection);
}

#[tokio::test]
async fn losing_the_source_elects_a_survivor_and_recovers_cached_audio() {
    let a = PlayerNode::new(A, &["42"]).await;
    let b = PlayerNode::new(B, &["42"]).await;
    a.node.connect(&b.node);
    a.node.devices(2).await;
    a.command(Command::PlayTrack("netease:track:42".into()))
        .await;
    b.wait_for(|state| state.player.playing && state.player.track_uri == "netease:track:42")
        .await;
    a.node.group.closed.cancel();
    eventually(|| {
        b.node
            .group
            .playback()
            .is_some_and(|p| p.id.author.id == B && p.media.is_some())
    })
    .await;
    assert_eq!(b.node.group.coordinator(), B);
    b.wait_for(|state| state.player.playing && state.player.track_uri == "netease:track:42")
        .await;
}

#[tokio::test]
async fn relay_starts_serving_before_the_source_download_finishes() {
    use crate::music::netease::client::StreamCancelHandle;

    let a = Node::new(A, CacheStore::open_in_memory());
    let b = Node::new(B, CacheStore::open_in_memory());
    a.connect(&b);
    a.devices(2).await;
    let audio: Vec<u8> = (0..160).collect();
    let (relay, finish) = StreamCancelHandle::test_room_audio(audio.len() as u64, &audio[..64]);
    let id = a.group.select(true, 0);
    a.group.ready(&id, media(42), Some(relay.clone()));
    b.track(42).await;
    let (request, _) = b.group.source(&b.group.playback().unwrap()).unwrap();
    let (report, prefix) = oneshot::channel();
    let download = tokio::task::spawn_blocking(move || {
        let (_, mut response) = request.unwrap().open_audio(WAIT).unwrap();
        assert_eq!(response.status(), 206);
        assert_eq!(response.headers()["content-range"], "bytes 0-159/160");
        let mut reader = response.body_mut().as_reader();
        let mut first = [0; 64];
        reader.read_exact(&mut first).unwrap();
        report.send(first).unwrap();
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).unwrap();
        rest
    });
    assert_eq!(timeout(WAIT, prefix).await.unwrap().unwrap(), audio[..64]);
    assert!(!relay.is_buffering());
    finish(&audio[64..]);
    assert_eq!(timeout(WAIT, download).await.unwrap().unwrap(), audio[64..]);
}

#[test]
fn cross_device_sync_accounts_for_different_hardware_buffers_and_manual_offset() {
    use crate::music::netease::player::test_presentation_positions;

    let (source_raw, source_audible) = test_presentation_positions(60_000);
    let (receiver_raw, receiver_audible) = test_presentation_positions(20_000);
    assert!(source_raw.abs_diff(receiver_raw) >= 39_000);
    assert!(source_audible.abs_diff(receiver_audible) <= 125);
    let mut clock = ClockEstimator::default();
    assert!(clock.observe(100_000, 130_100, 130_120, 100_220));
    let (offset, rtt) = clock.estimate().unwrap();
    assert_eq!((offset, rtt), (30_000.0, 200));
    let anchor = Anchor {
        source_time_us: 180_000,
        position_us: source_audible,
        playing: true,
    };
    let target = target_position_us(anchor, 150_000, offset, 0.0);
    let mut controller = DriftController::default();
    assert_eq!(
        controller.correct(target, receiver_audible),
        DriftAction::Hold
    );
    assert!(
        matches!(controller.correct(target + 5_000, receiver_audible), DriftAction::Speed(rate) if rate > 1.0 && rate <= MAX_SPEED)
    );
    assert_eq!(
        controller.correct(target + 200_000, receiver_audible),
        DriftAction::Seek(target + 200_000)
    );
    assert_eq!(
        target_position_us(anchor, 150_000, offset, 12.0),
        target + 12_000
    );
}

#[test]
fn discovery_filters_protocol_version_and_wire_uses_no_pin() {
    let record = |version| {
        mdns_sd::ServiceInfo::new(
            SERVICE_TYPE,
            A,
            "nsh-music-test.local.",
            "192.168.1.20,fd00::10",
            49152,
            &[
                ("deviceId", A),
                ("deviceName", "Device A"),
                ("version", version),
            ][..],
        )
        .unwrap()
        .as_resolved_service()
    };
    let (id, addresses) = discovery::endpoints(&record("2")).unwrap();
    assert_eq!(id, A);
    assert_eq!(
        addresses,
        [
            "192.168.1.20:49152".parse::<SocketAddr>().unwrap(),
            "[fd00::10]:49152".parse().unwrap()
        ]
    );
    assert!(discovery::endpoints(&record("1")).is_none());
    assert_eq!(VERSION, 2);
    assert!(matches!(
        serde_json::from_str(r#"{"type":"Ping","sentUs":123}"#),
        Ok(Message::Ping { sent_us: 123 })
    ));
    assert!(!discovery::on_link(Ipv4Addr::UNSPECIFIED.into()));
}

#[test]
fn music_room_native_exports_match_the_peer_api() {
    use nsh_core::element::{Registry, declarations};

    let mut registry = Registry::new();
    registry.class::<super::MusicRoom>();
    let ts = declarations(&registry, &[]);
    for signature in [
        "static defaultDeviceName(): string",
        "get state(): RoomState",
        "enable(): Promise<RoomState>",
        "disable(): void",
        "setDeviceName(name: string): void",
        "setDeviceOutput(deviceId: string, enabled: boolean): void",
        "setDeviceVolume(deviceId: string, volume: number): void",
        "setDeviceChannel(deviceId: string, channel: RoomChannel): void",
        "setLatencyOffsetMs(ms: number): void",
        "playTrack(trackUri: string): Promise<void>",
        "play(): Promise<void>",
        "pause(): Promise<void>",
        "seek(positionMs: number): Promise<void>",
        "next(): Promise<void>",
        "previous(): Promise<void>",
        "onState(listener: (state: RoomState) => void): () => void",
        "onSyncMetrics(listener: (metrics: SyncMetrics | null) => void): () => void",
    ] {
        assert!(ts.contains(signature), "missing {signature} in {ts}");
    }
    assert!(registry.undocumented().is_empty());
}

#[tokio::test]
#[ignore = "requires OS permission for local mDNS multicast"]
async fn real_mdns_advertises_and_discovers_two_devices() {
    let a = Node::new(A, CacheStore::open_in_memory());
    let b = Node::new(B, CacheStore::open_in_memory());
    discovery::start(Arc::clone(&a.group), a.port);
    discovery::start(Arc::clone(&b.group), b.port);
    a.devices(2).await;
    b.devices(2).await;
    b.group.rename("Renamed device".into());
    eventually(|| {
        a.group
            .state
            .borrow()
            .devices
            .iter()
            .any(|device| device.device_name == "Renamed device")
    })
    .await;
}
