//! Local streaming proxy for googlevideo URLs.
//!
//! YouTube refuses open-ended range requests on stream URLs (HTTP 403) and
//! throttles large single requests. mpv asks for whole files, so it talks to
//! this proxy instead, which serves mpv's (possibly open-ended) ranges by
//! fetching bounded chunks from YouTube, like yt-dlp's chunked downloader.
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const FIRST_CHUNK: u64 = 512 << 10; // small first chunk: fast start and seeks
const CHUNK: u64 = 8 << 20;

const PLAYLIST_CACHE_CAP: usize = 48;
const PLAYLIST_CACHE_TTL: Duration = Duration::from_secs(4 * 3600);
const SEGMENT_CACHE_MAX_BYTES: usize = 8 << 20; // strictly bounded 8 MiB single-use prewarm pool
const SEGMENT_MAX_ITEM_BYTES: usize = 3 << 20;
const SEGMENT_CACHE_TTL: Duration = Duration::from_secs(120);

struct CachedPlaylist {
    text: String,
    at: Instant,
}

struct CachedSegment {
    content_type: String,
    data: Vec<u8>,
    at: Instant,
}

#[derive(Default)]
struct SegmentCache {
    map: HashMap<String, CachedSegment>,
    order: VecDeque<String>,
    total_bytes: usize,
}

impl SegmentCache {
    fn insert(&mut self, url: String, content_type: String, data: Vec<u8>) {
        if data.is_empty() || data.len() > SEGMENT_MAX_ITEM_BYTES {
            return;
        }
        self.prune_expired();
        if let Some(old) = self.map.remove(&url) {
            self.total_bytes = self.total_bytes.saturating_sub(old.data.len());
        }
        while self.total_bytes + data.len() > SEGMENT_CACHE_MAX_BYTES {
            let Some(oldest) = self.order.pop_front() else {
                self.map.clear();
                self.total_bytes = 0;
                break;
            };
            if let Some(evicted) = self.map.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.data.len());
            }
        }
        self.total_bytes += data.len();
        self.order.push_back(url.clone());
        self.map.insert(url, CachedSegment { content_type, data, at: Instant::now() });
    }

    fn take(&mut self, url: &str) -> Option<(String, Vec<u8>)> {
        let seg = self.map.remove(url)?;
        self.total_bytes = self.total_bytes.saturating_sub(seg.data.len());
        if seg.at.elapsed() > SEGMENT_CACHE_TTL {
            return None;
        }
        Some((seg.content_type, seg.data))
    }

    fn prune_expired(&mut self) {
        let expired: Vec<String> = self
            .map
            .iter()
            .filter(|(_, v)| v.at.elapsed() > SEGMENT_CACHE_TTL)
            .map(|(k, _)| k.clone())
            .collect();
        for k in expired {
            if let Some(v) = self.map.remove(&k) {
                self.total_bytes = self.total_bytes.saturating_sub(v.data.len());
            }
        }
        self.order.retain(|k| self.map.contains_key(k));
    }
}

fn playlist_cache() -> &'static Mutex<HashMap<String, CachedPlaylist>> {
    static C: OnceLock<Mutex<HashMap<String, CachedPlaylist>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

fn segment_cache() -> &'static Mutex<SegmentCache> {
    static C: OnceLock<Mutex<SegmentCache>> = OnceLock::new();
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

fn pick_master_urls(text: &str, max_height: u32, audio_name: Option<&str>) -> (Option<String>, Option<String>) {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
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
    let pref = crate::store::settings_snapshot().codec_pref.clone();
    let codec_rank = |l: &str| -> u32 {
        let c = hls_attr(l, "CODECS").unwrap_or_default().to_lowercase();
        let kind = if c.contains("av01") { "av1" } else if c.contains("vp09") || c.contains("vp9") { "vp9" } else { "h264" };
        if kind == pref { 3 } else if kind == "h264" { 2 } else { 1 }
    };
    let bw = |l: &str| hls_attr(l, "BANDWIDTH").and_then(|b| b.parse::<u64>().ok()).unwrap_or(0);
    let fits: Vec<&(&str, &str)> = variants.iter().filter(|(l, _)| max_height == 0 || class(l) <= max_height).collect();
    let chosen = if fits.is_empty() {
        variants.iter().min_by_key(|(l, _)| (class(l), bw(l)))
    } else {
        fits.into_iter().max_by_key(|(l, _)| (class(l), !crate::api::streams::is_hdr_codecs(&hls_attr(l, "CODECS").unwrap_or_default()), codec_rank(l), bw(l)))
    };
    let Some((inf, uri)) = chosen else { return (None, None) };
    let audio_uri = hls_attr(inf, "AUDIO").and_then(|group| {
        let in_group: Vec<&&str> = medias
            .iter()
            .filter(|m| hls_attr(m, "TYPE").as_deref() == Some("AUDIO") && hls_attr(m, "GROUP-ID").as_deref() == Some(group.as_str()))
            .collect();
        let name_of = |m: &str| crate::api::streams::hls_media_name(m).unwrap_or_default();
        let audio = audio_name
            .and_then(|want| in_group.iter().find(|m| name_of(m) == want))
            .or_else(|| in_group.iter().find(|m| name_of(m).to_lowercase().contains("original")))
            .or_else(|| in_group.iter().find(|m| hls_attr(m, "DEFAULT").as_deref() == Some("YES")))
            .or_else(|| in_group.first())
            .copied()?;
        hls_attr(audio, "URI")
    });
    (Some((*uri).to_string()), audio_uri)
}

/// Extracts the initialization map URI (if any) and the first media segment URI from an HLS media playlist.
fn first_media_uris(media_playlist: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(2);
    for raw in media_playlist.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("#EXT-X-MAP") {
            if let Some(u) = hls_attr(line, "URI") {
                if !out.contains(&u) {
                    out.push(u);
                }
            }
        } else if !line.starts_with('#') {
            if !out.contains(&line.to_string()) {
                out.push(line.to_string());
            }
            break;
        }
    }
    out
}

fn fetch_segment_for_prewarm(url: &str) {
    if segment_cache().lock().map.contains_key(url) {
        return;
    }
    if let Ok(mut r) = agent().get(url).header("User-Agent", crate::api::http::BROWSER_UA).call() {
        if r.status().as_u16() < 400 {
            let ct = r
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_string();
            let mut data = Vec::new();
            if r.body_mut()
                .with_config()
                .limit(SEGMENT_MAX_ITEM_BYTES as u64)
                .reader()
                .read_to_end(&mut data)
                .is_ok()
                && !data.is_empty()
            {
                segment_cache().lock().insert(url.to_string(), ct, data);
            }
        }
    }
}

struct PrewarmPool {
    queue: Mutex<(VecDeque<String>, std::collections::HashSet<String>)>,
    cv: parking_lot::Condvar,
}

fn prewarm_pool() -> &'static PrewarmPool {
    static POOL: OnceLock<PrewarmPool> = OnceLock::new();
    POOL.get_or_init(|| PrewarmPool {
        queue: Mutex::new((VecDeque::new(), std::collections::HashSet::new())),
        cv: parking_lot::Condvar::new(),
    })
}

fn ensure_prewarm_workers() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        const WORKERS: usize = 2;
        for idx in 0..WORKERS {
            let _ = std::thread::Builder::new()
                .name(format!("hls-prewarm-{idx}"))
                .spawn(|| {
                    let pool = prewarm_pool();
                    loop {
                        let pl_url = {
                            let mut q = pool.queue.lock();
                            while q.0.is_empty() {
                                pool.cv.wait(&mut q);
                            }
                            q.0.pop_front().unwrap()
                        };
                        if playlist_cache_get(&pl_url).is_none() {
                            if let Ok(mut r) = agent().get(&pl_url).header("User-Agent", crate::api::http::BROWSER_UA).call() {
                                if r.status().as_u16() < 400 {
                                    if let Ok(text) = r.body_mut().with_config().limit(8 << 20).read_to_string() {
                                        let segs = first_media_uris(&text);
                                        cache_playlist(&pl_url, text);
                                        for seg in segs {
                                            fetch_segment_for_prewarm(&seg);
                                        }
                                    }
                                }
                            }
                        }
                        pool.queue.lock().1.remove(&pl_url);
                    }
                });
        }
    });
}

/// Stores the already-fetched master playlist in memory and pre-warms the selected
/// video & audio media playlists plus their initial segment on a bounded 2-worker pool.
pub fn cache_and_prewarm_hls(master_url: &str, master_text: String, max_height: u32, audio_name: Option<&str>) {
    let (vid_pl, aud_pl) = pick_master_urls(&master_text, max_height, audio_name);
    cache_playlist(master_url, master_text);
    ensure_prewarm_workers();
    let pool = prewarm_pool();
    let mut q = pool.queue.lock();
    for pl_url in [vid_pl, aud_pl].into_iter().flatten() {
        if playlist_cache_get(&pl_url).is_some() || q.1.contains(&pl_url) {
            continue;
        }
        // Keep queue small so rapid hovering never builds a backlog.
        if q.0.len() >= 8 {
            if let Some(old) = q.0.pop_front() {
                q.1.remove(&old);
            }
        }
        q.1.insert(pl_url.clone());
        q.0.push_back(pl_url);
        pool.cv.notify_one();
    }
}

struct Entry {
    url: String,
    len: Option<u64>,
    mime: String,
}

struct Proxy {
    port: u16,
    streams: Mutex<HashMap<u64, Entry>>,
    next: Mutex<u64>,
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
        Some(Proxy { port, streams: Mutex::new(HashMap::new()), next: Mutex::new(0) })
    })
    .as_ref()
}

/// Marks entries served as HLS playlists / plain pass-through instead of ranged media.
const HLS: &str = "#hls";
const PASS: &str = "#pass";

fn register(p: &Proxy, url: &str, len: Option<u64>, mime: &str) -> u64 {
    let id = {
        let mut n = p.next.lock();
        *n += 1;
        *n
    };
    let mut s = p.streams.lock();
    // keep the table bounded: old entries belong to videos no longer playing.
    // HLS registers one entry per segment, so the window is generous.
    if s.len() > 20_000 {
        let min_keep = id.saturating_sub(10_000);
        s.retain(|k, _| *k >= min_keep);
    }
    s.insert(id, Entry { url: url.to_string(), len, mime: mime.to_string() });
    id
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
    let mut header = Vec::new();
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
        } else if l.starts_with("#EXT-X-I-FRAME-STREAM-INF") || !l.starts_with('#') {
            // i-frame playlists aren't needed for playback
        } else {
            header.push(l);
        }
        i += 1;
    }
    let class = |l: &str| -> u32 {
        hls_attr(l, "RESOLUTION")
            .and_then(|r| r.split_once('x').and_then(|(w, h)| Some(crate::api::streams::quality_class(w.parse().ok()?, h.parse().ok()?))))
            .unwrap_or(0)
    };
    let pref = crate::store::settings_snapshot().codec_pref.clone();
    let codec_rank = |l: &str| -> u32 {
        let c = hls_attr(l, "CODECS").unwrap_or_default().to_lowercase();
        let kind = if c.contains("av01") { "av1" } else if c.contains("vp09") || c.contains("vp9") { "vp9" } else { "h264" };
        if kind == pref { 3 } else if kind == "h264" { 2 } else { 1 }
    };
    let bw = |l: &str| hls_attr(l, "BANDWIDTH").and_then(|b| b.parse::<u64>().ok()).unwrap_or(0);
    let fits: Vec<&(&str, &str)> = variants.iter().filter(|(l, _)| max_height == 0 || class(l) <= max_height).collect();
    let chosen = if fits.is_empty() {
        variants.iter().min_by_key(|(l, _)| (class(l), bw(l)))
    } else {
        fits.into_iter().max_by_key(|(l, _)| (class(l), !crate::api::streams::is_hdr_codecs(&hls_attr(l, "CODECS").unwrap_or_default()), codec_rank(l), bw(l)))
    };
    let Some((inf, uri)) = chosen else { return rewrite_playlist(p, text, max_height) };
    let local_pl = |u: &str| format!("http://127.0.0.1:{}/h/{}?max=0", p.port, register(p, u, None, HLS));
    let mut out = String::new();
    for h in header {
        out.push_str(h);
        out.push('\n');
    }
    if let Some(group) = hls_attr(inf, "AUDIO") {
        let in_group: Vec<&&str> = medias
            .iter()
            .filter(|m| hls_attr(m, "TYPE").as_deref() == Some("AUDIO") && hls_attr(m, "GROUP-ID").as_deref() == Some(group.as_str()))
            .collect();
        // the requested track, else the original, else the default, else the first
        let name_of = |m: &str| crate::api::streams::hls_media_name(m).unwrap_or_default();
        let audio = audio_name
            .and_then(|want| in_group.iter().find(|m| name_of(m) == want))
            .or_else(|| in_group.iter().find(|m| name_of(m).to_lowercase().contains("original")))
            .or_else(|| in_group.iter().find(|m| hls_attr(m, "DEFAULT").as_deref() == Some("YES")))
            .or_else(|| in_group.first())
            .copied();
        if let Some(m) = audio {
            match (m.find("URI=\""), hls_attr(m, "URI")) {
                (Some(i), Some(u)) => {
                    out.push_str(&m[..i + 5]);
                    out.push_str(&local_pl(&u));
                    out.push_str(&m[i + 5 + u.len()..]);
                }
                _ => out.push_str(m),
            }
            out.push('\n');
        }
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
        for attempt in 0..3u64 {
            if let Ok(mut r) = agent().get(url).header("User-Agent", crate::api::http::BROWSER_UA).call() {
                if r.status().as_u16() < 400 {
                    text = r.body_mut().with_config().limit(16 << 20).read_to_string().ok();
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(300 * (attempt + 1)));
        }
        if let Some(ref t) = text {
            if t.contains("#EXT-X-STREAM-INF") || t.contains("#EXT-X-ENDLIST") {
                cache_playlist(url, t.clone());
            }
        }
    }
    let Some(text) = text else {
        conn.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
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
    // Serve directly from single-use prewarmed segment cache on full GET (frees RAM immediately).
    if range.is_none() && !head_only {
        if let Some((ct, data)) = segment_cache().lock().take(url) {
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
    let mut resp = None;
    for attempt in 0..3u64 {
        let mut req = agent().get(url).header("User-Agent", crate::api::http::BROWSER_UA);
        let rg;
        if let Some((a, b)) = range {
            rg = match b {
                Some(b) => format!("bytes={a}-{b}"),
                None => format!("bytes={a}-"),
            };
            req = req.header("Range", &rg);
        }
        match req.call() {
            Ok(r) if r.status().as_u16() < 400 => {
                resp = Some(r);
                break;
            }
            _ => std::thread::sleep(std::time::Duration::from_millis(300 * (attempt + 1))),
        }
    }
    let Some(r) = resp else {
        conn.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
        return Ok(false);
    };
    let status = r.status().as_u16();
    let hdr = |k: &str| r.headers().get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
    let content_len = hdr("content-length");
    let can_keep = keep_alive && content_len.is_some();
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
    std::io::copy(&mut body, conn)?;
    conn.flush()?;
    Ok(can_keep)
}

fn agent() -> &'static ureq::Agent {
    crate::api::http::shared_agent()
}

/// Learns the total size with a 1-byte request when the API didn't provide it.
fn probe_len(url: &str) -> Option<u64> {
    let r = agent().get(url).header("User-Agent", crate::api::http::BROWSER_UA).header("Range", "bytes=0-0").call().ok()?;
    let cr = r.headers().get("content-range")?.to_str().ok()?.to_string();
    cr.rsplit('/').next()?.trim().parse().ok()
}

fn fetch_range(url: &str, start: u64, end: u64) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
    agent().get(url).header("User-Agent", crate::api::http::BROWSER_UA).header("Range", &format!("bytes={start}-{end}")).call()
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
            p.streams.lock().get(&id).map(|e| e.url.clone())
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
        let entry = id.and_then(|id| p.streams.lock().get(&id).map(|e| (e.url.clone(), e.len, e.mime.clone())));
        let Some((url, mut len, mime)) = entry else {
            conn.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
            return Ok(());
        };
        if len.is_none() {
            len = probe_len(&url);
            if let (Some(id), Some(l)) = (id, len) {
                if let Some(e) = p.streams.lock().get_mut(&id) {
                    e.len = Some(l);
                }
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
        let mut upcoming: Option<(u64, std::thread::JoinHandle<Result<ureq::http::Response<ureq::Body>, ureq::Error>>)> = None;
        while pos <= end {
            let size = if first { FIRST_CHUNK } else { CHUNK };
            first = false;
            let chunk_end = pos.saturating_add(size - 1).min(end);
            let mut attempt = 0;
            loop {
                let resp = upcoming
                    .take()
                    .filter(|(at, _)| *at == pos)
                    .and_then(|(_, task)| task.join().ok())
                    .unwrap_or_else(|| fetch_range(&url, pos, chunk_end));
                if crate::perf::on() {
                    match &resp {
                        Ok(r) => eprintln!("[proxy] {pos}-{chunk_end} -> {}", r.status()),
                        Err(e) => eprintln!("[proxy] {pos}-{chunk_end} -> error {e}"),
                    }
                }
                match resp {
                    Ok(r) if r.status().as_u16() == 206 || r.status().as_u16() == 200 => {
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
                        break;
                    }
                    _ if attempt < 3 => {
                        attempt += 1;
                        std::thread::sleep(std::time::Duration::from_millis(300 * attempt));
                    }
                    _ => return Ok(()),
                }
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

    #[::core::prelude::v1::test]
    fn segment_cache_respects_budget_and_single_use() {
        let mut cache = SegmentCache::default();
        let big = vec![7u8; 2 << 20];
        for i in 0..6 {
            cache.insert(format!("https://example.test/seg-{i}"), "video/mp4".into(), big.clone());
        }
        assert!(cache.total_bytes <= SEGMENT_CACHE_MAX_BYTES);
        // Oldest entries must have been evicted to stay under 8 MiB.
        assert!(cache.take("https://example.test/seg-0").is_none());
        let (ct, got) = cache.take("https://example.test/seg-5").expect("newest segment present");
        assert_eq!(ct, "video/mp4");
        assert_eq!(got.len(), 2 << 20);
        // Single-use: freed immediately on take.
        assert!(cache.take("https://example.test/seg-5").is_none());
    }

    #[::core::prelude::v1::test]
    fn picks_master_variant_audio_and_first_media_uris() {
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

        let media = "\
#EXTM3U
#EXT-X-MAP:URI=\"https://cdn.test/init.mp4\"
#EXTINF:5.0,
https://cdn.test/seg0.m4s
#EXTINF:5.0,
https://cdn.test/seg1.m4s
#EXT-X-ENDLIST
";
        assert_eq!(
            first_media_uris(media),
            vec!["https://cdn.test/init.mp4".to_string(), "https://cdn.test/seg0.m4s".to_string()]
        );
    }

    #[::core::prelude::v1::test]
    fn playlist_cache_stores_and_retrieves() {
        let url = "https://cdn.test/unit-master.m3u8";
        cache_playlist(url, "#EXTM3U\n#EXT-X-ENDLIST\n".into());
        assert_eq!(playlist_cache_get(url).as_deref(), Some("#EXTM3U\n#EXT-X-ENDLIST\n"));
    }

    #[::core::prelude::v1::test]
    fn loopback_proxy_serves_cached_hls_and_segment_over_keep_alive() {
        let master_url = "https://cdn.test/keepalive-master.m3u8";
        let media_url = "https://cdn.test/keepalive-1080.m3u8";
        let seg_url = "https://cdn.test/keepalive-seg0.m4s";
        let master = format!(
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=4000000,RESOLUTION=1920x1080,CODECS=\"av01.0.08M.08\"\n{media_url}\n"
        );
        let media = format!("#EXTM3U\n#EXTINF:4.0,\n{seg_url}\n#EXT-X-ENDLIST\n");
        cache_playlist(master_url, master);
        cache_playlist(media_url, media);
        segment_cache().lock().insert(seg_url.into(), "video/iso.segment".into(), b"FAKE_MP4_SEG".to_vec());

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

        // Request 3 on the SAME TCP socket: prewarmed segment (served from memory and freed!)
        let req3 = format!("GET {seg_path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        stream.write_all(req3.as_bytes()).unwrap();
        let (h3, b3) = read_http_response(&mut reader);
        assert!(h3.starts_with("HTTP/1.1 200 OK"), "{h3}");
        assert_eq!(b3, b"FAKE_MP4_SEG");
        assert!(segment_cache().lock().take(seg_url).is_none(), "single-use segment must be freed after serving");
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

    #[test]
    fn requests_the_next_range_before_the_first_body_finishes() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let total = FIRST_CHUNK + 3;
        let p = proxy().unwrap();
        let url = format!("http://{}/data", upstream.local_addr().unwrap());
        let id = register(p, &url, Some(total), "application/octet-stream");
        let server = std::thread::spawn(move || {
            let (mut first, _) = upstream.accept().unwrap();
            assert!(request(&first).contains(&format!("range: bytes=0-{}", FIRST_CHUNK - 1)));
            write!(first, "HTTP/1.1 206 Partial Content\r\nContent-Length: {FIRST_CHUNK}\r\nConnection: close\r\n\r\n").unwrap();
            // the second request must arrive while the first body is still unsent
            upstream.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            let second = loop {
                match upstream.accept() {
                    Ok((socket, _)) => break Some(socket),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break None,
                }
            };
            let Some(mut second) = second else { return false };
            second.set_nonblocking(false).unwrap();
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
}
