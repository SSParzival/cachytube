//! Player controller: owns the mpv instance, stream selection, SponsorBlock, queue and progress.
use super::mpv::{Mpv, MpvEvent, PropValue};
use crate::api::services::{self, Segment};
use crate::api::streams;
use crate::api::types::*;
use crate::store;
use crate::ui::{blocking, toast};
use gpui_kit::*;
use std::collections::HashSet;
use std::sync::Arc;

pub enum PlayerEvent {
    Ended,
    Loaded,
    /// average colour of the picture changed (ambient mode)
    Ambient,
    /// a new video frame: only the player views redraw. A plain notify would also
    /// re-render every view that reads the player while rendering (pages, tabs).
    Frame,
}

pub struct Player {
    /// speed to go back to while a press-and-hold plays at 2x
    pub boost: Option<f64>,
    mpv: Option<Arc<Mpv>>,
    pub init_error: Option<String>,
    pub video: Option<VideoItem>,
    pub streams: Option<Arc<StreamInfo>>,
    pub loading: bool,
    pub error: Option<String>,
    pub quality: u32,
    pub audio_only: bool,
    pub time: f64,
    pub duration: f64,
    pub paused: bool,
    pub buffering: bool,
    pub seeking: bool,
    pub cache_time: f64,
    pub volume: f64,
    pub muted: bool,
    pub rotation: u16,
    pub speed: f64,
    /// Frame rate of the file mpv plays, kept from `container-fps` so the quality
    /// readout never queries mpv on every render.
    pub fps: f64,
    pub eof: bool,
    /// a seek mpv hasn't finished: (target, when it was asked for)
    seek_target: Option<(f64, std::time::Instant)>,
    pub frame: Option<Arc<RenderImage>>,
    old_frames: Vec<Arc<RenderImage>>,
    pub video_size: (f64, f64),
    pub segments: Vec<Segment>,
    skipped: HashSet<String>,
    pub sb_prompt: Option<Segment>,
    muted_by_sb: bool,
    pub caption: Option<usize>,
    /// True once `sub-add` added an external track to the current file (avoids spurious `sub-remove` errors)
    sub_loaded: bool,
    pub queue: Vec<VideoItem>,
    pub queue_pos: Option<usize>,
    pub chapters: Vec<Chapter>,
    pub heatmap: Vec<(f64, f64, f32)>,
    /// archived annotations of the current video
    pub annotations: Arc<Vec<crate::api::annotations::Annotation>>,
    /// average colour of recent frames, for the ambient glow
    pub ambient: Option<Rgba>,
    ambient_tick: u32,
    ambient_at: std::time::Instant,
    /// Ignore stale frames up to this serial while switching/loading a new video.
    hold_picture: Option<u64>,
    pub loop_video: bool,
    load_serial: u64,
    speed_touched: bool,
    /// the source last handed to `loadfile`: a refusal for an older one is stale
    loaded_src: String,
    last_progress_save: f64,
    pub storyboard: Option<Storyboard>,
    last_prop_notify: std::time::Instant,
    fallback_tried: bool,
    pub channel_id: Option<String>,
    pub last_activity: std::time::Instant,
    pub audio_track: Option<String>,
    /// "Stats for nerds" overlay
    pub show_stats: bool,
    /// True once this video has actually been played/activated (prevents preloaded background tabs from polluting watch history)
    history_recorded: bool,
    /// True while parked in an inactive tab (uses compact demuxer buffer limits)
    background_mode: bool,
    /// Parked while playing (or preloaded in a background tab): resume once shown again
    resume_on_activate: bool,
    /// Set by `shutdown` so late background `Mpv::new` prewarms never attach a zombie engine.
    shut_down: bool,
    /// Yields background subscription preloading while this foreground player is loading/buffering.
    active_load: Option<streams::ActiveLoadGuard>,
    /// The `WatchPage` that currently owns this player (prevents `#mini-close` from letting
    /// another tab steal a parked Watch tab's player entity).
    owner: Option<WeakEntity<crate::ui::pages::watch::WatchPage>>,
}

impl Drop for Player {
    fn drop(&mut self) {
        // Never run Mpv::drop (thread joins + mpv_terminate_destroy) on the UI thread.
        if let Some(m) = self.mpv.take() {
            crate::mem::drop_off_thread(m);
        }
    }
}

impl EventEmitter<PlayerEvent> for Player {}

pub struct PlayerHandle(pub Entity<Player>);
impl Global for PlayerHandle {}

#[derive(Default)]
struct PlayerPool(Vec<WeakEntity<Player>>);
impl Global for PlayerPool {}

/// One idle pre-warmed `Player` (with `libmpv` initialized off-thread) so opening
/// a second or subsequent video never stalls waiting for `Mpv::new`.
#[derive(Default)]
struct StandbyPlayer(Option<Entity<Player>>);
impl Global for StandbyPlayer {}

/// Prevents deferred prewarms from spawning new libmpv engines after shutdown starts.
static SHUTTING_DOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
pub(crate) fn gpui_test_lock() -> parking_lot::MutexGuard<'static, ()> {
    static L: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    L.lock()
}

#[derive(Default)]
struct PendingQueue(Option<(Vec<VideoItem>, usize)>);
impl Global for PendingQueue {}

pub fn set_pending_queue(queue: Vec<VideoItem>, pos: usize, cx: &mut App) {
    cx.set_global(PendingQueue(Some((queue, pos))));
}

pub fn take_pending_queue(video_id: &str, cx: &mut App) -> Option<(Vec<VideoItem>, usize)> {
    let g = cx.try_global::<PendingQueue>()?;
    let matches = g.0.as_ref().is_some_and(|(q, _)| q.iter().any(|v| v.id == video_id));
    if !matches {
        return None;
    }
    cx.global_mut::<PendingQueue>().0.take()
}

pub fn player(cx: &App) -> Entity<Player> {
    cx.global::<PlayerHandle>().0.clone()
}

pub fn init(cx: &mut App) {
    SHUTTING_DOWN.store(false, std::sync::atomic::Ordering::SeqCst);
    let p = cx.new(Player::new);
    cx.set_global(PlayerHandle(p.clone()));
    cx.set_global(PlayerPool(vec![p.downgrade()]));
    cx.set_global(StandbyPlayer::default());
    cx.set_global(PendingQueue::default());
}

/// At most this many players keep a libmpv engine (the one playing and four parked
/// tabs; a parked one holds ~35-100 MB); the longest-parked ones beyond it are
/// released and reload when shown again.
const MAX_LIVE_ENGINES: usize = 5;

/// Allocates a dedicated `Player` entity for a Watch page and registers it in the pool.
/// Reuses the pre-warmed standby player when available so `libmpv` is already hot.
pub fn new_player(cx: &mut App) -> Entity<Player> {
    let p = cx
        .try_global::<StandbyPlayer>()
        .and_then(|s| s.0.as_ref().map(|_| ()))
        .and_then(|_| cx.global_mut::<StandbyPlayer>().0.take())
        .map(|sp| {
            let s = store::settings_snapshot();
            sp.update(cx, |p, _| {
                p.quality = s.default_quality;
                p.audio_only = s.audio_only;
                p.speed = s.default_speed;
                p.loop_video = s.loop_video;
                p.volume = s.volume;
            });
            sp
        })
        .unwrap_or_else(|| cx.new(Player::new));
    let pool = cx.default_global::<PlayerPool>();
    pool.0.retain(|w| w.upgrade().is_some());
    pool.0.push(p.downgrade());
    cx.defer(prewarm_standby);
    p
}

/// Makes `p` the player that shortcuts, the mini player and PiP drive. The previous one is
/// paused and parked with its engine, buffer and last frame intact, so showing it again is instant.
pub fn set_active_player(p: Entity<Player>, cx: &mut App) {
    let id = p.entity_id();
    let pool = cx.default_global::<PlayerPool>();
    pool.0.retain(|w| w.upgrade().is_some_and(|e| e.entity_id() != id));
    pool.0.push(p.downgrade());
    let old = player(cx);
    if old.entity_id() == id {
        return;
    }
    let (volume, muted) = {
        let o = old.read(cx);
        (o.volume, o.muted)
    };
    old.update(cx, |o, cx| o.park(cx));
    p.update(cx, |n, _| n.sync_volume_mute(volume, muted));
    cx.set_global(PlayerHandle(p));
    release_idle_engines(cx);
    // deferred: this usually runs while the app view itself is being updated
    cx.defer(crate::ui::app::rebind_player);
}

/// Releases the engines of the longest-parked players beyond [`MAX_LIVE_ENGINES`].
pub fn release_idle_engines(cx: &mut App) {
    let players: Vec<Entity<Player>> = cx.default_global::<PlayerPool>().0.iter().filter_map(|w| w.upgrade()).collect();
    let active = player(cx).entity_id();
    let live: Vec<bool> = players.iter().map(|p| p.read(cx).is_live_or_loading()).collect();
    let active_idx = players.iter().position(|p| p.entity_id() == active);
    for i in engines_to_release(&live, active_idx, MAX_LIVE_ENGINES) {
        players[i].update(cx, |p, cx| p.shutdown(cx));
    }
}

/// Indices (oldest first) of live engines to release so at most `max` stay live; never `active`.
fn engines_to_release(live: &[bool], active: Option<usize>, max: usize) -> Vec<usize> {
    let excess = live.iter().filter(|l| **l).count().saturating_sub(max);
    live.iter()
        .enumerate()
        .filter(|&(i, l)| *l && Some(i) != active)
        .map(|(i, _)| i)
        .take(excess)
        .collect()
}

/// Saves progress for every live video tab and tears down all libmpv engines off the UI thread.
pub fn save_and_shutdown_all(cx: &mut App) {
    SHUTTING_DOWN.store(true, std::sync::atomic::Ordering::SeqCst);
    let mut players: Vec<Entity<Player>> = cx
        .try_global::<PlayerPool>()
        .map(|pool| pool.0.iter().filter_map(|w| w.upgrade()).collect())
        .unwrap_or_default();
    if let Some(sp) = cx.try_global::<StandbyPlayer>().and_then(|s| s.0.clone()) {
        cx.global_mut::<StandbyPlayer>().0 = None;
        players.push(sp);
    }
    let active = player(cx);
    if !players.iter().any(|p| p.entity_id() == active.entity_id()) {
        players.push(active);
    }
    for p in players {
        p.update(cx, |p, cx| p.shutdown(cx));
    }
}

/// Snapshot of a video tab's playback state (position, pause state, quality, audio
/// track, speed, queue), used to rebuild a tab whose page or engine is gone.
#[derive(Clone, Debug)]
pub struct PlaybackSnapshot {
    pub video: VideoItem,
    pub time: f64,
    pub duration: f64,
    pub paused: bool,
    pub quality: u32,
    pub audio_track: Option<String>,
    pub audio_only: bool,
    pub speed: f64,
    pub queue: Vec<VideoItem>,
    pub queue_pos: Option<usize>,
}

fn prewarm_entity(pl: Entity<Player>, cx: &mut App) {
    if SHUTTING_DOWN.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    let weak = pl.downgrade();
    let s = store::settings_snapshot();
    let opts_owned = mpv_options(&s);
    cx.spawn(async move |cx| {
        let (tx, rx) = futures::channel::mpsc::unbounded::<MpvEvent>();
        let res = blocking(move || {
            let refs: Vec<(&str, &str)> = opts_owned.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
            Mpv::new(&refs, move |ev| {
                let _ = tx.unbounded_send(ev);
            })
        })
        .await;
        if let Ok(m) = res {
            let unused = if SHUTTING_DOWN.load(std::sync::atomic::Ordering::Acquire) {
                Some(m)
            } else if let Some(pl) = weak.upgrade() {
                pl.update(cx, |p, cx| {
                    if p.mpv.is_none() && !p.shut_down {
                        p.attach_mpv(m, rx, cx);
                        if let Some(mpv) = &p.mpv {
                            mpv.set_f64("volume", p.volume);
                            mpv.set_flag("mute", p.muted || p.muted_by_sb);
                            mpv.set_flag("pause", p.paused);
                            p.apply_buffer_mode();
                        }
                        None
                    } else {
                        Some(m)
                    }
                })
            } else {
                Some(m)
            };
            // Never run Mpv::drop (thread joins + mpv_terminate_destroy) on the UI thread.
            if let Some(extra) = unused {
                crate::mem::drop_off_thread(extra);
            }
        }
    })
    .detach();
}

/// Pre-warms libmpv on a background thread during startup so the UI thread never
/// stalls when opening the app or clicking the first video.
pub fn prewarm(cx: &mut App) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static STARTED: AtomicBool = AtomicBool::new(false);
    let pl = player(cx);
    if SHUTTING_DOWN.load(Ordering::Acquire) || pl.read(cx).is_live_or_loading() || STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    prewarm_entity(pl, cx);
}

/// Keeps one idle standby `Player` pre-warmed while below `MAX_LIVE_ENGINES`.
pub fn prewarm_standby(cx: &mut App) {
    if SHUTTING_DOWN.load(std::sync::atomic::Ordering::Acquire)
        || cx.try_global::<StandbyPlayer>().is_some_and(|s| s.0.is_some())
    {
        return;
    }
    let live_count = cx
        .try_global::<PlayerPool>()
        .map(|pool| {
            pool.0
                .iter()
                .filter_map(|w| w.upgrade())
                .filter(|p| p.read(cx).is_live_or_loading())
                .count()
        })
        .unwrap_or(0);
    if live_count >= MAX_LIVE_ENGINES {
        return;
    }
    let sp = cx.new(Player::new);
    cx.set_global(StandbyPlayer(Some(sp.clone())));
    prewarm_entity(sp, cx);
}

/// Demuxer limits (max bytes, back bytes, readahead secs): compact while parked in a background tab.
/// 8 MiB behind the playhead is ~9 s of 1080p60; seeking further back refetches through the proxy.
fn buffer_limits(background: bool) -> (&'static str, &'static str, &'static str) {
    if background { ("12MiB", "4MiB", "8") } else { ("32MiB", "8MiB", "30") }
}

/// Hardware decoders in order (mpv tries the next one when a codec or GPU can't).
/// Vulkan video (RADV) decodes without loading Mesa's VA-API driver and its LLVM, and
/// copies frames back with less CPU than VA-API; CUDA is only probed last.
const HWDEC: &str = "vulkan-copy,vaapi-copy,auto-copy";

fn mpv_options(s: &store::Settings) -> Vec<(String, String)> {
    mpv_options_for(s, false)
}

fn mpv_options_for(s: &store::Settings, background: bool) -> Vec<(String, String)> {
    let vol = format!("{}", s.volume.round());
    let ua = crate::api::http::BROWSER_UA;
    let hw = if s.hwdec { HWDEC } else { "no" };
    let (max_bytes, back_bytes, readahead) = buffer_limits(background);
    let mut opts_owned: Vec<(String, String)> = [
        ("vo", "libmpv"),
        ("hwdec", hw),
        ("keep-open", "yes"),
        ("idle", "yes"),
        ("ytdl", "no"),
        ("terminal", "no"),
        ("input-default-bindings", "no"),
        ("input-vo-keyboard", "no"),
        ("osc", "no"),
        // mpv's built-in Lua scripts (stats, console, menus...) each run their own
        // interpreter and thread in every player; the app draws its own UI
        ("load-scripts", "no"),
        ("load-stats-overlay", "no"),
        ("load-console", "no"),
        ("load-commands", "no"),
        ("load-context-menu", "no"),
        ("load-positioning", "no"),
        ("load-select", "no"),
        ("load-auto-profiles", "no"),
        ("cache", "yes"),
        ("cache-pause-initial", "no"),
        ("cache-pause-wait", "0.5"),
        ("demuxer-max-bytes", max_bytes),
        ("demuxer-max-back-bytes", back_bytes),
        ("demuxer-readahead-secs", readahead),
        ("demuxer-lavf-o", "reconnect=1,reconnect_streamed=1,reconnect_delay_max=2"),
        ("hls-bitrate", "max"),
        ("network-timeout", "15"),
        ("user-agent", ua),
        ("volume", vol.as_str()),
        ("volume-max", "150"),
        ("hr-seek", "yes"),
        ("force-seekable", "yes"),
        ("audio-client-name", "Cachytube"),
        ("audio-fallback-to-null", "yes"),
        ("sub-font-size", "42"),
        ("sub-border-size", "2.5"),
        ("sub-auto", "no"),
        ("osd-level", "0"),
        // software render path (frames are drawn at the video's size, so mostly a color
        // conversion): libswscale's integer SIMD path takes about half the total CPU of
        // zimg's multithreaded float pipeline here (2x 1080p60: 55% vs 110% of a core)
        ("sws-allow-zimg", "no"),
        ("sws-fast", "yes"),
        ("sws-scaler", "fast-bilinear"),
        ("video-sync", "audio"),
        ("framedrop", "vo"),
    ]
    .into_iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    if background {
        opts_owned.push(("pause".into(), "yes".into()));
    }
    if crate::store::mpv_http_proxy(&s.proxy) {
        opts_owned.push(("http-proxy".into(), s.proxy.clone()));
    }
    if let Ok(f) = std::env::var("STREAMTUBE_MPV_LOG") {
        opts_owned.push(("log-file".into(), f));
    }
    opts_owned
}

pub fn enqueue(v: VideoItem, cx: &mut App) {
    player(cx).update(cx, |p, cx| {
        if p.video.is_none() {
            p.queue.push(v.clone());
            p.queue_pos = Some(p.queue.len() - 1);
            p.play(v, None, cx);
        } else {
            if p.queue.is_empty() {
                if let Some(cur) = p.video.clone() {
                    p.queue.push(cur);
                    p.queue_pos = Some(0);
                }
            }
            p.queue.push(v);
        }
        cx.notify();
    });
}

impl Player {
    fn new(cx: &mut Context<Self>) -> Self {
        let s = store::settings_snapshot();
        Self {
            mpv: None,
            init_error: None,
            video: None,
            streams: None,
            loading: false,
            error: None,
            quality: s.default_quality,
            audio_only: s.audio_only,
            time: 0.0,
            duration: 0.0,
            paused: true,
            buffering: false,
            seeking: false,
            cache_time: 0.0,
            volume: s.volume,
            muted: false,
            rotation: 0,
            speed: s.default_speed,
            fps: 0.0,
            boost: None,
            eof: false,
            seek_target: None,
            frame: None,
            old_frames: Vec::new(),
            video_size: (0.0, 0.0),
            segments: Vec::new(),
            skipped: HashSet::new(),
            sb_prompt: None,
            muted_by_sb: false,
            caption: None,
            sub_loaded: false,
            queue: Vec::new(),
            queue_pos: None,
            chapters: Vec::new(),
            heatmap: Vec::new(),
            annotations: Arc::new(Vec::new()),
            ambient: None,
            ambient_tick: 0,
            ambient_at: std::time::Instant::now(),
            hold_picture: None,
            loop_video: s.loop_video,
            load_serial: 0,
            speed_touched: false,
            loaded_src: String::new(),
            last_progress_save: 0.0,
            storyboard: None,
            last_prop_notify: std::time::Instant::now(),
            fallback_tried: false,
            channel_id: None,
            last_activity: std::time::Instant::now(),
            audio_track: None,
            show_stats: false,
            history_recorded: false,
            background_mode: false,
            resume_on_activate: false,
            shut_down: false,
            active_load: None,
            owner: None,
        }
        .with_cx(cx)
    }

    pub fn set_owner(&mut self, page: WeakEntity<crate::ui::pages::watch::WatchPage>) {
        self.owner = Some(page);
    }

    pub fn has_live_owner(&self) -> bool {
        self.owner.as_ref().is_some_and(|w| w.upgrade().is_some())
    }

    pub fn is_owned_by_other(&self, page_id: EntityId) -> bool {
        self.owner
            .as_ref()
            .and_then(|w| w.upgrade())
            .is_some_and(|e| e.entity_id() != page_id)
    }

    #[cfg(test)]
    pub fn is_shut_down(&self) -> bool {
        self.shut_down
    }

    fn with_cx(self, _cx: &mut Context<Self>) -> Self {
        self
    }

    fn attach_mpv(
        &mut self,
        m: Arc<Mpv>,
        rx: futures::channel::mpsc::UnboundedReceiver<MpvEvent>,
        cx: &mut Context<Self>,
    ) {
        self.mpv = Some(m);
        cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            let mut rx = rx;
            while let Some(ev) = rx.next().await {
                // coalesce queued events
                let mut batch = vec![ev];
                while let Ok(e) = rx.try_recv() {
                    batch.push(e);
                }
                let ok = this
                    .update(cx, |p, cx| {
                        for e in batch {
                            p.handle_event(e, cx);
                        }
                    })
                    .is_ok();
                if !ok {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn mpv(&self) -> Option<Arc<Mpv>> {
        self.mpv.clone()
    }

    pub fn is_live_or_loading(&self) -> bool {
        self.mpv.is_some() || self.loading
    }

    pub fn history_recorded(&self) -> bool {
        self.history_recorded
    }

    fn apply_buffer_mode(&self) {
        let Some(m) = &self.mpv else { return };
        let (max_bytes, back_bytes, readahead) = buffer_limits(self.background_mode);
        m.set("demuxer-max-bytes", max_bytes);
        m.set("demuxer-max-back-bytes", back_bytes);
        m.set("demuxer-readahead-secs", readahead);
    }

    fn record_history_if_needed(&mut self) {
        if self.history_recorded {
            return;
        }
        if let Some(v) = &self.video {
            self.history_recorded = true;
            store::history_add(v);
            crate::api::web::report_start(&v.id, self.duration);
        }
    }

    /// Toggles compact memory mode when parking/unparking a tab's live mpv instance.
    /// Keeps the latest decoded `frame` so switching back to the tab draws immediately.
    fn set_background_mode(&mut self, bg: bool, cx: &mut Context<Self>) {
        if self.background_mode == bg {
            return;
        }
        self.background_mode = bg;
        self.apply_buffer_mode();
        if bg {
            for old in self.old_frames.drain(..) {
                cx.drop_image(old, None);
            }
        }
    }

    /// Pauses this player while its tab is hidden, remembering whether to resume.
    fn park(&mut self, cx: &mut Context<Self>) {
        self.end_boost();
        self.active_load = None;
        if !self.paused && self.video.is_some() {
            self.resume_on_activate = true;
            self.set_paused(true);
        }
        self.set_background_mode(true, cx);
        if let Some(m) = &self.mpv {
            m.release_render_buffer();
        }
        cx.notify();
    }

    /// Shows a parked player again: resumes where it was, reloading only if its engine was released.
    pub fn unpark(&mut self, cx: &mut Context<Self>) {
        let resume = std::mem::take(&mut self.resume_on_activate);
        if self.mpv.is_none() && !self.loading
            && let Some(mut snap) = self.snapshot()
        {
            snap.paused = !resume;
            self.restore_snapshot(snap, cx);
            return;
        }
        self.set_background_mode(false, cx);
        if resume {
            self.set_paused(false);
        }
        cx.notify();
    }

    /// Keeps shared volume & mute in sync across video tabs on switch.
    pub fn sync_volume_mute(&mut self, volume: f64, muted: bool) {
        let volume = volume.clamp(0.0, 150.0);
        self.volume = volume;
        self.muted = muted;
        if let Some(m) = &self.mpv {
            m.set_f64("volume", volume);
            m.set_flag("mute", muted || self.muted_by_sb);
        }
    }

    /// Releases this player's libmpv engine off the UI thread (used on tab close or LRU eviction).
    pub fn shutdown(&mut self, cx: &mut Context<Self>) {
        self.shut_down = true;
        self.active_load = None;
        self.save_progress(true);
        if self.history_recorded {
            if let Some(v) = &self.video {
                crate::api::web::report_stop(&v.id, self.time);
            }
        }
        self.load_serial += 1;
        if let Some(m) = self.mpv.take() {
            crate::mem::drop_off_thread(m);
        }
        self.loading = false;
        self.paused = true;
        self.buffering = false;
        self.seeking = false;
        if let Some(old) = self.frame.take() {
            cx.drop_image(old, None);
        }
        for old in self.old_frames.drain(..) {
            cx.drop_image(old, None);
        }
    }

    fn handle_event(&mut self, ev: MpvEvent, cx: &mut Context<Self>) {
        match ev {
            MpvEvent::Frame => {
                let t0 = std::time::Instant::now();
                crate::perf::add(&crate::perf::UI_FRAMES, 1);
                let _g = scopeguard(move || crate::perf::add(&crate::perf::UI_HANDLE_US, t0.elapsed().as_micros() as u64));
                if let Some(m) = &self.mpv {
                    if let Some(f) = m.take_frame() {
                        if should_hold_frame(self.hold_picture, f.serial) {
                            return;
                        }
                        self.hold_picture = None;
                        self.ambient_tick += 1;
                        let ambient_due =
                            self.ambient.is_none() || self.ambient_at.elapsed() >= std::time::Duration::from_millis(900);
                        if ambient_due && self.ambient_tick % 12 == 1 && store::settings_snapshot().ambient_mode {
                            if let Some(c) = average_color(&f.data, f.width, f.height) {
                                let changed = self
                                    .ambient
                                    .map(|o| (o.r - c.r).abs() + (o.g - c.g).abs() + (o.b - c.b).abs() > 0.08)
                                    .unwrap_or(true);
                                if changed {
                                    self.ambient_at = std::time::Instant::now();
                                    self.ambient = Some(c);
                                    cx.emit(PlayerEvent::Ambient);
                                }
                            }
                        }
                        if let Some(buf) = image::RgbaImage::from_raw(f.width, f.height, f.data) {
                            let img = Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(buf)]));
                            if let Some(old) = self.frame.replace(img) {
                                self.old_frames.push(old);
                            }
                            // keep 2 previous frames alive so an in-flight GPU swapchain reconfigure
                            // (e.g. fullscreen transition) never references a dropped atlas texture
                            while self.old_frames.len() > 2 {
                                let o = self.old_frames.remove(0);
                                cx.drop_image(o, None);
                            }
                            cx.emit(PlayerEvent::Frame);
                        }
                    }
                }
            }
            MpvEvent::FileLoaded => {
                self.seek_target = None;
                self.loading = false;
                self.active_load = None;
                self.eof = false;
                self.hold_picture = None;
                if let Some(m) = &self.mpv {
                    if let Some(fps) = m.get_f64("container-fps") {
                        self.fps = fps;
                    }
                }
                self.apply_caption();
                cx.emit(PlayerEvent::Loaded);
                cx.notify();
            }
            MpvEvent::PlaybackRestart => {
                self.seeking = false;
                self.seek_target = None;
                cx.notify();
            }
            MpvEvent::EndFile { eof, error } => {
                if let Some(e) = error {
                    if self.video.is_some() {
                        if (self.loading || self.time < 5.0) && !self.fallback_tried {
                            self.fallback_to_ytdlp(cx);
                        } else {
                            self.loading = false;
                            self.active_load = None;
                            self.error = Some(format!("Playback error: {e}"));
                        }
                    }
                }
                if eof {
                    self.active_load = None;
                    self.on_ended(cx);
                }
                cx.notify();
            }
            MpvEvent::Prop(name, val) => {
                // While frames are flowing, the frame event already redraws the player;
                // only redraw for clock/cache updates when no video frames arrive.
                let quiet = matches!(name, "time-pos" | "demuxer-cache-time")
                    && !self.paused
                    && !self.audio_only
                    && self.frame.is_some()
                    && self.last_prop_notify.elapsed() < std::time::Duration::from_millis(500);
                match (name, val) {
                    ("time-pos", PropValue::Double(t)) => {
                        // positions from before an unfinished seek would pull the bar back
                        if seek_settled(self.seek_target, t) {
                            self.seek_target = None;
                            self.time = t;
                            self.on_time(cx);
                        }
                    }
                    ("duration", PropValue::Double(d)) => self.duration = d,
                    ("pause", PropValue::Flag(b)) => self.paused = b,
                    ("eof-reached", PropValue::Flag(b)) => {
                        if b && !self.eof {
                            self.eof = true;
                            self.on_ended(cx);
                        }
                        self.eof = b;
                    }
                    ("paused-for-cache", PropValue::Flag(b)) => self.buffering = b,
                    ("seeking", PropValue::Flag(b)) => self.seeking = b,
                    ("demuxer-cache-time", PropValue::Double(c)) => self.cache_time = c,
                    ("speed", PropValue::Double(s)) => self.speed = s,
                    ("volume", PropValue::Double(v)) => self.volume = v,
                    // a SponsorBlock mute segment isn't the user muting: keep `muted` the
                    // user's own choice, or leaving the segment never unmutes (#322)
                    ("mute", PropValue::Flag(m)) if !self.muted_by_sb => self.muted = m,
                    ("dwidth", PropValue::Double(w)) => self.video_size.0 = w,
                    ("dheight", PropValue::Double(h)) => self.video_size.1 = h,
                    ("container-fps", PropValue::Double(fps)) => self.fps = fps,
                    _ => {}
                }
                if !quiet {
                    self.last_prop_notify = std::time::Instant::now();
                    cx.notify();
                }
            }
            MpvEvent::CommandFailed { args, error } => self.on_command_failed(args, error, cx),
            MpvEvent::Shutdown => {}
        }
    }

    /// mpv refused a command. A refused `loadfile` would otherwise leave the player loading
    /// forever with no picture or sound.
    fn on_command_failed(&mut self, args: Vec<String>, error: String, cx: &mut Context<Self>) {
        let current_load = args.first().is_some_and(|c| c == "loadfile") && args.get(1) == Some(&self.loaded_src);
        if !current_load {
            eprintln!("[mpv] {} failed: {error}", args.first().map(String::as_str).unwrap_or("command"));
            return;
        }
        match (&self.mpv, args.as_slice()) {
            // mpv before 0.38 has no index argument and takes the options third
            (Some(m), [_, src, flags, _, opts]) => {
                if let Err(e) = m.command(&["loadfile", src, flags, opts]) {
                    self.fail_load(e.to_string(), cx);
                }
            }
            _ => self.fail_load(format!("Could not open the video: {error}"), cx),
        }
    }

    fn fail_load(&mut self, error: String, cx: &mut Context<Self>) {
        self.loading = false;
        self.active_load = None;
        self.error = Some(error);
        cx.notify();
    }

    fn on_ended(&mut self, cx: &mut Context<Self>) {
        if let Some(v) = &self.video {
            let dur = if self.duration > 0.0 { self.duration } else { self.time.max(1.0) };
            if self.duration > 0.0 {
                self.time = dur;
            }
            if self.history_recorded {
                // through the queue, after any periodic save still waiting in it
                store::history_progress_queued(&v.id, dur, dur, true);
                self.last_progress_save = dur;
                crate::api::web::report_progress(&v.id, dur, false);
            }
            cx.default_global::<crate::ui::cards::Watched>().0.insert(v.id.clone(), (dur, dur));
            cx.defer(crate::ui::app::refresh_all_pages);
        }
        if self.loop_video {
            self.seek_to(0.0);
            self.set_paused(false);
            return;
        }
        cx.emit(PlayerEvent::Ended);
    }

    pub fn play_queue_index(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let Some(v) = self.queue.get(idx).cloned() {
            self.queue_pos = Some(idx);
            let id = v.id.clone();
            self.play(v, None, cx);
            crate::ui::app::sync_watch_route(id, cx);
        }
    }

    fn on_time(&mut self, cx: &mut Context<Self>) {
        let t = self.time;
        let just_completed = store::is_fully_watched_progress(t, self.duration)
            && !store::is_fully_watched_progress(self.last_progress_save, self.duration);
        // progress save (also fires immediately upon crossing the completed threshold)
        if just_completed || (t - self.last_progress_save).abs() >= 5.0 {
            self.save_progress(just_completed);
            let id = self.video.as_ref().map(|v| v.id.clone());
            if let Some(id) = id {
                cx.default_global::<crate::ui::cards::Watched>().0.insert(id, (t, self.duration));
            }
            if just_completed {
                cx.defer(crate::ui::app::refresh_all_pages);
            }
        }
        // SponsorBlock
        let s = store::settings_snapshot();
        if !s.sponsorblock || self.segments.is_empty() {
            self.set_muted_by_sb(false);
            return;
        }
        let mut prompt = None;
        let mut in_mute = false;
        for seg in self.segments.clone() {
            let action = s.sb_actions.get(&seg.category).map(String::as_str).unwrap_or("off");
            if action == "off" || seg.action == "poi" || seg.action == "full" {
                continue;
            }
            let inside = t >= seg.start && t < seg.end - 0.3;
            if !inside {
                continue;
            }
            if seg.action == "mute" {
                in_mute = true;
                continue;
            }
            if seg.end - seg.start < s.sb_min_duration {
                continue;
            }
            match action {
                "skip" if !self.skipped.contains(&seg.uuid) => {
                    self.skipped.insert(seg.uuid.clone());
                    let back_to = seg.start;
                    self.seek_to(seg.end);
                    let server = s.sponsorblock_server.clone();
                    let uuid = seg.uuid.clone();
                    std::thread::spawn(move || services::sponsor_viewed(&server, &uuid));
                    if s.sb_notify {
                        let weak = cx.entity().downgrade();
                        let mut actions: Vec<(SharedString, Arc<dyn Fn(&mut Window, &mut App)>)> = vec![(
                            "Unskip".into(),
                            Arc::new(move |_, cx: &mut App| {
                                if let Some(p) = weak.upgrade() {
                                    p.update(cx, |p, _| p.seek_to(back_to));
                                }
                            }),
                        )];
                        if !s.sb_user_id.is_empty() {
                            for (label, up) in [("Upvote", true), ("Downvote", false)] {
                                let (server, uuid, user) = (s.sponsorblock_server.clone(), seg.uuid.clone(), s.sb_user_id.clone());
                                actions.push((
                                    label.into(),
                                    Arc::new(move |_, cx: &mut App| {
                                        let (server, uuid, user) = (server.clone(), uuid.clone(), user.clone());
                                        cx.spawn(async move |cx| {
                                            let res = crate::ui::blocking(move || services::sponsor_vote(&server, &uuid, &user, up)).await;
                                            let _ = cx.update(|cx| match res {
                                                Ok(()) => toast(cx, "Thanks for voting"),
                                                Err(e) => toast(cx, format!("Vote failed: {e}")),
                                            });
                                        })
                                        .detach();
                                    }),
                                ));
                            }
                        }
                        crate::ui::toast_with_actions(cx, format!("Skipped {}", services::sponsor_category_name(&seg.category)), actions);
                    }
                }
                "ask" => prompt = Some(seg.clone()),
                _ => {}
            }
        }
        self.set_muted_by_sb(in_mute);
        self.sb_prompt = prompt;
    }

    fn set_muted_by_sb(&mut self, on: bool) {
        if on != self.muted_by_sb {
            self.muted_by_sb = on;
            if let Some(m) = &self.mpv {
                m.set_flag("mute", on || self.muted);
            }
        }
    }

    pub fn save_progress(&mut self, force: bool) {
        if !self.history_recorded {
            return;
        }
        if let Some(v) = &self.video {
            if force || self.time > 0.0 {
                // the periodic save goes to a background thread; a forced one (switching
                // videos, pausing, the end, quitting) is written before going on
                store::history_progress_queued(&v.id, self.time, self.duration, force);
                self.last_progress_save = self.time;
                crate::api::web::report_progress(&v.id, self.time, !self.paused);
            }
        }
    }

    /// Captures the current playback state for a Watch tab before switching away.
    pub fn snapshot(&self) -> Option<PlaybackSnapshot> {
        let video = self.video.clone()?;
        Some(PlaybackSnapshot {
            video,
            time: self.time,
            duration: self.duration,
            paused: self.paused,
            quality: self.quality,
            audio_track: self.audio_track.clone(),
            audio_only: self.audio_only,
            speed: self.speed,
            queue: self.queue.clone(),
            queue_pos: self.queue_pos,
        })
    }

    /// Restores a previously parked Watch tab's playback state (position, pause, quality, speed, queue).
    pub fn restore_snapshot(&mut self, snap: PlaybackSnapshot, cx: &mut Context<Self>) {
        self.background_mode = false;
        self.resume_on_activate = false;
        self.quality = snap.quality;
        self.audio_only = snap.audio_only;
        self.queue = snap.queue;
        self.queue_pos = snap.queue_pos;
        // Pass explicit time unconditionally (even 0.0) so a tab rewound to 0:00 never jumps to old history.
        let resume = Some(snap.time.max(0.0));
        let dur = snap.duration;
        self.play_inner(
            snap.video,
            resume,
            snap.paused,
            snap.audio_track,
            Some(snap.speed),
            cx,
        );
        if self.duration <= 0.0 && dur > 0.0 {
            self.duration = dur;
        }
    }

    /// Starts playing a video. Fetches streams immediately (without blocking on SponsorBlock)
    /// and resumes progress from the indexed history lookup.
    pub fn play(&mut self, video: VideoItem, start: Option<f64>, cx: &mut Context<Self>) {
        self.background_mode = false;
        self.resume_on_activate = false;
        self.play_inner(video, start, false, None, None, cx);
    }

    /// Preloads a video in a background tab (paused, compact buffer, first frame ready)
    /// without polluting watch history until the user actually switches to and plays it.
    pub fn play_background(&mut self, video: VideoItem, start: Option<f64>, cx: &mut Context<Self>) {
        self.background_mode = true;
        self.resume_on_activate = true;
        self.play_inner(video, start, true, None, None, cx);
    }

    fn play_inner(
        &mut self,
        mut video: VideoItem,
        start: Option<f64>,
        start_paused: bool,
        audio_track: Option<String>,
        explicit_speed: Option<f64>,
        cx: &mut Context<Self>,
    ) {
        self.save_progress(true);
        if self.history_recorded {
            if let Some(prev) = &self.video {
                crate::api::web::report_stop(&prev.id, self.time);
            }
        }
        // Prefer cached original untranslated title immediately.
        if let Some(Some(orig)) = services::original_title_cached(&video.id) {
            video.title = orig;
        }
        if self.video.as_ref().is_none_or(|current| current.id != video.id) {
            self.rotation = 0;
        }
        self.shut_down = false;
        self.load_serial += 1;
        self.speed_touched = false;
        self.fallback_tried = false;
        let serial = self.load_serial;
        self.video = Some(video.clone());
        self.loading = true;
        self.active_load = (!self.background_mode).then(streams::begin_active_load);
        self.error = None;
        self.init_error = None;
        self.time = start.unwrap_or(0.0);
        self.last_progress_save = self.time;
        self.paused = start_paused;
        self.history_recorded = false;
        self.duration = video.duration_secs.unwrap_or(0) as f64;
        self.eof = false;
        self.fps = 0.0;
        self.segments.clear();
        self.skipped.clear();
        self.sb_prompt = None;
        self.set_muted_by_sb(false);
        self.streams = None;
        self.storyboard = None;
        self.chapters.clear();
        self.heatmap.clear();
        self.annotations = Arc::new(Vec::new());
        self.ambient = None;
        self.channel_id = video.channel_id.clone();
        self.audio_track = audio_track;
        self.video_size = (0.0, 0.0);
        if let Some(old) = self.frame.take() {
            cx.drop_image(old, None);
        }
        let fast_info = self.mpv.is_some().then(|| streams::cached(&video.id)).flatten();
        if let Some(mpv) = &self.mpv {
            // Skip `stop` when taking the synchronous fast path: `loadfile replace` replaces
            // directly without tearing down and reopening the audio output device.
            if fast_info.is_none() {
                let _ = mpv.command(&["stop"]);
            }
            self.hold_picture = Some(mpv.presented_frames());
            mpv.set_flag("pause", start_paused);
            self.apply_buffer_mode();
        }
        if !start_paused {
            // with the browser sign-in, the video goes into the account's YouTube history
            // and the position reported as it plays is where other devices resume
            self.record_history_if_needed();
        }
        let s = store::settings_snapshot();
        let id = video.id.clone();
        let resume = if start.is_some() {
            start
        } else if s.resume_playback {
            store::history_progress_for(&id).and_then(|(p, d)| {
                (p > 10.0 && (d <= 0.0 || p < d - 15.0)).then_some(p)
            })
        } else {
            None
        };
        cx.notify();
        if s.annotations {
            self.load_annotations(cx);
        }
        // Fetch SponsorBlock independently so playback NEVER waits on sponsor.ajay.app!
        if s.sponsorblock {
            let id_sb = id.clone();
            let sb = s.clone();
            cx.spawn(async move |this, cx| {
                let segs = blocking(move || {
                    let cats: Vec<String> = sb
                        .sb_actions
                        .iter()
                        .filter(|(_, a)| a.as_str() != "off")
                        .map(|(c, _)| c.clone())
                        .collect();
                    services::sponsor_segments(&id_sb, &sb.sponsorblock_server, &cats).unwrap_or_default()
                })
                .await;
                let _ = this.update(cx, |p, cx| {
                    if p.load_serial == serial && !segs.is_empty() {
                        p.segments = segs;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        if !self.background_mode {
            cx.defer(prewarm_standby);
        }
        // Fast path: when both libmpv and StreamInfo are already hot in RAM
        // (preloaded subscription video, hover prefetch, or prewarmed engine),
        // queue `loadfile` synchronously without spawning a thread or waiting a tick.
        if let Some(info) = fast_info {
            if let Some(m) = &self.mpv {
                m.set_f64("volume", self.volume);
                m.set_flag("mute", self.muted || self.muted_by_sb);
                self.apply_buffer_mode();
            }
            let check_music_bg = self.apply_stream_info(Arc::new(info), &id, resume, explicit_speed, cx);
            cx.notify();
            if check_music_bg {
                let id_music = id.clone();
                cx.spawn(async move |this, cx| {
                    if blocking(move || crate::api::innertube::is_music(&id_music).unwrap_or(false)).await {
                        let _ = this.update(cx, |p, cx| {
                            if p.load_serial == serial && !p.speed_touched {
                                p.set_speed_live(1.0);
                                cx.notify();
                            }
                        });
                    }
                })
                .detach();
            }
            return;
        }
        // Resolve streams (and initialize libmpv off-thread in parallel when needed)
        // so the UI thread never stalls and background tabs pre-buffer seamlessly.
        let need_mpv = self.mpv.is_none();
        let bg_init = self.background_mode || start_paused;
        let opts_owned = need_mpv.then(|| mpv_options_for(&s, bg_init));
        cx.spawn(async move |this, cx| {
            let id2 = id.clone();
            let streams_fut = blocking(move || streams::get_streams(&id2));
            let mpv_fut = async move {
                let Some(opts_owned) = opts_owned else { return None };
                let (tx, rx) = futures::channel::mpsc::unbounded::<MpvEvent>();
                let res = blocking(move || {
                    let refs: Vec<(&str, &str)> = opts_owned.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
                    Mpv::new(&refs, move |ev| {
                        let _ = tx.unbounded_send(ev);
                    })
                })
                .await;
                Some((res, rx))
            };
            let (res, mpv_res) = futures::join!(streams_fut, mpv_fut);
            let mut drop_mpv: Option<Arc<Mpv>> = None;
            let mut check_music_bg = false;
            let updated = this.update(cx, |p, cx| {
                if p.load_serial != serial {
                    if let Some((Ok(m), _)) = mpv_res {
                        drop_mpv = Some(m);
                    }
                    return;
                }
                if let Some((mres, rx)) = mpv_res {
                    match mres {
                        Ok(m) => {
                            if p.mpv.is_none() {
                                p.attach_mpv(m, rx, cx);
                            } else {
                                drop_mpv = Some(m);
                            }
                        }
                        Err(e) => {
                            if p.mpv.is_none() {
                                p.loading = false;
                                p.active_load = None;
                                p.init_error = Some(format!("Could not start the video engine (libmpv): {e}"));
                                cx.notify();
                                return;
                            }
                        }
                    }
                }
                if let Some(m) = &p.mpv {
                    m.set_f64("volume", p.volume);
                    m.set_flag("mute", p.muted || p.muted_by_sb);
                    p.apply_buffer_mode();
                }
                match res {
                    Ok(info) => {
                        check_music_bg = p.apply_stream_info(Arc::new(info), &id, resume, explicit_speed, cx);
                    }
                    Err(e) => {
                        p.loading = false;
                        p.active_load = None;
                        p.error = Some(e.to_string());
                    }
                }
                cx.notify();
            });
            if updated.is_ok() && check_music_bg {
                let id_music = id.clone();
                if blocking(move || crate::api::innertube::is_music(&id_music).unwrap_or(false)).await {
                    let _ = this.update(cx, |p, cx| {
                        if p.load_serial == serial && !p.speed_touched {
                            p.set_speed_live(1.0);
                            cx.notify();
                        }
                    });
                }
            }
            if let Some(extra) = drop_mpv {
                crate::mem::drop_off_thread(extra);
            }
        })
        .detach();
    }

    /// Applies resolved stream metadata, picks speed/captions, and starts loading in mpv.
    /// Returns true if a background music-category check is still needed.
    fn apply_stream_info(
        &mut self,
        info: Arc<StreamInfo>,
        id: &str,
        resume: Option<f64>,
        explicit_speed: Option<f64>,
        cx: &mut Context<Self>,
    ) -> bool {
        let known_music = info.is_music.or_else(|| crate::api::innertube::is_music_cached(id));
        let music = known_music.unwrap_or_else(|| crate::api::innertube::looks_like_music(&info.title, &info.author));
        if self.duration <= 0.0 {
            self.duration = info.length_secs as f64;
        }
        if let Some(v) = self.video.as_mut() {
            if v.channel_id.is_none() && !info.channel_id.is_empty() {
                v.channel_id = Some(info.channel_id.clone());
            }
            if v.title.is_empty() {
                v.title = services::original_title_cached(&v.id)
                    .flatten()
                    .unwrap_or_else(|| info.title.clone());
            }
            if v.channel_name.is_empty() {
                v.channel_name = info.author.clone();
            }
        }
        if self.channel_id.is_none() && !info.channel_id.is_empty() {
            self.channel_id = Some(info.channel_id.clone());
        }
        self.storyboard = info.storyboard.clone();
        self.streams = Some(info.clone());
        let s = store::settings_snapshot();
        self.caption = if s.captions_enabled {
            self.streams.as_ref().and_then(|i| {
                i.captions
                    .iter()
                    .position(|c| c.lang.starts_with(&s.captions_lang))
            })
        } else {
            None
        };
        // music always starts at 1x; otherwise the channel's or the default speed
        // (a restored tab keeps the speed it had)
        let speed = explicit_speed.unwrap_or_else(|| {
            if music || info.is_live {
                return 1.0;
            }
            self.channel_id
                .as_deref()
                .filter(|_| s.remember_speed_per_channel)
                .and_then(store::channel_speed)
                .unwrap_or(s.default_speed)
        });
        self.speed = speed;
        let check_music_bg = known_music.is_none()
            && explicit_speed.is_none()
            && !info.is_live
            && (speed - 1.0).abs() > 0.001;
        let keep_pause = self.paused;
        self.load_current(resume, keep_pause, cx);
        check_music_bg
    }

    /// Fetches the current video's archived annotations (most videos have none).
    pub fn load_annotations(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.video.as_ref().map(|v| v.id.clone()) else { return };
        let serial = self.load_serial;
        cx.spawn(async move |this, cx| {
            let list = blocking(move || crate::api::annotations::fetch(&id).unwrap_or_default()).await;
            let _ = this.update(cx, |p, cx| {
                if p.load_serial == serial && !list.is_empty() {
                    p.annotations = Arc::new(list);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The built-in streams failed to open: fetch them again through yt-dlp.
    fn fallback_to_ytdlp(&mut self, cx: &mut Context<Self>) {
        self.fallback_tried = true;
        let Some(id) = self.video.as_ref().map(|v| v.id.clone()) else { return };
        streams::invalidate(&id);
        let serial = self.load_serial;
        let resume = (self.time > 1.0).then_some(self.time);
        cx.spawn(async move |this, cx| {
            let res = blocking(move || streams::ytdlp_streams(&id)).await;
            let _ = this.update(cx, |p, cx| {
                if p.load_serial != serial {
                    return;
                }
                match res {
                    Ok(info) => {
                        if p.storyboard.is_none() {
                            p.storyboard = info.storyboard.clone();
                        }
                        p.streams = Some(Arc::new(info));
                        p.load_current(resume, false, cx);
                    }
                    Err(e) => {
                        p.loading = false;
                        p.error = Some(format!("Could not play this video: {e}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// (Re)loads current streams into mpv with current quality/audio settings.
    fn load_current(&mut self, start: Option<f64>, keep_pause: bool, cx: &mut Context<Self>) {
        let (Some(mpv), Some(info)) = (self.mpv.clone(), self.streams.clone()) else { return };
        let s = store::settings_snapshot();
        let src = if info.hls_only || info.is_live || (info.video.is_empty() && info.muxed.is_empty()) {
            let audio = streams::hls_audio_choice(&info, self.audio_track.as_deref());
            info.hls_url.as_deref().map(|u| {
                if !info.is_live {
                    crate::player::proxy::prefetch_opening(u, self.quality, audio.as_deref(), start.unwrap_or(0.0), self.audio_only);
                }
                crate::player::proxy::local_hls(u, self.quality, audio.as_deref())
            })
        } else {
            let (v, a) = streams::pick_formats(&info, self.quality, &s.codec_pref, self.audio_track.as_deref());
            let v = if self.audio_only { None } else { v };
            if v.is_some() && a.is_none() && !self.audio_only {
                // a video-only URL plays silently: prefer a muxed or HLS source with sound
                info.muxed
                    .first()
                    .map(|m| crate::player::proxy::local_url(&m.url, m.content_length, &m.mime))
                    .or_else(|| info.hls_url.as_deref().map(|u| crate::player::proxy::local_hls(u, self.quality, self.audio_track.as_deref())))
                    .or_else(|| streams::mpv_source(v, None, info.length_secs))
            } else if v.is_none() && a.is_none() {
                info.muxed.last().map(|m| crate::player::proxy::local_url(&m.url, m.content_length, &m.mime))
            } else {
                streams::mpv_source(v, a, info.length_secs)
            }
        };
        let Some(src) = src else {
            let _ = mpv.command(&["stop"]);
            self.fail_load("No playable stream found".into(), cx);
            return;
        };
        self.hold_picture = Some(mpv.presented_frames());
        mpv.set("af", &audio_filter(s.normalize_volume, info.loudness_db));
        let was_paused = self.paused;
        let mut opts = vec![format!("speed={}", self.speed), format!("video-rotate={}", self.rotation)];
        if info.hls_only && !info.is_live {
            // the proxy already picked one rendition: limit how much of its opening
            // segments libavformat reads before playback can start or resume
            opts.push("demuxer-lavf-analyzeduration=0.5".into());
        }
        if !info.is_live {
            if let Some(t) = start.filter(|t| *t > 0.0) {
                opts.push(format!("start={t}"));
            }
        }
        if keep_pause && was_paused {
            opts.push("pause=yes".into());
        } else {
            opts.push("pause=no".into());
        }
        if let Some(v) = &self.video {
            opts.push(format!("force-media-title={}", mpv_verbatim(&v.title)));
        }
        mpv.set("vid", if self.audio_only { "no" } else { "auto" });
        self.loading = true;
        self.sub_loaded = false;
        // mpv 0.38 added the index argument; an older libmpv refuses it (see `on_command_failed`)
        self.loaded_src = src.clone();
        if let Err(e) = mpv.command(&["loadfile", &src, "replace", "-1", &opts.join(",")]) {
            self.fail_load(e.to_string(), cx);
        }
        // Pre-warm the next video in the active playlist/queue so advancing is instant.
        if let Some(next) = self.queue_pos.and_then(|i| self.queue.get(i + 1)) {
            streams::prefetch(&next.id);
        }
        cx.notify();
    }

    /// Applies caption styling settings to mpv (see [`caption_font`] and [`mpv_color`]).
    fn apply_caption_style(&self) {
        let Some(mpv) = &self.mpv else { return };
        let s = store::settings_snapshot();
        mpv.set("sub-font-size", &s.caption_size.to_string());
        mpv.set("sub-font", caption_font(&s.caption_font));
        mpv.set("sub-bold", "no");
        mpv.set("sub-margin-y", "40");
        mpv.set("sub-color", &mpv_color(s.caption_color, s.caption_opacity));
        if s.caption_background {
            mpv.set("sub-border-style", "background-box");
            mpv.set("sub-back-color", &mpv_color(s.caption_bg_color, s.caption_bg_opacity));
            mpv.set("sub-border-size", "2");
            mpv.set("sub-shadow-offset", "0");
        } else {
            mpv.set("sub-border-style", "outline-and-shadow");
            mpv.set("sub-border-color", "#FF000000");
            mpv.set("sub-shadow-color", "#80000000");
            let (border, shadow) = match s.caption_edge.as_str() {
                "outline" => ("2.5", "0"),
                "shadow" => ("0", "2"),
                "none" => ("0", "0"),
                _ => ("2.5", "1"),
            };
            mpv.set("sub-border-size", border);
            mpv.set("sub-shadow-offset", shadow);
        }
    }

    /// Re-applies settings that affect the current playback.
    pub fn apply_settings(&mut self, cx: &mut Context<Self>) {
        let s = store::settings_snapshot();
        self.loop_video = s.loop_video;
        if let Some(m) = &self.mpv {
            m.set("hwdec", if s.hwdec { HWDEC } else { "no" });
            m.set("af", &audio_filter(s.normalize_volume, self.streams.as_ref().and_then(|i| i.loudness_db)));
        }
        self.apply_caption_style();
        if self.video.is_some() {
            if s.audio_only != self.audio_only {
                self.set_audio_only(s.audio_only, cx);
            }
            let want_caps = s.captions_enabled;
            if want_caps && self.caption.is_none() {
                if let Some(i) = self.streams.as_ref().and_then(|i| {
                    i.captions
                        .iter()
                        .position(|c| c.lang.starts_with(&s.captions_lang))
                }) {
                    self.caption = Some(i);
                    self.apply_caption();
                }
            } else if !want_caps && self.caption.is_some() {
                self.caption = None;
                self.apply_caption();
            }
        }
        cx.notify();
    }

    fn apply_caption(&mut self) {
        self.apply_caption_style();
        let (Some(mpv), Some(info)) = (&self.mpv, &self.streams) else { return };
        if std::mem::take(&mut self.sub_loaded) {
            let _ = mpv.command(&["sub-remove"]);
        }
        if let Some(c) = self.caption.and_then(|i| info.captions.get(i)) {
            if mpv.command(&["sub-add", &c.url, "select", &c.name, &c.lang]).is_ok() {
                self.sub_loaded = true;
            }
        } else {
            mpv.set("sid", "no");
        }
    }

    pub fn set_caption(&mut self, idx: Option<usize>, cx: &mut Context<Self>) {
        self.caption = idx;
        self.apply_caption();
        if let Some(i) = idx {
            if let Some(c) = self.streams.as_ref().and_then(|s| s.captions.get(i)) {
                let lang = c.lang.split('-').next().unwrap_or("en").to_string();
                store::update_settings(|s| {
                    s.captions_enabled = true;
                    s.captions_lang = lang;
                });
            }
        } else {
            store::update_settings(|s| s.captions_enabled = false);
        }
        cx.notify();
    }

    /// Where "Jump ahead" goes: the next part of the video most viewers skip to.
    pub fn jump_ahead_target(&self) -> Option<f64> {
        let from = self.time + 5.0;
        let later: Vec<&(f64, f64, f32)> = self.heatmap.iter().filter(|m| m.0 > from).collect();
        let max = later.iter().map(|m| m.2).fold(0.0f32, f32::max);
        if max <= 0.0 {
            return None;
        }
        // first local peak that is close to the strongest one ahead
        for (i, m) in later.iter().enumerate() {
            let next = later.get(i + 1).map(|n| n.2).unwrap_or(0.0);
            if m.2 >= max * 0.8 && m.2 >= next {
                return Some(m.0);
            }
        }
        None
    }

    pub fn set_quality(&mut self, q: u32, cx: &mut Context<Self>) {
        if q > 0 && store::settings_snapshot().remember_quality {
            store::update_settings(|s| s.default_quality = q);
        }
        self.quality = q;
        let t = self.time;
        self.load_current(Some(t), true, cx);
    }

    pub fn set_audio_track(&mut self, lang: Option<String>, cx: &mut Context<Self>) {
        self.audio_track = lang;
        let t = self.time;
        self.load_current(Some(t), true, cx);
    }

    pub fn set_audio_only(&mut self, on: bool, cx: &mut Context<Self>) {
        self.audio_only = on;
        store::update_settings(|s| s.audio_only = on);
        if let Some(old) = self.frame.take() {
            cx.drop_image(old, None);
        }
        let t = self.time;
        self.load_current(Some(t), true, cx);
    }

    pub fn available_qualities(&self) -> Vec<u32> {
        let mut q: Vec<u32> = self
            .streams
            .as_ref()
            .map(|s| s.video.iter().filter(|f| f.height > 0).map(streams::fmt_class).collect())
            .unwrap_or_default();
        q.sort_unstable_by(|a, b| b.cmp(a));
        q.dedup();
        q
    }

    pub fn audio_tracks(&self) -> Vec<String> {
        let mut t: Vec<String> = self
            .streams
            .as_ref()
            .map(|s| s.audio.iter().filter_map(|a| a.audio_language.clone()).collect())
            .unwrap_or_default();
        t.sort();
        t.dedup();
        t
    }

    pub fn current_height(&self) -> u32 {
        if self.video_size.1 <= 0.0 {
            return 0;
        }
        streams::quality_class(self.video_size.0 as u32, self.video_size.1 as u32)
    }

    /// Frame rate mpv is playing, cached from `container-fps`.
    pub fn current_fps(&self) -> f64 {
        self.fps
    }

    /// Highest frame rate offered at a quality class, for the quality menu.
    pub fn quality_fps(&self, q: u32) -> f64 {
        self.streams
            .as_ref()
            .map(|s| {
                s.video
                    .iter()
                    .filter(|f| f.height > 0 && streams::fmt_class(f) == q)
                    .map(|f| f.fps as f64)
                    .fold(0.0, f64::max)
            })
            .unwrap_or(0.0)
    }

    /// Playback details for the "Stats for nerds" overlay, read from mpv.
    pub fn stats(&self) -> Vec<(&'static str, String)> {
        let Some(m) = &self.mpv else { return Vec::new() };
        let f = |k: &str| m.get_f64(k);
        let st = |k: &str| m.get_string(k).filter(|s| !s.is_empty());
        let mut out: Vec<(&'static str, String)> = Vec::new();
        if let Some(v) = &self.video {
            let source = self.streams.as_ref().map(|s| s.source).unwrap_or("");
            out.push(("Video ID", if source.is_empty() { v.id.clone() } else { format!("{}  ·  via {source}", v.id) }));
        }
        if !self.audio_only {
            let (w, h) = (f("video-params/w").unwrap_or(0.0), f("video-params/h").unwrap_or(0.0));
            let fps = f("container-fps").or_else(|| f("estimated-vf-fps")).unwrap_or(0.0);
            if w > 0.0 {
                out.push(("Resolution", format!("{w:.0}x{h:.0}@{fps:.0}")));
            }
            let dropped = f("frame-drop-count").unwrap_or(0.0) + f("decoder-frame-drop-count").unwrap_or(0.0);
            let shown = f("estimated-frame-number").unwrap_or(0.0);
            out.push(("Frames", format!("{dropped:.0} dropped of {shown:.0}")));
            if let Some(c) = st("video-codec") {
                let pf = st("video-params/hw-pixelformat").or_else(|| st("video-params/pixelformat")).unwrap_or_default();
                out.push(("Video codec", if pf.is_empty() { c } else { format!("{c}  ·  {pf}") }));
            }
            let hw = st("hwdec-current").filter(|s| s != "no").unwrap_or_else(|| "off (software)".into());
            out.push(("Hardware decoding", hw));
            let color = [st("video-params/colormatrix"), st("video-params/primaries"), st("video-params/gamma")].into_iter().flatten().collect::<Vec<_>>();
            if !color.is_empty() {
                out.push(("Color", color.join(" / ")));
            }
        }
        if let Some(c) = st("audio-codec-name").or_else(|| st("audio-codec")) {
            let rate = f("audio-params/samplerate").map(|r| format!("  ·  {:.1} kHz", r / 1000.0)).unwrap_or_default();
            let ch = f("audio-params/channel-count").map(|c| format!("  ·  {c:.0} ch")).unwrap_or_default();
            out.push(("Audio codec", format!("{c}{rate}{ch}")));
        }
        let kbps = |k: &str| f(k).filter(|b| *b > 0.0).map(|b| format!("{:.0} kbps", b / 1000.0));
        let rates = [kbps("video-bitrate").map(|v| format!("video {v}")), kbps("audio-bitrate").map(|a| format!("audio {a}"))].into_iter().flatten().collect::<Vec<_>>();
        if !rates.is_empty() {
            out.push(("Bitrate", rates.join("  ·  ")));
        }
        if let Some(b) = f("demuxer-cache-duration") {
            out.push(("Buffer health", format!("{b:.2} s")));
        }
        if let Some(sp) = f("cache-speed") {
            out.push(("Connection speed", format!("{:.0} Kbps", sp * 8.0 / 1000.0)));
        }
        if let Some(mb) = m.get_f64("demuxer-cache-state/fw-bytes") {
            out.push(("Buffered data", format!("{:.1} MB", mb / 1048576.0)));
        }
        out.push(("Volume", format!("{:.0}%{}", self.volume, if self.muted { " (muted)" } else { "" })));
        out.push(("Speed", format!("{:.2}x", self.speed)));
        if let Some(a) = f("avsync") {
            out.push(("A/V sync", format!("{:+.1} ms", a * 1000.0)));
        }
        out.push(("Position", format!("{:.1} / {:.1} s", self.time, self.duration)));
        out
    }

    // ───── transport controls ─────

    pub fn toggle_pause(&mut self) {
        if self.eof {
            self.seek_to(0.0);
            self.set_paused(false);
            return;
        }
        let p = !self.paused;
        self.set_paused(p);
    }

    pub fn set_paused(&mut self, p: bool) {
        self.paused = p;
        if !p {
            self.record_history_if_needed();
        }
        if let Some(m) = &self.mpv {
            m.set_flag("pause", p);
        }
        if p {
            self.save_progress(true);
        }
    }

    pub fn seek_to(&mut self, t: f64) {
        let t = if self.duration > 0.0 { t.clamp(0.0, self.duration - 0.1) } else { t.max(0.0) };
        self.time = t;
        self.seek_target = Some((t, std::time::Instant::now()));
        if let Some(m) = &self.mpv {
            let _ = m.command(&["seek", &format!("{t}"), "absolute+exact"]);
        }
    }

    pub fn seek_by(&mut self, d: f64) {
        let t = self.time + d;
        self.seek_to(t);
    }

    pub fn set_volume(&mut self, v: f64) {
        self.set_volume_live(v);
        self.save_volume();
    }

    /// Applies volume without writing settings.json/SQLite on every mouse move while dragging.
    pub(super) fn set_volume_live(&mut self, v: f64) {
        let v = v.clamp(0.0, 150.0);
        self.volume = v;
        if self.muted && v > 0.0 {
            self.muted = false;
        }
        if let Some(m) = &self.mpv {
            m.set_f64("volume", v);
            m.set_flag("mute", self.muted || self.muted_by_sb);
        }
    }

    pub(super) fn save_volume(&self) {
        let v = self.volume.min(100.0);
        store::update_settings(|s| s.volume = v);
    }

    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        if let Some(m) = &self.mpv {
            m.set_flag("mute", self.muted || self.muted_by_sb);
        }
    }

    /// Press-and-hold: plays at 2x until `end_boost`, without touching the saved speed.
    pub fn start_boost(&mut self) {
        if self.boost.is_some() || self.video.is_none() {
            return;
        }
        self.boost = Some(self.speed);
        if self.paused {
            self.set_paused(false);
        }
        if let Some(m) = &self.mpv {
            m.set_f64("speed", (self.speed * 2.0).clamp(2.0, 4.0));
        }
    }

    pub fn end_boost(&mut self) {
        if let Some(prev) = self.boost.take() {
            if let Some(m) = &self.mpv {
                m.set_f64("speed", prev);
            }
        }
    }

    pub fn set_speed(&mut self, s: f64) {
        self.set_speed_live(s);
        self.save_speed();
    }

    /// Applies a speed without saving it: the slider calls this on every move.
    pub(super) fn set_speed_live(&mut self, s: f64) {
        let s = (s * 100.0).round() / 100.0;
        let s = s.clamp(0.1, 5.0);
        self.speed_touched = true;
        self.boost = None;
        self.speed = s;
        if let Some(m) = &self.mpv {
            m.set_f64("speed", s);
        }
    }

    /// Remembers the current speed for the channel if enabled.
    pub(super) fn save_speed(&self) {
        if store::settings_snapshot().remember_speed_per_channel {
            if let Some(c) = &self.channel_id {
                store::set_channel_speed(c, self.speed);
            }
        }
    }

    pub fn set_rotation(&mut self, degrees: u16) {
        let deg = normalize_rotation(degrees);
        self.rotation = deg;
        if let Some(mpv) = &self.mpv {
            mpv.set("video-rotate", &deg.to_string());
        }
    }

    pub fn set_loop(&mut self, l: bool) {
        self.loop_video = l;
    }

    pub fn frame_step(&mut self, forward: bool) {
        if let Some(m) = &self.mpv {
            let _ = m.command(&[if forward { "frame-step" } else { "frame-back-step" }]);
        }
    }

    pub fn screenshot(&mut self, cx: &mut Context<Self>) {
        if let Some(m) = &self.mpv {
            let dir = dirs::picture_dir().unwrap_or_else(std::env::temp_dir).join("Cachytube");
            let _ = std::fs::create_dir_all(&dir);
            let name = format!(
                "{}-{}.png",
                self.video.as_ref().map(|v| v.id.as_str()).unwrap_or("frame"),
                self.time as u64
            );
            let path = dir.join(name);
            let _ = m.command(&["screenshot-to-file", &path.to_string_lossy(), "video"]);
            toast(cx, format!("Screenshot saved to {}", path.display()));
        }
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.save_progress(true);
        let stop_sync = self.video.as_ref().map(|v| (v.id.clone(), self.time));
        if let Some((vid, time)) = &stop_sync {
            crate::api::web::report_stop(vid, *time);
        }
        self.load_serial += 1;
        if let Some(m) = &self.mpv {
            let _ = m.command(&["stop"]);
        }
        self.video = None;
        self.streams = None;
        self.loading = false;
        self.active_load = None;
        self.sub_loaded = false;
        self.paused = true;
        self.fps = 0.0;
        self.set_muted_by_sb(false);
        self.queue.clear();
        self.queue_pos = None;
        self.chapters.clear();
        self.heatmap.clear();
        self.storyboard = None;
        self.segments.clear();
        self.annotations = Arc::new(Vec::new());
        self.ambient = None;
        if let Some(old) = self.frame.take() {
            cx.drop_image(old, None);
        }
        for old in self.old_frames.drain(..) {
            cx.drop_image(old, None);
        }
        // Deferred: `stop` runs inside `Player::update`, and `sync_tab_playback_paused`
        // persists tabs by reading `player(cx)`; running it synchronously panics in GPUI
        // with a re-entrant entity lease and terminates the whole app.
        if let Some((vid, time)) = stop_sync {
            cx.defer(move |cx| crate::ui::app::sync_tab_playback_paused(&vid, time, cx));
        }
        cx.notify();
    }

    /// Jumps to the start of the next (`dir` > 0) or previous chapter, as Ctrl+Right
    /// and Ctrl+Left do on YouTube. False when there is no chapter that way.
    pub fn seek_chapter(&mut self, dir: i32) -> bool {
        let starts: Vec<f64> = self.chapters.iter().map(|c| c.start).collect();
        match chapter_target(&starts, self.time, dir) {
            Some(t) => {
                self.seek_to(t);
                true
            }
            None => false,
        }
    }

    pub fn current_chapter(&self) -> Option<&Chapter> {
        self.chapters.iter().rev().find(|c| c.start <= self.time + 0.01)
    }

    pub fn highlight(&self) -> Option<&Segment> {
        self.segments.iter().find(|s| s.action == "poi" || s.category == "poi_highlight")
    }
}

/// Applies changed settings to every live player across open tabs.
pub fn apply_settings(cx: &mut App) {
    let mut players: Vec<Entity<Player>> = cx
        .try_global::<PlayerPool>()
        .map(|pool| pool.0.iter().filter_map(|w| w.upgrade()).collect())
        .unwrap_or_default();
    let active = player(cx);
    if !players.iter().any(|p| p.entity_id() == active.entity_id()) {
        players.push(active);
    }
    if let Some(sp) = cx.try_global::<StandbyPlayer>().and_then(|s| s.0.clone()) {
        if !players.iter().any(|p| p.entity_id() == sp.entity_id()) {
            players.push(sp);
        }
    }
    for p in players {
        p.update(cx, |p, cx| p.apply_settings(cx));
    }
}

struct Guard<F: FnMut()>(F);
impl<F: FnMut()> Drop for Guard<F> {
    fn drop(&mut self) {
        (self.0)()
    }
}
fn scopeguard<F: FnMut()>(f: F) -> Guard<F> {
    Guard(f)
}

/// YouTube reports how far a track sits above its playback reference. The
/// player only turns loud tracks down; quiet ones play untouched, like on
/// youtube.com. Positive `loudness_db` therefore becomes negative gain, and
/// the result is capped so a bad value cannot silence playback.
fn loudness_gain_db(loudness_db: Option<f64>) -> Option<f64> {
    loudness_db.filter(|db| db.is_finite() && *db > 0.0).map(|db| -db.min(24.0))
}

/// mpv `af` chain for static loudness normalization.
fn audio_filter(normalize: bool, loudness_db: Option<f64>) -> String {
    normalize
        .then(|| loudness_gain_db(loudness_db))
        .flatten()
        .map(|db| format!("volume={db:.2}dB"))
        .unwrap_or_default()
}

fn should_hold_frame(hold: Option<u64>, serial: u64) -> bool {
    hold.is_some_and(|held| serial <= held)
}

fn normalize_rotation(degrees: u16) -> u16 {
    match degrees % 360 {
        90 => 90,
        180 => 180,
        270 => 270,
        _ => 0,
    }
}

/// A `loadfile` option value that mpv takes verbatim (`%bytes%text`). Unquoted, a title
/// starting with `[`, `"` or `%` reads as quoting and mpv refuses the whole command.
fn mpv_verbatim(v: &str) -> String {
    format!("%{}%{v}", v.len())
}

/// Average colour of a BGRA frame from a sparse sample grid, slightly brightened
/// so dark scenes still give a visible glow.
fn average_color(data: &[u8], w: u32, h: u32) -> Option<Rgba> {
    if w < 4 || h < 4 || data.len() < (w * h * 4) as usize {
        return None;
    }
    let (mut r, mut g, mut b, mut n) = (0u64, 0u64, 0u64, 0u64);
    for gy in 0..12 {
        for gx in 0..16 {
            let x = (w - 1) * gx / 15;
            let y = (h - 1) * gy / 11;
            let i = ((y * w + x) * 4) as usize;
            b += data[i] as u64;
            g += data[i + 1] as u64;
            r += data[i + 2] as u64;
            n += 1;
        }
    }
    let f = |v: u64| ((v as f32 / n as f32) / 255.0 * 1.25).min(1.0);
    Some(Rgba { r: f(r), g: f(g), b: f(b), a: 1.0 })
}

/// The font for a caption font choice. libass looks fonts up by name, and finds
/// the nearest match when one isn't installed.
pub fn caption_font(key: &str) -> &'static str {
    if cfg!(windows) {
        match key {
            "serif" => "Georgia",
            "mono" => "Consolas",
            "casual" => "Comic Sans MS",
            _ => "Segoe UI",
        }
    } else {
        match key {
            "serif" => "DejaVu Serif",
            "mono" => "DejaVu Sans Mono",
            "casual" => "Comic Neue",
            _ => "DejaVu Sans",
        }
    }
}

/// 0xRRGGBB plus an opacity in percent, as mpv's "#AARRGGBB".
pub fn mpv_color(rgb: u32, opacity: u32) -> String {
    let a = (opacity.min(100) * 255 + 50) / 100;
    format!("#{a:02X}{:06X}", rgb & 0xFFFFFF)
}

#[cfg(test)]
mod caption_tests {
    #[::core::prelude::v1::test]
    fn colors() {
        assert_eq!(super::mpv_color(0xFFFF00, 100), "#FFFFFF00");
        assert_eq!(super::mpv_color(0x000000, 75), "#BF000000");
        assert_eq!(super::mpv_color(0x123456, 0), "#00123456");
    }
}

/// Where a chapter jump from `now` lands: the next chapter's start (`dir` > 0), or
/// the previous chapter's start (in the first chapter, its own start).
fn chapter_target(starts: &[f64], now: f64, dir: i32) -> Option<f64> {
    let now = now + 0.01;
    if dir > 0 {
        return starts.iter().copied().find(|&s| s > now);
    }
    let cur = starts.iter().rposition(|&s| s <= now)?;
    Some(starts[cur.saturating_sub(1)])
}

#[cfg(test)]
mod chapter_tests {
    use super::chapter_target;

    #[::core::prelude::v1::test]
    fn jumps() {
        let c = [0.0, 60.0, 120.0];
        assert_eq!(chapter_target(&c, 30.0, 1), Some(60.0));
        assert_eq!(chapter_target(&c, 60.0, 1), Some(120.0));
        assert_eq!(chapter_target(&c, 130.0, 1), None);
        assert_eq!(chapter_target(&c, 90.0, -1), Some(0.0));
        assert_eq!(chapter_target(&c, 60.0, -1), Some(0.0));
        assert_eq!(chapter_target(&c, 10.0, -1), Some(0.0));
        assert_eq!(chapter_target(&[], 10.0, 1), None);
    }
}

/// Whether a reported position ends the wait for a seek: it is near the target,
/// or mpv took over 4 s (a seek it dropped must not freeze the clock).
fn seek_settled(target: Option<(f64, std::time::Instant)>, reported: f64) -> bool {
    match target {
        None => true,
        Some((t, at)) => (reported - t).abs() < 1.0 || at.elapsed() > std::time::Duration::from_secs(4),
    }
}

#[cfg(test)]
mod pool_tests {
    use super::engines_to_release;

    #[test]
    fn releases_the_longest_parked_engines_first() {
        let live = [true, false, true, true, true, true];
        assert_eq!(engines_to_release(&live, Some(5), 4), vec![0]);
        assert_eq!(engines_to_release(&live, Some(5), 2), vec![0, 2, 3]);
    }

    #[test]
    fn never_releases_the_active_engine() {
        let live = [true, true, true];
        assert_eq!(engines_to_release(&live, Some(0), 1), vec![1, 2]);
        assert_eq!(engines_to_release(&live, Some(0), 0), vec![1, 2]);
    }

    #[test]
    fn nothing_to_release_within_the_limit() {
        assert!(engines_to_release(&[true, true, false], None, 4).is_empty());
        assert!(engines_to_release(&[], None, 0).is_empty());
    }
}

#[cfg(test)]
mod seek_tests {
    use super::seek_settled;
    use std::time::{Duration, Instant};

    #[test]
    fn stale_positions_wait_for_the_seek() {
        let now = Instant::now();
        assert!(seek_settled(None, 12.0));
        assert!(!seek_settled(Some((300.0, now)), 12.0), "old position while seeking forward");
        assert!(!seek_settled(Some((5.0, now)), 300.0), "old position while seeking back");
        assert!(seek_settled(Some((300.0, now)), 300.4), "landed");
        assert!(seek_settled(Some((300.0, now)), 299.2), "landed a frame early");
    }

    #[test]
    fn a_lost_seek_releases_the_clock() {
        let old = Instant::now() - Duration::from_secs(5);
        assert!(seek_settled(Some((300.0, old)), 12.0));
    }

    #[test]
    fn mpv_options_optimize_startup_and_memory() {
        let s = crate::store::Settings::default();
        let opts = super::mpv_options(&s);
        fn get<'a>(o: &'a [(String, String)], k: &str) -> Option<&'a str> {
            o.iter().find(|(a, _)| a == k).map(|(_, b)| b.as_str())
        }
        assert_eq!(get(&opts, "cache-pause-initial"), Some("no"));
        assert_eq!(get(&opts, "demuxer-max-bytes"), Some("32MiB"));
        assert_eq!(get(&opts, "demuxer-max-back-bytes"), Some("8MiB"));
        assert_eq!(get(&opts, "demuxer-readahead-secs"), Some("30"));
        assert_eq!(get(&opts, "hls-bitrate"), Some("max"));
        assert_eq!(get(&opts, "hwdec"), Some(super::HWDEC), "Vulkan video first, then VA-API");
        assert!(super::HWDEC.starts_with("vulkan-copy,vaapi-copy"));
        assert_eq!(get(&opts, "sws-allow-zimg"), Some("no"));
        assert_eq!(get(&opts, "audio-fallback-to-null"), Some("yes"));
        let off = super::mpv_options(&crate::store::Settings { hwdec: false, ..Default::default() });
        assert_eq!(get(&off, "hwdec"), Some("no"));
        assert!(get(&opts, "demuxer-lavf-o").unwrap_or("").contains("reconnect=1"));

        let bg = super::mpv_options_for(&s, true);
        assert_eq!(get(&bg, "demuxer-max-bytes"), Some("12MiB"));
        assert_eq!(get(&bg, "demuxer-max-back-bytes"), Some("4MiB"));
        assert_eq!(get(&bg, "demuxer-readahead-secs"), Some("8"));
        assert_eq!(get(&bg, "pause"), Some("yes"));
        for script in ["load-scripts", "load-stats-overlay", "load-console", "load-select", "load-auto-profiles"] {
            assert_eq!(get(&opts, script), Some("no"), "{script}: no Lua scripts per player");
        }
    }

    #[test]
    fn mpv_verbatim_prefixes_exact_utf8_byte_length() {
        for title in ["[OFFICIAL] Video, Part 1", "\"Quoted\"", "%10% test", "los JUEGOS son RAROS 🤨"] {
            let encoded = super::mpv_verbatim(title);
            assert_eq!(encoded, format!("%{}%{title}", title.len()));
        }
    }

    #[test]
    fn static_loudness_normalization_only_attenuates_loud_tracks() {
        assert_eq!(super::audio_filter(false, Some(7.5)), "");
        assert_eq!(super::audio_filter(true, Some(7.5)), "volume=-7.50dB");
        assert_eq!(super::audio_filter(true, None), "");
        assert_eq!(super::audio_filter(true, Some(-3.0)), "");
        assert_eq!(super::audio_filter(true, Some(0.0)), "");
        assert_eq!(super::audio_filter(true, Some(f64::NAN)), "");
        assert_eq!(super::audio_filter(true, Some(40.0)), "volume=-24.00dB");
    }

    #[test]
    fn frame_hold_gates_stale_frames_and_rotation_normalizes() {
        assert!(!super::should_hold_frame(None, 1));
        assert!(super::should_hold_frame(Some(10), 9));
        assert!(super::should_hold_frame(Some(10), 10));
        assert!(!super::should_hold_frame(Some(10), 11));
        assert_eq!(super::normalize_rotation(0), 0);
        assert_eq!(super::normalize_rotation(90), 90);
        assert_eq!(super::normalize_rotation(180), 180);
        assert_eq!(super::normalize_rotation(270), 270);
        assert_eq!(super::normalize_rotation(360), 0);
        assert_eq!(super::normalize_rotation(45), 0);
    }

    #[test]
    fn stop_defers_tab_sync_and_volume_live_updates_mute_state() {
        let _lock = super::gpui_test_lock();
        let platform = gpui_kit::platform::current_platform(true);
        gpui_kit::Application::with_platform(platform).run(|cx| {
            crate::store::init();
            super::init(cx);
            let pl = super::player(cx);

            // Simulate clicking #mini-close while a video is active: updating Player and
            // calling `stop` must NOT panic when deferred callbacks read `player(cx)`.
            let deferred_ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let ran2 = deferred_ran.clone();
            pl.update(cx, |p, cx| {
                p.video = Some(crate::api::types::VideoItem { id: "mini-stop-vid".into(), ..Default::default() });
                p.time = 42.0;
                p.paused = false;
                p.muted = true;
                p.muted_by_sb = true;
                p.set_volume_live(80.0);
                assert_eq!(p.volume, 80.0);
                assert!(!p.muted, "raising volume unmutes user mute");
                assert!(p.muted_by_sb, "SponsorBlock mute stays independent");
                p.set_volume_live(200.0);
                assert_eq!(p.volume, 150.0, "volume clamps at 150%");

                p.active_load = Some(crate::api::streams::begin_active_load());
                p.stop(cx);
                assert!(p.video.is_none());
                assert!(p.paused);
                assert!(p.active_load.is_none(), "stop must release ActiveLoadGuard");
                // Replicating the exact read `persist_tabs` performs after `stop` returns:
                cx.defer(move |cx| {
                    assert!(super::player(cx).read(cx).video.is_none());
                    ran2.store(true, std::sync::atomic::Ordering::SeqCst);
                });
            });
            // `cx.defer` flushed when `pl.update` finished; quit once the event loop starts.
            assert!(deferred_ran.load(std::sync::atomic::Ordering::SeqCst));
            // Verify StandbyPlayer allocation and shutdown guard (no StandbyPlayer resurrected after shutdown).
            let p2 = super::new_player(cx);
            assert_ne!(p2.entity_id(), pl.entity_id());
            assert!(!p2.read(cx).has_live_owner());
            crate::ui::pip::clear_if_closed(cx);
            super::save_and_shutdown_all(cx);
            assert!(p2.read(cx).shut_down, "shutdown marks pooled players shut_down");
            super::prewarm_standby(cx);
            assert!(
                cx.try_global::<super::StandbyPlayer>().is_none_or(|s| s.0.is_none()),
                "prewarm_standby must not resurrect a StandbyPlayer after save_and_shutdown_all"
            );
            cx.spawn(async move |cx| {
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    }
}
