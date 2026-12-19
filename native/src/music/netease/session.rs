//! NetEase Cloud Music session runner and command dispatcher.

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Condvar, Mutex, mpsc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use log::warn;
use tokio::sync::{oneshot, watch};

use super::{
    client::{AudioSelection, DownloadOutcome, NetEaseClient, QrAttempt, QrLogin, QrPollResult},
    http::{API_TIMEOUT, PLAY_START_TIMEOUT, RequestLimits, timeout_error},
    player::{PlayerManager, PreparedAudio, SwitchPlan, TickAction, context_href_of, prepare_room_audio, prepare_track_audio},
};
use crate::room::{
    Anchor, DeviceChange, Group, Media, Playback, PlayerRequest, RoomAudioRequest, Stamp, SyncMetrics,
    sync::{DriftAction, DriftController, PlaybackStart, now_us, target_position_us},
};
use crate::music::{
    cache::{CacheStore, MetaKind},
    command::{Command, CommandOutput},
    model::{CacheEntryKind, CoverColor, EngineError, ErrorCode, Health, PlayMode, Player, Track},
    paths::Paths,
    session::{Answer, Request, Session, Snapshot},
};

#[cfg(target_os = "android")]
use crate::media::{MediaCommand, android::{Backend as AndroidMedia, Event as AndroidMediaEvent}};

const QR_POLL_INTERVAL: Duration = Duration::from_millis(1500);
const QR_TIMEOUT: Duration = Duration::from_secs(180);
const DATA_WORKERS: usize = 4;
const MAX_PENDING_TASKS: usize = 32;

type Job = Box<dyn FnOnce() + Send + 'static>;

#[derive(Default)]
struct TaskQueue {
    jobs: VecDeque<Job>,
    search: Option<Job>,
    shutdown: bool,
}

struct PoolInner {
    queue: Mutex<TaskQueue>,
    cvar: Condvar,
}

/// A bounded pool with a replaceable slot for the newest search.
struct TaskPool {
    inner: Arc<PoolInner>,
}

impl TaskPool {
    fn new(workers: usize) -> Self {
        let inner = Arc::new(PoolInner {
            queue: Mutex::new(TaskQueue::default()),
            cvar: Condvar::new(),
        });
        for i in 0..workers {
            let worker = Arc::clone(&inner);
            let _ = std::thread::Builder::new()
                .name(format!("netease-worker-{i}"))
                .spawn(move || loop {
                    let job = {
                        let mut queue = worker.queue.lock().unwrap();
                        loop {
                            if queue.shutdown {
                                return;
                            }
                            if let Some(job) = queue.jobs.pop_front().or_else(|| queue.search.take()) {
                                break job;
                            }
                            queue = worker.cvar.wait(queue).unwrap();
                        }
                    };
                    job();
                });
        }
        TaskPool { inner }
    }

    fn execute(&self, job: impl FnOnce() + Send + 'static) -> bool {
        let mut queue = self.inner.queue.lock().unwrap();
        if queue.shutdown || queue.jobs.len() >= MAX_PENDING_TASKS {
            return false;
        }
        queue.jobs.push_back(Box::new(job));
        self.inner.cvar.notify_one();
        true
    }

    fn replace_search(&self, job: impl FnOnce() + Send + 'static) {
        let mut queue = self.inner.queue.lock().unwrap();
        if !queue.shutdown {
            queue.search = Some(Box::new(job));
            self.inner.cvar.notify_one();
        }
    }
}

impl Drop for TaskPool {
    fn drop(&mut self) {
        let mut queue = self.inner.queue.lock().unwrap();
        queue.shutdown = true;
        queue.jobs.clear();
        queue.search = None;
        self.inner.cvar.notify_all();
    }
}

type RefreshKey = (u64, CacheEntryKind, Option<String>, Option<u64>);
type RefreshWaiters = Arc<Mutex<HashMap<RefreshKey, Vec<oneshot::Sender<Answer>>>>>;

#[derive(Clone)]
struct BackgroundRefresh {
    pool: Arc<TaskPool>,
    pending: RefreshWaiters,
}

impl BackgroundRefresh {
    fn new() -> Self {
        Self { pool: Arc::new(TaskPool::new(1)), pending: Arc::new(Mutex::new(HashMap::new())) }
    }

    fn enqueue(&self, client: Arc<NetEaseClient>, key: RefreshKey, reply: Option<oneshot::Sender<Answer>>) {
        {
            let mut pending = self.pending.lock().unwrap();
            if let Some(waiters) = pending.get_mut(&key) {
                waiters.extend(reply);
                return;
            }
            pending.insert(key.clone(), reply.into_iter().collect());
        }
        let pending = Arc::clone(&self.pending);
        let queued_key = key.clone();
        if !self.pool.execute(move || {
            let (generation, kind, item, like_revision) = &queued_key;
            let result = if like_revision.is_some() {
                client.refresh_liked_songs_if_changed(*generation)
            } else {
                client.revalidate_entry(*kind, item.as_deref(), *generation)
            }.map(|()| CommandOutput::Unit);
            if let Some(waiters) = pending.lock().unwrap().remove(&queued_key) {
                for reply in waiters {
                    let _ = reply.send(result.clone());
                }
            }
        })
            && let Some(waiters) = self.pending.lock().unwrap().remove(&key) {
                for reply in waiters {
                    let _ = reply.send(Err(EngineError::new(ErrorCode::Internal, "网易云后台请求队列已满")));
                }
            }
    }
}

struct PrefetchInner {
    pending: Option<(String, AudioSelection, Arc<AtomicBool>)>,
    current_cancel: Option<Arc<AtomicBool>>,
    shutdown: bool,
}

/// Single-slot background prefetcher for the next playable track's audio file.
///
/// Only one track pre-download runs at a time, and any switch, quality change,
/// `RepeatOne` toggle, sign-out, or audio cache clear cancels it immediately.
struct PrefetchManager {
    inner: Arc<(Mutex<PrefetchInner>, Condvar)>,
}

impl PrefetchManager {
    fn new(client: Arc<NetEaseClient>) -> Self {
        let inner = Arc::new((
            Mutex::new(PrefetchInner {
                pending: None,
                current_cancel: None,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let bg = Arc::clone(&inner);
        let _ = std::thread::Builder::new()
            .name("netease-prefetch".into())
            .spawn(move || {
                let (lock, cvar) = &*bg;
                loop {
                    let (uri, selection, cancel) = {
                        let mut guard = lock.lock().unwrap();
                        while guard.pending.is_none() && !guard.shutdown {
                            guard = cvar.wait(guard).unwrap();
                        }
                        if guard.shutdown {
                            return;
                        }
                        let (uri, selection, cancel) = guard.pending.take().unwrap();
                        guard.current_cancel = Some(Arc::clone(&cancel));
                        (uri, selection, cancel)
                    };
                    client.prefetch_track_audio(&uri, selection, &cancel);
                    let mut guard = lock.lock().unwrap();
                    if guard
                        .current_cancel
                        .as_ref()
                        .is_some_and(|c| Arc::ptr_eq(c, &cancel))
                    {
                        guard.current_cancel = None;
                    }
                }
            });
        Self { inner }
    }

    fn start(&self, uri: String, selection: AudioSelection) {
        let (lock, cvar) = &*self.inner;
        let mut guard = lock.lock().unwrap();
        if guard.shutdown {
            return;
        }
        if let Some(ref active) = guard.current_cancel {
            active.store(true, Ordering::Release);
        }
        if let Some((_, _, prev)) = guard.pending.take() {
            prev.store(true, Ordering::Release);
        }
        guard.pending = Some((uri, selection, Arc::new(AtomicBool::new(false))));
        cvar.notify_one();
    }

    fn cancel(&self) {
        let (lock, _) = &*self.inner;
        let mut guard = lock.lock().unwrap();
        if let Some(ref active) = guard.current_cancel {
            active.store(true, Ordering::Release);
        }
        if let Some((_, _, prev)) = guard.pending.take() {
            prev.store(true, Ordering::Release);
        }
    }
}

impl Drop for PrefetchManager {
    fn drop(&mut self) {
        // The worker stops after its current network read observes cancellation.
        // Dropping the session must not wait on the CDN.
        let (lock, cvar) = &*self.inner;
        let mut guard = lock.lock().unwrap();
        guard.shutdown = true;
        if let Some(ref active) = guard.current_cancel {
            active.store(true, Ordering::Release);
        }
        guard.pending = None;
        cvar.notify_all();
    }
}

/// Starts the NetEase Cloud Music native session backed by `cache`.
pub fn start(paths: Paths, cache: Arc<CacheStore>) -> (Session, watch::Receiver<Snapshot>, JoinHandle<()>) {
    start_with_client(Arc::new(NetEaseClient::new_with_cache(&paths.data, cache)))
}

pub(super) fn start_with_client(client: Arc<NetEaseClient>) -> (Session, watch::Receiver<Snapshot>, JoinHandle<()>) {
    let (requests, queue) = mpsc::channel();
    let wake_tx = requests.clone();
    let (events_tx, events_rx) = mpsc::channel();
    let auth = client.auth_state();
    let initial_snapshot = Snapshot {
        player: Player::default(),
        health: Health::ready(),
        signed_in: Some(auth.1),
        auth: 0,
    };

    let (out, state) = watch::channel(initial_snapshot.clone());

    let thread = std::thread::Builder::new()
        .name("netease-session".into())
        .spawn(move || {
            let prefetch = PrefetchManager::new(Arc::clone(&client));
            #[cfg(target_os = "android")]
            let media = android_media(wake_tx.clone());
            let mut runner = NetEaseRunner {
                queue,
                wake_tx,
                events_tx,
                events_rx,
                out,
                client,
                pool: TaskPool::new(DATA_WORKERS),
                storage_pool: TaskPool::new(1),
                mutation_pool: TaskPool::new(1),
                qr_pool: TaskPool::new(2),
                refresh: BackgroundRefresh::new(),
                search_seq: Arc::new(AtomicU64::new(0)),
                qr_seq: 0,
                prefetch,
                player: None, // initialized in thread
                #[cfg(target_os = "android")]
                media,
                snapshot: initial_snapshot,
                last_auth: auth,
                signing_in: None,
                active_load: None,
                loaded_track_load_id: 0,
                download_done_load_id: 0,
                current_download_ready: false,
                room: None,
            };
            runner.run();
        })
        .expect("the netease session thread starts");

    (Session::from_sender(requests), state, thread)
}

#[cfg(target_os = "android")]
fn android_media(queue: mpsc::Sender<Request>) -> Option<AndroidMedia> {
    AndroidMedia::new(move |event| {
        let (command, position) = match event {
            AndroidMediaEvent::Focus(playing) => {
                let _ = queue.send(Request::PlatformFocus(playing));
                return;
            }
            AndroidMediaEvent::Command(command, position) => (command, position),
        };
        let command = match command {
            MediaCommand::Play => Command::Play,
            MediaCommand::Pause => Command::Pause,
            MediaCommand::Toggle => Command::Toggle,
            MediaCommand::Next => Command::Next,
            MediaCommand::Previous => Command::Previous,
            MediaCommand::Seek => {
                let Some(position) = position else { return };
                Command::Seek(position)
            }
            MediaCommand::Raise => return,
        };
        let _ = queue.send(Request::Command {
            command,
            reply: oneshot::channel().0,
        });
    })
}

struct SigningInState {
    id: u64,
    generation: u64,
    attempt: Arc<QrAttempt>,
    cancelled: Arc<AtomicBool>,
    unikey: Option<String>,
    deadline: Instant,
    next_poll: Instant,
    polling: bool,
}

struct ActiveLoad {
    load_id: u64,
    reply: Option<oneshot::Sender<Answer>>,
    auto_advance: bool,
    attempts: usize,
    context_href: String,
    deadline: Instant,
    preparing_audio: bool,
}

struct RoomPlayback {
    group: Arc<Group>,
    enabled_at: Instant,
    selection: Option<Stamp>,
    applied_seek: Option<Stamp>,
    remote_output: Option<bool>,
    last_audible_volume: f64,
    missing_since: Option<Instant>,
    retry_at: Option<Instant>,
    last_seek_at: Option<Instant>,
    drift: DriftController,
    ended: bool,
    device_paused: bool,
}

impl RoomPlayback {
    fn select(&mut self, id: Stamp) {
        self.selection = Some(id);
        self.applied_seek = None;
        self.remote_output = None;
        self.missing_since = None;
        self.retry_at = None;
        self.last_seek_at = None;
        self.drift = DriftController::default();
        self.group.metrics.send_replace(None);
        self.ended = false;
    }

    fn follows_remote(&self) -> bool {
        self.selection
            .as_ref()
            .is_some_and(|id| id.author != self.group.key)
    }
}

enum RunnerEvent {
    AudioPrepared {
        load_id: u64,
        result: Box<Result<PreparedAudio, EngineError>>,
    },
    RoomTrackMetadata { load_id: u64, track: Track },
    AudioDownloadFinished {
        load_id: u64,
        outcome: DownloadOutcome,
    },
    QrStarted {
        id: u64,
        result: Result<QrLogin, EngineError>,
    },
    QrPolled {
        id: u64,
        result: Result<QrPollResult, EngineError>,
    },
    LikeCompleted {
        generation: u64,
        track_uri: String,
        on: bool,
        reply: oneshot::Sender<Answer>,
        result: Result<(), EngineError>,
    },
    SingleTrackReady {
        load_id: u64,
        context_href: String,
        result: Result<Track, EngineError>,
    },
    ContextTracksReady {
        load_id: u64,
        uri: String,
        track_uri: Option<String>,
        result: Result<Vec<Track>, EngineError>,
    },
    LikedRefreshed,
    AuthCheck,
    AudioCacheEnabled,
}

struct NetEaseRunner {
    queue: mpsc::Receiver<Request>,
    wake_tx: mpsc::Sender<Request>,
    events_tx: mpsc::Sender<RunnerEvent>,
    events_rx: mpsc::Receiver<RunnerEvent>,
    out: watch::Sender<Snapshot>,
    client: Arc<NetEaseClient>,
    pool: TaskPool,
    storage_pool: TaskPool,
    mutation_pool: TaskPool,
    qr_pool: TaskPool,
    refresh: BackgroundRefresh,
    search_seq: Arc<AtomicU64>,
    qr_seq: u64,
    prefetch: PrefetchManager,
    player: Option<PlayerManager>,
    #[cfg(target_os = "android")]
    media: Option<AndroidMedia>,
    snapshot: Snapshot,
    last_auth: (u64, bool),
    signing_in: Option<SigningInState>,
    active_load: Option<ActiveLoad>,
    loaded_track_load_id: u64,
    download_done_load_id: u64,
    current_download_ready: bool,
    room: Option<RoomPlayback>,
}

impl NetEaseRunner {
    fn next_wait_timeout(&self) -> Option<Duration> {
        let mut timeout: Option<Duration> = None;
        let mut clamp = |d: Duration| {
            timeout = Some(match timeout {
                Some(cur) => cur.min(d),
                None => d,
            });
        };

        if self.player.as_ref().is_some_and(PlayerManager::needs_tick) {
            clamp(Duration::from_millis(100));
        }
        if self.room.is_some() {
            clamp(Duration::from_millis(60));
        }
        if let Some(active) = &self.active_load {
            clamp(active.deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(100)));
        }
        if let Some(sign_in) = &self.signing_in {
            let now = Instant::now();
            let target = if sign_in.polling || sign_in.unikey.is_none() {
                sign_in.deadline
            } else {
                sign_in.deadline.min(sign_in.next_poll)
            };
            clamp(target.saturating_duration_since(now));
        }
        timeout
    }

    fn run(&mut self) {
        self.player = Some(PlayerManager::new(self.client.clone()));

        loop {
            self.drain_events();

            // Block indefinitely while idle (paused, no active load or QR flow)
            // so the session thread causes zero background CPU/battery wakeups.
            let next_req = match self.next_wait_timeout() {
                Some(wait) => self.queue.recv_timeout(wait),
                None => self.queue.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            };
            match next_req {
                Ok(Request::Command { command, reply }) => {
                    self.dispatch_command(command, reply);
                }
                Ok(Request::Wake) => {
                    self.drain_events();
                }
                Ok(Request::Room(request)) => self.handle_room_request(request),
                #[cfg(target_os = "android")]
                Ok(Request::PlatformFocus(playing)) => self.platform_focus(playing),
                Ok(Request::SignIn) => {
                    self.start_sign_in();
                    self.publish();
                }
                Ok(Request::CancelSignIn) => {
                    self.cancel_sign_in();
                    self.snapshot.health = Health::ready();
                    self.publish();
                }
                Ok(Request::SignOut) => {
                    self.cancel_sign_in();
                    self.client.clear_session();
                    self.snapshot.health = Health::ready();
                    self.publish();
                }
                Ok(Request::Retry) => {
                    self.snapshot.health = Health::ready();
                    self.publish();
                }
                Ok(Request::Shutdown(ack)) => {
                    if let Some(room) = self.room.take() {
                        room.group.closed.cancel();
                    }
                    self.cancel_sign_in();
                    self.search_seq.fetch_add(1, Ordering::AcqRel);
                    self.prefetch.cancel();
                    self.current_download_ready = false;
                    self.supersede_load();
                    if let Some(ref mut p) = self.player {
                        p.cancel_pending_load();
                        let _ = p.pause();
                    }
                    let _ = ack.send(());
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    // Periodic tick
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break;
                }
            }

            self.drain_events();

            self.tick_room();
            let tick_action = self.player.as_mut().map_or(TickAction::None, PlayerManager::tick);
            if matches!(tick_action, TickAction::ReplayCurrent | TickAction::Ended)
                && let Some(room) = self.room.as_mut().filter(|room| room.follows_remote())
            {
                room.ended = true;
                let _ = self.player.as_mut().unwrap().pause();
                self.publish();
                continue;
            }
            match tick_action {
                TickAction::None => {}
                TickAction::Changed => self.publish(),
                TickAction::StreamFailed(error) => {
                    self.room_load_failed(true);
                    self.current_download_ready = false;
                    self.prefetch.cancel();
                    if self.snapshot.health.status == crate::music::model::HealthStatus::Ready {
                        self.snapshot.health.error = Some(error);
                    }
                    self.publish();
                }
                TickAction::ReplayCurrent => {
                    if let Some(track) = self.player.as_ref().and_then(|p| p.current_track().cloned()) {
                        let href = self
                            .player
                            .as_ref()
                            .map(|p| p.context_href().to_string())
                            .unwrap_or_default();
                        let plan = self
                            .player
                            .as_mut()
                            .unwrap()
                            .begin_track_load(track, href, 0);
                        if self.claim_automatic_room_selection() {
                            self.launch_switch(plan, None, false, None);
                        }
                    }
                }
                TickAction::Ended => {
                    if let Some(ref mut p) = self.player {
                        match p.prepare_next() {
                            Ok(plan @ SwitchPlan::Load { .. }) => {
                                if self.claim_automatic_room_selection() {
                                    self.launch_switch(plan, None, true, None);
                                }
                            }
                            Ok(SwitchPlan::Paused) => {
                                if let Some(room) = &self.room { room.group.control(Some(false), None); }
                                let _ = p.pause();
                                self.publish();
                            }
                            Err(_) => self.publish(),
                        }
                    }
                }
            }

            self.expire_load();
            self.poll_sign_in();
        }
    }

    fn send_event(&self, event: RunnerEvent) {
        let _ = self.events_tx.send(event);
        let _ = self.wake_tx.send(Request::Wake);
    }

    fn supersede_load(&mut self) {
        if let Some(mut prev) = self.active_load.take()
            && let Some(reply) = prev.reply.take()
        {
            let _ = reply.send(Ok(CommandOutput::Unit));
        }
    }

    fn drain_events(&mut self) {
        self.expire_load();
        if self.client.auth_state() != self.last_auth {
            self.publish();
        }
        while let Ok(event) = self.events_rx.try_recv() {
            self.handle_event(event);
        }
    }

    fn handle_event(&mut self, event: RunnerEvent) {
        match event {
            RunnerEvent::QrStarted { id, result } => {
                let Some(state) = self.signing_in.as_mut().filter(|state| state.id == id) else { return };
                match result {
                    Ok(qr) => {
                        state.unikey = Some(qr.unikey);
                        state.next_poll = Instant::now() + QR_POLL_INTERVAL;
                        self.snapshot.health = Health::signing_in_qr(qr.image, qr.text, "请使用网易云音乐手机 App 扫码并在手机上确认登录");
                    }
                    Err(error) => {
                        self.cancel_sign_in();
                        self.snapshot.health = Health::failed(error);
                    }
                }
                self.publish();
            }
            RunnerEvent::QrPolled { id, result } => self.finish_sign_in_poll(id, result),
            RunnerEvent::LikeCompleted { generation, track_uri, on, reply, result } => {
                let result = if self.client.auth_state().0 == generation { result } else { Err(NetEaseClient::session_changed()) };
                if result.is_ok() {
                    if let Some(player) = &mut self.player {
                        player.set_liked_state(&track_uri, on);
                    }
                    let key = (generation, CacheEntryKind::LikedSongs, None, Some(self.client.liked_revision()));
                    self.refresh.enqueue(Arc::clone(&self.client), key, None);
                }
                let _ = reply.send(result.map(|()| CommandOutput::Unit));
                self.publish();
            }
            RunnerEvent::AudioPrepared { load_id, result } => {
                if self.active_load.as_ref().is_none_or(|a| a.load_id != load_id) {
                    if let Ok(prepared) = *result
                        && let Some(cancel) = prepared.cancel
                    {
                        cancel.cancel();
                    }
                    return;
                }
                let mut active = self.active_load.take().unwrap();
                match *result {
                    Ok(prepared) => {
                        let immediate = prepared.download_finished;
                        let local_output = self.room.as_ref().map(|room| room.group.settings());
                        let starting = self.snapshot.player.playing
                            && local_output.is_none_or(|out| {
                                out.enabled
                                    && out.volume > 0.0
                                    && self.room.as_ref().is_none_or(|room| !room.device_paused)
                            });
                        let mut playback = self.request_audio_focus(starting);
                        if playback.is_err()
                            && let Some(room) = &mut self.room
                        {
                            room.device_paused = true;
                            self.player
                                .as_mut()
                                .unwrap()
                                .set_room_output(local_output.map(|mut out| {
                                    out.enabled = false;
                                    out
                                }));
                            playback = Ok(());
                        }
                        if let Some(ref mut p) = self.player {
                            if playback.is_err() {
                                let _ = p.pause();
                            }
                            if let Some(room) = &mut self.room
                                && let Some(desired) = room.group.playback()
                                && room.selection.as_ref() == Some(&desired.id)
                                && desired.id.author == room.group.key
                            {
                                room.applied_seek = Some(desired.seek.stamp.clone());
                                if desired.playing.value && room.group.has_remote_output() {
                                    p.schedule_room_start(PlaybackStart::source(
                                        now_us(),
                                        desired.seek.value,
                                        true,
                                        p.output_delay_us(),
                                        room.group.latency_ms(),
                                    ));
                                } else if desired.seek.value != 0
                                    || desired.seek.stamp != desired.id
                                {
                                    let _ = p.seek(desired.seek.value as f64 / 1_000.0);
                                }
                                if !desired.playing.value {
                                    let _ = p.pause();
                                }
                            }
                            p.finish_track_load(load_id, prepared);
                        }
                        if let Some(reply) = active.reply.take() {
                            let _ = reply.send(playback.map(|()| CommandOutput::Unit));
                        }
                        self.loaded_track_load_id = load_id;
                        if immediate || self.download_done_load_id == load_id {
                            self.current_download_ready = true;
                            self.spawn_prefetch();
                        }
                        self.publish();
                    }
                    Err(err) => {
                        if active.auto_advance && err.code == ErrorCode::NotFound && Instant::now() < active.deadline {
                            if let Some(ref mut p) = self.player {
                                match p.advance_next_after_failure(active.attempts, active.context_href.clone()) {
                                    Ok(plan) => {
                                        self.launch_switch(plan, active.reply.take(), true, Some(active.deadline));
                                        return;
                                    }
                                    Err(_) => {
                                        p.fail_audio_load(load_id);
                                    }
                                }
                            }
                        } else if let Some(ref mut p) = self.player {
                            p.fail_audio_load(load_id);
                        }
                        self.room_load_failed(true);
                        if self.room.is_some() && active.reply.is_some() {
                            self.snapshot.health.error = Some(err.clone());
                        }
                        if let Some(reply) = active.reply.take() {
                            let _ = reply.send(Err(err));
                        } else if self.snapshot.health.status == crate::music::model::HealthStatus::Ready {
                            self.snapshot.health.error = Some(err);
                        }
                        self.publish();
                    }
                }
            }
            RunnerEvent::RoomTrackMetadata { load_id, track } => {
                if let Some(player) = self.player.as_mut().filter(|player| player.load_seq().load(Ordering::Acquire) == load_id) {
                    player.update_track_metadata(track);
                    if let Some(room) = &self.room
                        && let Some(playback) = room.group.playback().filter(|p| p.id.author == room.group.key)
                        && let Some(media) = player.room_media()
                    {
                        room.group.ready(&playback.id, media, player.room_relay());
                    }
                    self.publish();
                }
            }
            RunnerEvent::AudioDownloadFinished { load_id, outcome } => {
                if !self.player.as_ref().is_some_and(|p| p.load_seq().load(Ordering::Acquire) == load_id) {
                    return;
                }
                if matches!(outcome, DownloadOutcome::Complete) {
                    self.download_done_load_id = load_id;
                    if self.loaded_track_load_id == load_id && !self.current_download_ready {
                        self.current_download_ready = true;
                        self.spawn_prefetch();
                    }
                }
            }
            RunnerEvent::SingleTrackReady { load_id, context_href, result } => {
                if self.active_load.as_ref().is_none_or(|a| a.load_id != load_id) {
                    return;
                }
                let mut active = self.active_load.take().unwrap();
                match result {
                    Ok(track) => {
                        if let Some(ref mut p) = self.player {
                            let plan = p.start_single_track(track, context_href);
                            if !self.snapshot.player.playing {
                                let _ = p.pause();
                            }
                            self.launch_switch(plan, active.reply.take(), false, Some(active.deadline));
                        }
                    }
                    Err(err) => {
                        if let Some(ref mut p) = self.player {
                            p.fail_track_load(load_id);
                        }
                        self.room_load_failed(false);
                        if let Some(reply) = active.reply.take() {
                            let _ = reply.send(Err(err));
                        }
                        self.publish();
                    }
                }
            }
            RunnerEvent::ContextTracksReady { load_id, uri, track_uri, result } => {
                if self.active_load.as_ref().is_none_or(|a| a.load_id != load_id) {
                    return;
                }
                let mut active = self.active_load.take().unwrap();
                match result {
                    Ok(tracks) => {
                        if let Some(ref mut p) = self.player {
                            match p.prepare_context(&uri, track_uri.as_deref(), tracks) {
                                Ok(plan) => {
                                    if !self.snapshot.player.playing {
                                        let _ = p.pause();
                                    }
                                    self.launch_switch(plan, active.reply.take(), track_uri.is_none(), Some(active.deadline));
                                }
                                Err(err) => {
                                    p.fail_track_load(load_id);
                                    self.room_load_failed(false);
                                    if let Some(reply) = active.reply.take() {
                                        let _ = reply.send(Err(err));
                                    }
                                    self.publish();
                                }
                            }
                        }
                    }
                    Err(err) => {
                        if let Some(ref mut p) = self.player {
                            p.fail_track_load(load_id);
                        }
                        self.room_load_failed(false);
                        if let Some(reply) = active.reply.take() {
                            let _ = reply.send(Err(err));
                        }
                        self.publish();
                    }
                }
            }
            RunnerEvent::LikedRefreshed => {
                if let Some(ref mut p) = self.player
                    && p.refresh_liked_from_cache()
                {
                    self.publish();
                }
            }
            RunnerEvent::AudioCacheEnabled => {
                if self.current_download_ready {
                    self.spawn_prefetch();
                }
            }
            RunnerEvent::AuthCheck => {
                if self.client.auth_state() != self.last_auth {
                    self.publish();
                }
            }
        }
    }

    fn spawn_prefetch(&mut self) {
        if self.room.as_ref().is_some_and(RoomPlayback::follows_remote) {
            return;
        }
        let Some(ref mut p) = self.player else {
            return;
        };
        if let Some(next_uri) = p.peek_upcoming_track_uri() {
            self.prefetch.start(next_uri, self.client.audio_selection_for_session(self.last_auth.0));
        }
    }

    fn launch_switch(&mut self, plan: SwitchPlan, reply: Option<oneshot::Sender<Answer>>, auto_advance: bool, deadline: Option<Instant>) {
        self.prefetch.cancel();
        let deadline = deadline.unwrap_or_else(|| Instant::now() + PLAY_START_TIMEOUT);
        let generation = self.last_auth.0;
        self.snapshot.health.error = None;
        self.current_download_ready = false;
        match plan {
            SwitchPlan::Paused => {
                self.supersede_load();
                if let Some(r) = reply {
                    let _ = r.send(Ok(CommandOutput::Unit));
                }
                self.publish();
            }
            SwitchPlan::Load {
                load_id,
                track,
                context_href,
                attempts,
                liked_needs_refresh,
            } => {
                self.supersede_load();
                self.active_load = Some(ActiveLoad {
                    load_id,
                    reply,
                    auto_advance,
                    attempts,
                    context_href,
                    deadline,
                    preparing_audio: true,
                });

                if liked_needs_refresh {
                    let events_tx = self.events_tx.clone();
                    let wake_tx = self.wake_tx.clone();
                    self.client.try_start_liked_refresh(move || {
                        let _ = events_tx.send(RunnerEvent::LikedRefreshed);
                        let _ = wake_tx.send(Request::Wake);
                    });
                }

                self.publish();

                let Some(ref mut p) = self.player else {
                    return;
                };
                let need_audio = p.ensure_audio_sink() || self.room.is_some();
                let selection = self.client.audio_selection_for_session(generation);
                let load_seq: Arc<AtomicU64> = p.load_seq();
                let client = Arc::clone(&self.client);
                let events_tx = self.events_tx.clone();
                let wake_tx = self.wake_tx.clone();
                let needs_metadata = self.room.is_some() && track.name.is_empty();
                let track_uri = track.uri;

                let done_tx = self.events_tx.clone();
                let done_wake = self.wake_tx.clone();
                let on_download_done: Arc<dyn Fn(DownloadOutcome) + Send + Sync> = Arc::new(move |outcome| {
                    let _ = done_tx.send(RunnerEvent::AudioDownloadFinished { load_id, outcome });
                    let _ = done_wake.send(Request::Wake);
                });
                if std::thread::Builder::new()
                    .name("netease-track-load".into())
                    .spawn(move || {
                        let generation_counter = Arc::clone(&load_seq);
                        let result = prepare_track_audio(
                            &client,
                            &track_uri,
                            need_audio,
                            selection,
                            Arc::new(move || generation_counter.load(Ordering::Acquire) != load_id),
                            deadline,
                            Some(on_download_done),
                        );
                        let enrich = needs_metadata && result.is_ok();
                        let _ = events_tx.send(RunnerEvent::AudioPrepared {
                            load_id,
                            result: Box::new(result),
                        });
                        let _ = wake_tx.send(Request::Wake);
                        if enrich && load_seq.load(Ordering::Acquire) == load_id
                            && let Some(raw_id) = crate::room::track_id(&track_uri)
                            && let Ok(tracks) = client.song_details(&[raw_id.to_owned()], generation)
                            && let Some(track) = tracks.into_iter().next().filter(|track| !track.name.is_empty())
                        {
                            let _ = events_tx.send(RunnerEvent::RoomTrackMetadata { load_id, track });
                            let _ = wake_tx.send(Request::Wake);
                        }
                    })
                    .is_err()
                {
                    self.send_event(RunnerEvent::AudioPrepared {
                        load_id,
                        result: Box::new(Err(EngineError::new(ErrorCode::Internal, "无法启动音频加载线程"))),
                    });
                }
            }
        }
    }

    fn publish(&mut self) {
        let auth = self.client.auth_state();
        if auth != self.last_auth {
            self.last_auth = auth;
            self.snapshot.auth += 1;
            if self.snapshot.health.status == crate::music::model::HealthStatus::Ready {
                self.snapshot.health.error = None;
            }
            self.search_seq.fetch_add(1, Ordering::AcqRel);
            if self.signing_in.as_ref().is_some_and(|state| state.generation != auth.0) {
                self.cancel_sign_in();
                self.snapshot.health = Health::ready();
            }
            self.prefetch.cancel();
            self.current_download_ready = false;
            // Keep listening to a peer across account changes, but never keep
            // serving this account's track or queue after the session ends.
            if self.room.as_ref().is_some_and(RoomPlayback::follows_remote) {
                if let Some(player) = &mut self.player {
                    player.refresh_liked_from_cache();
                }
            } else {
                if let Some(room) = &mut self.room {
                    room.group.clear_local_playback();
                    room.selection = None;
                }
                self.supersede_load();
                if let Some(ref mut p) = self.player {
                    p.clear_session_state();
                }
            }
        }
        self.snapshot.signed_in = Some(auth.1);
        if let Some(ref mut p) = self.player {
            let state = p.state();
            p.record_published(&state);
            #[cfg(target_os = "android")]
            if let Some(media) = &mut self.media {
                media.publish(&state);
            }
            self.snapshot.player = state;
        }
        let _ = self.out.send(self.snapshot.clone());
    }

    fn request_audio_focus(&self, _starting: bool) -> Result<(), EngineError> {
        #[cfg(target_os = "android")]
        if _starting && self.media.as_ref().is_some_and(|media| !media.request_focus()) {
            return Err(EngineError::new(ErrorCode::Internal, "无法获取 Android 音频焦点"));
        }
        Ok(())
    }

    fn expire_load(&mut self) {
        if self.active_load.as_ref().is_some_and(|active| Instant::now() >= active.deadline) {
            let mut active = self.active_load.take().unwrap();
            if let Some(player) = &mut self.player {
                player.expire_track_load(active.load_id, active.preparing_audio);
            }
            self.room_load_failed(active.preparing_audio);
            if let Some(reply) = active.reply.take() {
                let _ = reply.send(Err(timeout_error()));
            } else if active.preparing_audio && self.snapshot.health.status == crate::music::model::HealthStatus::Ready {
                self.snapshot.health.error = Some(timeout_error());
            }
            self.publish();
        }
    }

    fn cancel_sign_in(&mut self) {
        if let Some(state) = self.signing_in.take() {
            state.cancelled.store(true, Ordering::Release);
        }
    }

    fn start_sign_in(&mut self) {
        self.cancel_sign_in();
        self.qr_seq += 1;
        let now = Instant::now();
        let attempt = Arc::new(QrAttempt::default());
        let cancelled = Arc::new(AtomicBool::new(false));
        let id = self.qr_seq;
        self.signing_in = Some(SigningInState {
            id, generation: self.last_auth.0, attempt: Arc::clone(&attempt), cancelled: Arc::clone(&cancelled),
            unikey: None, deadline: now + QR_TIMEOUT, next_poll: now, polling: false,
        });
        self.snapshot.health = Health::signing_in_qr("", "", "正在获取网易云登录二维码");
        let client = Arc::clone(&self.client);
        let events = self.events_tx.clone();
        let wake = self.wake_tx.clone();
        if !self.qr_pool.execute(move || {
            let is_cancelled = || cancelled.load(Ordering::Acquire);
            let limits = RequestLimits { deadline: Some(now + API_TIMEOUT), cancelled: Some(&is_cancelled) };
            let result = client.start_qr_login(&attempt, limits);
            let _ = events.send(RunnerEvent::QrStarted { id, result });
            let _ = wake.send(Request::Wake);
        }) {
            self.cancel_sign_in();
            self.snapshot.health = Health::failed(EngineError::new(ErrorCode::Internal, "网易云登录请求队列已满"));
        }
    }

    fn poll_sign_in(&mut self) {
        let Some(state) = self.signing_in.as_mut() else { return };
        let now = Instant::now();
        if now >= state.deadline {
            self.cancel_sign_in();
            self.snapshot.health = Health::failed(EngineError::new(ErrorCode::Timeout, "二维码已过期，请重新点击登录"));
            self.publish();
            return;
        }
        if state.polling || now < state.next_poll {
            return;
        }
        let Some(unikey) = state.unikey.clone() else { return };
        let (id, deadline) = (state.id, state.deadline.min(now + API_TIMEOUT));
        let (attempt, cancelled) = (Arc::clone(&state.attempt), Arc::clone(&state.cancelled));
        let client = Arc::clone(&self.client);
        let events = self.events_tx.clone();
        let wake = self.wake_tx.clone();
        state.next_poll = now + QR_POLL_INTERVAL;
        state.polling = self.qr_pool.execute(move || {
            let is_cancelled = || cancelled.load(Ordering::Acquire);
            let limits = RequestLimits { deadline: Some(deadline), cancelled: Some(&is_cancelled) };
            let result = client.poll_qr_login(&unikey, &attempt, limits);
            let _ = events.send(RunnerEvent::QrPolled { id, result });
            let _ = wake.send(Request::Wake);
        });
    }

    fn finish_sign_in_poll(&mut self, id: u64, result: Result<QrPollResult, EngineError>) {
        let Some(state) = self.signing_in.as_mut().filter(|state| state.id == id) else { return };
        if Instant::now() >= state.deadline {
            self.poll_sign_in();
            return;
        }
        state.polling = false;
        state.next_poll = Instant::now() + QR_POLL_INTERVAL;
        match result {
            Ok(QrPollResult::WaitingScan) => {
                self.snapshot.health.prompt = "请使用网易云音乐手机 App 扫码登录".to_string();
            }
            Ok(QrPollResult::ScannedWaitingConfirm) => {
                self.snapshot.health.prompt = "已扫码，请在手机上确认登录".to_string();
            }
            Ok(QrPollResult::Success(credentials)) => {
                let generation = state.generation;
                self.cancel_sign_in();
                self.snapshot.health = match self.client.commit_qr_login(generation, credentials) {
                    Ok(()) => Health::ready(),
                    Err(error) => Health::failed(error),
                };
            }
            Ok(QrPollResult::Expired) => {
                self.cancel_sign_in();
                self.snapshot.health = Health::failed(EngineError::new(ErrorCode::Timeout, "二维码已过期，请重新点击登录"));
            }
            Err(error) if error.code == ErrorCode::SignedOut => {
                self.cancel_sign_in();
                self.snapshot.health = Health::signing_in_qr("", "", error.message);
            }
            Err(error) => {
                warn!("QR poll error: {error}");
                self.snapshot.health.prompt = "网易云暂时无法连接，正在等待重试".to_string();
                state.next_poll = Instant::now() + Duration::from_secs(5);
            }
        }
        self.publish();
    }

    fn handle_room_request(&mut self, request: PlayerRequest) {
        match request {
            PlayerRequest::Enable { group, reply } => {
                if self
                    .room
                    .as_ref()
                    .is_some_and(|room| room.group.closed.is_cancelled())
                {
                    self.stop_room();
                }
                if self.room.is_some() || group.closed.is_cancelled() {
                    let _ = reply.send(Err("ROOM_BUSY: 此播放器已在局域网组网中".into()));
                    return;
                }
                // A room can start before the player publishes its first snapshot.
                // Preserve the actual gain and mute before touching the audio sink.
                let Some(player) = &self.player else {
                    PlayerRequest::Enable { group, reply }.unavailable();
                    return;
                };
                let local = player.state();
                if local.volume != 1.0 {
                    let _ = group.update_device(&group.key.id, DeviceChange::Volume(local.volume));
                }
                if local.muted {
                    let _ = group.update_device(&group.key.id, DeviceChange::Enabled(false));
                }
                self.room = Some(RoomPlayback {
                    group,
                    enabled_at: Instant::now(),
                    selection: None,
                    applied_seek: None,
                    remote_output: None,
                    last_audible_volume: if local.volume > 0.0 { local.volume } else { 1.0 },
                    missing_since: None,
                    retry_at: None,
                    last_seek_at: None,
                    drift: DriftController::default(),
                    ended: false,
                    device_paused: false,
                });
                self.tick_room();
                let _ = reply.send(Ok(()));
            }
            PlayerRequest::Disable { group } => {
                if self
                    .room
                    .as_ref()
                    .is_some_and(|room| Arc::ptr_eq(&room.group, &group))
                {
                    self.stop_room();
                }
            }
        }
    }

    fn stop_room(&mut self) {
        if let Some(room) = self.room.take() {
            #[cfg(target_os = "android")]
            if let Some(media) = &mut self.media {
                media.set_room(false, false);
            }
            room.group.metrics.send_replace(None);
            if room.follows_remote() {
                self.clear_followed_track();
            }
            if let Some(player) = &mut self.player {
                player.set_sync_speed(1.0);
                if room.device_paused {
                    let _ = player.pause();
                }
                player.set_room_output(None);
            }
            self.publish();
        }
    }

    fn claim_room_selection(&mut self, playing: bool, position_us: u64) {
        if let Some(room) = &mut self.room {
            room.select(room.group.select(playing, position_us));
        }
    }

    fn claim_automatic_room_selection(&mut self) -> bool {
        let Some(room) = &mut self.room else {
            return true;
        };
        let Some(id) = room.group.advance(room.selection.as_ref()) else {
            return false;
        };
        room.select(id);
        true
    }

    fn tick_room(&mut self) {
        let Some(room) = &mut self.room else { return };
        if room.group.closed.is_cancelled() {
            self.stop_room();
            return;
        }
        let group = Arc::clone(&room.group);
        #[cfg(target_os = "android")]
        if let Some(media) = &mut self.media {
            media.set_room(true, group.state.borrow().devices.len() > 1);
        }
        let mut output = group.settings();
        output.enabled &= !room.device_paused;
        if output.enabled && output.volume > 0.0 {
            room.last_audible_volume = output.volume;
        }
        let Some(player) = &mut self.player else {
            return;
        };
        player.set_room_output(Some(output));
        let Some(playback) = group.playback() else {
            if room.selection.take().is_some() {
                self.clear_followed_track();
                return;
            }
            if room.enabled_at.elapsed() >= Duration::from_millis(1200)
                && let Some(media) = player.room_media()
                && let Some(id) = group.seed(
                    self.snapshot.player.playing,
                    player.position_us_at(now_us()),
                )
            {
                room.select(id.clone());
                room.applied_seek = Some(id.clone());
                group.ready(&id, media, player.room_relay());
            }
            if self.snapshot.player.muted != (!output.enabled || output.volume == 0.0)
                || self.snapshot.player.volume != output.volume
            {
                self.publish();
            }
            return;
        };

        if room.selection.as_ref() != Some(&playback.id) {
            room.select(playback.id.clone());
            self.prefetch.cancel();
            self.supersede_load();
            self.current_download_ready = false;
            self.snapshot.health.error = None;
            self.player.as_mut().unwrap().wait_for_room_track();
            self.publish();
        }
        if playback.id.author == group.key {
            self.tick_room_source(&group, playback, output.enabled && output.volume > 0.0);
        } else {
            self.tick_room_receiver(&group, playback, output.enabled);
        }
        if self.snapshot.player.muted != (!output.enabled || output.volume == 0.0)
            || self.snapshot.player.volume != output.volume
        {
            self.publish();
        }
    }

    fn tick_room_source(&mut self, group: &Group, mut playback: Playback, output: bool) {
        let room = self.room.as_mut().unwrap();
        let seek_changed = room
            .applied_seek
            .as_ref()
            .is_none_or(|seek| *seek != playback.seek.stamp);
        let playing = playback.playing.value && self.snapshot.health.error.is_none();
        let changed = playing != self.snapshot.player.playing;
        if playing
            && output
            && (changed || self.snapshot.player.muted)
            && self.request_audio_focus(true).is_err()
        {
            self.room.as_mut().unwrap().device_paused = true;
            return;
        }
        self.room.as_mut().unwrap().applied_seek = Some(playback.seek.stamp.clone());
        let player = self.player.as_mut().unwrap();
        if playing
            && (changed || seek_changed)
            && playback.media.is_some()
            && group.has_remote_output()
        {
            let position_us = if seek_changed {
                playback.seek.value
            } else {
                (player.position_ms() * 1_000.0).round() as u64
            };
            player.schedule_room_start(PlaybackStart::source(
                now_us(),
                position_us,
                false,
                player.output_delay_us(),
                group.latency_ms(),
            ));
        } else {
            if seek_changed && (playback.seek.stamp != playback.id || playback.seek.value != 0) {
                let _ = player.seek(playback.seek.value as f64 / 1_000.0);
            }
            if changed {
                let _ = if playing {
                    player.play()
                } else {
                    player.pause()
                };
            }
        }
        if playback.media.is_none()
            && self.active_load.is_none()
            && self.loaded_track_load_id == player.load_seq().load(Ordering::Acquire)
            && self.snapshot.health.error.is_none()
            && let Some(media) = player.room_media()
        {
            group.ready(&playback.id, media, player.room_relay());
            // Send the first timing packet together with the relay announcement.
            if let Some(ready) = group.playback().filter(|ready| ready.id == playback.id) {
                playback.media = ready.media;
            }
        }
        let now = now_us();
        let latency = group.latency_ms();
        let start = player
            .room_start()
            .filter(|start| playing && now < start.at_us.max(start.room_time(latency)));
        if playback.media.is_some() && (start.is_some() || !playing || !player.pending_audio_seek())
        {
            let running = start.is_none()
                && playing
                && !player.is_buffering()
                && player.has_presented_audio(now);
            let position = if let Some(start) = start {
                start.position_us
            } else if player.pending_audio_seek() {
                (player.position_ms() * 1_000.0) as u64
            } else {
                player.position_us_at(now)
            };
            let manual_us = if running {
                (latency * 1_000.0).round() as i64
            } else {
                0
            };
            group.set_anchor(
                &playback,
                Anchor {
                    source_time_us: now,
                    position_us: position.saturating_add_signed(-manual_us),
                    playing: running,
                },
                start.map(|start| start.room_time(latency)),
            );
            group.metrics.send_replace(Some(SyncMetrics {
                is_source: true,
                speed: 1.0,
                output_latency_ms: player.output_delay_us() as f64 / 1_000.0,
                latency_offset_ms: latency,
                ..SyncMetrics::default()
            }));
        }
        if changed || seek_changed {
            self.publish();
        }
    }

    fn tick_room_receiver(&mut self, group: &Group, playback: Playback, output: bool) {
        let room = self.room.as_mut().unwrap();
        let Some((audio, observation)) = group.source(&playback) else {
            self.player.as_mut().unwrap().set_sync_speed(1.0);
            room.drift = DriftController::default();
            group.metrics.send_if_modified(|m| m.take().is_some());
            let missing_since = room.missing_since.get_or_insert_with(Instant::now);
            if missing_since.elapsed() >= Duration::from_millis(1400)
                && let Some(media) = &playback.media
            {
                let player = self.player.as_mut().unwrap();
                let position = if room
                    .applied_seek
                    .as_ref()
                    .is_some_and(|seek| *seek == playback.seek.stamp)
                {
                    player.position_us_at(now_us())
                } else {
                    playback.seek.value
                };
                if let Some(id) = group.recover(&playback, position) {
                    let relay = player
                        .room_relay()
                        .filter(|relay| relay.room_audio_complete());
                    let can_keep_audio = relay.is_some()
                        && self.active_load.is_none()
                        && player
                            .current_track()
                            .is_some_and(|track| track.uri == media.track.uri)
                        && self.snapshot.health.error.is_none();
                    room.select(id.clone());
                    if can_keep_audio {
                        room.applied_seek = Some(id.clone());
                        player.set_sync_speed(1.0);
                        group.ready(&id, (**media).clone(), relay);
                    } else {
                        player.play_room_stream(media);
                        let plan = player.begin_track_load(
                            media.track.clone(),
                            player.context_href().to_owned(),
                            0,
                        );
                        self.launch_switch(plan, None, false, None);
                    }
                }
            }
            return;
        };
        room.missing_since = None;
        let Some(media) = playback.media.as_ref() else {
            return;
        };
        if !media.track.name.is_empty()
            && self
                .player
                .as_ref()
                .and_then(PlayerManager::current_track)
                .is_some_and(|current| current.uri == media.track.uri && current.name.is_empty())
        {
            self.player
                .as_mut()
                .unwrap()
                .update_track_metadata(media.track.clone());
            self.publish();
        }
        let room = self.room.as_mut().unwrap();
        if room.remote_output != Some(output)
            || room.retry_at.is_some_and(|at| at <= Instant::now())
        {
            room.remote_output = Some(output);
            room.retry_at = None;
            room.applied_seek = None;
            room.last_seek_at = None;
            room.drift = DriftController::default();
            room.ended = false;
            self.load_room_audio(group, media, audio.filter(|_| output));
            return;
        }
        if self.active_load.is_some() || self.snapshot.health.error.is_some() {
            return;
        }

        let now = now_us();
        let player = self.player.as_ref().unwrap();
        let duration = player
            .current_track()
            .map_or(0.0, |track| track.duration_ms);
        let seek_changed = room
            .applied_seek
            .as_ref()
            .is_none_or(|seek| *seek != playback.seek.stamp);
        room.applied_seek = Some(playback.seek.stamp.clone());
        let observation =
            observation.filter(|sample| sample.received.elapsed() < Duration::from_secs(1));
        let latency_ms = if output { group.latency_ms() } else { 0.0 };
        let scheduled = observation.and_then(|sample| {
            let start = PlaybackStart::follow(
                now,
                sample.start_at_us?,
                sample.anchor.position_us,
                sample.offset_us?,
                latency_ms,
            );
            (start.at_us <= now + 2_000_000).then_some(start)
        });
        let retime = player
            .room_start()
            .zip(scheduled)
            .is_some_and(|(current, next)| current.can_retime(next, now, player.output_delay_us()));
        let playing = playback.playing.value
            && (scheduled.is_some()
                || observation
                    .is_some_and(|sample| sample.anchor.playing && sample.offset_us.is_some()));
        let actual = if !self.snapshot.player.playing && player.pending_audio_seek() {
            (player.position_ms() * 1_000.0).round() as u64
        } else {
            player.position_us_at(now)
        };
        let target = scheduled
            .map(|start| start.position_us)
            .or_else(|| {
                observation.map(|sample| {
                    target_position_us(
                        sample.anchor,
                        now,
                        sample.offset_us.unwrap_or_default(),
                        latency_ms,
                    )
                })
            })
            .or_else(|| seek_changed.then_some(playback.seek.value));
        let target = target.map(|target| {
            if duration > 0.0 {
                target.min((duration * 1000.0).round() as u64)
            } else {
                target
            }
        });
        let was_playing = self.snapshot.player.playing;
        let measuring = playing
            && was_playing
            && output
            && !seek_changed
            && !retime
            && !player.is_buffering()
            && !player.pending_audio_seek();
        if room.ended && !seek_changed {
            return;
        }
        room.ended = false;
        let cooling_down = room
            .last_seek_at
            .is_some_and(|at| at.elapsed() < Duration::from_millis(350));
        let action = match target {
            Some(target) if playing && (!was_playing || seek_changed || retime) => {
                DriftAction::Seek(target)
            }
            Some(target) if seek_changed && !playback.playing.value => DriftAction::Seek(target),
            Some(target)
                if !playing
                    && !playback.playing.value
                    && actual.abs_diff(target) >= 2_500
                    && !cooling_down =>
            {
                DriftAction::Seek(target)
            }
            Some(target) if playing && !player.pending_audio_seek() && !player.is_buffering() => {
                match room.drift.correct(target, actual) {
                    DriftAction::Seek(_) if cooling_down => DriftAction::Hold,
                    action => action,
                }
            }
            _ => DriftAction::Hold,
        };
        if playing
            && (!was_playing || self.snapshot.player.muted)
            && output
            && group.settings().volume > 0.0
            && self.request_audio_focus(true).is_err()
        {
            self.room.as_mut().unwrap().device_paused = true;
            return;
        }
        let player = self.player.as_mut().unwrap();
        let speed = match action {
            DriftAction::Speed(speed) => speed,
            _ => 1.0,
        };
        player.set_sync_speed(speed);
        if !playing && was_playing {
            let _ = player.pause();
        }
        if !playing || matches!(action, DriftAction::Seek(_)) {
            self.room.as_mut().unwrap().drift = DriftController::default();
        }
        if let DriftAction::Seek(target) = action {
            if playing {
                player.schedule_room_start(PlaybackStart {
                    at_us: scheduled.map_or(now, |start| start.at_us),
                    position_us: target,
                });
            } else {
                let _ = player.seek(target as f64 / 1_000.0);
            }
            self.room.as_mut().unwrap().last_seek_at = Some(Instant::now());
        }
        if let Some(sample) = observation.filter(|_| measuring) {
            group.metrics.send_replace(Some(SyncMetrics {
                is_source: false,
                rtt_ms: sample.rtt_us as f64 / 1_000.0,
                clock_offset_ms: sample.offset_us.unwrap_or_default() / 1_000.0,
                drift_ms: (target.unwrap_or(actual) as i128 - actual as i128) as f64 / 1_000.0,
                speed: f64::from(speed),
                output_latency_ms: player.output_delay_us() as f64 / 1_000.0,
                latency_offset_ms: group.latency_ms(),
                hard_seek: matches!(action, DriftAction::Seek(_)),
            }));
        } else {
            group.metrics.send_if_modified(|m| m.take().is_some());
        }
        if playing != was_playing || matches!(action, DriftAction::Seek(_)) {
            self.publish();
        }
    }

    #[cfg(target_os = "android")]
    fn platform_focus(&mut self, playing: bool) {
        if let Some(room) = &mut self.room {
            room.device_paused = !playing;
            self.tick_room();
        } else {
            let command = if playing {
                Command::Play
            } else {
                Command::Pause
            };
            self.dispatch_command(command, oneshot::channel().0);
        }
    }

    fn clear_followed_track(&mut self) {
        self.prefetch.cancel();
        self.supersede_load();
        self.current_download_ready = false;
        self.snapshot.health.error = None;
        if let Some(player) = &mut self.player {
            player.clear_session_state();
        }
        self.publish();
    }

    fn room_load_failed(&mut self, preparing_audio: bool) {
        let Some(room) = &mut self.room else { return };
        if room.follows_remote() {
            room.retry_at = Some(Instant::now() + Duration::from_millis(900));
            return;
        }
        // A failed source cannot publish an anchor. Let peers leave buffering.
        // Keep a failed audio load locally for retry, but discard stale track
        // details if the new selection never got past metadata resolution.
        room.group.clear_local_playback();
        room.selection = None;
        if !preparing_audio && let Some(player) = &mut self.player {
            player.clear_session_state();
        }
    }

    fn load_room_audio(&mut self, group: &Group, media: &Media, audio: Option<RoomAudioRequest>) {
        self.prefetch.cancel();
        self.supersede_load();
        let player = self.player.as_mut().unwrap();
        let load_id = player.play_room_stream(media);
        let load_seq = player.load_seq();
        self.snapshot.health.error = None;
        self.current_download_ready = false;
        let Some(audio) = audio.filter(|_| player.ensure_audio_sink()) else {
            player.finish_track_load(
                load_id,
                PreparedAudio {
                    source: None,
                    position: None,
                    duration_ms: None,
                    cancel: None,
                    download_finished: true,
                },
            );
            self.publish();
            return;
        };
        let deadline = Instant::now() + PLAY_START_TIMEOUT;
        self.active_load = Some(ActiveLoad {
            load_id,
            reply: None,
            auto_advance: false,
            attempts: 0,
            context_href: String::new(),
            deadline,
            preparing_audio: true,
        });
        self.publish();
        let client = Arc::clone(&self.client);
        let events = self.events_tx.clone();
        let wake = self.wake_tx.clone();
        let closed = group.closed.clone();
        let spawn = std::thread::Builder::new()
            .name("nsh-room-track-load".into())
            .spawn(move || {
                let cancelled = Arc::new(move || {
                    closed.is_cancelled() || load_seq.load(Ordering::Acquire) != load_id
                });
                let result = prepare_room_audio(&client, &audio, cancelled, deadline);
                let _ = events.send(RunnerEvent::AudioPrepared {
                    load_id,
                    result: Box::new(result),
                });
                let _ = wake.send(Request::Wake);
            });
        if spawn.is_err() {
            self.send_event(RunnerEvent::AudioPrepared {
                load_id,
                result: Box::new(Err(EngineError::new(
                    ErrorCode::Internal,
                    "无法启动音乐房音频加载线程",
                ))),
            });
        }
    }

    fn load_single_track(
        &mut self,
        uri: String,
        reply: Option<oneshot::Sender<Answer>>,
    ) {
        let generation = self.last_auth.0;
        let raw_id = uri
            .strip_prefix("netease:track:")
            .unwrap_or(&uri)
            .to_string();
        let cached = self
            .player
            .as_ref()
            .and_then(|p| p.find_queued_track(&uri).filter(|track| !track.name.is_empty()))
            .or_else(|| self.client.cached_track(&uri));
        let Some(player) = &mut self.player else {
            if let Some(reply) = reply {
                let _ = reply.send(Ok(CommandOutput::Unit));
            }
            return;
        };
        let context_href = format!("/track/{raw_id}");
        if let Some(track) = cached {
            let plan = player.start_single_track(track, context_href);
            self.launch_switch(plan, reply, false, None);
            return;
        }

        let load_id = player.begin_pending_metadata(None, context_href.clone());
        let load_seq = player.load_seq();
        self.supersede_load();
        self.active_load = Some(ActiveLoad {
            load_id,
            reply,
            auto_advance: false,
            attempts: 0,
            context_href: context_href.clone(),
            deadline: Instant::now() + PLAY_START_TIMEOUT,
            preparing_audio: false,
        });
        self.publish();

        let client = Arc::clone(&self.client);
        let events = self.events_tx.clone();
        let wake = self.wake_tx.clone();
        let event_href = context_href.clone();
        let spawn = std::thread::Builder::new()
            .name("netease-track-meta".into())
            .spawn(move || {
                if load_seq.load(Ordering::Acquire) != load_id {
                    return;
                }
                let result = client
                    .song_details(&[raw_id], generation)
                    .and_then(|tracks| {
                        tracks
                            .into_iter()
                            .next()
                            .ok_or_else(|| EngineError::new(ErrorCode::NotFound, "未找到歌曲"))
                    });
                let _ = events.send(RunnerEvent::SingleTrackReady {
                    load_id,
                    context_href: event_href,
                    result,
                });
                let _ = wake.send(Request::Wake);
            });
        if spawn.is_err() {
            self.send_event(RunnerEvent::SingleTrackReady {
                load_id,
                context_href,
                result: Err(EngineError::new(
                    ErrorCode::Internal,
                    "无法启动歌曲加载线程",
                )),
            });
        }
    }

    fn dispatch_command(&mut self, cmd: Command, reply: oneshot::Sender<Answer>) {
        self.tick_room();
        if let Some(room) = &self.room {
            let group = Arc::clone(&room.group);
            let playback = group.playback();
            if matches!(cmd, Command::Play | Command::Toggle)
                && !room.follows_remote()
                && let Some(plan) = self
                    .player
                    .as_mut()
                    .and_then(PlayerManager::retry_interrupted_stream)
            {
                self.claim_room_selection(
                    true,
                    (self.snapshot.player.position_ms * 1_000.0) as u64,
                );
                self.launch_switch(plan, Some(reply), false, None);
                return;
            }
            let transport = match &cmd {
                Command::Play => Some((Some(true), None)),
                Command::Pause => Some((Some(false), None)),
                Command::Toggle => Some((
                    Some(!playback.as_ref().is_some_and(|p| p.playing.value)),
                    None,
                )),
                Command::Seek(ms) if ms.is_finite() => {
                    Some((None, Some((ms * 1000.0).round() as u64)))
                }
                Command::Previous
                    if self
                        .player
                        .as_ref()
                        .is_some_and(|player| player.position_ms() > 3_000.0) =>
                {
                    Some((None, Some(0)))
                }
                _ => None,
            };
            if let Some((playing, seek)) = transport
                && group.control(playing, seek)
            {
                if playing == Some(true) {
                    self.room.as_mut().unwrap().device_paused = false;
                }
                self.tick_room();
                let _ = reply.send(Ok(CommandOutput::Unit));
                return;
            }
            match &cmd {
                Command::SetVolume(volume) if volume.is_finite() => {
                    let _ = group.update_device(&group.key.id, DeviceChange::Volume(volume.clamp(0.0, 1.0)));
                    self.tick_room();
                    let _ = reply.send(Ok(CommandOutput::Unit));
                    return;
                }
                Command::SetMuted(muted) => {
                    // The player bar can unmute a device silenced by a room slider.
                    let change = if !muted && group.settings().volume == 0.0 {
                        DeviceChange::Volume(room.last_audible_volume)
                    } else {
                        DeviceChange::Enabled(!muted)
                    };
                    let _ = group.update_device(&group.key.id, change);
                    self.tick_room();
                    let _ = reply.send(Ok(CommandOutput::Unit));
                    return;
                }
                Command::PlayTrack(_) => {
                    self.claim_room_selection(true, 0)
                }
                Command::SetQuality(quality) if room.follows_remote() => {
                    self.client.set_quality(*quality);
                    self.publish();
                    let _ = reply.send(Ok(CommandOutput::Unit));
                    return;
                }
                _ => {}
            }
        }
        match cmd {
            Command::Colors(_) => {
                let _ = reply.send(Ok(CommandOutput::Colors(CoverColor::default())));
            }
            Command::Search(query) => {
                let seq = self.search_seq.fetch_add(1, Ordering::AcqRel) + 1;
                let current = Arc::clone(&self.search_seq);
                let client = Arc::clone(&self.client);
                let generation = self.last_auth.0;
                self.pool.replace_search(move || {
                    let cancelled = || current.load(Ordering::Acquire) != seq;
                    let limits = RequestLimits { deadline: Some(Instant::now() + API_TIMEOUT), cancelled: Some(&cancelled) };
                    let result = client.search(&query, generation, limits).map(CommandOutput::Search);
                    let _ = reply.send(result);
                });
            }
            Command::Home { .. }
            | Command::Playlist { .. }
            | Command::Album { .. }
            | Command::Artist { .. }
            | Command::LikedSongs { .. }
            | Command::Library { .. }
            | Command::Me { .. }
            | Command::Lyrics { .. } => {
                let client = Arc::clone(&self.client);
                let auth = self.last_auth;
                let events_tx = self.events_tx.clone();
                let wake_tx = self.wake_tx.clone();
                let refresh = self.refresh.clone();
                self.pool.execute(move || {
                    let (answer, revalidate) = if client.auth_state() == auth {
                        run_data_command(&client, cmd, auth.0)
                    } else {
                        (Err(NetEaseClient::session_changed()), None)
                    };
                    let same_session = client.auth_state() == auth;
                    let _ = reply.send(if same_session { answer } else { Err(NetEaseClient::session_changed()) });
                    if same_session && let Some(task) = revalidate {
                        refresh.enqueue(Arc::clone(&client), (auth.0, task.kind, task.key, None), None);
                    }
                    if client.auth_state() != auth {
                        let _ = events_tx.send(RunnerEvent::AuthCheck);
                        let _ = wake_tx.send(Request::Wake);
                    }
                });
            }
            Command::Revalidate { kind, key } => {
                self.refresh.enqueue(Arc::clone(&self.client), (self.last_auth.0, kind, key, None), Some(reply));
            }
            Command::ClearAudioCache => {
                self.prefetch.cancel();
                let client = Arc::clone(&self.client);
                self.storage_pool.execute(move || {
                    client.cache().clear_audio();
                    let _ = reply.send(Ok(CommandOutput::Unit));
                });
            }
            Command::ClearMetadataCache => {
                let client = Arc::clone(&self.client);
                self.storage_pool.execute(move || {
                    client.clear_metadata_and_lyrics_cache();
                    let _ = reply.send(Ok(CommandOutput::Unit));
                });
            }
            Command::SetAudioCacheLimit(limit_bytes) => {
                let bytes = if limit_bytes.is_finite() && limit_bytes > 0.0 {
                    limit_bytes.round() as u64
                } else {
                    0
                };
                if bytes == 0 {
                    self.prefetch.cancel();
                }
                let client = Arc::clone(&self.client);
                let events_tx = self.events_tx.clone();
                let wake_tx = self.wake_tx.clone();
                self.storage_pool.execute(move || {
                    let was_disabled = client.cache().audio_limit_bytes() == 0;
                    let result = client.cache().set_audio_limit_bytes(bytes).map(|()| CommandOutput::Unit);
                    let enabled = result.is_ok() && was_disabled && bytes > 0;
                    let _ = reply.send(result);
                    if enabled {
                        let _ = events_tx.send(RunnerEvent::AudioCacheEnabled);
                        let _ = wake_tx.send(Request::Wake);
                    }
                });
            }
            Command::Toggle | Command::Play => {
                if let Some(plan) = self.player.as_mut().and_then(PlayerManager::retry_interrupted_stream) {
                    self.launch_switch(plan, Some(reply), false, None);
                    return;
                }
                let p = &self.snapshot.player;
                if let Err(error) = self.request_audio_focus(!p.playing && !p.buffering && !p.track_uri.is_empty()) {
                    let _ = reply.send(Err(error));
                    return;
                }
                let res = self
                    .player
                    .as_mut()
                    .map_or(Ok(()), |player| match cmd {
                        Command::Toggle => player.toggle(),
                        _ => player.play(),
                    })
                    .map(|()| CommandOutput::Unit);
                let _ = reply.send(res);
                self.publish();
            }
            Command::Pause => {
                let res = self
                    .player
                    .as_mut()
                    .map_or(Ok(()), PlayerManager::pause)
                    .map(|()| CommandOutput::Unit);
                let _ = reply.send(res);
                self.publish();
            }
            Command::Next => {
                let Some(ref mut p) = self.player else {
                    let _ = reply.send(Ok(CommandOutput::Unit));
                    return;
                };
                match p.prepare_next() {
                    Ok(plan) => {
                        if matches!(plan, SwitchPlan::Load { .. }) { self.claim_room_selection(true, 0); }
                        self.launch_switch(plan, Some(reply), true, None);
                    }
                    Err(err) => {
                        let _ = reply.send(Err(err));
                        self.publish();
                    }
                }
            }
            Command::Previous => {
                let Some(ref mut p) = self.player else {
                    let _ = reply.send(Ok(CommandOutput::Unit));
                    return;
                };
                match p.prepare_previous() {
                    Ok(plan) => {
                        if matches!(plan, SwitchPlan::Load { .. }) { self.claim_room_selection(true, 0); }
                        self.launch_switch(plan, Some(reply), false, None);
                    }
                    Err(err) => {
                        let _ = reply.send(Err(err));
                        self.publish();
                    }
                }
            }
            Command::Seek(ms) => {
                let res = self
                    .player
                    .as_mut()
                    .map_or(Ok(()), |p| p.seek(ms))
                    .map(|()| CommandOutput::Unit);
                let _ = reply.send(res);
                self.publish();
            }
            Command::SetVolume(vol) => {
                let res = self
                    .player
                    .as_mut()
                    .map_or(Ok(()), |p| p.set_volume(vol))
                    .map(|()| CommandOutput::Unit);
                let _ = reply.send(res);
                self.publish();
            }
            Command::SetMuted(m) => {
                let res = self
                    .player
                    .as_mut()
                    .map_or(Ok(()), |p| p.set_muted(m))
                    .map(|()| CommandOutput::Unit);
                let _ = reply.send(res);
                self.publish();
            }
            Command::SetPlayMode(mode) => {
                let res = self
                    .player
                    .as_mut()
                    .map_or(Ok(()), |p| p.set_play_mode(mode))
                    .map(|()| CommandOutput::Unit);
                let _ = reply.send(res);
                if mode == PlayMode::RepeatOne {
                    self.prefetch.cancel();
                } else if self.current_download_ready {
                    self.spawn_prefetch();
                }
                self.publish();
            }
            Command::SetQuality(quality) => {
                self.prefetch.cancel();
                let plan = self.player.as_mut().and_then(|p| p.set_quality(quality));
                if let Some(plan) = plan {
                    self.claim_room_selection(self.snapshot.player.playing, (self.snapshot.player.position_ms * 1_000.0) as u64);
                    self.launch_switch(plan, Some(reply), false, None);
                } else {
                    let _ = reply.send(Ok(CommandOutput::Unit));
                    self.publish();
                }
            }
            Command::SetLiked(on) => {
                let Some(track) = self.player.as_ref().and_then(PlayerManager::current_track) else {
                    let _ = reply.send(Ok(CommandOutput::Unit));
                    return;
                };
                let track_uri = track.uri.clone();
                let client = Arc::clone(&self.client);
                let generation = self.last_auth.0;
                let events = self.events_tx.clone();
                let wake = self.wake_tx.clone();
                self.mutation_pool.execute(move || {
                    let result = client.set_liked(&track_uri, on, generation);
                    let _ = events.send(RunnerEvent::LikeCompleted { generation, track_uri, on, reply, result });
                    let _ = wake.send(Request::Wake);
                });
            }
            Command::PlayTrack(uri) => self.load_single_track(uri, Some(reply)),
            Command::PlayContext { uri, track_uri } => {
                let generation = self.last_auth.0;
                let cached_tracks = match self.client.cached_collection_tracks(&uri, generation) {
                    Ok(tracks) => tracks.or_else(|| {
                        self.player.as_ref().and_then(|p| p.reusable_queue(&uri, track_uri.as_deref()))
                    }),
                    Err(err) => {
                        let _ = reply.send(Err(err));
                        self.publish();
                        return;
                    }
                };

                if let Some(tracks) = cached_tracks {
                    if let Some(ref mut p) = self.player {
                        match p.prepare_context(&uri, track_uri.as_deref(), tracks) {
                            Ok(plan) => {
                                self.claim_room_selection(true, 0);
                                self.launch_switch(plan, Some(reply), track_uri.is_none(), None);
                            }
                            Err(err) => {
                                let _ = reply.send(Err(err));
                                self.publish();
                            }
                        }
                    } else {
                        let _ = reply.send(Ok(CommandOutput::Unit));
                    }
                    return;
                }

                self.claim_room_selection(true, 0);
                self.supersede_load();
                let Some(ref mut p) = self.player else {
                    let _ = reply.send(Ok(CommandOutput::Unit));
                    return;
                };
                let context_href = context_href_of(&uri);
                let load_id = p.begin_pending_metadata(Some(&uri), context_href.clone());
                let load_seq = p.load_seq();
                self.active_load = Some(ActiveLoad {
                    load_id,
                    reply: Some(reply),
                    auto_advance: track_uri.is_none(),
                    attempts: 0,
                    context_href,
                    deadline: Instant::now() + PLAY_START_TIMEOUT,
                    preparing_audio: false,
                });
                self.publish();

                let client = Arc::clone(&self.client);
                let events_tx = self.events_tx.clone();
                let wake_tx = self.wake_tx.clone();
                let _ = std::thread::Builder::new()
                    .name("netease-context-meta".into())
                    .spawn(move || {
                        if load_seq.load(Ordering::Acquire) != load_id {
                            return;
                        }
                        let result = client.collection_tracks_for_playback(&uri, generation);
                        let _ = events_tx.send(RunnerEvent::ContextTracksReady {
                            load_id,
                            uri,
                            track_uri,
                            result,
                        });
                        let _ = wake_tx.send(Request::Wake);
                    });
            }
        }
    }
}

struct RevalidateTask {
    kind: CacheEntryKind,
    key: Option<String>,
}

fn run_data_command(client: &NetEaseClient, cmd: Command, generation: u64) -> (Answer, Option<RevalidateTask>) {
    match cmd {
        Command::Home { force } => match client.query_home(force, generation) {
            Ok((home, stale)) => (
                Ok(CommandOutput::Home(home)),
                stale.then_some(RevalidateTask {
                    kind: CacheEntryKind::Home,
                    key: None,
                }),
            ),
            Err(err) => (Err(err), None),
        },
        Command::Playlist { uri, force } => match client.query_collection(MetaKind::Playlist, &uri, force, generation) {
            Ok((col, stale)) => (
                Ok(CommandOutput::Collection(col)),
                stale.then_some(RevalidateTask {
                    kind: CacheEntryKind::Playlist,
                    key: Some(uri),
                }),
            ),
            Err(err) => (Err(err), None),
        },
        Command::Album { uri, force } => match client.query_collection(MetaKind::Album, &uri, force, generation) {
            Ok((col, stale)) => (
                Ok(CommandOutput::Collection(col)),
                stale.then_some(RevalidateTask {
                    kind: CacheEntryKind::Album,
                    key: Some(uri),
                }),
            ),
            Err(err) => (Err(err), None),
        },
        Command::Artist { uri, force } => match client.query_collection(MetaKind::Artist, &uri, force, generation) {
            Ok((col, stale)) => (
                Ok(CommandOutput::Collection(col)),
                stale.then_some(RevalidateTask {
                    kind: CacheEntryKind::Artist,
                    key: Some(uri),
                }),
            ),
            Err(err) => (Err(err), None),
        },
        Command::LikedSongs { force } => {
            match client.query_collection(MetaKind::LikedSongs, "", force, generation) {
                Ok((col, stale)) => (
                    Ok(CommandOutput::Collection(col)),
                    stale.then_some(RevalidateTask {
                        kind: CacheEntryKind::LikedSongs,
                        key: None,
                    }),
                ),
                Err(err) => (Err(err), None),
            }
        }
        Command::Library { force } => match client.query_library(force, generation) {
            Ok((lib, stale)) => (
                Ok(CommandOutput::Library(lib)),
                stale.then_some(RevalidateTask {
                    kind: CacheEntryKind::Library,
                    key: None,
                }),
            ),
            Err(err) => (Err(err), None),
        },
        Command::Me { force } => match client.query_me(force, generation) {
            Ok((me, stale)) => (
                Ok(CommandOutput::Me(me)),
                stale.then_some(RevalidateTask {
                    kind: CacheEntryKind::Me,
                    key: None,
                }),
            ),
            Err(err) => (Err(err), None),
        },
        Command::Lyrics { uri, force } => match client.query_lyrics(&uri, force, generation) {
            Ok((lyrics, stale)) => (
                Ok(CommandOutput::Lyrics(lyrics)),
                stale.then_some(RevalidateTask {
                    kind: CacheEntryKind::Lyrics,
                    key: Some(uri),
                }),
            ),
            Err(err) => (Err(err), None),
        },
        _ => (Ok(CommandOutput::Unit), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_search_is_replaced_and_foreground_commands_keep_priority() {
        let pool = TaskPool::new(1);
        let (release, blocked) = mpsc::channel();
        let (completed, results) = mpsc::channel();
        assert!(pool.execute(move || { let _ = blocked.recv(); }));

        let obsolete = completed.clone();
        pool.replace_search(move || { let _ = obsolete.send("old search"); });
        let newest = completed.clone();
        pool.replace_search(move || { let _ = newest.send("current search"); });
        assert!(pool.execute(move || { let _ = completed.send("page"); }));
        release.send(()).unwrap();
        assert_eq!(results.recv_timeout(Duration::from_secs(1)).unwrap(), "page");
        assert_eq!(results.recv_timeout(Duration::from_secs(1)).unwrap(), "current search");
        assert!(results.recv_timeout(Duration::from_secs(1)).is_err());
    }

    #[test]
    fn publishing_reflects_a_session_cleared_by_the_client() {
        check_session_clear(false);
    }

    #[test]
    fn joining_a_room_does_not_keep_account_tracks_on_sign_out() {
        check_session_clear(true);
    }

    fn check_session_clear(in_room: bool) {
        let data = tempfile::tempdir().unwrap();
        let client = Arc::new(NetEaseClient::new(data.path()));
        client.save_cookie_str("MUSIC_U=fixture");
        let snapshot = Snapshot {
            player: Player::default(),
            health: Health::ready(),
            signed_in: Some(client.is_signed_in()),
            auth: 0,
        };
        let (out, state) = watch::channel(snapshot.clone());
        let (wake_tx, queue) = mpsc::channel();
        let (events_tx, events_rx) = mpsc::channel();
        let mut player = PlayerManager::new(client.clone());
        let track = Track {
            uri: "netease:track:42".into(),
            name: "Private track".into(),
            playable: true,
            ..Track::default()
        };
        player.prepare_context("netease:playlist:21", None, vec![track]).unwrap();
        let mut runner = NetEaseRunner {
            queue,
            wake_tx,
            events_tx,
            events_rx,
            out,
            client: client.clone(),
            pool: TaskPool::new(1),
            storage_pool: TaskPool::new(1),
            mutation_pool: TaskPool::new(1),
            qr_pool: TaskPool::new(2),
            refresh: BackgroundRefresh::new(),
            search_seq: Arc::new(AtomicU64::new(0)),
            qr_seq: 0,
            prefetch: PrefetchManager::new(client.clone()),
            player: Some(player),
            #[cfg(target_os = "android")]
            media: None,
            snapshot,
            last_auth: client.auth_state(),
            signing_in: None,
            active_load: None,
            loaded_track_load_id: 0,
            download_done_load_id: 0,
            current_download_ready: false,
            room: None,
        };
        runner.publish();
        assert_eq!(state.borrow().signed_in, Some(true));
        assert_eq!(state.borrow().player.title, "Private track");

        if in_room {
            let group = Group::new(
                "aaaaaaaaaaaaaaaaaaaaaa".into(),
                "Local".into(),
                Arc::clone(client.cache()),
                Default::default(),
            ).unwrap();
            let (reply, answer) = oneshot::channel();
            runner.handle_room_request(PlayerRequest::Enable { group, reply });
            answer.blocking_recv().unwrap().unwrap();
        }
        client.clear_session();
        runner.publish();

        assert_eq!(state.borrow().signed_in, Some(false));
        assert_eq!(state.borrow().auth, 1);
        assert!(state.borrow().player.track_uri.is_empty());
        assert!(state.borrow().player.context_href.is_empty());
        assert_eq!(runner.player.as_ref().unwrap().queue_len(), 0);
    }
}
