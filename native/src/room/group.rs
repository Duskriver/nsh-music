//! Connected devices and mergeable room state shared by the transports and player.

use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI32, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use subtle::ConstantTimeEq;
use tokio::sync::{Semaphore, watch};
use tokio_util::sync::CancellationToken;

use crate::music::{cache::CacheStore, netease::client::StreamCancelHandle};

use super::{
    RoomAudioRequest, RoomChannel, RoomDevice, RoomState, SyncMetrics,
    protocol::{
        Anchor, DeviceKey, Hello, MAX_DEVICES, MAX_PLAYLIST_TRACKS, Media, Playback, Replica,
        Settings, SourceAnchor, Stamp, VERSION, Value, track_id,
    },
    random_token,
    sync::latency_offset_ms,
    valid_name, valid_token,
};

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Output {
    pub enabled: bool,
    pub volume: f64,
    pub channel: RoomChannel,
}

pub(crate) enum DeviceChange {
    Enabled(bool),
    Volume(f64),
    Channel(RoomChannel),
}

pub(crate) struct Group {
    pub key: DeviceKey,
    pub closed: CancellationToken,
    pub cache: Arc<CacheStore>,
    pub audio_requests: Arc<Semaphore>,
    pub connections: Arc<Semaphore>,
    pub state: watch::Sender<RoomState>,
    pub metrics: watch::Sender<Option<SyncMetrics>>,
    pub replica: watch::Sender<Replica>,
    pub name: watch::Sender<String>,
    pub anchor: watch::Sender<Option<SourceAnchor>>,
    latency: AtomicI32,
    inner: Mutex<Inner>,
}

struct Inner {
    peers: BTreeMap<String, Peer>,
    replica: Replica,
    clock: (u64, u64),
    relay: Option<StreamCancelHandle>,
}

struct Peer {
    hello: Hello,
    address: SocketAddr,
    token: String,
    closed: CancellationToken,
    observation: Option<Observation>,
}

#[derive(Clone, Copy)]
pub(crate) struct Observation {
    pub anchor: Anchor,
    pub start_at_us: Option<u64>,
    pub offset_us: Option<f64>,
    pub rtt_us: u64,
    pub received: Instant,
}

pub(crate) struct Connection {
    group: Arc<Group>,
    pub key: DeviceKey,
    pub closed: CancellationToken,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.closed.cancel();
        let mut inner = self.group.inner.lock().unwrap();
        inner.peers.remove(&self.key.id);
        self.group.publish(&inner);
    }
}

impl Group {
    pub fn new(
        id: String,
        name: String,
        cache: Arc<CacheStore>,
        closed: CancellationToken,
    ) -> Result<Arc<Self>, String> {
        let key = DeviceKey {
            id,
            incarnation: random_token::<12>()?,
        };
        let room = Arc::new(Self {
            key,
            closed,
            cache,
            audio_requests: Arc::new(Semaphore::new(MAX_DEVICES * 2)),
            connections: Arc::new(Semaphore::new(MAX_DEVICES * 2)),
            state: watch::Sender::new(RoomState::default()),
            metrics: watch::Sender::new(None),
            replica: watch::Sender::new(Replica::default()),
            name: watch::Sender::new(name),
            anchor: watch::Sender::new(None),
            latency: AtomicI32::new(0),
            inner: Mutex::new(Inner {
                peers: BTreeMap::new(),
                replica: Replica::default(),
                clock: (0, 0),
                relay: None,
            }),
        });
        room.publish(&room.inner.lock().unwrap());
        Ok(room)
    }

    pub fn hello(&self, port: u16) -> Result<Hello, String> {
        Ok(Hello {
            version: VERSION,
            device: self.key.clone(),
            name: self.name.borrow().clone(),
            port,
            audio_token: random_token::<24>()?,
        })
    }

    pub fn join(
        self: &Arc<Self>,
        mut hello: Hello,
        mut address: SocketAddr,
        token: String,
    ) -> Option<Connection> {
        if hello.version != VERSION
            || hello.port == 0
            || hello.device.id == self.key.id
            || !valid_key(&hello.device)
            || !valid_token(&hello.audio_token, 32)
        {
            return None;
        }
        hello.name = valid_name(hello.name).ok()?;
        address.set_port(hello.port);
        let mut inner = self.inner.lock().unwrap();
        if self.closed.is_cancelled()
            || inner.peers.len() >= MAX_DEVICES - 1
            || inner.peers.contains_key(&hello.device.id)
        {
            return None;
        }
        let key = hello.device.clone();
        let closed = self.closed.child_token();
        inner.peers.insert(
            key.id.clone(),
            Peer {
                hello,
                address,
                token,
                closed: closed.clone(),
                observation: None,
            },
        );
        inner
            .replica
            .settings
            .retain(|settings| settings.device.id != key.id || settings.device == key);
        self.publish(&inner);
        Some(Connection {
            group: Arc::clone(self),
            key,
            closed,
        })
    }

    fn elected<'a>(&'a self, inner: &'a Inner) -> &'a str {
        inner
            .peers
            .first_key_value()
            .map_or(&self.key.id, |(id, _)| id.min(&self.key.id))
    }

    #[cfg(test)]
    pub fn coordinator(&self) -> String {
        self.elected(&self.inner.lock().unwrap()).to_owned()
    }

    pub fn rename(&self, name: String) {
        let inner = self.inner.lock().unwrap();
        self.name.send_replace(name);
        self.publish(&inner);
    }

    pub fn rename_peer(&self, key: &DeviceKey, name: String) {
        if let Ok(name) = valid_name(name) {
            let mut inner = self.inner.lock().unwrap();
            if let Some(peer) = inner
                .peers
                .get_mut(&key.id)
                .filter(|peer| peer.hello.device == *key)
            {
                peer.hello.name = name;
                self.publish(&inner);
            }
        }
    }

    pub fn settings(&self) -> Output {
        device_settings(&self.inner.lock().unwrap().replica, &self.key)
    }

    pub fn has_remote_output(&self) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.peers.values().any(|peer| {
            let output = device_settings(&inner.replica, &peer.hello.device);
            output.enabled && output.volume > 0.0
        })
    }

    pub fn update_device(&self, id: &str, change: DeviceChange) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap();
        let device = if id == self.key.id {
            self.key.clone()
        } else {
            inner
                .peers
                .get(id)
                .ok_or("ROOM_DEVICE_OFFLINE: 设备已离线")?
                .hello
                .device
                .clone()
        };
        let stamp = self.stamp(&mut inner);
        let mut settings = Settings {
            device,
            output: None,
            volume: None,
            channel: None,
        };
        match change {
            DeviceChange::Enabled(value) => settings.output = Some(Value { stamp, value }),
            DeviceChange::Volume(value) => {
                // Raise a previously disabled output at the requested level in one
                // update. At zero keep an active stream synchronized, silently.
                if value > 0.0 {
                    settings.output = Some(Value {
                        stamp: stamp.clone(),
                        value: true,
                    });
                }
                settings.volume = Some(Value { stamp, value });
            }
            DeviceChange::Channel(value) => settings.channel = Some(Value { stamp, value }),
        }
        self.merge_settings(&mut inner, settings);
        self.publish(&inner);
        Ok(())
    }

    pub fn set_latency(&self, ms: f64) {
        self.latency.store(
            (latency_offset_ms(ms) * 1000.0).round() as i32,
            Ordering::Relaxed,
        );
    }

    pub fn latency_ms(&self) -> f64 {
        f64::from(self.latency.load(Ordering::Relaxed)) / 1000.0
    }

    pub fn select(&self, playing: bool, position_us: u64) -> Stamp {
        self.start_selection(&mut self.inner.lock().unwrap(), playing, position_us)
    }

    /// Withdraw only our own selection. A peer may have taken over since the
    /// player last observed the room.
    pub fn clear_local_playback(&self) {
        let mut inner = self.inner.lock().unwrap();
        if inner
            .replica
            .playback
            .as_ref()
            .is_some_and(|p| p.id.author == self.key)
        {
            let stamp = self.stamp(&mut inner);
            self.clear_playback(&mut inner, stamp);
            self.publish(&inner);
        }
    }

    fn clear_playback(&self, inner: &mut Inner, stamp: Stamp) {
        inner.replica.playback = None;
        inner.replica.cleared = Some(stamp);
        inner.relay = None;
        for peer in inner.peers.values_mut() {
            peer.observation = None;
        }
        self.anchor.send_replace(None);
        self.metrics.send_replace(None);
    }

    /// Advances a completed local selection only while it is still current.
    pub fn advance(&self, expected: Option<&Stamp>) -> Option<Stamp> {
        let mut inner = self.inner.lock().unwrap();
        if inner.replica.playback.as_ref().map(|playback| &playback.id) != expected {
            return None;
        }
        Some(self.start_selection(&mut inner, true, 0))
    }

    pub fn recover(&self, previous: &Playback, position_us: u64) -> Option<Stamp> {
        let mut inner = self.inner.lock().unwrap();
        if inner.replica.playback.as_ref() != Some(previous)
            || self.elected(&inner) != self.key.id
            || inner
                .peers
                .get(&previous.id.author.id)
                .is_some_and(|peer| peer.hello.device == previous.id.author)
        {
            return None;
        }
        Some(self.start_selection(&mut inner, previous.playing.value, position_us))
    }

    pub fn seed(&self, playing: bool, position_us: u64) -> Option<Stamp> {
        let mut inner = self.inner.lock().unwrap();
        if inner.replica.playback.is_some() || self.elected(&inner) != self.key.id {
            return None;
        }
        Some(self.start_selection(&mut inner, playing, position_us))
    }

    fn start_selection(&self, inner: &mut Inner, playing: bool, position_us: u64) -> Stamp {
        let stamp = self.stamp(inner);
        inner.replica.cleared = None;
        inner.replica.playback = Some(Playback {
            id: stamp.clone(),
            media: None,
            playing: Value {
                stamp: stamp.clone(),
                value: playing,
            },
            seek: Value {
                stamp: stamp.clone(),
                value: position_us,
            },
        });
        inner.relay = None;
        self.anchor.send_replace(None);
        self.publish(inner);
        stamp
    }

    pub fn control(&self, playing: Option<bool>, seek: Option<u64>) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let stamp = self.stamp(&mut inner);
        let Some(playback) = &mut inner.replica.playback else {
            return false;
        };
        if let Some(value) = playing {
            playback.playing = Value {
                stamp: stamp.clone(),
                value,
            };
        }
        if let Some(value) = seek {
            playback.seek = Value { stamp, value };
        }
        for peer in inner.peers.values_mut() {
            peer.observation = None;
        }
        self.publish(&inner);
        true
    }

    pub fn playback(&self) -> Option<Playback> {
        self.inner.lock().unwrap().replica.playback.clone()
    }

    pub fn ready(&self, id: &Stamp, media: Media, relay: Option<StreamCancelHandle>) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(playback) = &mut inner.replica.playback
            && playback.id == *id
            && id.author == self.key
        {
            playback.media = Some(Arc::new(media));
            inner.relay = relay;
            self.publish(&inner);
        }
    }

    pub fn set_anchor(&self, playback: &Playback, anchor: Anchor, start_at_us: Option<u64>) {
        let inner = self.inner.lock().unwrap();
        if inner.replica.playback.as_ref() == Some(playback) && playback.id.author == self.key {
            self.anchor.send_replace(Some(SourceAnchor {
                selection: playback.id.clone(),
                seek: playback.seek.stamp.clone(),
                playing: playback.playing.stamp.clone(),
                anchor,
                start_at_us,
            }));
        }
    }

    pub fn observe(&self, key: &DeviceKey, packet: SourceAnchor, observation: Observation) {
        let mut inner = self.inner.lock().unwrap();
        if key != &packet.selection.author
            || inner.replica.playback.as_ref().is_none_or(|playback| {
                playback.id != packet.selection
                    || playback.seek.stamp != packet.seek
                    || playback.playing.stamp != packet.playing
            })
        {
            return;
        }
        if let Some(peer) = inner
            .peers
            .get_mut(&key.id)
            .filter(|peer| peer.hello.device == *key)
        {
            peer.observation = Some(observation);
        }
    }

    pub fn source(
        &self,
        playback: &Playback,
    ) -> Option<(Option<RoomAudioRequest>, Option<Observation>)> {
        let inner = self.inner.lock().unwrap();
        let peer = inner
            .peers
            .get(&playback.id.author.id)
            .filter(|peer| peer.hello.device == playback.id.author)?;
        let audio = playback.media.clone().map(|media| {
            RoomAudioRequest::new(
                media,
                &playback.id,
                peer.address,
                peer.hello.audio_token.clone(),
            )
        });
        Some((audio, peer.observation))
    }

    pub fn relay(
        &self,
        token: &str,
        id: &str,
        selection: &str,
    ) -> Option<(Arc<Media>, Option<StreamCancelHandle>, CancellationToken)> {
        let inner = self.inner.lock().unwrap();
        let peer = inner
            .peers
            .values()
            .find(|peer| bool::from(peer.token.as_bytes().ct_eq(token.as_bytes())))?;
        if self.closed.is_cancelled()
            || !device_settings(&inner.replica, &peer.hello.device).enabled
        {
            return None;
        }
        let playback = inner.replica.playback.as_ref().filter(|playback| {
            playback.id.author == self.key && playback.id.relay_key() == selection
        })?;
        let media = playback
            .media
            .clone()
            .filter(|media| track_id(&media.track.uri) == Some(id))?;
        Some((media, inner.relay.clone(), peer.closed.clone()))
    }

    pub fn merge(&self, incoming: Replica) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(cleared) = incoming.cleared
            && valid_key(&cleared.author)
            && inner
                .replica
                .cleared
                .as_ref()
                .is_none_or(|last| cleared > *last)
            && inner
                .replica
                .playback
                .as_ref()
                .is_none_or(|p| cleared > p.id)
        {
            observe_stamp(&mut inner, &cleared);
            self.clear_playback(&mut inner, cleared);
        }
        if let Some(incoming) = incoming.playback
            && valid_key(&incoming.id.author)
            && inner
                .replica
                .cleared
                .as_ref()
                .is_none_or(|last| incoming.id > *last)
            && incoming.playing.stamp >= incoming.id
            && incoming.seek.stamp >= incoming.id
            && incoming.media.as_ref().is_none_or(|media| {
                track_id(&media.track.uri).is_some()
                    && media.context.len() <= 256
                    && media.playlist.len() <= MAX_PLAYLIST_TRACKS
            })
        {
            observe_stamp(&mut inner, &incoming.id);
            observe_stamp(&mut inner, &incoming.playing.stamp);
            observe_stamp(&mut inner, &incoming.seek.stamp);
            inner.replica.cleared = None;
            match &mut inner.replica.playback {
                Some(current) if current.id == incoming.id => {
                    if current.media.is_none()
                        || (current
                            .media
                            .as_ref()
                            .is_some_and(|media| media.track.name.is_empty())
                            && incoming
                                .media
                                .as_ref()
                                .is_some_and(|media| !media.track.name.is_empty()))
                    {
                        current.media = incoming.media;
                    }
                    let changed = incoming.playing.stamp > current.playing.stamp
                        || incoming.seek.stamp > current.seek.stamp;
                    current.playing.merge(incoming.playing);
                    current.seek.merge(incoming.seek);
                    if changed {
                        for peer in inner.peers.values_mut() {
                            peer.observation = None;
                        }
                    }
                }
                current
                    if current
                        .as_ref()
                        .is_none_or(|current| current.id < incoming.id) =>
                {
                    *current = Some(incoming);
                    inner.relay = None;
                    for peer in inner.peers.values_mut() {
                        peer.observation = None;
                    }
                    self.anchor.send_replace(None);
                }
                _ => {}
            }
        }
        for settings in incoming.settings.into_iter().take(MAX_DEVICES * 2) {
            if !valid_key(&settings.device)
                || settings
                    .volume
                    .as_ref()
                    .is_some_and(|vol| !(0.0..=1.0).contains(&vol.value))
                || (settings.device.id == self.key.id && settings.device != self.key)
                || inner
                    .peers
                    .get(&settings.device.id)
                    .is_some_and(|peer| peer.hello.device != settings.device)
            {
                continue;
            }
            if let Some(output) = &settings.output {
                observe_stamp(&mut inner, &output.stamp);
            }
            if let Some(volume) = &settings.volume {
                observe_stamp(&mut inner, &volume.stamp);
            }
            if let Some(channel) = &settings.channel {
                observe_stamp(&mut inner, &channel.stamp);
            }
            self.merge_settings(&mut inner, settings);
        }
        self.publish(&inner);
    }

    fn merge_settings(&self, inner: &mut Inner, incoming: Settings) {
        let list = &mut inner.replica.settings;
        match list.binary_search_by(|settings| settings.device.cmp(&incoming.device)) {
            Ok(index) => {
                let current = &mut list[index];
                merge_field(&mut current.output, incoming.output);
                merge_field(&mut current.volume, incoming.volume);
                merge_field(&mut current.channel, incoming.channel);
            }
            Err(mut index) => {
                if list.len() == MAX_DEVICES * 2 {
                    if let Some(stale) = list.iter().position(|settings| {
                        !inner.peers.contains_key(&settings.device.id)
                            && settings.device.id != self.key.id
                    }) {
                        list.remove(stale);
                        index -= usize::from(stale < index);
                    } else {
                        return;
                    }
                }
                list.insert(index, incoming);
            }
        }
    }

    // Physical time orders independently issued operations; the logical value preserves
    // causality when a peer's wall clock is behind or several actions share a timestamp.
    fn stamp(&self, inner: &mut Inner) -> Stamp {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_micros() as u64;
        inner.clock = if now > inner.clock.0 {
            (now, 0)
        } else {
            (inner.clock.0, inner.clock.1.saturating_add(1))
        };
        Stamp {
            time: inner.clock.0,
            logical: inner.clock.1,
            author: self.key.clone(),
        }
    }

    fn publish(&self, inner: &Inner) {
        self.replica.send_if_modified(|snapshot| {
            if *snapshot == inner.replica {
                return false;
            }
            *snapshot = inner.replica.clone();
            true
        });
        let name = self.name.borrow().clone();
        let devices = inner
            .peers
            .values()
            .map(|peer| (&peer.hello.device, peer.hello.name.as_str()))
            .chain(std::iter::once((&self.key, name.as_str())))
            .map(|(key, name)| {
                let output = device_settings(&inner.replica, key);
                RoomDevice {
                    device_id: key.id.clone(),
                    device_name: name.to_owned(),
                    output_enabled: output.enabled,
                    volume: output.volume,
                    channel: output.channel,
                }
            });
        let mut devices: Vec<_> = devices.collect();
        devices.sort_unstable_by(|a, b| a.device_id.cmp(&b.device_id));
        self.state.send_if_modified(|state| {
            let next = RoomState {
                enabled: true,
                device_id: self.key.id.clone(),
                device_name: name,
                devices,
                track: inner
                    .replica
                    .playback
                    .as_ref()
                    .and_then(|p| p.media.as_ref())
                    .map(|media| media.track.clone()),
                playing: inner
                    .replica
                    .playback
                    .as_ref()
                    .is_some_and(|p| p.playing.value),
                error: state.error.clone(),
            };
            if *state == next {
                return false;
            }
            *state = next;
            true
        });
    }
}

fn valid_key(key: &DeviceKey) -> bool {
    valid_token(&key.id, 22) && valid_token(&key.incarnation, 16)
}

fn observe_stamp(inner: &mut Inner, stamp: &Stamp) {
    inner.clock = inner.clock.max((stamp.time, stamp.logical));
}

fn merge_field<T>(current: &mut Option<Value<T>>, incoming: Option<Value<T>>) {
    if let Some(incoming) = incoming {
        match current {
            Some(current) => current.merge(incoming),
            None => *current = Some(incoming),
        }
    }
}

fn device_settings(replica: &Replica, key: &DeviceKey) -> Output {
    let settings = replica
        .settings
        .iter()
        .find(|settings| settings.device == *key);
    Output {
        enabled: settings
            .and_then(|s| s.output.as_ref())
            .is_none_or(|v| v.value),
        volume: settings
            .and_then(|s| s.volume.as_ref())
            .map_or(1.0, |v| v.value),
        channel: settings
            .and_then(|s| s.channel.as_ref())
            .map_or(RoomChannel::Stereo, |v| v.value),
    }
}
