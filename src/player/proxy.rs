//! Local streaming proxy for googlevideo URLs.
//!
//! YouTube refuses open-ended range requests on stream URLs (HTTP 403) and
//! throttles large single requests. mpv asks for whole files, so it talks to
//! this proxy instead, which serves mpv's (possibly open-ended) ranges by
//! fetching bounded chunks from YouTube, like yt-dlp's chunked downloader.
use parking_lot::Mutex;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const FIRST_CHUNK: u64 = 512 << 10; // small first chunk: fast start and seeks
const CHUNK: u64 = 8 << 20;

const PLAYLIST_CACHE_CAP: usize = 96;
const PLAYLIST_CACHE_TTL: Duration = Duration::from_secs(4 * 3600);
struct CachedPlaylist {
    text: String,
    at: Instant,
}

fn playlist_cache() -> &'static Mutex<HashMap<String, CachedPlaylist>> {
    static C: OnceLock<Mutex<HashMap<String, CachedPlaylist>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Caches an HLS playlist body so mpv's request hits memory immediately (0 RTT).
pub fn cache_playlist(url: &str, text: String) {
    if url.is_empty() || text.is_empty() {
        return;
    }
    let mut c = playlist_cache().lock();
    c.retain(|_, v| v.at.elapsed() < PLAYLIST_CACHE_TTL);
    if c.len() >= PLAYLIST_CACHE_CAP && !c.contains_key(url) {
        if let Some(oldest) = c.iter().min_by_key(|(_, v)| v.at).map(|(k, _)| k.clone()) {
            c.remove(&oldest);
        }
    }
    c.insert(url.to_string(), CachedPlaylist { text, at: Instant::now() });
}

fn playlist_cache_get(url: &str) -> Option<String> {
    let mut c = playlist_cache().lock();
    let hit = c.get(url).filter(|v| v.at.elapsed() < PLAYLIST_CACHE_TTL).map(|v| v.text.clone());
    if hit.is_none() {
        c.remove(url);
    }
    hit
}

fn select_master_variant<'a>(lines: &[&'a str], max_height: u32, audio_name: Option<&str>) -> Option<(&'a str, &'a str, Option<(&'a str, String)>)> {
    let mut medias = Vec::new();
    let mut variants: Vec<(&str, &str)> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        if l.starts_with("#EXT-X-STREAM-INF") {
            if let Some(u) = lines.get(i + 1).filter(|u| !u.starts_with('#')) {
                variants.push((l, u));
                i += 2;
                continue;
            }
        } else if l.starts_with("#EXT-X-MEDIA") {
            medias.push(l);
        }
        i += 1;
    }
    let class = |l: &str| -> u32 {
        hls_attr(l, "RESOLUTION")
            .and_then(|r| r.split_once('x').and_then(|(w, h)| Some(crate::api::streams::quality_class(w.parse().ok()?, h.parse().ok()?))))
            .unwrap_or(0)
    };
    let st = crate::store::settings_snapshot();
    let pref = st.codec_pref.clone();
    let enhanced = st.enhanced_bitrate;
    let codec_rank = |l: &str| -> u32 {
        let c = hls_attr(l, "CODECS").unwrap_or_default().to_lowercase();
        let kind = if c.contains("av01") { "av1" } else if c.contains("vp09") || c.contains("vp9") { "vp9" } else { "h264" };
        if kind == pref { 3 } else if kind == "h264" { 2 } else { 1 }
    };
    let fps = |l: &str| hls_attr(l, "FRAME-RATE").and_then(|f| f.parse::<f64>().ok()).unwrap_or(0.0) as u32;
    let bw = |l: &str| hls_attr(l, "BANDWIDTH").and_then(|b| b.parse::<u64>().ok()).unwrap_or(0);
    let fits: Vec<&(&str, &str)> = variants.iter().filter(|(l, _)| max_height == 0 || class(l) <= max_height).collect();
    let chosen = if fits.is_empty() {
        variants.iter().min_by_key(|(l, _)| (class(l), bw(l)))
    } else {
        fits.into_iter().max_by_key(|(l, _)| {
            let sdr = !crate::api::streams::is_hdr_codecs(&hls_attr(l, "CODECS").unwrap_or_default());
            if enhanced {
                (class(l), sdr, fps(l), bw(l), codec_rank(l) as u64)
            } else {
                (class(l), sdr, fps(l), codec_rank(l) as u64, bw(l))
            }
        })
    };
    let (inf, uri) = chosen?;
    let audio = hls_attr(inf, "AUDIO").and_then(|group| {
        let in_group: Vec<&&str> = medias
            .iter()
            .filter(|m| hls_attr(m, "TYPE").as_deref() == Some("AUDIO") && hls_attr(m, "GROUP-ID").as_deref() == Some(group.as_str()))
            .collect();
        let name_of = |m: &str| crate::api::streams::hls_media_name(m).unwrap_or_default();
        let m = audio_name
            .and_then(|want| in_group.iter().find(|m| name_of(m) == want))
            .or_else(|| in_group.iter().find(|m| name_of(m).to_lowercase().contains("original")))
            .or_else(|| in_group.iter().find(|m| hls_attr(m, "DEFAULT").as_deref() == Some("YES")))
            .or_else(|| in_group.first())
            .copied()?;
        let u = hls_attr(m, "URI")?;
        Some((*m, u))
    });
    Some((inf, uri, audio))
}

pub(crate) fn pick_master_urls(text: &str, max_height: u32, audio_name: Option<&str>) -> (Option<String>, Option<String>) {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    match select_master_variant(&lines, max_height, audio_name) {
        Some((_, uri, audio)) => (Some(uri.to_string()), audio.map(|(_, u)| u)),
        None => (None, None),
    }
}

// ---- opening & warm prefetch ---------------------------------------------
// mpv opens an HLS video one request at a time: the rendition playlists, then
// the init section and first segments of each rendition, each a fresh round
// trip to YouTube. For the video being opened (`prefetch_opening`), the proxy
// fetches those in parallel; for preloaded subscription / hovered videos
// (`prefetch_warm`), the proxy warms the rendition playlists plus init + first
// segment into a bounded LRU cache so clicking them starts from RAM (0 RTT).

/// A prefetched response body and its content type.
type Body = (Vec<u8>, String);

enum Slot {
    Pending { token: u64, warm: bool, generation: u64, at: Instant },
    Ready { body: Body, warm: bool, generation: u64, at: Instant, seq: u64 },
    Failed { at: Instant },
}

#[derive(Default)]
struct Opening {
    /// bumps with every active load so stale active-load downloads are dropped
    generation: u64,
    slots: HashMap<String, Slot>,
    bytes: usize,
    seq: u64,
    next_tok: u64,
}

impl Opening {
    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }

    fn next_token(&mut self) -> u64 {
        self.next_tok = self.next_tok.wrapping_add(1);
        self.next_tok
    }

    /// Replaces `slots[url]` while keeping `self.bytes` strictly equal to the
    /// sum of all `Slot::Ready` body lengths.
    fn insert_slot(&mut self, url: String, slot: Slot) {
        if let Slot::Ready { body, .. } = &slot {
            self.bytes += body.0.len();
        }
        if let Some(Slot::Ready { body: old, .. }) = self.slots.insert(url, slot) {
            self.bytes = self.bytes.saturating_sub(old.0.len());
        }
    }

    fn evict_expired(&mut self) -> usize {
        let now = Instant::now();
        let mut freed = 0usize;
        self.slots.retain(|_, slot| match slot {
            Slot::Ready { body, warm, at, .. } => {
                let ttl = if *warm { WARM_KEEP } else { OPENING_KEEP };
                if now.saturating_duration_since(*at) >= ttl {
                    freed += body.0.len();
                    false
                } else {
                    true
                }
            }
            Slot::Pending { at, .. } => now.saturating_duration_since(*at) < Duration::from_secs(60),
            Slot::Failed { at } => now.saturating_duration_since(*at) < Duration::from_secs(30),
        });
        self.bytes = self.bytes.saturating_sub(freed);
        freed
    }

    /// Evicts oldest warm `Ready` entries until `self.bytes + needed <= OPENING_LIMIT`.
    /// Never evicts active-opening entries (`!warm`).
    fn make_room(&mut self, needed: usize) -> bool {
        self.evict_expired();
        if needed > OPENING_LIMIT {
            return false;
        }
        while self.bytes + needed > OPENING_LIMIT {
            let oldest = self
                .slots
                .iter()
                .filter_map(|(k, slot)| match slot {
                    Slot::Ready { warm: true, seq, .. } => Some((*seq, k.clone())),
                    _ => None,
                })
                .min_by_key(|(seq, _)| *seq)
                .map(|(_, k)| k);
            let Some(key) = oldest else { break };
            if let Some(Slot::Ready { body, .. }) = self.slots.remove(&key) {
                self.bytes = self.bytes.saturating_sub(body.0.len());
            }
        }
        self.bytes + needed <= OPENING_LIMIT
    }

    /// Starts a new active opening generation, dropping stale active entries while
    /// preserving fresh warm preloaded entries for other videos.
    fn begin_opening(&mut self) -> (u64, usize) {
        self.generation += 1;
        let expired = self.evict_expired();
        let mut active_dropped = 0usize;
        self.slots.retain(|_, slot| match slot {
            Slot::Ready { body, warm: false, .. } => {
                active_dropped += body.0.len();
                false
            }
            Slot::Pending { warm: false, .. } | Slot::Failed { .. } => false,
            _ => true,
        });
        self.bytes = self.bytes.saturating_sub(active_dropped);
        (self.generation, expired + active_dropped)
    }

    fn claim_active(&mut self, generation: u64, url: &str) -> Option<u64> {
        if self.generation != generation {
            return None;
        }
        self.evict_expired();
        if let Some(slot) = self.slots.get_mut(url) {
            match slot {
                // Already cached or downloading (e.g. from subscription / hover preload): promote to active.
                Slot::Ready { warm, generation: g, at, .. } => {
                    *warm = false;
                    *g = generation;
                    *at = Instant::now();
                    return None;
                }
                Slot::Pending { warm, generation: g, .. } => {
                    *warm = false;
                    *g = generation;
                    return None;
                }
                Slot::Failed { .. } => {}
            }
        }
        if self.bytes >= OPENING_LIMIT && !self.make_room(1) {
            return None;
        }
        let token = self.next_token();
        self.insert_slot(url.to_owned(), Slot::Pending { token, warm: false, generation, at: Instant::now() });
        Some(token)
    }

    fn claim_warm_slot(&mut self, url: &str) -> Option<u64> {
        self.evict_expired();
        if let Some(slot) = self.slots.get(url) {
            if !matches!(slot, Slot::Failed { .. }) {
                return None;
            }
        }
        let token = self.next_token();
        self.insert_slot(url.to_owned(), Slot::Pending { token, warm: true, generation: 0, at: Instant::now() });
        Some(token)
    }

    fn finish_active(&mut self, generation: u64, token: u64, url: &str, body: Option<Body>) {
        if self.generation != generation {
            return;
        }
        if !matches!(self.slots.get(url), Some(Slot::Pending { token: t, .. }) if *t == token) {
            return;
        }
        let now = Instant::now();
        let slot = match body {
            Some(b) if self.make_room(b.0.len()) => {
                let seq = self.next_seq();
                Slot::Ready { body: b, warm: false, generation, at: now, seq }
            }
            _ => Slot::Failed { at: now },
        };
        self.insert_slot(url.to_owned(), slot);
    }

    fn finish_warm_slot(&mut self, token: u64, url: &str, body: Option<Body>) -> bool {
        // Verify ownership so a stale warm fetch can never clobber a newer Pending/Ready slot
        // or corrupt `self.bytes`. Respect promotion if an active load claimed our in-flight slot.
        let (warm, generation) = match self.slots.get(url) {
            Some(Slot::Pending { token: t, warm, generation, .. }) if *t == token => {
                if !*warm && *generation == self.generation {
                    (false, *generation)
                } else {
                    (true, 0)
                }
            }
            None | Some(Slot::Failed { .. }) => {
                let Some(b) = body else { return false };
                if !self.make_room(b.0.len()) {
                    return false;
                }
                let seq = self.next_seq();
                self.insert_slot(
                    url.to_owned(),
                    Slot::Ready { body: b, warm: true, generation: 0, at: Instant::now(), seq },
                );
                return true;
            }
            Some(Slot::Ready { .. }) | Some(Slot::Pending { .. }) => return false,
        };
        let now = Instant::now();
        let (slot, stored) = match body {
            Some(b) if self.make_room(b.0.len()) => {
                let seq = self.next_seq();
                (Slot::Ready { body: b, warm, generation, at: now, seq }, true)
            }
            _ => (Slot::Failed { at: now }, false),
        };
        self.insert_slot(url.to_owned(), slot);
        stored
    }

    fn take_ready(&mut self, url: &str) -> Option<Body> {
        self.evict_expired();
        if matches!(self.slots.get(url), Some(Slot::Ready { .. })) {
            let Some(Slot::Ready { body, .. }) = self.slots.remove(url) else { return None };
            self.bytes = self.bytes.saturating_sub(body.0.len());
            return Some(body);
        }
        None
    }
}

static OPENING: Mutex<Option<Opening>> = Mutex::new(None);
static OPENING_READY: parking_lot::Condvar = parking_lot::Condvar::new();
/// segments fetched per rendition from the start position on active open
const OPENING_SEGMENTS: usize = 3;
/// segments fetched per rendition during background warm preload (subscriptions / hover)
const WARM_SEGMENTS: usize = 1;
/// what the copies hold at most; each one is freed when mpv takes it
const OPENING_LIMIT: usize = 32 << 20;
/// how long active opening copies mpv never asked for are kept
const OPENING_KEEP: Duration = Duration::from_secs(60);
/// how long warm preloaded copies (subscriptions / hover) are kept
const WARM_KEEP: Duration = Duration::from_secs(15 * 60);
/// how long mpv's request waits for a copy that is still downloading
const OPENING_WAIT: Duration = Duration::from_secs(12);

/// Starts fetching what mpv asks for first when it opens `master_url` at `start` seconds.
pub fn prefetch_opening(master_url: &str, max_height: u32, audio: Option<&str>, start: f64, audio_only: bool) {
    let (generation, dropped_bytes) = {
        let mut o = OPENING.lock();
        o.get_or_insert_with(Opening::default).begin_opening()
    };
    if dropped_bytes > 0 {
        crate::mem::trim_soon();
    }
    OPENING_READY.notify_all();
    let (master_url, audio) = (master_url.to_owned(), audio.map(str::to_owned));
    let _ = std::thread::Builder::new().name("hls-opening".into()).spawn(move || {
        let master = playlist_cache_get(&master_url).or_else(|| {
            let text = String::from_utf8(fetch_bytes(&master_url)?.0).ok()?;
            cache_playlist(&master_url, text.clone());
            Some(text)
        });
        let (video, audio) = master.map(|m| pick_master_urls(&m, max_height, audio.as_deref())).unwrap_or_default();
        let renditions: Vec<String> = if audio_only {
            audio.into_iter().collect()
        } else {
            [video, audio].into_iter().flatten().collect()
        };
        for url in renditions {
            if let Some(cached) = playlist_cache_get(&url) {
                prefetch_rendition_media(generation, &cached, start);
            } else if let Some(tok) = claim(generation, &url) {
                std::thread::spawn(move || prefetch_rendition(generation, tok, &url, start));
            }
        }
        std::thread::sleep(OPENING_KEEP);
        let mut dropped = 0usize;
        {
            let mut o = OPENING.lock();
            if let Some(o) = o.as_mut().filter(|o| o.generation == generation) {
                o.slots.retain(|_, slot| match slot {
                    Slot::Ready { body, warm: false, generation: g, .. } if *g == generation => {
                        dropped += body.0.len();
                        false
                    }
                    _ => true,
                });
                o.bytes = o.bytes.saturating_sub(dropped);
            }
        }
        if dropped > 0 {
            crate::mem::trim_soon();
        }
    });
}

/// Synchronously warms rendition playlists plus init and first opening segment(s)
/// for a video into the bounded multi-video LRU cache (used by subscription
/// preloading, hover prefetch, and next-in-queue prefetch).
/// Returns true if every selected rendition's playlist & opening segments are warm.
pub fn prefetch_warm(master_url: &str, max_height: u32, audio: Option<&str>, start: f64, audio_only: bool) -> bool {
    let master = playlist_cache_get(master_url).or_else(|| {
        let text = String::from_utf8(fetch_bytes(master_url)?.0).ok()?;
        cache_playlist(master_url, text.clone());
        Some(text)
    });
    let Some(master) = master else { return false };
    let (video, audio) = pick_master_urls(&master, max_height, audio);
    let renditions: Vec<String> = if audio_only {
        audio.into_iter().collect()
    } else {
        [video, audio].into_iter().flatten().collect()
    };
    if renditions.is_empty() {
        return false;
    }
    let ok = std::sync::atomic::AtomicBool::new(true);
    std::thread::scope(|s| {
        for url in renditions {
            let ok = &ok;
            s.spawn(move || {
                if !warm_rendition(&url, start) {
                    ok.store(false, std::sync::atomic::Ordering::Relaxed);
                }
            });
        }
    });
    ok.load(std::sync::atomic::Ordering::Relaxed)
}

fn warm_rendition(url: &str, start: f64) -> bool {
    let text = match playlist_cache_get(url) {
        Some(t) => t,
        None => {
            let Some((bytes, _)) = fetch_bytes(url) else { return false };
            let Ok(t) = String::from_utf8(bytes) else { return false };
            if t.contains("#EXT-X-ENDLIST") {
                cache_playlist(url, t.clone());
            }
            t
        }
    };
    if !text.contains("#EXT-X-ENDLIST") || text.contains("#EXT-X-BYTERANGE") {
        return true;
    }
    let media = opening_media_n(&text, start, WARM_SEGMENTS);
    if media.is_empty() {
        return false;
    }
    let any_ok = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        for seg in media {
            let any_ok = &any_ok;
            if let Some(tok) = claim_warm(&seg) {
                s.spawn(move || {
                    let body = fetch_bytes(&seg);
                    if finish_warm(tok, &seg, body) {
                        any_ok.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                });
            } else {
                // Already cached or in flight for this URL.
                any_ok.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
    });
    any_ok.load(std::sync::atomic::Ordering::Relaxed)
}

fn prefetch_rendition_media(generation: u64, text: &str, start: f64) {
    // byte-range playlists share one file and live ones change: leave those to mpv
    if !text.contains("#EXT-X-ENDLIST") || text.contains("#EXT-X-BYTERANGE") {
        return;
    }
    for media in opening_media_n(text, start, OPENING_SEGMENTS) {
        if let Some(tok) = claim(generation, &media) {
            std::thread::spawn(move || {
                let body = fetch_bytes(&media);
                finish(generation, tok, &media, body);
            });
        }
    }
}

/// One rendition's playlist, then its init section and opening segments.
fn prefetch_rendition(generation: u64, token: u64, url: &str, start: f64) {
    // Re-use a playlist already validated and cached by streams.rs (0 RTT)
    let cached = playlist_cache_get(url);
    let body = if cached.is_some() { None } else { fetch_bytes(url) };
    let text_ref = cached
        .as_deref()
        .or_else(|| body.as_ref().and_then(|(b, _)| std::str::from_utf8(b).ok()));
    if cached.is_none() {
        if let Some(t) = text_ref.filter(|t| t.contains("#EXT-X-ENDLIST")) {
            cache_playlist(url, t.to_owned());
        }
    }
    let media = text_ref
        .filter(|t| t.contains("#EXT-X-ENDLIST") && !t.contains("#EXT-X-BYTERANGE"))
        .map(|t| opening_media_n(t, start, OPENING_SEGMENTS))
        .unwrap_or_default();
    finish(generation, token, url, body);
    for media in media {
        if let Some(tok) = claim(generation, &media) {
            std::thread::spawn(move || {
                let body = fetch_bytes(&media);
                finish(generation, tok, &media, body);
            });
        }
    }
}

/// The init section and the segments mpv plays first from `start` seconds, in
/// order. Opening a stream reads its first segment to learn the format, also
/// when playback then starts further in, so that one is always included.
#[cfg(test)]
fn opening_media(text: &str, start: f64) -> Vec<String> {
    opening_media_n(text, start, OPENING_SEGMENTS)
}

fn opening_media_n(text: &str, start: f64, count: usize) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let (mut segments, mut first, mut at, mut duration) = (0, true, 0.0, 0.0);
    for line in text.lines().map(str::trim) {
        if line.starts_with("#EXT-X-MAP:") {
            out.extend(hls_attr(line, "URI"));
        } else if let Some(d) = line.strip_prefix("#EXTINF:") {
            duration = d.split(',').next().and_then(|d| d.trim().parse::<f64>().ok()).unwrap_or(0.0);
        } else if !line.is_empty() && !line.starts_with('#') {
            at += duration;
            if at <= start {
                if std::mem::take(&mut first) {
                    out.push(line.to_owned());
                }
                continue;
            }
            first = false;
            out.push(line.to_owned());
            segments += 1;
            if segments == count {
                break;
            }
        }
    }
    out
}

fn claim(generation: u64, url: &str) -> Option<u64> {
    let mut o = OPENING.lock();
    o.as_mut().and_then(|o| o.claim_active(generation, url))
}

fn claim_warm(url: &str) -> Option<u64> {
    let mut o = OPENING.lock();
    o.get_or_insert_with(Opening::default).claim_warm_slot(url)
}

fn finish(generation: u64, token: u64, url: &str, body: Option<Body>) {
    let mut o = OPENING.lock();
    if let Some(o) = o.as_mut() {
        o.finish_active(generation, token, url, body);
    }
    drop(o);
    OPENING_READY.notify_all();
}

fn finish_warm(token: u64, url: &str, body: Option<Body>) -> bool {
    let mut o = OPENING.lock();
    let stored = o.as_mut().is_some_and(|o| o.finish_warm_slot(token, url, body));
    drop(o);
    OPENING_READY.notify_all();
    stored
}

/// The prefetched body of `url`, waiting while its download is still running.
/// Each copy is handed out once: later requests (seeks back) go upstream.
fn take_opening(url: &str) -> Option<Body> {
    let deadline = Instant::now() + OPENING_WAIT;
    let mut o = OPENING.lock();
    loop {
        let state = o.as_mut()?;
        state.evict_expired();
        match state.slots.get(url)? {
            Slot::Pending { .. } => {}
            Slot::Failed { .. } => return None,
            Slot::Ready { .. } => return state.take_ready(url),
        }
        if OPENING_READY.wait_until(&mut o, deadline).timed_out() {
            return None;
        }
    }
}

fn fetch_bytes(url: &str) -> Option<Body> {
    for attempt in 0..3u64 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(200));
        }
        let Ok(mut r) = agent(url).get(url).header("User-Agent", crate::api::http::BROWSER_UA).call() else { continue };
        if r.status().as_u16() >= 400 {
            continue;
        }
        let mime = r.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("application/octet-stream").to_owned();
        if let Ok(body) = r.body_mut().with_config().limit(OPENING_LIMIT as u64).read_to_vec() {
            return Some((body, mime));
        }
    }
    None
}

const MAX_ENTRIES: usize = 60_000;
// Every segment of the video and audio playlists of the playing video must fit:
// 2 x 20,000 segments of 5.33 s is about 29 h. Fewer evicted a 14 h video's first
// playlist while its second was being rewritten, so mpv skipped those segments.
const KEEP_MEDIA_ENTRIES: usize = 40_000;
const MAX_HLS_ENTRIES: usize = 1_024;

struct Entry {
    url: String,
    len: Option<u64>,
    mime: String,
    last_used: u64,
}

#[derive(Default)]
struct StreamTable {
    streams: HashMap<u64, Entry>,
    /// Deduplication index: mime -> (url -> id), kept in sync with `streams`.
    by_key: HashMap<String, HashMap<String, u64>>,
    next: u64,
    use_seq: u64,
}

impl StreamTable {
    fn touch(&mut self) -> u64 {
        self.use_seq = self.use_seq.wrapping_add(1);
        self.use_seq
    }

    fn register(&mut self, url: &str, len: Option<u64>, mime: &str) -> u64 {
        let used = self.touch();
        if let Some(id) = self.by_key.get(mime).and_then(|urls| urls.get(url).copied()) {
            if let Some(entry) = self.streams.get_mut(&id) {
                entry.last_used = used;
                if entry.len.is_none() {
                    entry.len = len;
                }
                return id;
            }
        }
        self.next += 1;
        let id = self.next;
        if self.streams.len() >= MAX_ENTRIES {
            self.evict();
        }
        self.streams.insert(
            id,
            Entry { url: url.to_string(), len, mime: mime.to_string(), last_used: used },
        );
        self.by_key.entry(mime.to_string()).or_default().insert(url.to_string(), id);
        id
    }

    fn get_url(&mut self, id: u64) -> Option<String> {
        let used = self.touch();
        let entry = self.streams.get_mut(&id)?;
        entry.last_used = used;
        Some(entry.url.clone())
    }

    fn get_stream(&mut self, id: u64) -> Option<(String, Option<u64>, String)> {
        let used = self.touch();
        let entry = self.streams.get_mut(&id)?;
        entry.last_used = used;
        Some((entry.url.clone(), entry.len, entry.mime.clone()))
    }

    fn set_len(&mut self, id: u64, len: u64) {
        if let Some(entry) = self.streams.get_mut(&id) {
            entry.len = Some(len);
        }
    }

    fn evict(&mut self) {
        // Evict least-recently-used non-HLS entries first so active/recent HLS
        // playlists are never displaced by live segment churn.
        let mut media: Vec<(u64, u64)> = self
            .streams
            .iter()
            .filter(|(_, e)| e.mime != HLS)
            .map(|(&id, e)| (e.last_used, id))
            .collect();
        if media.len() > KEEP_MEDIA_ENTRIES {
            let remove_count = media.len() - KEEP_MEDIA_ENTRIES;
            media.select_nth_unstable_by_key(remove_count, |&(used, _)| used);
            for &(_, id) in &media[..remove_count] {
                self.remove(id);
            }
        }
        let mut hls: Vec<(u64, u64)> = self
            .streams
            .iter()
            .filter(|(_, e)| e.mime == HLS)
            .map(|(&id, e)| (e.last_used, id))
            .collect();
        if hls.len() > MAX_HLS_ENTRIES {
            let remove_count = hls.len() - MAX_HLS_ENTRIES;
            hls.select_nth_unstable_by_key(remove_count, |&(used, _)| used);
            for &(_, id) in &hls[..remove_count] {
                self.remove(id);
            }
        }
    }

    fn remove(&mut self, id: u64) {
        if let Some(entry) = self.streams.remove(&id) {
            if let Some(urls) = self.by_key.get_mut(&entry.mime) {
                if urls.get(&entry.url).copied() == Some(id) {
                    urls.remove(&entry.url);
                }
                if urls.is_empty() {
                    self.by_key.remove(&entry.mime);
                }
            }
        }
    }
}

struct Proxy {
    port: u16,
    table: Mutex<StreamTable>,
}

fn proxy() -> Option<&'static Proxy> {
    static P: OnceLock<Option<Proxy>> = OnceLock::new();
    P.get_or_init(|| {
        let listener = TcpListener::bind("127.0.0.1:0").ok()?;
        let port = listener.local_addr().ok()?.port();
        std::thread::Builder::new()
            .name("stream-proxy".into())
            .spawn(move || {
                for conn in listener.incoming().flatten() {
                    std::thread::spawn(move || {
                        let _ = serve(conn);
                    });
                }
            })
            .ok()?;
        Some(Proxy { port, table: Mutex::new(StreamTable::default()) })
    })
    .as_ref()
}

/// Marks entries served as HLS playlists / plain pass-through instead of ranged media.
const HLS: &str = "#hls";
const PASS: &str = "#pass";

fn register(p: &Proxy, url: &str, len: Option<u64>, mime: &str) -> u64 {
    p.table.lock().register(url, len, mime)
}

/// Returns a local URL that serves `url` to mpv. Non-googlevideo URLs pass through.
pub fn local_url(url: &str, len: Option<u64>, mime: &str) -> String {
    if !url.contains("googlevideo.com") {
        return url.to_string();
    }
    let Some(p) = proxy() else { return url.to_string() };
    let id = register(p, url, len, mime);
    format!("http://127.0.0.1:{}/s/{id}", p.port)
}

/// Serves an HLS master playlist to mpv through the proxy. Every playlist and
/// segment is fetched by the app (so it uses the app's network settings, e.g.
/// IPv4 only, which the stream URLs are bound to), and variants taller than
/// `max_height` (0 = no limit) are left out so mpv plays the chosen quality.
pub fn local_hls(url: &str, max_height: u32, audio: Option<&str>) -> String {
    let Some(p) = proxy() else { return url.to_string() };
    let id = register(p, url, None, HLS);
    match audio {
        Some(a) => format!("http://127.0.0.1:{}/h/{id}?max={max_height}&audio={}", p.port, crate::api::http::urlencode(a)),
        None => format!("http://127.0.0.1:{}/h/{id}?max={max_height}", p.port),
    }
}

fn hls_attr(line: &str, key: &str) -> Option<String> {
    // match KEY= at an attribute boundary (so AUDIO= doesn't hit "VIDEO-RANGE=..."-like names)
    let mut search = line;
    loop {
        let i = search.find(&format!("{key}="))?;
        let before = search[..i].chars().last();
        let rest = &search[i + key.len() + 1..];
        if matches!(before, Some(':') | Some(',')) {
            return Some(match rest.strip_prefix('"') {
                Some(q) => q.split('"').next()?.to_string(),
                None => rest.split(',').next()?.to_string(),
            });
        }
        search = rest;
    }
}

/// Reduces a master playlist to the one variant mpv should play (best fit for
/// `max_height` and the codec preference) plus its default audio rendition.
/// ffmpeg opens every playlist a master lists before starting, so serving the
/// full master (often 30+ playlists) delays the start by many seconds.
fn rewrite_master(p: &Proxy, text: &str, max_height: u32, audio_name: Option<&str>) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let Some((inf, uri, audio)) = select_master_variant(&lines, max_height, audio_name) else {
        return rewrite_playlist(p, text, max_height);
    };
    let local_pl = |u: &str| format!("http://127.0.0.1:{}/h/{}?max=0", p.port, register(p, u, None, HLS));
    let mut out = String::new();
    for l in &lines {
        if !l.starts_with("#EXT-X-STREAM-INF")
            && !l.starts_with("#EXT-X-MEDIA")
            && !l.starts_with("#EXT-X-I-FRAME-STREAM-INF")
            && l.starts_with('#')
        {
            out.push_str(l);
            out.push('\n');
        }
    }
    if let Some((m, u)) = audio {
        if let Some(i) = m.find("URI=\"") {
            out.push_str(&m[..i + 5]);
            out.push_str(&local_pl(&u));
            out.push_str(&m[i + 5 + u.len()..]);
        } else {
            out.push_str(m);
        }
        out.push('\n');
    }
    out.push_str(inf);
    out.push('\n');
    out.push_str(&local_pl(uri));
    out.push('\n');
    out
}

/// Rewrites one playlist so all its URLs point back at the proxy. Whether a
/// URI is another playlist or media is decided by the tag it belongs to.
fn rewrite_playlist(p: &Proxy, text: &str, max_height: u32) -> String {
    let local = |u: &str, playlist: bool| -> String {
        if playlist {
            format!("http://127.0.0.1:{}/h/{}?max=0", p.port, register(p, u, None, HLS))
        } else {
            format!("http://127.0.0.1:{}/p/{}", p.port, register(p, u, None, PASS))
        }
    };
    let lines: Vec<&str> = text.lines().collect();
    // which variants fit the quality limit (if none do, keep them all)
    let height_of = |l: &str| -> Option<u32> {
        let r = l.split("RESOLUTION=").nth(1)?.split(',').next()?;
        let (w, h) = r.split_once('x')?;
        Some(crate::api::streams::quality_class(w.parse().ok()?, h.parse().ok()?))
    };
    let any_fits = max_height == 0
        || lines.iter().any(|l| l.starts_with("#EXT-X-STREAM-INF") && height_of(l).map(|h| h <= max_height).unwrap_or(true));
    let mut out = String::with_capacity(text.len());
    let mut skip_next_uri = false;
    let mut next_is_playlist = false;
    for line in lines {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with("#EXT-X-STREAM-INF") {
            if any_fits && max_height > 0 && height_of(t).map(|h| h > max_height).unwrap_or(false) {
                skip_next_uri = true;
                continue;
            }
            next_is_playlist = true;
        }
        if !t.starts_with('#') {
            if skip_next_uri {
                skip_next_uri = false;
                continue;
            }
            out.push_str(&local(t, next_is_playlist));
            next_is_playlist = false;
            out.push('\n');
            continue;
        }
        // tags carrying URIs: renditions / i-frame lists are playlists, EXT-X-MAP and keys are media
        if let Some(i) = t.find("URI=\"") {
            let rest = &t[i + 5..];
            if let Some(j) = rest.find('"') {
                let u = &rest[..j];
                let playlist = t.starts_with("#EXT-X-MEDIA") || t.starts_with("#EXT-X-I-FRAME-STREAM-INF");
                out.push_str(&t[..i + 5]);
                out.push_str(&local(u, playlist));
                out.push_str(&rest[j..]);
                out.push('\n');
                continue;
            }
        }
        out.push_str(t);
        out.push('\n');
    }
    out
}

fn serve_playlist(conn: &mut TcpStream, p: &Proxy, url: &str, max_height: u32, audio: Option<&str>, keep_alive: bool) -> std::io::Result<bool> {
    let mut text = playlist_cache_get(url);
    if text.is_none() {
        text = take_opening(url).and_then(|(body, _)| String::from_utf8(body).ok());
        for attempt in (0..3u64).take_while(|_| text.is_none()) {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            if let Ok(mut r) = agent(url).get(url).header("User-Agent", crate::api::http::BROWSER_UA).call() {
                if r.status().as_u16() < 400 {
                    text = r.body_mut().with_config().limit(16 << 20).read_to_string().ok();
                    break;
                }
            }
        }
        if let Some(ref t) = text {
            if t.contains("#EXT-X-STREAM-INF") || t.contains("#EXT-X-ENDLIST") {
                cache_playlist(url, t.clone());
            }
        }
    }
    let Some(text) = text else {
        // A DPI-shaped link can stall TLS/connect past every retry: let mpv's libcurl
        // try the CDN URL directly instead of failing immediately with 502.
        write!(conn, "HTTP/1.1 302 Found\r\nLocation: {url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
        conn.flush()?;
        return Ok(false);
    };
    let body = if text.contains("#EXT-X-STREAM-INF") { rewrite_master(p, &text, max_height, audio) } else { rewrite_playlist(p, &text, max_height) };
    let conn_hdr = if keep_alive { "keep-alive" } else { "close" };
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\nConnection: {conn_hdr}\r\n\r\n",
        body.len()
    );
    conn.write_all(head.as_bytes())?;
    conn.write_all(body.as_bytes())?;
    conn.flush()?;
    Ok(keep_alive)
}

/// Plain pass-through (HLS segments): forwards the request and streams the reply.
fn serve_pass(conn: &mut TcpStream, url: &str, range: Option<(u64, Option<u64>)>, head_only: bool, keep_alive: bool) -> std::io::Result<bool> {
    // A copy the opening prefetch fetched is served from memory and freed.
    if matches!(range, None | Some((0, None))) && !head_only {
        if let Some((data, ct)) = take_opening(url) {
            let conn_hdr = if keep_alive { "keep-alive" } else { "close" };
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: {conn_hdr}\r\n\r\n",
                data.len()
            );
            conn.write_all(head.as_bytes())?;
            conn.write_all(&data)?;
            conn.flush()?;
            return Ok(keep_alive);
        }
    }
    let Some(r) = open_pass(url, range) else {
        write!(conn, "HTTP/1.1 302 Found\r\nLocation: {url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
        conn.flush()?;
        return Ok(false);
    };
    let status = r.status().as_u16();
    let hdr = |k: &str| r.headers().get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
    let content_len = hdr("content-length");
    // where a resumed request has to end: YouTube refuses open-ended ranges
    let (start, end) = range.unwrap_or((0, None));
    let end = end.or_else(|| content_len.as_deref()?.parse::<u64>().ok().filter(|l| *l > 0).map(|l| start + l - 1));
    let expected_len = content_len.as_deref().and_then(|v| v.trim().parse::<u64>().ok());
    let can_keep = keep_alive && expected_len.is_some();
    let conn_hdr = if can_keep { "keep-alive" } else { "close" };
    let mut head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {}\r\nConnection: {conn_hdr}\r\n",
        if status == 206 { "Partial Content" } else { "OK" },
        hdr("content-type").unwrap_or_else(|| "application/octet-stream".into())
    );
    if let Some(l) = content_len {
        head.push_str(&format!("Content-Length: {l}\r\n"));
    }
    if let Some(cr) = hdr("content-range") {
        head.push_str(&format!("Content-Range: {cr}\r\n"));
    }
    head.push_str("\r\n");
    conn.write_all(head.as_bytes())?;
    if head_only {
        conn.flush()?;
        return Ok(can_keep);
    }
    let mut body = r.into_body().into_reader();
    let (mut sent, mut resumes) = (0u64, 0);
    let mut buf = [0; 32 * 1024];
    loop {
        let n = match body.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            // The upstream read failed part-way (a reset, a network blip). A
            // cut-off segment corrupts the picture until the video is reloaded,
            // so carry on from the same byte with a new bounded request.
            Err(e) => {
                if crate::perf::on() {
                    eprintln!("[proxy] segment read error after {sent} bytes: {e}");
                }
                resumes += 1;
                if resumes > 5 {
                    return Err(e);
                }
                let Some(r) = open_pass(url, Some((start + sent, end))) else { return Err(e) };
                let whole = r.status().as_u16() == 200;
                body = r.into_body().into_reader();
                if whole {
                    // the server ignored the range: skip what mpv already has
                    let skip = start + sent;
                    if std::io::copy(&mut (&mut body).take(skip), &mut std::io::sink())? < skip {
                        return Err(e);
                    }
                }
                continue;
            }
        };
        conn.write_all(&buf[..n])?;
        sent += n as u64;
    }
    conn.flush()?;
    // a body shorter than announced would desync the next response on this connection
    Ok(can_keep && expected_len == Some(sent))
}

/// Requests `url` (optionally a byte range), retrying a few times on errors.
fn open_pass(url: &str, range: Option<(u64, Option<u64>)>) -> Option<ureq::http::Response<ureq::Body>> {
    for attempt in 0..3u64 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(200));
        }
        let mut req = agent(url).get(url).header("User-Agent", crate::api::http::BROWSER_UA);
        if let Some((a, b)) = range {
            let rg = match b {
                Some(b) => format!("bytes={a}-{b}"),
                None => format!("bytes={a}-"),
            };
            req = req.header("Range", rg);
        }
        match req.call() {
            Ok(r) if r.status().as_u16() < 400 => return Some(r),
            _ => continue,
        }
    }
    None
}

/// A local upstream (the tests' fake servers): range retries need no real backoff.
fn is_loopback(url: &str) -> bool {
    url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:") || url.starts_with("http://[::1]:")
}

fn agent(url: &str) -> ureq::Agent {
    crate::api::http::proxy_agent(url)
}

/// Learns the total size with a 1-byte request when the API didn't provide it.
fn probe_len(url: &str) -> Option<u64> {
    let r = fetch_range_retrying(url, 0, 0)?;
    let cr = r.headers().get("content-range")?.to_str().ok()?.to_string();
    cr.rsplit('/').next()?.trim().parse().ok()
}

type RangeResponse = Result<ureq::http::Response<ureq::Body>, ureq::Error>;

fn fetch_range(url: &str, start: u64, end: u64) -> RangeResponse {
    agent(url).get(url).header("User-Agent", crate::api::http::BROWSER_UA).header("Range", &format!("bytes={start}-{end}")).call()
}

/// The response when it carries the range's bytes (206, or 200 for a whole small file).
fn range_ok(res: RangeResponse, start: u64, end: u64) -> Option<ureq::http::Response<ureq::Body>> {
    if crate::perf::on() {
        match &res {
            Ok(r) => eprintln!("[proxy] {start}-{end} -> {}", r.status()),
            Err(e) => eprintln!("[proxy] {start}-{end} -> error {e}"),
        }
    }
    res.ok().filter(|r| matches!(r.status().as_u16(), 200 | 206))
}

/// Waits before each new attempt at a range YouTube refuses. Stream URLs fresh from yt-dlp
/// (its TV client, which plays videos made for kids) answer 403 for their first ~2.5 s.
const RANGE_RETRY_MS: [u64; 6] = [300, 600, 900, 1200, 1500, 1500];
const LOOPBACK_RETRY_MS: [u64; 6] = [10, 10, 10, 10, 10, 10];

/// One range, asked for again while it is refused; None once ~6 s of attempts failed.
fn fetch_range_retrying(url: &str, start: u64, end: u64) -> Option<ureq::http::Response<ureq::Body>> {
    let delays = if is_loopback(url) { &LOOPBACK_RETRY_MS } else { &RANGE_RETRY_MS };
    std::iter::once(0).chain(delays.iter().copied()).find_map(|wait| {
        std::thread::sleep(Duration::from_millis(wait));
        range_ok(fetch_range(url, start, end), start, end)
    })
}

fn serve(mut conn: TcpStream) -> std::io::Result<()> {
    conn.set_nodelay(true).ok();
    conn.set_read_timeout(Some(Duration::from_secs(15))).ok();
    let mut reader = BufReader::new(conn.try_clone()?);
    loop {
        let mut request_line = String::new();
        if reader.read_line(&mut request_line)? == 0 {
            return Ok(());
        }
        let mut range: Option<(u64, Option<u64>)> = None;
        let mut keep_alive = request_line.contains("HTTP/1.1");
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            let lower = line.to_ascii_lowercase();
            if let Some(v) = lower.strip_prefix("range:") {
                if let Some(spec) = v.trim().strip_prefix("bytes=") {
                    let (a, b) = spec.split_once('-').unwrap_or((spec, ""));
                    if let Ok(a) = a.trim().parse::<u64>() {
                        range = Some((a, b.trim().parse::<u64>().ok()));
                    }
                }
            } else if let Some(v) = lower.strip_prefix("connection:") {
                if v.contains("close") {
                    keep_alive = false;
                } else if v.contains("keep-alive") {
                    keep_alive = true;
                }
            }
        }
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or("");
        let path = parts.next().unwrap_or("");
        let Some(p) = proxy() else { return Ok(()) };
        if crate::perf::on() {
            eprintln!("[proxy] {method} {path} range={range:?}");
        }
        let lookup = |rest: &str| -> Option<String> {
            let id: u64 = rest.split('?').next()?.parse().ok()?;
            p.table.lock().get_url(id)
        };
        if let Some(rest) = path.strip_prefix("/h/") {
            let query = rest.split_once('?').map(|q| q.1).unwrap_or("");
            let param = |k: &str| query.split('&').find_map(|kv| kv.strip_prefix(k).and_then(|v| v.strip_prefix('=')));
            let max = param("max").and_then(|m| m.parse().ok()).unwrap_or(0);
            let audio = param("audio").map(crate::api::http::urldecode);
            let again = match lookup(rest) {
                Some(url) => serve_playlist(&mut conn, p, &url, max, audio.as_deref(), keep_alive)?,
                None => {
                    conn.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
                    false
                }
            };
            if !again {
                return Ok(());
            }
            continue;
        }
        if let Some(rest) = path.strip_prefix("/p/") {
            let again = match lookup(rest) {
                Some(url) => serve_pass(&mut conn, &url, range, method == "HEAD", keep_alive)?,
                None => {
                    conn.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
                    false
                }
            };
            if !again {
                return Ok(());
            }
            continue;
        }
        let id: Option<u64> = path.strip_prefix("/s/").and_then(|s| s.parse().ok());
        let entry = id.and_then(|id| p.table.lock().get_stream(id));
        let Some((url, mut len, mime)) = entry else {
            conn.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
            return Ok(());
        };
        if len.is_none() {
            len = probe_len(&url);
            if let (Some(id), Some(l)) = (id, len) {
                p.table.lock().set_len(id, l);
            }
        }
        let Some(total) = len else {
            conn.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
            return Ok(());
        };
        if total == 0 {
            conn.write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
            return Ok(());
        }
        let (start, end) = match range {
            Some((a, b)) => (a.min(total), b.unwrap_or(total - 1).min(total - 1)),
            None => (0, total - 1),
        };
        if start >= total || end < start {
            let h = format!("HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            conn.write_all(h.as_bytes())?;
            return Ok(());
        }
        let body_len = end - start + 1;
        // the first chunk is asked for before answering: a range YouTube keeps refusing reaches
        // mpv as an HTTP error (so the player falls back), not as a 206 cut off before its body
        let mut next = None;
        if method != "HEAD" {
            let first_end = start.saturating_add(FIRST_CHUNK - 1).min(end);
            match fetch_range_retrying(&url, start, first_end) {
                Some(r) => next = Some((start, r)),
                None => {
                    conn.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
                    return Ok(());
                }
            }
        }
        let head = if range.is_some() {
            format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Type: {mime}\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {body_len}\r\nConnection: close\r\n\r\n"
            )
        } else {
            format!("HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nAccept-Ranges: bytes\r\nContent-Length: {body_len}\r\nConnection: close\r\n\r\n")
        };
        conn.write_all(head.as_bytes())?;
        if method == "HEAD" {
            return Ok(());
        }
        let mut pos = start;
        let mut first = true;
        let mut stalls = 0;
        let mut buf = vec![0u8; 64 * 1024];
        // the next chunk's request, started while this one is forwarded: each chunk is a new
        // request to YouTube, and waiting for its first byte only after the previous body
        // left a gap that a 2x 1080p60 stream could not afford
        let mut upcoming: Option<(u64, std::thread::JoinHandle<RangeResponse>)> = None;
        while pos <= end {
            let size = if first { FIRST_CHUNK } else { CHUNK };
            first = false;
            let chunk_end = pos.saturating_add(size - 1).min(end);
            // fetched before the head, prefetched while the previous chunk was forwarded, or now
            let resp = next
                .take()
                .filter(|(at, _)| *at == pos)
                .map(|(_, r)| r)
                .or_else(|| {
                    let (at, task) = upcoming.take().filter(|(at, _)| *at == pos)?;
                    range_ok(task.join().ok()?, at, chunk_end)
                })
                .or_else(|| fetch_range_retrying(&url, pos, chunk_end));
            let Some(r) = resp else { return Ok(()) };
            if r.status().as_u16() == 206 && chunk_end < end {
                let (next, stop) = (chunk_end + 1, chunk_end.saturating_add(CHUNK).min(end));
                let url = url.clone();
                upcoming = std::thread::Builder::new()
                    .name("proxy-prefetch".into())
                    .spawn(move || fetch_range(&url, next, stop))
                    .ok()
                    .map(|task| (next, task));
            }
            let mut body = r.into_body().into_reader();
            loop {
                let n = match body.read(&mut buf) {
                    Ok(n) => n,
                    Err(e) => {
                        if crate::perf::on() {
                            eprintln!("[proxy] upstream read error at {pos}: {e}");
                        }
                        break;
                    }
                };
                if n == 0 {
                    break;
                }
                // a write error means mpv closed the connection (e.g. it seeked)
                if let Err(e) = conn.write_all(&buf[..n]) {
                    if crate::perf::on() {
                        eprintln!("[proxy] client closed at {pos}: {e}");
                    }
                    return Err(e);
                }
                pos += n as u64;
            }
            if pos <= chunk_end {
                // upstream ended early; retry from where we are (but don't spin forever)
                stalls += 1;
                if stalls > 5 {
                    return Ok(());
                }
            }
        }
        return conn.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serializes tests that share the process-wide `OPENING` cache so concurrent
    /// `prefetch_opening` calls cannot reset another test's active generation mid-assertion.
    fn opening_test_lock() -> parking_lot::MutexGuard<'static, ()> {
        static L: Mutex<()> = Mutex::new(());
        L.lock()
    }

    /// Puts a ready copy of `url` in the current opening generation, as a finished download would.
    fn put_opening(url: &str, body: &[u8]) {
        let generation = OPENING.lock().get_or_insert_with(Opening::default).generation;
        let tok = claim(generation, url).expect("claim opening slot");
        finish(generation, tok, url, Some((body.to_vec(), "video/mp4".into())));
    }

    #[::core::prelude::v1::test]
    fn opening_copies_are_single_use_and_wait_for_downloads() {
        let _lock = opening_test_lock();
        put_opening("https://example.test/opening-ready.m4s", b"SEG");
        let (body, mime) = take_opening("https://example.test/opening-ready.m4s").expect("ready copy");
        assert_eq!((body.as_slice(), mime.as_str()), (&b"SEG"[..], "video/mp4"));
        assert!(take_opening("https://example.test/opening-ready.m4s").is_none(), "freed once taken");
        assert!(take_opening("https://example.test/opening-never-claimed.m4s").is_none());

        // mpv's request waits for a download still running instead of fetching it again
        let url = "https://example.test/opening-pending.m4s";
        let generation = OPENING.lock().as_ref().unwrap().generation;
        let tok = claim(generation, url).expect("first claim succeeds");
        assert!(claim(generation, url).is_none(), "one download per URL");
        let waiter = std::thread::spawn(move || take_opening(url));
        std::thread::sleep(Duration::from_millis(50));
        finish(generation, tok, url, Some((b"LATE".to_vec(), "video/mp4".into())));
        assert_eq!(waiter.join().unwrap().map(|b| b.0), Some(b"LATE".to_vec()));

        // a failed download sends mpv upstream at once; a stale generation's download is dropped
        let failed = "https://example.test/opening-failed.m4s";
        let tok_f = claim(generation, failed).expect("claim failed slot");
        finish(generation, tok_f, failed, None);
        assert!(take_opening(failed).is_none());
        finish(generation + 1000, 999999, "https://example.test/opening-stale.m4s", Some((b"OLD".to_vec(), "video/mp4".into())));
        assert!(take_opening("https://example.test/opening-stale.m4s").is_none());
    }

    #[::core::prelude::v1::test]
    fn opening_copies_stay_within_the_limit() {
        let _lock = opening_test_lock();
        let generation = OPENING.lock().get_or_insert_with(Opening::default).generation;
        let url = "https://example.test/opening-too-big.m4s";
        let tok = claim(generation, url).expect("claim big slot");
        finish(generation, tok, url, Some((vec![0; OPENING_LIMIT + 1], "video/mp4".into())));
        assert!(take_opening(url).is_none(), "a copy over the limit is not kept");
    }

    #[::core::prelude::v1::test]
    fn opening_media_takes_init_first_segment_and_those_from_the_start() {
        let media = "\
#EXTM3U
#EXT-X-MAP:URI=\"https://cdn.test/init.mp4\"
#EXTINF:5.0,
https://cdn.test/seg0.m4s
#EXTINF:5.0,
https://cdn.test/seg1.m4s
#EXTINF:5.0,
https://cdn.test/seg2.m4s
#EXTINF:5.0,
https://cdn.test/seg3.m4s
#EXTINF:5.0,
https://cdn.test/seg4.m4s
#EXTINF:5.0,
https://cdn.test/seg5.m4s
#EXT-X-ENDLIST
";
        let seg = |n: &[u8]| -> Vec<String> {
            std::iter::once("https://cdn.test/init.mp4".to_string()).chain(n.iter().map(|i| format!("https://cdn.test/seg{i}.m4s"))).collect()
        };
        assert_eq!(opening_media(media, 0.0), seg(&[0, 1, 2]));
        // resuming at 12 s: the first segment (format probe), then the one holding 12 s and the next two
        assert_eq!(opening_media(media, 12.0), seg(&[0, 2, 3, 4]));
        // a segment ending exactly at the start isn't played
        assert_eq!(opening_media(media, 10.0), seg(&[0, 2, 3, 4]));
        assert_eq!(opening_media(media, 28.0), seg(&[0, 5]), "past the end: only what exists");
        assert!(opening_media("#EXTM3U\n#EXT-X-ENDLIST\n", 0.0).is_empty());
        assert_eq!(opening_media_n(media, 0.0, WARM_SEGMENTS), seg(&[0]), "warm preload takes init + first segment only");
        assert_eq!(opening_media_n(media, 12.0, WARM_SEGMENTS), seg(&[0, 2]), "warm resume keeps first segment + resume segment");
        assert!(opening_media_n(media, 0.0, 0).is_empty());
    }

    #[::core::prelude::v1::test]
    fn warm_cache_survives_opening_and_evicts_lru_within_limit() {
        let mut o = Opening::default();
        let u1 = "https://example.test/warm-sub-1.m4s";
        let u2 = "https://example.test/warm-sub-2.m4s";
        let u_inflight = "https://example.test/warm-inflight.m4s";
        let active_old = "https://example.test/active-old.m4s";

        let t1 = o.claim_warm_slot(u1).expect("claim u1");
        assert!(o.claim_warm_slot(u1).is_none(), "warm claim deduplicates");
        assert!(o.finish_warm_slot(t1, u1, Some((b"SUB1".to_vec(), "video/mp4".into()))));
        let t2 = o.claim_warm_slot(u2).expect("claim u2");
        assert!(o.finish_warm_slot(t2, u2, Some((b"SUB2".to_vec(), "video/mp4".into()))));
        let t_inf = o.claim_warm_slot(u_inflight).expect("claim inflight");
        assert_eq!(o.bytes, 8);

        let (gen1, _) = o.begin_opening();
        let t_old = o.claim_active(gen1, active_old).expect("claim active_old");
        o.finish_active(gen1, t_old, active_old, Some((b"OLDACT".to_vec(), "video/mp4".into())));
        assert_eq!(o.bytes, 14);

        // Starting a new opening drops old active slots but keeps warm subscription preloads.
        let (gen2, dropped) = o.begin_opening();
        assert_eq!(dropped, 6);
        assert_eq!(o.bytes, 8);
        assert!(o.take_ready(active_old).is_none(), "stale active slot dropped");

        // Claiming an already-warmed URL promotes it to active without re-downloading.
        assert!(o.claim_active(gen2, u1).is_none(), "already warm: promoted without re-download");
        assert!(o.claim_active(gen2, u_inflight).is_none(), "in-flight warm promoted to active");
        assert!(o.finish_warm_slot(t_inf, u_inflight, Some((b"FLY".to_vec(), "video/mp4".into()))));
        assert_eq!(o.take_ready(u1).map(|b| b.0), Some(b"SUB1".to_vec()));
        assert_eq!(o.take_ready(u2).map(|b| b.0), Some(b"SUB2".to_vec()));
        assert_eq!(o.take_ready(u_inflight).map(|b| b.0), Some(b"FLY".to_vec()));
        assert_eq!(o.bytes, 0);

        // LRU eviction: oldest warm entry is evicted when adding entries beyond OPENING_LIMIT.
        let half = OPENING_LIMIT / 2 + 1024;
        let big1 = "https://example.test/warm-big-1.m4s";
        let big2 = "https://example.test/warm-big-2.m4s";
        let tb1 = o.claim_warm_slot(big1).expect("claim big1");
        assert!(o.finish_warm_slot(tb1, big1, Some((vec![1u8; half], "video/mp4".into()))));
        let tb2 = o.claim_warm_slot(big2).expect("claim big2");
        assert!(o.finish_warm_slot(tb2, big2, Some((vec![2u8; half], "video/mp4".into()))));
        assert!(o.take_ready(big1).is_none(), "oldest warm entry evicted to stay under OPENING_LIMIT");
        assert_eq!(o.bytes, half);
        assert_eq!(o.take_ready(big2).map(|b| b.0.len()), Some(half));
        assert_eq!(o.bytes, 0);

        // Active entry is never evicted to make room for a warm entry.
        let act_big = "https://example.test/act-big.m4s";
        let warm_over = "https://example.test/warm-over.m4s";
        let ta = o.claim_active(gen2, act_big).expect("claim act_big");
        o.finish_active(gen2, ta, act_big, Some((vec![9u8; half], "video/mp4".into())));
        let tw = o.claim_warm_slot(warm_over).expect("claim warm_over");
        assert!(!o.finish_warm_slot(tw, warm_over, Some((vec![8u8; half], "video/mp4".into()))));
        assert!(o.take_ready(warm_over).is_none(), "warm entry rejected rather than evicting active opening");
        assert_eq!(o.take_ready(act_big).map(|b| b.0.len()), Some(half));
        assert_eq!(o.bytes, 0);
    }

    #[::core::prelude::v1::test]
    fn stale_warm_completion_never_clobbers_newer_slot_or_leaks_bytes() {
        let mut o = Opening::default();
        let u = "https://example.test/race-seg0.m4s";

        // 1) Warm fetch claims slot; active load gen 1 promotes it; active load gen 2 drops gen 1
        //    and starts a fresh download for the same URL.
        let warm_tok = o.claim_warm_slot(u).expect("warm claim");
        let (gen1, _) = o.begin_opening();
        assert!(o.claim_active(gen1, u).is_none(), "promoted in-flight warm");
        let (gen2, _) = o.begin_opening();
        let act_tok = o.claim_active(gen2, u).expect("gen2 fresh claim after gen1 dropped");

        // 2) Stale warm fetch fails while gen2 is still Pending -> must NOT overwrite gen2's Pending with Failed.
        assert!(!o.finish_warm_slot(warm_tok, u, None));
        assert!(matches!(o.slots.get(u), Some(Slot::Pending { token, .. }) if *token == act_tok));

        // 3) Gen2 finishes with 1000 bytes -> Ready(1000), bytes == 1000.
        o.finish_active(gen2, act_tok, u, Some((vec![7u8; 1000], "video/mp4".into())));
        assert_eq!(o.bytes, 1000);

        // 4) Stale warm fetch finishes with None OR Some -> must NOT clobber Ready or inflate bytes.
        assert!(!o.finish_warm_slot(warm_tok, u, None));
        assert_eq!(o.bytes, 1000);
        assert!(!o.finish_warm_slot(warm_tok, u, Some((vec![3u8; 500], "video/mp4".into()))));
        assert_eq!(o.bytes, 1000);

        // 5) Taking Ready yields gen2's exact payload and drops bytes cleanly back to 0.
        let body = o.take_ready(u).expect("gen2 ready body intact");
        assert_eq!(body.0, vec![7u8; 1000]);
        assert_eq!(o.bytes, 0);

        // 6) If a promoted warm fetch completes after its gen was dropped AND nobody else re-claimed,
        //    a successful body can still populate the warm cache, while a failure leaves no Failed scar.
        let u2 = "https://example.test/race-seg1.m4s";
        let wt2 = o.claim_warm_slot(u2).expect("warm claim u2");
        let (gen3, _) = o.begin_opening();
        assert!(o.claim_active(gen3, u2).is_none());
        let (_gen4, _) = o.begin_opening();
        assert!(o.finish_warm_slot(wt2, u2, Some((b"SAVED".to_vec(), "video/mp4".into()))));
        assert_eq!(o.bytes, 5);
        assert_eq!(o.take_ready(u2).map(|b| b.0), Some(b"SAVED".to_vec()));
        assert_eq!(o.bytes, 0);
    }

    #[::core::prelude::v1::test]
    fn picks_master_variant_and_audio() {
        let master = "\
#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a1\",NAME=\"English\",DEFAULT=YES,URI=\"https://cdn.test/en.m3u8\"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a1\",NAME=\"Spanish (original)\",DEFAULT=NO,URI=\"https://cdn.test/es.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720,CODECS=\"avc1.4d401f\",AUDIO=\"a1\"
https://cdn.test/720.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080,CODECS=\"av01.0.08M.08\",AUDIO=\"a1\"
https://cdn.test/1080.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=12000000,RESOLUTION=3840x2160,CODECS=\"av01.0.12M.08\",AUDIO=\"a1\"
https://cdn.test/2160.m3u8
";
        let (v, a) = pick_master_urls(master, 1080, None);
        assert_eq!(v.as_deref(), Some("https://cdn.test/1080.m3u8"));
        assert_eq!(a.as_deref(), Some("https://cdn.test/es.m3u8"));
    }

    #[::core::prelude::v1::test]
    fn playlist_cache_stores_and_retrieves() {
        let url = "https://cdn.test/unit-master.m3u8";
        cache_playlist(url, "#EXTM3U\n#EXT-X-ENDLIST\n".into());
        assert_eq!(playlist_cache_get(url).as_deref(), Some("#EXTM3U\n#EXT-X-ENDLIST\n"));
    }

    #[::core::prelude::v1::test]
    fn loopback_proxy_serves_cached_hls_and_segment_over_keep_alive() {
        let _lock = opening_test_lock();
        let master_url = "https://cdn.test/keepalive-master.m3u8";
        let media_url = "https://cdn.test/keepalive-1080.m3u8";
        let seg_url = "https://cdn.test/keepalive-seg0.m4s";
        let master = format!(
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=4000000,RESOLUTION=1920x1080,CODECS=\"av01.0.08M.08\"\n{media_url}\n"
        );
        let media = format!("#EXTM3U\n#EXTINF:4.0,\n{seg_url}\n#EXT-X-ENDLIST\n");
        cache_playlist(master_url, master);
        cache_playlist(media_url, media);
        put_opening(seg_url, b"FAKE_MP4_SEG");

        let local_master = local_hls(master_url, 1080, None);
        let rest = local_master.strip_prefix("http://127.0.0.1:").expect("local proxy url");
        let (port_str, path) = rest.split_once('/').expect("port and path");
        let port: u16 = port_str.parse().unwrap();

        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect proxy");
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();

        fn read_http_response(reader: &mut BufReader<TcpStream>) -> (String, Vec<u8>) {
            let mut headers = String::new();
            let mut content_len = 0usize;
            loop {
                let mut line = String::new();
                let n = reader.read_line(&mut line).unwrap();
                assert!(n > 0, "unexpected EOF reading headers");
                if line == "\r\n" || line == "\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_len = v.trim().parse().unwrap();
                }
                headers.push_str(&line);
            }
            let mut body = vec![0u8; content_len];
            reader.read_exact(&mut body).unwrap();
            (headers, body)
        }

        let mut reader = BufReader::new(stream.try_clone().unwrap());

        // Request 1: master playlist over keep-alive
        let req1 = format!("GET /{path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: keep-alive\r\n\r\n");
        stream.write_all(req1.as_bytes()).unwrap();
        let (h1, b1) = read_http_response(&mut reader);
        assert!(h1.starts_with("HTTP/1.1 200 OK"), "{h1}");
        assert!(h1.to_ascii_lowercase().contains("connection: keep-alive"), "{h1}");
        let master_body = String::from_utf8(b1).unwrap();
        let local_media = master_body.lines().find(|l| l.starts_with("http://127.0.0.1:")).expect("rewritten media url");
        let media_path = local_media.split_once(&format!(":{port}")).unwrap().1;

        // Request 2 on the SAME TCP socket: media playlist
        let req2 = format!("GET {media_path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: keep-alive\r\n\r\n");
        stream.write_all(req2.as_bytes()).unwrap();
        let (h2, b2) = read_http_response(&mut reader);
        assert!(h2.starts_with("HTTP/1.1 200 OK"), "{h2}");
        let media_body = String::from_utf8(b2).unwrap();
        let local_seg = media_body.lines().find(|l| l.starts_with("http://127.0.0.1:")).expect("rewritten seg url");
        let seg_path = local_seg.split_once(&format!(":{port}")).unwrap().1;

        // Request 3 on the SAME TCP socket: prefetched segment (served from memory and freed)
        let req3 = format!("GET {seg_path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        stream.write_all(req3.as_bytes()).unwrap();
        let (h3, b3) = read_http_response(&mut reader);
        assert!(h3.starts_with("HTTP/1.1 200 OK"), "{h3}");
        assert_eq!(b3, b"FAKE_MP4_SEG");
        assert!(take_opening(seg_url).is_none(), "single-use segment must be freed after serving");
    }

    #[::core::prelude::v1::test]
    fn prefetch_warm_serves_playlists_and_first_segments_with_zero_upstream_hits_on_play() {
        let _lock = opening_test_lock();
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let up_addr = upstream.local_addr().unwrap();
        let base = format!("http://{up_addr}");
        let master = format!(
            "#EXTM3U\n\
             #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a1\",NAME=\"Original\",DEFAULT=YES,URI=\"{base}/audio.m3u8\"\n\
             #EXT-X-STREAM-INF:BANDWIDTH=4000000,RESOLUTION=1920x1080,CODECS=\"av01.0.08M.08\",AUDIO=\"a1\"\n\
             {base}/video.m3u8\n"
        );
        let video_pl = format!(
            "#EXTM3U\n#EXT-X-MAP:URI=\"{base}/v-init.mp4\"\n#EXTINF:5.0,\n{base}/v-seg0.m4s\n#EXTINF:5.0,\n{base}/v-seg1.m4s\n#EXT-X-ENDLIST\n"
        );
        let audio_pl = format!(
            "#EXTM3U\n#EXT-X-MAP:URI=\"{base}/a-init.mp4\"\n#EXTINF:5.0,\n{base}/a-seg0.m4s\n#EXTINF:5.0,\n{base}/a-seg1.m4s\n#EXT-X-ENDLIST\n"
        );

        let stop = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(AtomicUsize::new(0));
        let stop2 = stop.clone();
        let hits2 = hits.clone();
        let (m2, v2, a2) = (master.clone(), video_pl.clone(), audio_pl.clone());
        upstream.set_nonblocking(true).unwrap();
        let srv = std::thread::spawn(move || {
            while !stop2.load(Ordering::Relaxed) {
                match upstream.accept() {
                    Ok((mut sock, _)) => {
                        sock.set_nonblocking(false).unwrap();
                        sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                        let mut reader = BufReader::new(sock.try_clone().unwrap());
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            continue;
                        }
                        loop {
                            let mut h = String::new();
                            if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                                break;
                            }
                        }
                        hits2.fetch_add(1, Ordering::SeqCst);
                        let path = line.split_whitespace().nth(1).unwrap_or("");
                        let (ct, body): (&str, &[u8]) = match path {
                            "/master.m3u8" => ("application/vnd.apple.mpegurl", m2.as_bytes()),
                            "/video.m3u8" => ("application/vnd.apple.mpegurl", v2.as_bytes()),
                            "/audio.m3u8" => ("application/vnd.apple.mpegurl", a2.as_bytes()),
                            "/v-init.mp4" => ("video/mp4", b"VINIT"),
                            "/v-seg0.m4s" => ("video/mp4", b"VSEG0"),
                            "/a-init.mp4" => ("audio/mp4", b"AINIT"),
                            "/a-seg0.m4s" => ("audio/mp4", b"ASEG0"),
                            _ => ("text/plain", b"UNEXPECTED"),
                        };
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = sock.write_all(head.as_bytes());
                        let _ = sock.write_all(body);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        // Preload via prefetch_warm, then shut down the upstream server completely.
        let master_url = format!("{base}/master.m3u8");
        assert!(prefetch_warm(&master_url, 1080, None, 0.0, false));
        let warm_hits = hits.load(Ordering::SeqCst);
        assert_eq!(warm_hits, 7, "master + 2 rendition playlists + 2 inits + 2 opening segments");
        stop.store(true, Ordering::Relaxed);
        srv.join().unwrap();

        // Now playback opens through the local proxy with upstream OFFLINE:
        // every single master/rendition playlist and init+seg0 must be served 200 OK from RAM.
        let get = |url: &str| -> String {
            let rest = url.strip_prefix("http://127.0.0.1:").unwrap();
            let (port_str, path) = rest.split_once('/').unwrap();
            let mut s = TcpStream::connect(("127.0.0.1", port_str.parse::<u16>().unwrap())).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            write!(s, "GET /{path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").unwrap();
            let mut resp = Vec::new();
            s.read_to_end(&mut resp).unwrap();
            let resp_s = String::from_utf8(resp).unwrap();
            assert!(resp_s.starts_with("HTTP/1.1 200 OK"), "expected 200 from RAM for {url}, got: {resp_s}");
            resp_s.split_once("\r\n\r\n").unwrap().1.to_string()
        };

        let master_body = get(&local_hls(&master_url, 1080, None));
        let audio_local = master_body
            .lines()
            .find(|l| l.starts_with("#EXT-X-MEDIA"))
            .and_then(|l| hls_attr(l, "URI"))
            .expect("rewritten audio playlist");
        let video_local = master_body
            .lines()
            .find(|l| l.starts_with("http://127.0.0.1:"))
            .expect("rewritten video playlist");

        let v_body = get(video_local);
        let a_body = get(&audio_local);
        let v_init = v_body.lines().find(|l| l.starts_with("#EXT-X-MAP")).and_then(|l| hls_attr(l, "URI")).unwrap();
        let v_seg0 = v_body.lines().find(|l| l.starts_with("http://127.0.0.1:")).unwrap();
        let a_init = a_body.lines().find(|l| l.starts_with("#EXT-X-MAP")).and_then(|l| hls_attr(l, "URI")).unwrap();
        let a_seg0 = a_body.lines().find(|l| l.starts_with("http://127.0.0.1:")).unwrap();

        assert_eq!(get(&v_init), "VINIT");
        assert_eq!(get(v_seg0), "VSEG0");
        assert_eq!(get(&a_init), "AINIT");
        assert_eq!(get(a_seg0), "ASEG0");
        assert_eq!(hits.load(Ordering::SeqCst), warm_hits, "zero upstream requests during playback start");
    }

    #[::core::prelude::v1::test]
    fn inflight_warm_promoted_by_prefetch_opening_serves_without_duplicate_fetch() {
        let _lock = opening_test_lock();
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let up_addr = upstream.local_addr().unwrap();
        let base = format!("http://{up_addr}");
        let master = format!(
            "#EXTM3U\n\
             #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a1\",NAME=\"Original\",DEFAULT=YES,URI=\"{base}/audio.m3u8\"\n\
             #EXT-X-STREAM-INF:BANDWIDTH=4000000,RESOLUTION=1920x1080,CODECS=\"av01.0.08M.08\",AUDIO=\"a1\"\n\
             {base}/video.m3u8\n"
        );
        let video_pl = format!(
            "#EXTM3U\n#EXT-X-MAP:URI=\"{base}/v-init.mp4\"\n#EXTINF:5.0,\n{base}/v-seg0.m4s\n#EXTINF:5.0,\n{base}/v-seg1.m4s\n#EXT-X-ENDLIST\n"
        );
        let audio_pl = format!(
            "#EXTM3U\n#EXT-X-MAP:URI=\"{base}/a-init.mp4\"\n#EXTINF:5.0,\n{base}/a-seg0.m4s\n#EXT-X-ENDLIST\n"
        );

        let stop = Arc::new(AtomicBool::new(false));
        let seg0_hits = Arc::new(AtomicUsize::new(0));
        let seg0_started = Arc::new(AtomicBool::new(false));
        let release_seg0 = Arc::new(AtomicBool::new(false));
        let (stop2, seg0_hits2, seg0_started2, release_seg02) =
            (stop.clone(), seg0_hits.clone(), seg0_started.clone(), release_seg0.clone());
        let (m2, v2, a2) = (master.clone(), video_pl.clone(), audio_pl.clone());
        upstream.set_nonblocking(true).unwrap();
        let srv = std::thread::spawn(move || {
            let mut handlers = Vec::new();
            while !stop2.load(Ordering::Relaxed) {
                match upstream.accept() {
                    Ok((mut sock, _)) => {
                        let (m, v, a) = (m2.clone(), v2.clone(), a2.clone());
                        let (sh, ss, rs) = (seg0_hits2.clone(), seg0_started2.clone(), release_seg02.clone());
                        handlers.push(std::thread::spawn(move || {
                            sock.set_nonblocking(false).unwrap();
                            sock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                            let mut reader = BufReader::new(sock.try_clone().unwrap());
                            let mut line = String::new();
                            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                                return;
                            }
                            loop {
                                let mut h = String::new();
                                if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                                    break;
                                }
                            }
                            let path = line.split_whitespace().nth(1).unwrap_or("");
                            if path == "/v-seg0.m4s" {
                                sh.fetch_add(1, Ordering::SeqCst);
                                ss.store(true, Ordering::SeqCst);
                                let deadline = Instant::now() + Duration::from_secs(3);
                                while !rs.load(Ordering::SeqCst) && Instant::now() < deadline {
                                    std::thread::sleep(Duration::from_millis(5));
                                }
                            }
                            let (ct, body): (&str, &[u8]) = match path {
                                "/master.m3u8" => ("application/vnd.apple.mpegurl", m.as_bytes()),
                                "/video.m3u8" => ("application/vnd.apple.mpegurl", v.as_bytes()),
                                "/audio.m3u8" => ("application/vnd.apple.mpegurl", a.as_bytes()),
                                "/v-init.mp4" => ("video/mp4", b"VINIT"),
                                "/v-seg0.m4s" => ("video/mp4", b"VSEG0-DELAYED"),
                                "/v-seg1.m4s" => ("video/mp4", b"VSEG1"),
                                "/a-init.mp4" => ("audio/mp4", b"AINIT"),
                                "/a-seg0.m4s" => ("audio/mp4", b"ASEG0"),
                                _ => ("text/plain", b"UNEXPECTED"),
                            };
                            let head = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = sock.write_all(head.as_bytes());
                            let _ = sock.write_all(body);
                        }));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
            for h in handlers {
                let _ = h.join();
            }
        });

        // Start warm preload on a background thread; wait until /v-seg0.m4s is mid-flight (Slot::Pending).
        let master_url = format!("{base}/master.m3u8");
        let m_bg = master_url.clone();
        let warm_thread = std::thread::spawn(move || prefetch_warm(&m_bg, 1080, None, 0.0, false));
        let deadline = Instant::now() + Duration::from_secs(3);
        while !seg0_started.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(seg0_started.load(Ordering::SeqCst), "warm preload should have started /v-seg0.m4s");

        // User clicks video while /v-seg0.m4s is still Pending: prefetch_opening promotes it instead of re-fetching.
        prefetch_opening(&master_url, 1080, None, 0.0, false);
        std::thread::sleep(Duration::from_millis(40));

        // Now a proxy consumer waits on /v-seg0.m4s via take_opening while we release the upstream response.
        let seg0_url = format!("{base}/v-seg0.m4s");
        let seg0_url2 = seg0_url.clone();
        let consumer = std::thread::spawn(move || take_opening(&seg0_url2));
        std::thread::sleep(Duration::from_millis(30));
        release_seg0.store(true, Ordering::SeqCst);

        let body = consumer.join().unwrap().expect("take_opening receives promoted in-flight segment");
        assert_eq!(body.0, b"VSEG0-DELAYED");
        assert!(warm_thread.join().unwrap(), "prefetch_warm completes cleanly");
        assert_eq!(seg0_hits.load(Ordering::SeqCst), 1, "promoted in-flight segment must NOT be downloaded twice");

        stop.store(true, Ordering::Relaxed);
        srv.join().unwrap();
    }
}

#[cfg(test)]
mod range_prefetch_tests {
    use super::*;

    fn request(socket: &TcpStream) -> String {
        socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut reader = BufReader::new(socket);
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut request).unwrap(), 0);
        }
        request.to_ascii_lowercase()
    }

    fn accept_within(listener: &TcpListener, secs: u64) -> Option<TcpStream> {
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            match listener.accept() {
                Ok((socket, _)) => {
                    socket.set_nonblocking(false).unwrap();
                    return Some(socket);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => return None,
            }
        }
    }

    #[test]
    fn requests_the_next_range_before_the_first_body_finishes() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let total = FIRST_CHUNK + 3;
        let p = proxy().unwrap();
        let url = format!("http://{}/data", upstream.local_addr().unwrap());
        let id = register(p, &url, Some(total), "application/octet-stream");
        let server = std::thread::spawn(move || {
            let mut first = accept_within(&upstream, 5).expect("the proxy never asked upstream for the first range");
            assert!(request(&first).contains(&format!("range: bytes=0-{}", FIRST_CHUNK - 1)));
            write!(first, "HTTP/1.1 206 Partial Content\r\nContent-Length: {FIRST_CHUNK}\r\nConnection: close\r\n\r\n").unwrap();
            // the second request must arrive while the first body is still unsent
            let Some(mut second) = accept_within(&upstream, 3) else { return false };
            assert!(request(&second).contains(&format!("range: bytes={FIRST_CHUNK}-{}", total - 1)));
            second.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 3\r\nConnection: close\r\n\r\nend").unwrap();
            first.write_all(&vec![b'a'; FIRST_CHUNK as usize]).unwrap();
            true
        });
        let mut client = TcpStream::connect(("127.0.0.1", p.port)).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(client, "GET /s/{id} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
        let mut result = Vec::new();
        let read = client.read_to_end(&mut result);
        assert!(server.join().unwrap(), "the next request started only after the first body");
        read.unwrap();
        let body = result.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        assert_eq!(result.len() - body, total as usize);
        assert!(result[body..body + FIRST_CHUNK as usize].iter().all(|&b| b == b'a'));
        assert!(result.ends_with(b"end"));
    }

    #[test]
    fn a_segment_cut_off_upstream_resumes_from_the_byte_it_reached() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let p = proxy().unwrap();
        let url = format!("http://{}/seg", upstream.local_addr().unwrap());
        let id = register(p, &url, None, PASS);
        let server = std::thread::spawn(move || {
            let (mut first, _) = upstream.accept().unwrap();
            let req = request(&first);
            assert!(!req.contains("range:"), "{req}");
            // promise 10 bytes, send 5, then drop the connection
            first.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nhello").unwrap();
            drop(first);
            let (mut second, _) = upstream.accept().unwrap();
            let req = request(&second);
            second.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 5\r\nConnection: close\r\n\r\nworld").unwrap();
            req
        });
        let mut client = TcpStream::connect(("127.0.0.1", p.port)).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(client, "GET /p/{id} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
        let mut result = Vec::new();
        client.read_to_end(&mut result).unwrap();
        assert!(server.join().unwrap().contains("range: bytes=5-9"), "a bounded range from the byte reached");
        assert!(result.starts_with(b"HTTP/1.1 200 OK"), "{}", String::from_utf8_lossy(&result));
        assert!(result.ends_with(b"\r\n\r\nhelloworld"), "{}", String::from_utf8_lossy(&result));
    }

    #[test]
    fn retries_transient_403_and_returns_502_when_upstream_keeps_refusing() {
        // Case 1: two 403 replies followed by 206 must deliver the 206 body cleanly.
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let p = proxy().unwrap();
        let url = format!("http://{}/retry", upstream.local_addr().unwrap());
        let id = register(p, &url, Some(5), "video/mp4");
        let srv = std::thread::spawn(move || {
            for attempt in 0..3 {
                let mut sock = accept_within(&upstream, 3).expect("upstream connection");
                let _ = request(&sock);
                if attempt < 2 {
                    sock.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                } else {
                    sock.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello").unwrap();
                }
            }
        });
        let mut client = TcpStream::connect(("127.0.0.1", p.port)).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(client, "GET /s/{id} HTTP/1.1\r\nHost: localhost\r\nRange: bytes=0-4\r\nConnection: close\r\n\r\n").unwrap();
        let mut out = Vec::new();
        client.read_to_end(&mut out).unwrap();
        srv.join().unwrap();
        let out_s = String::from_utf8(out).unwrap();
        assert!(out_s.starts_with("HTTP/1.1 206 Partial Content"), "{out_s}");
        assert!(out_s.ends_with("\r\n\r\nhello"), "{out_s}");

        // Case 2: persistent 403 must reach mpv as 502 (never a truncated 206).
        let upstream2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let url2 = format!("http://{}/deny", upstream2.local_addr().unwrap());
        let id2 = register(p, &url2, Some(5), "video/mp4");
        let srv2 = std::thread::spawn(move || {
            for _ in 0..=RANGE_RETRY_MS.len() {
                let Some(mut sock) = accept_within(&upstream2, 3) else { break };
                let _ = request(&sock);
                sock.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            }
        });
        let mut client2 = TcpStream::connect(("127.0.0.1", p.port)).unwrap();
        client2.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(client2, "GET /s/{id2} HTTP/1.1\r\nHost: localhost\r\nRange: bytes=0-4\r\nConnection: close\r\n\r\n").unwrap();
        let mut out2 = Vec::new();
        client2.read_to_end(&mut out2).unwrap();
        srv2.join().unwrap();
        let out2_s = String::from_utf8(out2).unwrap();
        assert!(out2_s.starts_with("HTTP/1.1 502 Bad Gateway"), "{out2_s}");
    }

    #[test]
    fn dead_pass_upstream_redirects_with_302_to_origin_url() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let p = proxy().unwrap();
        let url = format!("http://{}/seg.m4s", upstream.local_addr().unwrap());
        let id = register(p, &url, None, PASS);
        let srv = std::thread::spawn(move || {
            for _ in 0..3 {
                let Some(mut sock) = accept_within(&upstream, 3) else { break };
                let _ = request(&sock);
                sock.write_all(b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            }
        });
        let mut client = TcpStream::connect(("127.0.0.1", p.port)).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(client, "GET /p/{id} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
        let mut out = Vec::new();
        client.read_to_end(&mut out).unwrap();
        srv.join().unwrap();
        let out_s = String::from_utf8(out).unwrap();
        assert!(out_s.starts_with("HTTP/1.1 302 Found"), "{out_s}");
        assert!(out_s.contains(&format!("Location: {url}\r\n")), "{out_s}");
    }
}

#[cfg(test)]
mod live_hls_table_tests {
    use super::*;

    fn test_proxy() -> Proxy {
        Proxy { port: 12345, table: Mutex::new(StreamTable::default()) }
    }

    #[test]
    fn live_playlist_reloads_deduplicate_and_never_evict_playlists() {
        let p = test_proxy();
        let master = "https://manifest.googlevideo.com/api/manifest/hls_variant/master.m3u8";
        let media = "https://manifest.googlevideo.com/api/manifest/hls_playlist/live720.m3u8";
        let master_id = register(&p, master, None, HLS);
        let media_id = register(&p, media, None, HLS);

        let mut reload0_seg0 = None;
        let mut reload0_seg1 = None;
        for reload in 0..50usize {
            assert_eq!(p.table.lock().get_url(media_id).as_deref(), Some(media));
            let mut playlist = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:5\n");
            for seg in reload..(reload + 720) {
                playlist.push_str("#EXTINF:5.0,\n");
                playlist.push_str(&format!("https://rr1.googlevideo.com/videoplayback/sq/{seg}/file/seg.ts\n"));
            }
            let rewritten = rewrite_playlist(&p, &playlist, 0);
            if reload == 0 {
                let mut lines = rewritten.lines().filter(|l| l.contains("/p/"));
                reload0_seg0 = lines.next().map(str::to_owned);
                reload0_seg1 = lines.next().map(str::to_owned);
            } else if reload == 1 {
                let lines: Vec<&str> = rewritten.lines().filter(|l| l.contains("/p/")).collect();
                assert_eq!(lines.len(), 720);
                assert_eq!(Some(lines[0].to_string()), reload0_seg1);
                assert_ne!(Some(lines[0].to_string()), reload0_seg0);
            }
        }

        let mut table = p.table.lock();
        assert_eq!(table.streams.len(), 771);
        let indexed: usize = table.by_key.values().map(HashMap::len).sum();
        assert_eq!(indexed, table.streams.len());
        assert_eq!(table.get_url(master_id).as_deref(), Some(master));
        assert_eq!(table.get_url(media_id).as_deref(), Some(media));
    }

    #[test]
    fn long_vod_keeps_every_segment_of_its_video_and_audio_playlists() {
        let p = test_proxy();
        let playlist = |itag: u32| {
            let mut text = String::from("#EXTM3U\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-TARGETDURATION:7\n");
            for sq in 0..11_068 {
                text.push_str(&format!("#EXTINF:5.333333,\nhttps://rr1.googlevideo.com/videoplayback/itag/{itag}/sq/{sq}/file/seg.ts\n"));
            }
            text.push_str("#EXT-X-ENDLIST\n");
            text
        };
        let video = rewrite_playlist(&p, &playlist(311), 0);
        let audio = rewrite_playlist(&p, &playlist(234), 0);
        let mut table = p.table.lock();
        for line in video.lines().chain(audio.lines()).filter(|l| l.contains("/p/")) {
            let id: u64 = line.rsplit('/').next().and_then(|n| n.parse().ok()).unwrap();
            assert!(table.get_url(id).is_some(), "segment {line} was evicted");
        }
    }

    #[test]
    fn hls_cap_evicts_least_recently_used_playlists_and_keeps_index_in_sync() {
        let p = test_proxy();
        let active = "https://manifest.googlevideo.com/api/manifest/hls_playlist/active.m3u8";
        let active_id = register(&p, active, None, HLS);
        let mut stale_ids = Vec::with_capacity(MAX_HLS_ENTRIES + 50);
        for i in 0..(MAX_HLS_ENTRIES + 50) {
            stale_ids.push(register(&p, &format!("https://manifest.googlevideo.com/api/manifest/hls_playlist/old{i}.m3u8"), None, HLS));
        }
        assert_eq!(p.table.lock().get_url(active_id).as_deref(), Some(active));
        for seg in 0..MAX_ENTRIES {
            register(&p, &format!("https://rr1.googlevideo.com/videoplayback/seg/{seg}.ts"), None, PASS);
        }
        let mut table = p.table.lock();
        assert_eq!(table.streams.values().filter(|e| e.mime == HLS).count(), MAX_HLS_ENTRIES);
        assert!(table.streams.len() <= MAX_ENTRIES);
        let indexed: usize = table.by_key.values().map(HashMap::len).sum();
        assert_eq!(indexed, table.streams.len());
        assert_eq!(table.get_url(active_id).as_deref(), Some(active));
        assert!(table.get_url(stale_ids[0]).is_none());
    }

    #[test]
    fn register_deduplicates_by_url_and_mime_and_fills_missing_length() {
        let p = test_proxy();
        let url = "https://rr1.googlevideo.com/videoplayback?id=1";
        let id_pass = register(&p, url, None, PASS);
        let id_pass_again = register(&p, url, Some(4096), PASS);
        let id_hls = register(&p, url, None, HLS);
        assert_eq!(id_pass, id_pass_again);
        assert_ne!(id_pass, id_hls);
        let mut table = p.table.lock();
        assert_eq!(table.get_stream(id_pass).map(|(_, l, _)| l), Some(Some(4096)));
    }
}
