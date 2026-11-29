//! NetEase Cloud Music session runner and command dispatcher.

use std::{
    collections::VecDeque,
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
    client::{NetEaseClient, QrPollResult},
    player::{PlayerManager, PreparedAudio, SwitchPlan, TickAction, context_href_of, prepare_track_audio},
};
use crate::music::{
    cache::{CacheStore, MetaKind},
    command::{Command, CommandOutput},
    model::{CacheEntryKind, CoverColor, EngineError, ErrorCode, Health, PlayMode, Player, Track},
    paths::Paths,
    session::{Answer, Request, Session, Snapshot},
};

const QR_POLL_INTERVAL: Duration = Duration::from_millis(1500);
const QR_TIMEOUT: Duration = Duration::from_secs(180);
const DATA_WORKERS: usize = 4;

type Job = Box<dyn FnOnce() + Send + 'static>;

struct PoolInner {
    queue: Mutex<(VecDeque<Job>, bool)>,
    cvar: Condvar,
}

/// Lightweight fixed-size worker pool for NetEase API data fetches and prefetches,
/// avoiding per-request OS thread creation and bounding concurrent requests.
struct TaskPool {
    inner: Arc<PoolInner>,
}

impl TaskPool {
    fn new(workers: usize) -> Self {
        let inner = Arc::new(PoolInner {
            queue: Mutex::new((VecDeque::new(), false)),
            cvar: Condvar::new(),
        });
        for i in 0..workers {
            let worker = Arc::clone(&inner);
            let _ = std::thread::Builder::new()
                .name(format!("netease-worker-{i}"))
                .spawn(move || loop {
                    let job = {
                        let mut guard = worker.queue.lock().unwrap();
                        while guard.0.is_empty() && !guard.1 {
                            guard = worker.cvar.wait(guard).unwrap();
                        }
                        if guard.1 && guard.0.is_empty() {
                            return;
                        }
                        guard.0.pop_front()
                    };
                    if let Some(job) = job {
                        job();
                    }
                });
        }
        TaskPool { inner }
    }

    fn execute(&self, job: impl FnOnce() + Send + 'static) {
        let mut guard = self.inner.queue.lock().unwrap();
        if guard.1 {
            return;
        }
        guard.0.push_back(Box::new(job));
        self.inner.cvar.notify_one();
    }
}

impl Drop for TaskPool {
    fn drop(&mut self) {
        let mut guard = self.inner.queue.lock().unwrap();
        guard.1 = true;
        self.inner.cvar.notify_all();
    }
}

struct PrefetchInner {
    pending: Option<(String, Arc<AtomicBool>)>,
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
                    let (uri, cancel) = {
                        let mut guard = lock.lock().unwrap();
                        while guard.pending.is_none() && !guard.shutdown {
                            guard = cvar.wait(guard).unwrap();
                        }
                        if guard.shutdown {
                            return;
                        }
                        let (uri, cancel) = guard.pending.take().unwrap();
                        guard.current_cancel = Some(Arc::clone(&cancel));
                        (uri, cancel)
                    };
                    client.prefetch_track_audio(&uri, &cancel);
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

    fn start(&self, uri: String) {
        let (lock, cvar) = &*self.inner;
        let mut guard = lock.lock().unwrap();
        if guard.shutdown {
            return;
        }
        if let Some(ref active) = guard.current_cancel {
            active.store(true, Ordering::Release);
        }
        if let Some((_, prev)) = guard.pending.take() {
            prev.store(true, Ordering::Release);
        }
        guard.pending = Some((uri, Arc::new(AtomicBool::new(false))));
        cvar.notify_one();
    }

    fn cancel(&self) {
        let (lock, _) = &*self.inner;
        let mut guard = lock.lock().unwrap();
        if let Some(ref active) = guard.current_cancel {
            active.store(true, Ordering::Release);
        }
        if let Some((_, prev)) = guard.pending.take() {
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
    let (requests, queue) = mpsc::channel();
    let wake_tx = requests.clone();
    let (events_tx, events_rx) = mpsc::channel();
    let client = Arc::new(NetEaseClient::new_with_cache(&paths.data, cache));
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
            let mut runner = NetEaseRunner {
                queue,
                wake_tx,
                events_tx,
                events_rx,
                out,
                client,
                pool: TaskPool::new(DATA_WORKERS),
                storage_pool: TaskPool::new(1),
                prefetch,
                player: None, // initialized in thread
                snapshot: initial_snapshot,
                last_auth: auth,
                signing_in: None,
                active_load: None,
                loaded_track_load_id: 0,
                download_done_load_id: 0,
                current_download_ready: false,
            };
            runner.run();
        })
        .expect("the netease session thread starts");

    (Session::from_sender(requests), state, thread)
}

struct SigningInState {
    unikey: String,
    started_at: Instant,
    last_poll: Instant,
}

struct ActiveLoad {
    load_id: u64,
    reply: Option<oneshot::Sender<Answer>>,
    auto_advance: bool,
    attempts: usize,
    context_href: String,
}

enum RunnerEvent {
    AudioPrepared {
        load_id: u64,
        result: Box<Result<PreparedAudio, EngineError>>,
    },
    AudioDownloadFinished {
        load_id: u64,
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
    prefetch: PrefetchManager,
    player: Option<PlayerManager>,
    snapshot: Snapshot,
    last_auth: (u64, bool),
    signing_in: Option<SigningInState>,
    active_load: Option<ActiveLoad>,
    loaded_track_load_id: u64,
    download_done_load_id: u64,
    current_download_ready: bool,
}

impl NetEaseRunner {
    fn run(&mut self) {
        self.player = Some(PlayerManager::new(self.client.clone()));

        loop {
            self.drain_events();

            // Check for incoming requests with a 100ms timeout
            match self.queue.recv_timeout(Duration::from_millis(100)) {
                Ok(Request::Command { command, reply }) => {
                    self.dispatch_command(command, reply);
                }
                Ok(Request::Wake) => {
                    self.drain_events();
                }
                Ok(Request::SignIn) => {
                    self.start_sign_in();
                    self.publish();
                }
                Ok(Request::CancelSignIn) => {
                    self.signing_in = None;
                    self.snapshot.health = Health::ready();
                    self.publish();
                }
                Ok(Request::SignOut) => {
                    self.signing_in = None;
                    self.client.clear_session();
                    self.snapshot.health = Health::ready();
                    self.publish();
                }
                Ok(Request::Retry) => {
                    self.snapshot.health = Health::ready();
                    self.publish();
                }
                Ok(Request::Shutdown(ack)) => {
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

            // 1. Tick player
            let tick_action = self
                .player
                .as_mut()
                .map_or(TickAction::None, PlayerManager::tick);
            match tick_action {
                TickAction::None => {}
                TickAction::Changed => self.publish(),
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
                        self.launch_switch(plan, None, false);
                    }
                }
                TickAction::Ended => {
                    if let Some(ref mut p) = self.player {
                        match p.prepare_next() {
                            Ok(plan) => self.launch_switch(plan, None, true),
                            Err(_) => self.publish(),
                        }
                    }
                }
            }

            // 2. Poll QR login if active
            if let Some(ref state) = self.signing_in {
                if state.started_at.elapsed() >= QR_TIMEOUT {
                    self.signing_in = None;
                    self.snapshot.health = Health::failed(EngineError::new(
                        ErrorCode::Timeout,
                        "二维码已过期，请重新点击登录",
                    ));
                    self.publish();
                } else if state.last_poll.elapsed() >= QR_POLL_INTERVAL {
                    let unikey = state.unikey.clone();
                    self.signing_in.as_mut().unwrap().last_poll = Instant::now();

                    match self.client.poll_qr_login(&unikey) {
                        Ok(QrPollResult::WaitingScan) => {
                            self.snapshot.health.prompt = "请使用网易云音乐手机 App 扫码登录".to_string();
                            self.publish();
                        }
                        Ok(QrPollResult::ScannedWaitingConfirm) => {
                            self.snapshot.health.prompt = "已扫码，请在手机上确认登录".to_string();
                            self.publish();
                        }
                        Ok(QrPollResult::Success) => {
                            self.signing_in = None;
                            self.snapshot.health = Health::ready();
                            self.publish();
                        }
                        Ok(QrPollResult::Expired) => {
                            self.signing_in = None;
                            self.snapshot.health = Health::failed(EngineError::new(
                                ErrorCode::Timeout,
                                "二维码已过期，请重新点击登录",
                            ));
                            self.publish();
                        }
                        Err(e) if e.code == ErrorCode::SignedOut => {
                            self.signing_in = None;
                            self.snapshot.health = Health::signing_in_qr("", e.message);
                            self.publish();
                        }
                        Err(e) => {
                            warn!("QR poll error: {e}");
                        }
                    }
                }
            }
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
        if self.client.auth_state() != self.last_auth {
            self.publish();
        }
        while let Ok(event) = self.events_rx.try_recv() {
            self.handle_event(event);
        }
    }

    fn handle_event(&mut self, event: RunnerEvent) {
        match event {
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
                        if let Some(ref mut p) = self.player {
                            p.finish_track_load(load_id, prepared);
                        }
                        if let Some(reply) = active.reply.take() {
                            let _ = reply.send(Ok(CommandOutput::Unit));
                        }
                        self.loaded_track_load_id = load_id;
                        if immediate || self.download_done_load_id == load_id {
                            self.current_download_ready = true;
                            self.spawn_prefetch();
                        }
                        self.publish();
                    }
                    Err(err) => {
                        let stop_retry = err.code == ErrorCode::Internal || err.code == ErrorCode::SignedOut;
                        if active.auto_advance && !stop_retry {
                            if let Some(ref mut p) = self.player {
                                match p.advance_next_after_failure(active.attempts, active.context_href.clone()) {
                                    Ok(plan) => {
                                        self.launch_switch(plan, active.reply.take(), true);
                                        return;
                                    }
                                    Err(_) => {
                                        p.fail_track_load(load_id);
                                    }
                                }
                            }
                        } else if let Some(ref mut p) = self.player {
                            p.fail_track_load(load_id);
                        }
                        if let Some(reply) = active.reply.take() {
                            let _ = reply.send(Err(err));
                        }
                        self.publish();
                    }
                }
            }
            RunnerEvent::AudioDownloadFinished { load_id } => {
                self.download_done_load_id = load_id;
                let still_current = self.loaded_track_load_id == load_id
                    && self
                        .player
                        .as_ref()
                        .is_some_and(|p| p.load_seq().load(Ordering::Acquire) == load_id);
                if still_current {
                    self.current_download_ready = true;
                    self.spawn_prefetch();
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
                            self.launch_switch(plan, active.reply.take(), false);
                        }
                    }
                    Err(err) => {
                        if let Some(ref mut p) = self.player {
                            p.fail_track_load(load_id);
                        }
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
                                    self.launch_switch(plan, active.reply.take(), track_uri.is_none());
                                }
                                Err(err) => {
                                    p.fail_track_load(load_id);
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
        let Some(ref mut p) = self.player else {
            return;
        };
        if let Some(next_uri) = p.peek_upcoming_track_uri() {
            self.prefetch.start(next_uri);
        }
    }

    fn launch_switch(&mut self, plan: SwitchPlan, reply: Option<oneshot::Sender<Answer>>, auto_advance: bool) {
        self.prefetch.cancel();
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

                let Some(ref p) = self.player else {
                    return;
                };
                let need_audio = p.has_audio_sink();
                let load_seq: Arc<AtomicU64> = p.load_seq();
                let client = Arc::clone(&self.client);
                let events_tx = self.events_tx.clone();
                let wake_tx = self.wake_tx.clone();
                let track_uri = track.uri;

                let done_tx = self.events_tx.clone();
                let done_wake = self.wake_tx.clone();
                let on_download_done: Arc<dyn Fn(bool) + Send + Sync> = Arc::new(move |clean| {
                    if clean {
                        let _ = done_tx.send(RunnerEvent::AudioDownloadFinished { load_id });
                        let _ = done_wake.send(Request::Wake);
                    }
                });

                if std::thread::Builder::new()
                    .name("netease-track-load".into())
                    .spawn(move || {
                        let result = prepare_track_audio(
                            &client,
                            &track_uri,
                            need_audio,
                            Arc::new(move || load_seq.load(Ordering::Acquire) != load_id),
                            Some(on_download_done),
                        );
                        let _ = events_tx.send(RunnerEvent::AudioPrepared {
                            load_id,
                            result: Box::new(result),
                        });
                        let _ = wake_tx.send(Request::Wake);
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
            self.prefetch.cancel();
            self.current_download_ready = false;
            self.supersede_load();
            if let Some(ref mut p) = self.player {
                p.clear_session_state();
            }
        }
        self.snapshot.signed_in = Some(auth.1);
        if let Some(ref mut p) = self.player {
            let state = p.state();
            p.record_published(&state);
            self.snapshot.player = state;
        }
        let _ = self.out.send(self.snapshot.clone());
    }

    fn start_sign_in(&mut self) {
        match self.client.start_qr_login() {
            Ok((unikey, qr_image)) => {
                self.snapshot.health = Health::signing_in_qr(
                    qr_image,
                    "请使用网易云音乐手机 App 扫码并在手机上确认登录",
                );
                let now = Instant::now();
                self.signing_in = Some(SigningInState {
                    unikey,
                    started_at: now,
                    last_poll: now,
                });
            }
            Err(e) => {
                self.snapshot.health = Health::failed(e);
            }
        }
    }

    fn dispatch_command(&mut self, cmd: Command, reply: oneshot::Sender<Answer>) {
        match cmd {
            Command::Colors(_) => {
                let _ = reply.send(Ok(CommandOutput::Colors(CoverColor::default())));
            }
            Command::Home { .. }
            | Command::Search(_)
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
                self.pool.execute(move || {
                    let (answer, revalidate) = if client.auth_state() == auth {
                        run_data_command(&client, cmd, auth.0)
                    } else {
                        (Err(NetEaseClient::session_changed()), None)
                    };
                    let same_session = client.auth_state() == auth;
                    let _ = reply.send(if same_session { answer } else { Err(NetEaseClient::session_changed()) });
                    if same_session && let Some(task) = revalidate {
                        let _ = client.revalidate_entry(task.kind, task.key.as_deref(), auth.0);
                    }
                    if client.auth_state() != auth {
                        let _ = events_tx.send(RunnerEvent::AuthCheck);
                        let _ = wake_tx.send(Request::Wake);
                    }
                });
            }
            Command::Revalidate { kind, key } => {
                let client = Arc::clone(&self.client);
                let auth = self.last_auth;
                let events_tx = self.events_tx.clone();
                let wake_tx = self.wake_tx.clone();
                self.pool.execute(move || {
                    let res = if client.auth_state() == auth {
                        client.revalidate_entry(kind, key.as_deref(), auth.0).map(|()| CommandOutput::Unit)
                    } else {
                        Err(NetEaseClient::session_changed())
                    };
                    let _ = reply.send(res);
                    if client.auth_state() != auth {
                        let _ = events_tx.send(RunnerEvent::AuthCheck);
                        let _ = wake_tx.send(Request::Wake);
                    }
                });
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
            Command::Toggle => {
                let res = self
                    .player
                    .as_mut()
                    .map_or(Ok(()), PlayerManager::toggle)
                    .map(|()| CommandOutput::Unit);
                let _ = reply.send(res);
                self.publish();
            }
            Command::Play => {
                let res = self
                    .player
                    .as_mut()
                    .map_or(Ok(()), PlayerManager::play)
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
                    Ok(plan) => self.launch_switch(plan, Some(reply), true),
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
                    Ok(plan) => self.launch_switch(plan, Some(reply), false),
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
                    self.launch_switch(plan, Some(reply), false);
                } else {
                    let _ = reply.send(Ok(CommandOutput::Unit));
                    self.publish();
                }
            }
            Command::SetLiked(on) => {
                let generation = self.last_auth.0;
                let res = self
                    .player
                    .as_mut()
                    .map_or(Ok(()), |p| p.set_liked(on, generation))
                    .map(|()| CommandOutput::Unit);
                let ok = res.is_ok();
                let _ = reply.send(res);
                if ok {
                    let client = Arc::clone(&self.client);
                    self.pool.execute(move || {
                        client.refresh_liked_songs_if_changed(generation);
                    });
                }
                self.publish();
            }
            Command::PlayTrack(uri) => {
                let generation = self.last_auth.0;
                let raw_id = uri.strip_prefix("netease:track:").unwrap_or(&uri).to_string();
                let context_href = format!("/track/{raw_id}");
                let cached = self
                    .player
                    .as_ref()
                    .and_then(|p| p.find_queued_track(&uri))
                    .or_else(|| self.client.cached_track(&uri));

                if let Some(track) = cached {
                    if let Some(ref mut p) = self.player {
                        let plan = p.start_single_track(track, context_href);
                        self.launch_switch(plan, Some(reply), false);
                    } else {
                        let _ = reply.send(Ok(CommandOutput::Unit));
                    }
                    return;
                }

                self.supersede_load();
                let Some(ref mut p) = self.player else {
                    let _ = reply.send(Ok(CommandOutput::Unit));
                    return;
                };
                let load_id = p.begin_pending_metadata(None, context_href.clone());
                let load_seq = p.load_seq();
                self.active_load = Some(ActiveLoad {
                    load_id,
                    reply: Some(reply),
                    auto_advance: false,
                    attempts: 0,
                    context_href: context_href.clone(),
                });
                self.publish();

                let client = Arc::clone(&self.client);
                let events_tx = self.events_tx.clone();
                let wake_tx = self.wake_tx.clone();
                let _ = std::thread::Builder::new()
                    .name("netease-track-meta".into())
                    .spawn(move || {
                        if load_seq.load(Ordering::Acquire) != load_id {
                            return;
                        }
                        let result = client.song_details(&[raw_id], generation).and_then(|tracks| {
                            tracks
                                .into_iter()
                                .next()
                                .ok_or_else(|| EngineError::new(ErrorCode::NotFound, "未找到歌曲"))
                        });
                        let _ = events_tx.send(RunnerEvent::SingleTrackReady {
                            load_id,
                            context_href,
                            result,
                        });
                        let _ = wake_tx.send(Request::Wake);
                    });
            }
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
                            Ok(plan) => self.launch_switch(plan, Some(reply), track_uri.is_none()),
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
        Command::Search(q) => (client.search(&q, generation).map(CommandOutput::Search), None),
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
    fn publishing_reflects_a_session_cleared_by_the_client() {
        let data = std::env::temp_dir().join(format!("nsh-music-netease-session-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&data).unwrap();
        let client = Arc::new(NetEaseClient::new(&data));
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
            prefetch: PrefetchManager::new(client.clone()),
            player: Some(player),
            snapshot,
            last_auth: client.auth_state(),
            signing_in: None,
            active_load: None,
            loaded_track_load_id: 0,
            download_done_load_id: 0,
            current_download_ready: false,
        };
        runner.publish();
        assert_eq!(state.borrow().signed_in, Some(true));
        assert_eq!(state.borrow().player.title, "Private track");

        client.clear_session();
        runner.publish();
        let _ = std::fs::remove_dir_all(data);

        assert_eq!(state.borrow().signed_in, Some(false));
        assert_eq!(state.borrow().auth, 1);
        assert!(state.borrow().player.track_uri.is_empty());
        assert!(state.borrow().player.context_href.is_empty());
        assert_eq!(runner.player.as_ref().unwrap().queue_len(), 0);
    }
}
