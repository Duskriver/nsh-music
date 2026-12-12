//! Native room controls and subscriptions exposed to the app.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

use nsh_core::{element::CallbackArgs, prelude::*};
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::music::{Session, Track, cache::CacheStore, command::Command, engine, paths::Paths};

use super::{
    DeviceChange, Group, PlayerRequest, RoomChannel, RoomDevice, discovery, protocol::track_id,
    random_token, server, sync::latency_offset_ms, valid_name, valid_token,
};

#[derive(Debug, Clone, PartialEq, Default, JsObject)]
#[non_exhaustive]
pub struct RoomState {
    /// Whether LAN playback is enabled.
    pub enabled: bool,
    /// This installation's stable device ID.
    pub device_id: String,
    /// This device's display name.
    pub device_name: String,
    /// Connected devices, including this device, ordered by device ID.
    pub devices: Vec<RoomDevice>,
    /// The selected track, when its audio is ready.
    pub track: Option<Track>,
    /// Whether the room is set to play.
    pub playing: bool,
    /// Latest discovery or room startup error.
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, JsObject)]
#[non_exhaustive]
pub struct SyncMetrics {
    /// This device supplies the reference clock. Only receivers measure drift and RTT.
    pub is_source: bool,
    /// Best round-trip time in the current clock window.
    pub rtt_ms: f64,
    /// Estimated source clock minus the local clock.
    pub clock_offset_ms: f64,
    /// Target minus the local audible media position.
    pub drift_ms: f64,
    /// Current playback speed multiplier.
    pub speed: f64,
    /// Measured hardware presentation delay, including the output callback buffer.
    pub output_latency_ms: f64,
    /// Additional user-set output compensation.
    pub latency_offset_ms: f64,
    /// Whether this sample initiated a seek to correct drift.
    pub hard_seek: bool,
}

type Feed<T> = watch::Sender<(u64, T)>;

/// Controls a LAN playback group using the same native player as MusicEngine.
#[class]
pub struct MusicRoom {
    session: Session,
    cache: Arc<CacheStore>,
    path: PathBuf,
    active: Option<Arc<Group>>,
    pending: Option<CancellationToken>,
    state: Feed<RoomState>,
    metrics: Feed<Option<SyncMetrics>>,
    latency_ms: f64,
}

#[class]
impl MusicRoom {
    /// Creates a LAN playback controller.
    pub fn new() -> Self {
        let engine = engine::engine();
        let path = Paths::platform().data;
        let (device_id, error) = match load_device_id(&path) {
            Ok(id) => (id, None),
            Err(error) => (String::new(), Some(error)),
        };
        let device_name = fs::read_to_string(path.join("room-device-name"))
            .ok()
            .and_then(|name| valid_name(name).ok())
            .unwrap_or_else(Self::default_device_name);
        Self {
            session: engine.session().clone(),
            cache: Arc::clone(engine.cache()),
            path,
            active: None,
            pending: None,
            state: watch::Sender::new((
                0,
                RoomState {
                    device_id,
                    device_name,
                    error,
                    ..RoomState::default()
                },
            )),
            metrics: watch::Sender::new((0, None)),
            latency_ms: 0.0,
        }
    }

    /// Returns the system hostname when available, or a name based on the platform.
    pub fn default_device_name() -> String {
        system_device_name()
            .and_then(|name| valid_name(name).ok())
            .unwrap_or_else(|| format!("NSH Music ({})", std::env::consts::OS))
    }

    /// Current device and group state.
    #[getter]
    pub fn state(&self) -> RoomState {
        // A slider reads back its own change before the async feed catches up.
        match &self.active {
            Some(group) => group.state.borrow().clone(),
            None => self.state.borrow().1.clone(),
        }
    }

    /// Starts the local HTTP/WebSocket listener and automatic LAN discovery.
    pub async fn enable(this: Instance<Self>) -> Result<RoomState, String> {
        let pending = this.with_mut(|room| {
            if room
                .active
                .as_ref()
                .is_some_and(|active| !active.closed.is_cancelled())
            {
                return Ok(None);
            }
            if room.pending.is_some() {
                return Err("ROOM_BUSY: 正在开启局域网组网".to_owned());
            }
            let mut state = room.state();
            if state.device_id.is_empty() {
                state.device_id = load_device_id(&room.path)?;
            }
            state.error = None;
            let generation = advance(&room.state, &room.metrics, state.clone());
            let cancel = CancellationToken::new();
            room.pending = Some(cancel.clone());
            Ok(Some((
                generation,
                cancel,
                state,
                room.session.clone(),
                Arc::clone(&room.cache),
            )))
        })?;
        let Some((generation, cancel, state, session, cache)) = pending else {
            return Ok(this.with(|room| room.state()));
        };
        let result = background(async move {
            let group = Group::new(state.device_id, state.device_name, cache, cancel.clone())?;
            let guard = cancel.clone().drop_guard();
            let port =
                server::start(Arc::clone(&group)).map_err(|err| format!("ROOM_LISTEN: {err}"))?;
            discovery::start(Arc::clone(&group), port)?;
            let (reply, answer) = oneshot::channel();
            session.send_room(PlayerRequest::Enable {
                group: Arc::clone(&group),
                reply,
            });
            tokio::select! {
                _ = cancel.cancelled() => return Err("ROOM_CANCELLED: 组网已取消".into()),
                result = answer => result.map_err(|_| "ROOM_PLAYER_UNAVAILABLE: 播放器已关闭")??,
            }
            guard.disarm();
            Ok(group)
        })
        .await
        .map_err(|err| err.to_string())
        .and_then(|result| result);

        this.with_mut(|room| {
            if room.state.borrow().0 != generation {
                return Err("ROOM_CANCELLED: 组网已取消".into());
            }
            let pending = room.pending.take();
            let group = match result {
                Ok(group) => group,
                Err(error) => {
                    if let Some(cancel) = pending {
                        cancel.cancel();
                    }
                    room.state
                        .send_modify(|(_, state)| state.error = Some(error.clone()));
                    return Err(error);
                }
            };
            group.rename(room.state().device_name);
            group.set_latency(room.latency_ms);
            let source = group.state.subscribe();
            let state = source.borrow().clone();
            room.state.send_replace((generation, state.clone()));
            forward(
                source,
                room.state.clone(),
                generation,
                group.closed.clone(),
                |value| value,
            );
            forward(
                group.metrics.subscribe(),
                room.metrics.clone(),
                generation,
                group.closed.clone(),
                |value| value,
            );
            room.active = Some(group);
            Ok(state)
        })
    }

    /// Stops LAN discovery, disconnects peers and restores local playback controls.
    pub fn disable(&mut self) {
        if let Some(cancel) = self.pending.take() {
            cancel.cancel();
        }
        if let Some(group) = self.active.take() {
            group.closed.cancel();
            self.session.send_room(PlayerRequest::Disable { group });
        }
        let state = self.state();
        advance(
            &self.state,
            &self.metrics,
            RoomState {
                device_id: state.device_id,
                device_name: state.device_name,
                ..RoomState::default()
            },
        );
    }

    /// Persists the display name and advertises it to the current LAN.
    pub fn set_device_name(&mut self, name: String) -> Result<(), String> {
        let name = valid_name(name)?;
        write_identity(&self.path, "room-device-name", &name, false)?;
        self.state
            .send_modify(|(_, state)| state.device_name.clone_from(&name));
        if let Some(group) = &self.active {
            group.rename(name);
        }
        Ok(())
    }

    /// Enables or disables audio output on any connected device.
    pub fn set_device_output(&self, device_id: String, enabled: bool) -> Result<(), String> {
        self.group()?
            .update_device(&device_id, DeviceChange::Enabled(enabled))
    }

    /// Sets the volume from 0 to 1. Zero silences playback, raising it enables output.
    pub fn set_device_volume(&self, device_id: String, volume: f64) -> Result<(), String> {
        if !volume.is_finite() {
            return Err("ROOM_VOLUME: 音量必须是有限数值".into());
        }
        self.group()?
            .update_device(&device_id, DeviceChange::Volume(volume.clamp(0.0, 1.0)))
    }

    /// Routes the full mix, left channel or right channel to a connected device.
    pub fn set_device_channel(
        &self,
        device_id: String,
        channel: RoomChannel,
    ) -> Result<(), String> {
        self.group()?
            .update_device(&device_id, DeviceChange::Channel(channel))
    }

    /// Fine-tunes this device's timing by at most ±500 ms. Positive advances local audio.
    pub fn set_latency_offset_ms(&mut self, ms: f64) {
        self.latency_ms = latency_offset_ms(ms);
        if let Some(group) = &self.active {
            group.set_latency(self.latency_ms);
        }
    }

    /// Selects a NetEase track by URI or numeric ID and starts it across the group.
    pub async fn play_track(this: Instance<Self>, track_uri: String) -> Result<(), String> {
        let id = track_id(&track_uri).ok_or("ROOM_INVALID_TRACK: 无效的歌曲 ID")?;
        Self::command(this, Command::PlayTrack(format!("netease:track:{id}"))).await
    }

    /// Resumes the selected track on all devices.
    pub async fn play(this: Instance<Self>) -> Result<(), String> {
        Self::command(this, Command::Play).await
    }

    /// Pauses the selected track on all devices.
    pub async fn pause(this: Instance<Self>) -> Result<(), String> {
        Self::command(this, Command::Pause).await
    }

    /// Seeks within the selected track, in milliseconds.
    pub async fn seek(this: Instance<Self>, position_ms: f64) -> Result<(), String> {
        Self::command(this, Command::Seek(position_ms)).await
    }

    /// Selects the next track in the active playback context.
    pub async fn next(this: Instance<Self>) -> Result<(), String> {
        Self::command(this, Command::Next).await
    }

    /// Selects the previous track or seeks to the start of the current track.
    pub async fn previous(this: Instance<Self>) -> Result<(), String> {
        Self::command(this, Command::Previous).await
    }

    /// Calls the listener with current group state and later changes.
    pub fn on_state(&self, cx: CallCx<'_>, #[args(state)] listener: Callback<RoomState>) -> Stop {
        listen(cx, self.state.subscribe(), listener)
    }

    /// Calls the listener with local synchronization measurements when available.
    pub fn on_sync_metrics(
        &self,
        cx: CallCx<'_>,
        #[args(metrics)] listener: Callback<Option<SyncMetrics>>,
    ) -> Stop {
        listen(cx, self.metrics.subscribe(), listener)
    }
}

impl MusicRoom {
    fn group(&self) -> Result<&Group, String> {
        self.active
            .as_deref()
            .filter(|group| !group.closed.is_cancelled())
            .ok_or_else(|| "ROOM_INACTIVE: 局域网组网尚未开启".into())
    }

    async fn command(this: Instance<Self>, command: Command) -> Result<(), String> {
        let answer = this.with(|room| room.group().map(|_| room.session.command(command)))?;
        answer
            .await
            .map_err(|error| error.to_string())?
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

impl Default for MusicRoom {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for MusicRoom {
    fn drop(&mut self) {
        self.disable();
    }
}

fn system_device_name() -> Option<String> {
    #[cfg(unix)]
    {
        let mut buffer = [0u8; 256];
        // SAFETY: gethostname writes at most the provided length into the buffer.
        if unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) } == 0 {
            let len = buffer.iter().position(|&byte| byte == 0)?;
            return String::from_utf8(buffer[..len].to_vec()).ok();
        }
        None
    }
    #[cfg(not(unix))]
    std::env::var("COMPUTERNAME").ok()
}

pub(crate) fn load_device_id(path: &Path) -> Result<String, String> {
    let file = path.join("room-device-id");
    let read = || -> Result<String, String> {
        let id = fs::read_to_string(&file).map_err(|err| format!("ROOM_IDENTITY: {err}"))?;
        valid_token(&id, 22)
            .then_some(id)
            .ok_or_else(|| "ROOM_IDENTITY: 设备 ID 无效".into())
    };
    if file.exists() {
        return read();
    }
    write_identity(path, "room-device-id", &random_token::<16>()?, true)?;
    read()
}

fn write_identity(path: &Path, file: &str, value: &str, create: bool) -> Result<(), String> {
    let write = || -> std::io::Result<()> {
        fs::create_dir_all(path)?;
        let mut temp = tempfile::NamedTempFile::new_in(path)?;
        temp.write_all(value.as_bytes())?;
        temp.as_file().sync_all()?;
        if create {
            match temp.persist_noclobber(path.join(file)) {
                Err(err) if err.error.kind() != std::io::ErrorKind::AlreadyExists => {
                    return Err(err.error);
                }
                _ => {}
            }
        } else {
            temp.persist(path.join(file))?;
        }
        Ok(())
    };
    write().map_err(|err| format!("ROOM_IDENTITY: {err}"))
}

// Both forwarding tasks must accept exactly the same room generation, including
// after a failed start or a disable followed by another enable.
fn advance(state: &Feed<RoomState>, metrics: &Feed<Option<SyncMetrics>>, value: RoomState) -> u64 {
    let generation = state.borrow().0 + 1;
    metrics.send_replace((generation, None));
    state.send_replace((generation, value));
    generation
}

fn forward<T, U>(
    mut source: watch::Receiver<T>,
    target: Feed<U>,
    generation: u64,
    cancel: CancellationToken,
    map: impl Fn(T) -> U + Send + 'static,
) where
    T: Clone + Send + Sync + 'static,
    U: PartialEq + Send + Sync + 'static,
{
    background(async move {
        loop {
            let value = map(source.borrow_and_update().clone());
            let mut current = false;
            target.send_if_modified(|(active, last)| {
                current = *active == generation;
                if current && *last != value {
                    *last = value;
                    return true;
                }
                false
            });
            if !current {
                break;
            }
            tokio::select! {
                _ = cancel.cancelled() => break,
                changed = source.changed() => if changed.is_err() { break },
            }
        }
    });
}

fn listen<T: CallbackArgs + Clone + 'static>(
    cx: CallCx<'_>,
    mut source: watch::Receiver<(u64, T)>,
    listener: Callback<T>,
) -> Stop {
    let stop = CancellationToken::new();
    let cancel = stop.clone();
    listener.post(source.borrow_and_update().1.clone());
    cx.start(async move {
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                changed = source.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    listener.post(source.borrow_and_update().1.clone());
                }
            }
        }
    });
    Stop::new(move || stop.cancel())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn metrics_follow_the_active_room_across_restarts() {
        let state = watch::Sender::new((0, RoomState::default()));
        let metrics = watch::Sender::new((0, None));
        let mut listener = metrics.subscribe();
        let first = watch::Sender::new(None);
        let second = watch::Sender::new(None);
        for (source, delay) in [(&first, 12.0), (&second, 24.0)] {
            let generation = advance(
                &state,
                &metrics,
                RoomState {
                    enabled: true,
                    ..Default::default()
                },
            );
            forward(
                source.subscribe(),
                metrics.clone(),
                generation,
                CancellationToken::new(),
                |m| m,
            );
            source.send_replace(Some(SyncMetrics {
                output_latency_ms: delay,
                ..Default::default()
            }));
            tokio::time::timeout(
                Duration::from_secs(1),
                listener.wait_for(|(id, sample)| {
                    *id == generation
                        && sample
                            .as_ref()
                            .is_some_and(|m| m.output_latency_ms == delay)
                }),
            )
            .await
            .unwrap()
            .unwrap();

            let disabled = advance(&state, &metrics, RoomState::default());
            source.send_replace(Some(SyncMetrics::default()));
            tokio::task::yield_now().await;
            assert_eq!(*listener.borrow(), (disabled, None));
        }
    }
}
