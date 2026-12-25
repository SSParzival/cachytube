//! Persistent storage: settings (JSON) + SQLite for subscriptions, history, playlists, caches.
use crate::api::types::VideoItem;
use anyhow::Result;
use parking_lot::{Mutex, RwLock};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    // Appearance
    pub theme: String,
    pub accent: u32,
    pub grid_columns: u32,
    /// columns on a channel's Videos tab (0 = auto)
    pub channel_grid_columns: u32,
    // Region
    pub region: String,
    pub language: String,
    // Backend
    pub stream_backend: String,
    pub ytdlp_path: String,
    pub proxy: String,
    // Player
    pub default_quality: u32,
    pub codec_pref: String,
    pub default_speed: f64,
    pub remember_speed_per_channel: bool,
    pub resume_playback: bool,
    pub volume: f64,
    pub hwdec: bool,
    pub audio_only: bool,
    pub captions_enabled: bool,
    pub captions_lang: String,
    pub loop_video: bool,
    pub seek_step: f64,
    // SponsorBlock / DeArrow / RYD
    pub sponsorblock: bool,
    pub sponsorblock_server: String,
    /// category -> "skip" | "ask" | "show" | "off"
    pub sb_actions: HashMap<String, String>,
    pub sb_min_duration: f64,
    pub sb_notify: bool,
    pub dearrow_titles: bool,
    pub dearrow_thumbnails: bool,
    pub ryd: bool,
    // Distraction-free / content filtering
    pub hide_live: bool,
    pub hide_upcoming: bool,
    pub hide_comments: bool,
    pub hide_chat: bool,
    pub hide_watched_in_feed: bool,
    pub hide_view_counts: bool,
    pub hide_description: bool,
    pub hide_channel_avatars: bool,
    pub hide_chapters: bool,
    pub blocked_keywords: Vec<String>,
    /// (channel_id, name)
    pub blocked_channels: Vec<(String, String)>,
    // Privacy
    pub history_enabled: bool,
    pub search_history_enabled: bool,
    /// look for a new version on GitHub at startup
    pub check_updates: bool,
    // Subscriptions
    pub feed_source: String,
    pub feed_include_live: bool,
    // Downloads / external
    pub download_dir: String,
    /// The user picked (or accepted) the download folder; until then the first download asks.
    pub download_dir_chosen: bool,
    pub download_format: String,
    pub external_player: String,
    // appearance / player customization
    pub ui_scale: f32,
    pub density: String,
    pub thumb_radius: f32,
    pub caption_size: u32,
    pub caption_background: bool,
    /// "sans", "serif", "mono" or "casual"
    pub caption_font: String,
    /// 0xRRGGBB
    pub caption_color: u32,
    /// percent
    pub caption_opacity: u32,
    pub caption_bg_color: u32,
    pub caption_bg_opacity: u32,
    /// edge around the text when there's no background:
    /// "outline-shadow", "outline", "shadow" or "none"
    pub caption_edge: String,
    pub controls_hide_ms: u64,
    pub show_storyboard: bool,
    // SponsorBlock account (private ID, used for voting)
    pub sb_user_id: String,
    // Premium-style features
    pub show_heatmap: bool,
    pub jump_ahead: bool,
    pub enhanced_bitrate: bool,
    /// Connect to YouTube over IPv4 only. Many ISPs' IPv6 ranges get the
    /// "confirm you're not a bot" wall while IPv4 from the same line doesn't.
    pub ipv4_only: bool,
    pub background_play: bool,
    // Tweaks (from YouTube patch sets like Morphe/ReVanced)
    pub ambient_mode: bool,
    pub remember_quality: bool,
    pub exit_fullscreen_at_end: bool,
    /// "light" | "default" | "strong": gradient behind the player controls
    pub controls_shade: String,
    pub double_click_fullscreen: bool,
    /// show archived annotations (notes and links YouTube removed in 2019)
    pub annotations: bool,
    /// keep page scrollbars on screen instead of showing them on hover
    pub always_scrollbars: bool,
    /// level loud and quiet videos to a steady volume with EBU R128 loudness normalization
    pub normalize_volume: bool,
    /// allow mouse wheel on the video surface to change volume instead of scrolling
    pub video_wheel_volume: bool,
    /// hide recommendations on the Home page (subscriptions and channel pages still work)
    pub hide_home_feed: bool,
}

impl Default for Settings {
    fn default() -> Self {
        let mut sb = HashMap::new();
        for (c, _, _) in crate::api::services::SB_CATEGORIES {
            let a = match *c {
                "sponsor" | "selfpromo" | "interaction" => "skip",
                "poi_highlight" | "intro" | "outro" | "preview" | "filler" | "music_offtopic" | "hook" => "show",
                _ => "off",
            };
            sb.insert(c.to_string(), a.to_string());
        }
        Self {
            theme: "dark".into(),
            accent: 0xD60270,
            grid_columns: 6,
            channel_grid_columns: 8,
            region: "US".into(),
            language: "en".into(),
            stream_backend: "auto".into(),
            ytdlp_path: String::new(),
            proxy: String::new(),
            default_quality: 1080,
            codec_pref: "av1".into(),
            default_speed: 1.5,
            remember_speed_per_channel: false,
            resume_playback: true,
            volume: 65.0,
            hwdec: true,
            audio_only: false,
            captions_enabled: false,
            captions_lang: "en".into(),
            loop_video: false,
            seek_step: 5.0,
            sponsorblock: true,
            sponsorblock_server: "https://sponsor.ajay.app".into(),
            sb_actions: sb,
            sb_min_duration: 0.0,
            sb_notify: true,
            annotations: false,
            always_scrollbars: false,
            dearrow_titles: false,
            dearrow_thumbnails: false,
            ryd: true,
            hide_live: false,
            hide_upcoming: false,
            hide_comments: false,
            hide_chat: true,
            hide_watched_in_feed: true,
            hide_view_counts: false,
            hide_description: false,
            hide_channel_avatars: false,
            hide_chapters: false,
            blocked_keywords: Vec::new(),
            blocked_channels: Vec::new(),
            history_enabled: true,
            search_history_enabled: true,
            check_updates: false,
            feed_source: "full".into(),
            feed_include_live: true,
            download_dir: dirs::download_dir()
                .map(|d| d.join("Cachytube").to_string_lossy().into_owned())
                .unwrap_or_default(),
            download_dir_chosen: false,
            download_format: "1080".into(),
            external_player: String::new(),
            ui_scale: 1.0,
            density: "default".into(),
            thumb_radius: 2.0,
            caption_size: 40,
            caption_background: true,
            caption_font: "sans".into(),
            caption_color: 0xFFFFFF,
            caption_opacity: 100,
            caption_bg_color: 0x000000,
            caption_bg_opacity: 75,
            caption_edge: "outline-shadow".into(),
            controls_hide_ms: 2500,
            show_storyboard: true,
            sb_user_id: String::new(),
            show_heatmap: true,
            jump_ahead: false,
            enhanced_bitrate: false,
            ipv4_only: true,
            background_play: true,
            ambient_mode: false,
            remember_quality: false,
            exit_fullscreen_at_end: true,
            controls_shade: "default".into(),
            double_click_fullscreen: true,
            normalize_volume: false,
            video_wheel_volume: false,
            hide_home_feed: false,
        }
    }
}

fn settings_lock() -> &'static RwLock<Arc<Settings>> {
    static S: OnceLock<RwLock<Arc<Settings>>> = OnceLock::new();
    S.get_or_init(|| {
        let mut s = load_settings();
        normalize_settings(&mut s);
        RwLock::new(Arc::new(s))
    })
}

fn settings_file() -> PathBuf {
    data_dir().join("settings.json")
}

/// Settings live in settings.json (written atomically) and are mirrored into the
/// database. The file is read first, so a damaged or replaced database never
/// takes the settings with it, and a field that no longer parses (a type changed
/// between versions) only resets that one field instead of all of them.
fn load_settings() -> Settings {
    let from_file = std::fs::read_to_string(settings_file())
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .filter(|v| v.is_object());
    let raw = from_file.or_else(|| {
        load_setting_json::<serde_json::Value>("settings").map(|v| match v {
            serde_json::Value::String(t) => serde_json::from_str(&t).unwrap_or(serde_json::Value::Null),
            v => v,
        })
    });
    let Some(raw) = raw else { return Settings::default() };
    let s = settings_from_value(raw);
    // the file is the copy that survives; write it the first time
    if !settings_file().exists() {
        let _ = write_settings_file(&s);
    }
    s
}

/// Builds settings from stored JSON, keeping every field that parses.
pub(crate) fn settings_from_value(raw: serde_json::Value) -> Settings {
    if let Ok(s) = serde_json::from_value::<Settings>(raw.clone()) {
        return s;
    }
    let serde_json::Value::Object(stored) = raw else { return Settings::default() };
    let Ok(serde_json::Value::Object(mut merged)) = serde_json::to_value(Settings::default()) else {
        return Settings::default();
    };
    for (k, v) in stored {
        if !merged.contains_key(&k) {
            continue;
        }
        let prev = merged.insert(k.clone(), v);
        if serde_json::from_value::<Settings>(serde_json::Value::Object(merged.clone())).is_err() {
            // this field doesn't fit the current type: keep the default
            if let Some(p) = prev {
                merged.insert(k, p);
            }
        }
    }
    serde_json::from_value(serde_json::Value::Object(merged)).unwrap_or_default()
}

fn write_settings_file(s: &Settings) -> Result<()> {
    let path = settings_file();
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(s)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn normalize_settings(s: &mut Settings) {
    const LADDER: [u32; 7] = [144, 240, 360, 480, 720, 1080, 1440];
    if s.default_quality != 2160 && s.default_quality != 4320 && !LADDER.contains(&s.default_quality) {
        s.default_quality = LADDER.iter().copied().filter(|l| *l <= s.default_quality.max(144)).max().unwrap_or(1080);
        if s.default_quality < 720 {
            s.default_quality = 1080;
        }
    }
    s.ui_scale = s.ui_scale.clamp(0.75, 1.5);
    if s.ui_scale == 0.0 {
        s.ui_scale = 1.0;
    }
}

pub fn settings_snapshot() -> Arc<Settings> {
    settings_lock().read().clone()
}

pub fn update_settings(f: impl FnOnce(&mut Settings)) {
    // one writer at a time, so two quick changes from different threads
    // can't both start from the same old copy and drop one of them
    static WRITE: Mutex<()> = Mutex::new(());
    let _w = WRITE.lock();
    let mut s = (*settings_snapshot()).clone();
    f(&mut s);
    let _ = write_settings_file(&s);
    let _ = save_setting_json("settings", &s);
    *settings_lock().write() = Arc::new(s);
}

/// Whether mpv can use this proxy itself (it only speaks HTTP proxies).
pub fn mpv_http_proxy(p: &str) -> bool {
    let p = p.trim().to_ascii_lowercase();
    p.starts_with("http://") || p.starts_with("https://")
}

pub fn proxy_setting() -> Option<String> {
    let p = settings_snapshot().proxy.clone();
    (!p.trim().is_empty()).then_some(p)
}

pub fn data_dir() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        // a separate profile (portable use, clean test runs)
        if let Some(d) = std::env::var_os("STREAMTUBE_DATA_DIR").filter(|d| !d.is_empty()) {
            let d = PathBuf::from(d);
            let _ = std::fs::create_dir_all(&d);
            return d;
        }
        // tests never touch the real profile
        #[cfg(test)]
        {
            let d = std::env::temp_dir().join(format!("streamtube-test-{}", std::process::id()));
            let _ = std::fs::create_dir_all(&d);
            return d;
        }
        let base = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
        let d = base.join("Cachytube");
        // carry over data from the app's previous name
        let old = base.join("Ferrotube");
        if !d.exists() && old.exists() {
            let _ = std::fs::rename(&old, &d);
        }
        let _ = std::fs::create_dir_all(&d);
        // A -wal/-shm left without its database belongs to some other copy of it;
        // SQLite would replay it onto whatever database is put there next and
        // damage it, so drop it before anything opens the database.
        if !d.join("streamtube.db").exists() {
            let _ = std::fs::remove_file(d.join("streamtube.db-wal"));
            let _ = std::fs::remove_file(d.join("streamtube.db-shm"));
        }
        if !d.join("streamtube.db").exists() && d.join("ferrotube.db").exists() {
            for ext in ["", "-wal", "-shm"] {
                let _ = std::fs::rename(d.join(format!("ferrotube.db{ext}")), d.join(format!("streamtube.db{ext}")));
            }
        }
        d
    })
    .clone()
}

const TABLES: &str = "CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);
     CREATE TABLE IF NOT EXISTS subscriptions (channel_id TEXT PRIMARY KEY, name TEXT NOT NULL, avatar TEXT, added_at INTEGER NOT NULL);
     CREATE TABLE IF NOT EXISTS profiles (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, color INTEGER NOT NULL);
     CREATE TABLE IF NOT EXISTS profile_channels (profile_id INTEGER NOT NULL, channel_id TEXT NOT NULL, PRIMARY KEY(profile_id, channel_id));
     CREATE TABLE IF NOT EXISTS history (video_id TEXT PRIMARY KEY, json TEXT NOT NULL, watched_at INTEGER NOT NULL, progress REAL NOT NULL DEFAULT 0, duration REAL NOT NULL DEFAULT 0);
     CREATE TABLE IF NOT EXISTS playlists (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, created_at INTEGER NOT NULL, protected INTEGER NOT NULL DEFAULT 0, yt_id TEXT);
     CREATE TABLE IF NOT EXISTS playlist_items (playlist_id INTEGER NOT NULL, video_id TEXT NOT NULL, json TEXT NOT NULL, added_at INTEGER NOT NULL, position INTEGER NOT NULL, PRIMARY KEY(playlist_id, video_id));
     CREATE TABLE IF NOT EXISTS search_history (query TEXT PRIMARY KEY, at INTEGER NOT NULL);
     CREATE TABLE IF NOT EXISTS feed_cache (channel_id TEXT PRIMARY KEY, json TEXT NOT NULL, fetched_at INTEGER NOT NULL);
     CREATE TABLE IF NOT EXISTS channel_speed (channel_id TEXT PRIMARY KEY, speed REAL NOT NULL);
     CREATE TABLE IF NOT EXISTS saved_playlists (playlist_id TEXT PRIMARY KEY, json TEXT NOT NULL, added_at INTEGER NOT NULL);
     CREATE TABLE IF NOT EXISTS original_titles (video_id TEXT PRIMARY KEY, title TEXT NOT NULL, fetched_at INTEGER NOT NULL);";

/// Opens the database and checks it. A damaged one (its pages no longer agree
/// with each other, so lookups can return another row's data) is rebuilt from
/// every row that can still be read, and the damaged file is kept beside it.
fn open_checked(path: &std::path::Path) -> Connection {
    let conn = Connection::open(path).expect("open db");
    let ok = conn
        .query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))
        .map(|r| r == "ok")
        .unwrap_or(false);
    if ok {
        return conn;
    }
    eprintln!("streamtube: the database failed its check, rebuilding it");
    let fresh = path.with_extension("db.rebuild");
    let _ = std::fs::remove_file(&fresh);
    if rebuild_into(&conn, &fresh).is_err() {
        let _ = std::fs::remove_file(&fresh);
        return conn;
    }
    drop(conn);
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let damaged = path.with_extension(format!("db.damaged-{stamp}"));
    if std::fs::rename(path, &damaged).is_err() {
        let _ = std::fs::remove_file(&fresh);
        return Connection::open(path).expect("open db");
    }
    for ext in ["-wal", "-shm"] {
        let from = PathBuf::from(format!("{}{ext}", path.display()));
        let _ = std::fs::rename(&from, PathBuf::from(format!("{}{ext}", damaged.display())));
    }
    let _ = std::fs::rename(&fresh, path);
    Connection::open(path).expect("open db")
}

fn rebuild_into(old: &Connection, fresh: &std::path::Path) -> Result<()> {
    let new = Connection::open(fresh)?;
    new.execute_batch(TABLES)?;
    let tables: Vec<String> = {
        let mut st = new.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")?;
        st.query_map([], |r| r.get(0))?.filter_map(Result::ok).collect()
    };
    new.execute_batch("BEGIN")?;
    for t in tables {
        let Ok(st) = old.prepare(&format!("SELECT * FROM \"{t}\" LIMIT 0")) else { continue };
        let n = st.column_count();
        let cols: Vec<String> = st.column_names().map(|c| format!("\"{c}\"")).collect();
        drop(st);
        let marks = vec!["?"; n].join(",");
        let insert = format!("INSERT OR IGNORE INTO \"{t}\"({}) VALUES ({marks})", cols.join(","));
        // Walk the table itself in rowid order (not an index: a damaged index points
        // keys at the wrong rows). When a page can't be read, start again a little
        // past the last good row, so one bad page doesn't lose everything after it.
        let select = format!("SELECT rowid, * FROM \"{t}\" NOT INDEXED WHERE rowid > ?1 ORDER BY rowid");
        let mut after = i64::MIN;
        let mut skip = 1i64;
        let mut tries = 0;
        while tries < 64 {
            let Ok(mut st) = old.prepare(&select) else { break };
            let Ok(mut rows) = st.query([after]) else { break };
            let mut progressed = false;
            let finished = loop {
                match rows.next() {
                    Ok(Some(r)) => {
                        let Ok(id) = r.get::<_, i64>(0) else { continue };
                        after = id;
                        progressed = true;
                        let vals: Vec<rusqlite::types::Value> =
                            (1..=n).map(|i| r.get(i).unwrap_or(rusqlite::types::Value::Null)).collect();
                        let _ = new.execute(&insert, rusqlite::params_from_iter(vals));
                    }
                    Ok(None) => break true,
                    Err(_) => break false,
                }
            };
            if finished {
                break;
            }
            // jump over the unreadable part, further each time it fails again
            skip = if progressed { 1 } else { skip.saturating_mul(4) };
            after = after.saturating_add(skip);
            tries += 1;
        }
    }
    new.execute_batch("COMMIT")?;
    Ok(())
}

fn db() -> &'static Mutex<Connection> {
    static DB: OnceLock<Mutex<Connection>> = OnceLock::new();
    DB.get_or_init(|| {
        let conn = open_checked(&data_dir().join("streamtube.db"));
        // WAL is crash-safe with synchronous=NORMAL, which skips an fsync on every
        // 5-second playback progress save
        conn.execute_batch(&format!("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; {TABLES}"))
        .expect("init db");
        // built-in playlists
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM playlists WHERE protected=1", [], |r| r.get(0))
            .unwrap_or(0);
        if n == 0 {
            let now = crate::api::json::now();
            let _ = conn.execute("INSERT INTO playlists(name, created_at, protected) VALUES ('Watch later', ?1, 1)", [now]);
            let _ = conn.execute("INSERT INTO playlists(name, created_at, protected) VALUES ('Favorites', ?1, 1)", [now + 1]);
        }
        Mutex::new(conn)
    })
}

pub fn init() {
    let _ = db();
    let _ = settings_snapshot();
}

fn load_setting_json<T: for<'de> Deserialize<'de>>(key: &str) -> Option<T> {
    let conn = db().lock();
    let v: Option<String> = conn
        .query_row("SELECT value FROM kv WHERE key=?1", [key], |r| r.get(0))
        .optional()
        .ok()
        .flatten();
    v.and_then(|s| serde_json::from_str(&s).ok())
}

fn save_setting_json<T: Serialize>(key: &str, v: &T) -> Result<()> {
    db().lock().execute(
        "INSERT INTO kv(key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key, serde_json::to_string(v)?],
    )?;
    Ok(())
}

pub fn kv_get(key: &str) -> Option<String> {
    load_setting_json(key)
}

pub fn kv_set(key: &str, v: &str) {
    let _ = save_setting_json(key, &v);
}

// ───────────────────────── subscriptions & profiles ─────────────────────────

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Subscription {
    pub channel_id: String,
    pub name: String,
    pub avatar: Option<String>,
}

/// The sidebar and the feed page read these on every frame (also while the window is
/// resized), so they come from memory; any change drops the copy.
static SUBS: RwLock<Option<Arc<Vec<Subscription>>>> = RwLock::new(None);
static PROFILES: RwLock<Option<Arc<Vec<Profile>>>> = RwLock::new(None);
static PLAYLISTS: RwLock<Option<Arc<Vec<LocalPlaylist>>>> = RwLock::new(None);

fn playlists_changed() {
    *PLAYLISTS.write() = None;
}

fn cached<T>(slot: &RwLock<Option<Arc<T>>>, load: impl FnOnce() -> T) -> Arc<T> {
    if let Some(v) = slot.read().clone() {
        return v;
    }
    let v = Arc::new(load());
    *slot.write() = Some(v.clone());
    v
}

fn lists_changed() {
    *SUBS.write() = None;
    *PROFILES.write() = None;
}

pub fn subscriptions() -> Arc<Vec<Subscription>> {
    cached(&SUBS, || {
        let conn = db().lock();
        let mut st = conn
            .prepare("SELECT channel_id, name, avatar FROM subscriptions ORDER BY name COLLATE NOCASE")
            .unwrap();
        st.query_map([], |r| Ok(Subscription { channel_id: r.get(0)?, name: r.get(1)?, avatar: r.get(2)? }))
            .unwrap()
            .filter_map(Result::ok)
            .collect()
    })
}

/// From the in-memory list: cards and pages ask on every frame, and the database
/// lock may be held by feed workers.
pub fn is_subscribed(channel_id: &str) -> bool {
    subscriptions().iter().any(|s| s.channel_id == channel_id)
}

pub fn subscribe(channel_id: &str, name: &str, avatar: Option<&str>) {
    let _ = db().lock().execute(
        "INSERT INTO subscriptions(channel_id, name, avatar, added_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(channel_id) DO UPDATE SET name=excluded.name, avatar=COALESCE(excluded.avatar, avatar)",
        params![channel_id, name, avatar, crate::api::json::now()],
    );
    lists_changed();
}

pub fn unsubscribe(channel_id: &str) {
    let conn = db().lock();
    let _ = conn.execute("DELETE FROM subscriptions WHERE channel_id=?1", [channel_id]);
    let _ = conn.execute("DELETE FROM profile_channels WHERE channel_id=?1", [channel_id]);
    let _ = conn.execute("DELETE FROM feed_cache WHERE channel_id=?1", [channel_id]);
    drop(conn);
    lists_changed();
}

#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub id: i64,
    pub name: String,
    pub color: u32,
    pub channels: Vec<String>,
}

pub fn profiles() -> Arc<Vec<Profile>> {
    cached(&PROFILES, || {
        let conn = db().lock();
        let mut st = conn.prepare("SELECT id, name, color FROM profiles ORDER BY id").unwrap();
        let mut ps: Vec<Profile> = st
            .query_map([], |r| Ok(Profile { id: r.get(0)?, name: r.get(1)?, color: r.get::<_, i64>(2)? as u32, channels: vec![] }))
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        for p in ps.iter_mut() {
            let mut st = conn.prepare("SELECT channel_id FROM profile_channels WHERE profile_id=?1").unwrap();
            p.channels = st.query_map([p.id], |r| r.get(0)).unwrap().filter_map(Result::ok).collect();
        }
        ps
    })
}

pub fn create_profile(name: &str, color: u32) -> i64 {
    let conn = db().lock();
    let _ = conn.execute("INSERT INTO profiles(name, color) VALUES (?1, ?2)", params![name, color as i64]);
    let id = conn.last_insert_rowid();
    drop(conn);
    lists_changed();
    id
}

pub fn delete_profile(id: i64) {
    let conn = db().lock();
    let _ = conn.execute("DELETE FROM profiles WHERE id=?1", [id]);
    let _ = conn.execute("DELETE FROM profile_channels WHERE profile_id=?1", [id]);
    drop(conn);
    lists_changed();
}

pub fn set_profile_channel(profile_id: i64, channel_id: &str, member: bool) {
    let conn = db().lock();
    let _ = if member {
        conn.execute("INSERT OR IGNORE INTO profile_channels VALUES (?1, ?2)", params![profile_id, channel_id])
    } else {
        conn.execute("DELETE FROM profile_channels WHERE profile_id=?1 AND channel_id=?2", params![profile_id, channel_id])
    };
    drop(conn);
    lists_changed();
}

// ───────────────────────── feed cache ─────────────────────────

pub fn feed_cache_get(channel_id: &str) -> Option<(Vec<VideoItem>, i64)> {
    let conn = db().lock();
    conn.query_row(
        "SELECT json, fetched_at FROM feed_cache WHERE channel_id=?1",
        [channel_id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
    )
    .optional()
    .ok()
    .flatten()
    .and_then(|(j, t)| serde_json::from_str(&j).ok().map(|v| (v, t)))
}

pub fn feed_cache_put(channel_id: &str, videos: &[VideoItem]) {
    if let Ok(j) = serde_json::to_string(videos) {
        let _ = db().lock().execute(
            "INSERT INTO feed_cache VALUES (?1, ?2, ?3) ON CONFLICT(channel_id) DO UPDATE SET json=excluded.json, fetched_at=excluded.fetched_at",
            params![channel_id, j, crate::api::json::now()],
        );
    }
}

// ───────────────────────── history ─────────────────────────

#[derive(Clone, Debug)]
pub struct HistoryEntry {
    pub video: VideoItem,
    pub watched_at: i64,
    pub progress: f64,
    pub duration: f64,
}

pub fn history_add(v: &VideoItem) {
    if !settings_snapshot().history_enabled {
        return;
    }
    if let Ok(j) = serde_json::to_string(v) {
        let _ = db().lock().execute(
            "INSERT INTO history(video_id, json, watched_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(video_id) DO UPDATE SET json=excluded.json, watched_at=excluded.watched_at",
            params![v.id, j, crate::api::json::now()],
        );
    }
}

pub fn history_progress(video_id: &str, progress: f64, duration: f64) {
    if !settings_snapshot().history_enabled {
        return;
    }
    let _ = db().lock().execute(
        "UPDATE history SET progress=?2, duration=?3 WHERE video_id=?1",
        params![video_id, progress, duration],
    );
}

/// Like `history_progress`, on a background thread: the player saves progress every
/// few seconds, and a slow disk must not stall the UI thread (it draws the video).
/// Writes keep their order; with `wait`, this returns once the write (and every one
/// queued before it) is done.
pub fn history_progress_queued(video_id: &str, progress: f64, duration: f64, wait: bool) {
    type Job = (String, f64, f64, Option<std::sync::mpsc::Sender<()>>);
    static WORKER: std::sync::OnceLock<Mutex<std::sync::mpsc::Sender<Job>>> = std::sync::OnceLock::new();
    let tx = WORKER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let _ = std::thread::Builder::new().name("history-progress".into()).spawn(move || {
            for (id, p, d, done) in rx {
                history_progress(&id, p, d);
                if let Some(done) = done {
                    let _ = done.send(());
                }
            }
        });
        Mutex::new(tx)
    });
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    if tx.lock().send((video_id.to_string(), progress, duration, wait.then_some(done_tx))).is_err() {
        history_progress(video_id, progress, duration);
        return;
    }
    if wait {
        let _ = done_rx.recv_timeout(std::time::Duration::from_secs(5));
    }
}

pub fn history_list(query: &str, limit: usize) -> Vec<HistoryEntry> {
    let conn = db().lock();
    let mut st = conn
        .prepare("SELECT json, watched_at, progress, duration FROM history ORDER BY watched_at DESC")
        .unwrap();
    let q = query.to_lowercase();
    st.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, f64>(2)?, r.get::<_, f64>(3)?))
    })
    .unwrap()
    .filter_map(Result::ok)
        .filter_map(|(j, t, p, d)| {
            let mut v: VideoItem = serde_json::from_str(&j).ok()?;
            crate::api::json::one_line(&mut v.title);
            crate::api::json::one_line(&mut v.channel_name);
            Some(HistoryEntry { video: v, watched_at: t, progress: p, duration: d })
        })
    .filter(|h| q.is_empty() || h.video.title.to_lowercase().contains(&q) || h.video.channel_name.to_lowercase().contains(&q))
    .take(limit)
    .collect()
}

/// Returns true only when a video was watched to completion (>= 98% watched, or
/// >= 95% with at most 15 seconds remaining). Partially watched videos and
/// entries without a known positive duration return false so they stay in feeds.
pub fn is_fully_watched_progress(progress: f64, duration: f64) -> bool {
    if !progress.is_finite() || !duration.is_finite() || duration <= 0.0 || progress <= 0.0 {
        return false;
    }
    let frac = progress / duration;
    frac >= 0.98 || (frac >= 0.95 && (duration - progress) <= 15.0)
}

/// video_id -> (progress, duration)
pub fn progress_map() -> HashMap<String, (f64, f64)> {
    let conn = db().lock();
    let mut st = conn.prepare("SELECT video_id, progress, duration FROM history").unwrap();
    st.query_map([], |r| Ok((r.get::<_, String>(0)?, (r.get::<_, f64>(1)?, r.get::<_, f64>(2)?))))
        .unwrap()
        .filter_map(Result::ok)
        .collect()
}

/// Single-video progress lookup via primary key index (avoids scanning the whole history table).
pub fn history_progress_for(video_id: &str) -> Option<(f64, f64)> {
    let conn = db().lock();
    conn.query_row(
        "SELECT progress, duration FROM history WHERE video_id=?1",
        [video_id],
        |r| Ok((r.get::<_, f64>(0)?, r.get::<_, f64>(1)?)),
    )
    .optional()
    .ok()
    .flatten()
}

const ORIGINAL_TITLE_TTL_SECS: i64 = 7 * 24 * 3600;
const ORIGINAL_TITLES_MAX_ROWS: i64 = 5000;

/// Returns a cached original (untranslated) video title if fresh.
pub fn original_title_get(video_id: &str) -> Option<String> {
    let conn = db().lock();
    let min_ts = crate::api::json::now() - ORIGINAL_TITLE_TTL_SECS;
    conn.query_row(
        "SELECT title FROM original_titles WHERE video_id=?1 AND fetched_at>=?2",
        params![video_id, min_ts],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
}

/// Persists an original (untranslated) video title and keeps the cache bounded.
pub fn original_title_put(video_id: &str, title: &str) {
    if video_id.is_empty() || title.trim().is_empty() {
        return;
    }
    let conn = db().lock();
    let ts = crate::api::json::now();
    let _ = conn.execute(
        "INSERT INTO original_titles(video_id, title, fetched_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(video_id) DO UPDATE SET title=excluded.title, fetched_at=excluded.fetched_at",
        params![video_id, title, ts],
    );
    // Periodically prune oldest rows every 64 writes to keep DB size bounded without burst stalls.
    use std::sync::atomic::{AtomicU64, Ordering};
    static WRITES: AtomicU64 = AtomicU64::new(0);
    if (WRITES.fetch_add(1, Ordering::Relaxed) & 0x3f) == 0 {
        let _ = conn.execute(
            "DELETE FROM original_titles WHERE video_id IN (
                SELECT video_id FROM original_titles ORDER BY fetched_at DESC LIMIT -1 OFFSET ?1
            )",
            [ORIGINAL_TITLES_MAX_ROWS],
        );
    }
}

/// Merges an entry from the account's YouTube history: adds it when missing and keeps
/// the furthest resume position. Local entries keep their own date and order.
/// Returns true when the entry was new.
pub fn history_merge_remote(v: &VideoItem, progress: f64, duration: f64, watched_at: i64) -> bool {
    if !settings_snapshot().history_enabled {
        return false;
    }
    let Ok(j) = serde_json::to_string(v) else { return false };
    let conn = db().lock();
    let existed = conn
        .query_row("SELECT 1 FROM history WHERE video_id=?1", [&v.id], |_| Ok(()))
        .optional()
        .ok()
        .flatten()
        .is_some();
    let _ = conn.execute(
        "INSERT INTO history(video_id, json, watched_at, progress, duration) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(video_id) DO UPDATE SET
           progress = CASE WHEN excluded.progress > history.progress THEN excluded.progress ELSE history.progress END,
           duration = CASE WHEN history.duration > 0 THEN history.duration ELSE excluded.duration END",
        params![v.id, j, watched_at, progress, duration],
    );
    !existed
}

pub fn history_remove(video_id: &str) {
    let _ = db().lock().execute("DELETE FROM history WHERE video_id=?1", [video_id]);
}

pub fn history_count() -> usize {
    db().lock().query_row("SELECT COUNT(*) FROM history", [], |r| r.get::<_, i64>(0)).map_or(0, |n| n as usize)
}

pub fn history_clear() {
    let _ = db().lock().execute("DELETE FROM history", []);
}

// ───────────────────────── search history ─────────────────────────

pub fn search_history_add(q: &str) {
    if !settings_snapshot().search_history_enabled || q.trim().is_empty() {
        return;
    }
    let _ = db().lock().execute(
        "INSERT INTO search_history VALUES (?1, ?2) ON CONFLICT(query) DO UPDATE SET at=excluded.at",
        params![q.trim(), crate::api::json::now()],
    );
}

pub fn search_history(prefix: &str, limit: usize) -> Vec<String> {
    let conn = db().lock();
    let mut st = conn
        .prepare("SELECT query FROM search_history WHERE query LIKE ?1 ORDER BY at DESC LIMIT ?2")
        .unwrap();
    st.query_map(params![format!("{}%", prefix.replace('%', "")), limit as i64], |r| r.get(0))
        .unwrap()
        .filter_map(Result::ok)
        .collect()
}

/// Adds searches made on other devices without moving existing entries;
/// `at` is when they should sort (older than anything searched here).
pub fn search_history_merge_remote(q: &str, at: i64) -> bool {
    if !settings_snapshot().search_history_enabled || q.trim().is_empty() {
        return false;
    }
    db().lock().execute("INSERT OR IGNORE INTO search_history VALUES (?1, ?2)", params![q.trim(), at]).map(|n| n > 0).unwrap_or(false)
}

pub fn search_history_remove(q: &str) {
    let _ = db().lock().execute("DELETE FROM search_history WHERE query=?1", [q]);
}

pub fn search_history_clear() {
    let _ = db().lock().execute("DELETE FROM search_history", []);
}

// ───────────────────────── local playlists ─────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub struct LocalPlaylist {
    pub id: i64,
    pub name: String,
    pub protected: bool,
    pub count: usize,
    pub thumbnail: Option<String>,
}

pub fn playlists() -> Vec<LocalPlaylist> {
    (*cached(&PLAYLISTS, || {
        let conn = db().lock();
        let mut st = conn
            .prepare(
                "SELECT p.id, p.name, p.protected, (SELECT COUNT(*) FROM playlist_items i WHERE i.playlist_id=p.id),
                        (SELECT json FROM playlist_items i WHERE i.playlist_id=p.id ORDER BY position LIMIT 1)
                 FROM playlists p ORDER BY p.protected DESC, p.created_at",
            )
            .unwrap();
        st.query_map([], |r| {
            let j: Option<String> = r.get(4)?;
            Ok(LocalPlaylist {
                id: r.get(0)?,
                name: r.get(1)?,
                protected: r.get::<_, i64>(2)? != 0,
                count: r.get::<_, i64>(3)? as usize,
                thumbnail: j.and_then(|j| serde_json::from_str::<VideoItem>(&j).ok()).map(|v| v.thumbnail),
            })
        })
        .unwrap()
        .filter_map(Result::ok)
        .collect()
    }))
    .clone()
}

pub fn playlist_create(name: &str) -> i64 {
    let conn = db().lock();
    let _ = conn.execute(
        "INSERT INTO playlists(name, created_at) VALUES (?1, ?2)",
        params![name, crate::api::json::now()],
    );
    let id = conn.last_insert_rowid();
    drop(conn);
    playlists_changed();
    id
}

pub fn playlist_rename(id: i64, name: &str) {
    let _ = db().lock().execute("UPDATE playlists SET name=?2 WHERE id=?1", params![id, name]);
    playlists_changed();
}

pub fn playlist_delete(id: i64) {
    let conn = db().lock();
    let deleted = conn.execute("DELETE FROM playlists WHERE id=?1 AND protected=0", [id]).unwrap_or(0);
    if deleted > 0 {
        let _ = conn.execute("DELETE FROM playlist_items WHERE playlist_id=?1", [id]);
    }
    drop(conn);
    if deleted > 0 {
        playlists_changed();
    }
}

pub fn playlist_items(id: i64) -> Vec<VideoItem> {
    let conn = db().lock();
    let mut st = conn
        .prepare("SELECT json FROM playlist_items WHERE playlist_id=?1 ORDER BY position")
        .unwrap();
    st.query_map([id], |r| r.get::<_, String>(0))
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|j| serde_json::from_str(&j).ok())
        .collect()
}

pub fn playlist_add(id: i64, v: &VideoItem) {
    let conn = db().lock();
    let pos: i64 = conn
        .query_row("SELECT COALESCE(MAX(position), -1) + 1 FROM playlist_items WHERE playlist_id=?1", [id], |r| r.get(0))
        .unwrap_or(0);
    if let Ok(j) = serde_json::to_string(v) {
        let _ = conn.execute(
            "INSERT OR IGNORE INTO playlist_items VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, v.id, j, crate::api::json::now(), pos],
        );
    }
    drop(conn);
    playlists_changed();
}

pub fn playlist_remove(id: i64, video_id: &str) {
    let _ = db().lock().execute(
        "DELETE FROM playlist_items WHERE playlist_id=?1 AND video_id=?2",
        params![id, video_id],
    );
    playlists_changed();
}

pub fn playlist_contains(id: i64, video_id: &str) -> bool {
    db().lock()
        .query_row(
            "SELECT 1 FROM playlist_items WHERE playlist_id=?1 AND video_id=?2",
            params![id, video_id],
            |_| Ok(()),
        )
        .optional()
        .ok()
        .flatten()
        .is_some()
}

/// Moves an item up (-1) or down (+1).
pub fn playlist_move(id: i64, video_id: &str, delta: i64) {
    let items = playlist_items(id);
    let Some(idx) = items.iter().position(|v| v.id == video_id) else { return };
    let target = idx as i64 + delta;
    if target < 0 || target >= items.len() as i64 {
        return;
    }
    let mut ids: Vec<String> = items.iter().map(|v| v.id.clone()).collect();
    ids.swap(idx, target as usize);
    let conn = db().lock();
    for (i, vid) in ids.iter().enumerate() {
        let _ = conn.execute(
            "UPDATE playlist_items SET position=?3 WHERE playlist_id=?1 AND video_id=?2",
            params![id, vid, i as i64],
        );
    }
    drop(conn);
    playlists_changed();
}

pub fn saved_playlists() -> Vec<crate::api::types::PlaylistItem> {
    let conn = db().lock();
    let mut st = conn.prepare("SELECT json FROM saved_playlists ORDER BY added_at DESC").unwrap();
    st.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|j| serde_json::from_str(&j).ok())
        .collect()
}

pub fn save_playlist(p: &crate::api::types::PlaylistItem, save: bool) {
    let conn = db().lock();
    let _ = if save {
        conn.execute(
            "INSERT OR REPLACE INTO saved_playlists VALUES (?1, ?2, ?3)",
            params![p.id, serde_json::to_string(p).unwrap_or_default(), crate::api::json::now()],
        )
    } else {
        conn.execute("DELETE FROM saved_playlists WHERE playlist_id=?1", [&p.id])
    };
}

pub fn is_playlist_saved(id: &str) -> bool {
    db().lock()
        .query_row("SELECT 1 FROM saved_playlists WHERE playlist_id=?1", [id], |_| Ok(()))
        .optional()
        .ok()
        .flatten()
        .is_some()
}

// ───────────────────────── per-channel speed ─────────────────────────

pub fn channel_speed(channel_id: &str) -> Option<f64> {
    memo(&SPEEDS, channel_id, || {
        db().lock()
            .query_row("SELECT speed FROM channel_speed WHERE channel_id=?1", [channel_id], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    })
}

pub fn set_channel_speed(channel_id: &str, speed: f64) {
    let _ = db().lock().execute(
        "INSERT INTO channel_speed VALUES (?1, ?2) ON CONFLICT(channel_id) DO UPDATE SET speed=excluded.speed",
        params![channel_id, speed],
    );
    memo_set(&SPEEDS, channel_id, Some(speed));
}

pub fn speed_reset_available(channel_id: &str) -> bool {
    channel_speed(channel_id).is_some()
}

pub fn clear_channel_speed(channel_id: &str) {
    let _ = db().lock().execute("DELETE FROM channel_speed WHERE channel_id=?1", [channel_id]);
    memo_set(&SPEEDS, channel_id, None);
}

// ───────────────────────── content filter ─────────────────────────

/// Returns true if the video should be hidden according to filtering settings.
pub fn is_filtered(v: &VideoItem, s: &Settings) -> bool {
    if v.is_short {
        return true;
    }
    if s.hide_live && v.is_live {
        return true;
    }
    if s.hide_upcoming && v.is_upcoming {
        return true;
    }
    if let Some(cid) = &v.channel_id {
        if s.blocked_channels.iter().any(|(id, _)| id == cid) {
            return true;
        }
    }
    if !s.blocked_keywords.is_empty() {
        let t = v.title.to_lowercase();
        if s.blocked_keywords.iter().any(|k| !k.trim().is_empty() && t.contains(&k.trim().to_lowercase())) {
            return true;
        }
    }
    false
}

/// Per-video values read while drawing (like state, channel speed), remembered
/// after the first database read.
static RATINGS: RwLock<Option<HashMap<String, i8>>> = RwLock::new(None);
static SPEEDS: RwLock<Option<HashMap<String, Option<f64>>>> = RwLock::new(None);

fn memo<V: Copy>(slot: &RwLock<Option<HashMap<String, V>>>, key: &str, load: impl FnOnce() -> V) -> V {
    if let Some(v) = slot.read().as_ref().and_then(|m| m.get(key).copied()) {
        return v;
    }
    let v = load();
    slot.write().get_or_insert_with(HashMap::new).insert(key.to_string(), v);
    v
}

fn memo_set<V>(slot: &RwLock<Option<HashMap<String, V>>>, key: &str, v: V) {
    slot.write().get_or_insert_with(HashMap::new).insert(key.to_string(), v);
}

/// Local like state of a video: 1 liked, -1 disliked, 0 none.
pub fn rating(video_id: &str) -> i8 {
    memo(&RATINGS, video_id, || kv_get(&format!("rating:{video_id}")).and_then(|s| s.parse().ok()).unwrap_or(0))
}

pub fn set_rating(video_id: &str, r: i8) {
    kv_set(&format!("rating:{video_id}"), &r.to_string());
    memo_set(&RATINGS, video_id, r);
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    #[test]
    fn a_bad_field_keeps_the_others() {
        let raw = serde_json::json!({
            "hide_comments": true,
            "blocked_keywords": ["spoiler"],
            "sb_actions": { "sponsor": "ask" },
            // wrong type, e.g. from another version
            "default_quality": "high",
            "not_a_setting": 1
        });
        let s = settings_from_value(raw);
        assert!(s.hide_comments);
        assert_eq!(s.blocked_keywords, vec!["spoiler".to_string()]);
        assert_eq!(s.sb_actions.get("sponsor").map(String::as_str), Some("ask"));
        assert_eq!(s.default_quality, Settings::default().default_quality);
    }

    #[test]
    fn damaged_database_is_rebuilt() {
        let dir = std::env::temp_dir().join(format!("st-rebuild-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("streamtube.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(TABLES).unwrap();
            for i in 0..300 {
                c.execute("INSERT INTO kv VALUES (?1, ?2)", params![format!("k{i}"), "x".repeat(200)]).unwrap();
            }
            c.execute("INSERT INTO subscriptions VALUES ('UC1', 'One', NULL, 1)", []).unwrap();
        }
        // scribble over a page in the middle of the file, as a damaged write would
        {
            use std::io::{Seek, SeekFrom, Write};
            let mut f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            // the header of a page in the middle of the kv table
            f.seek(SeekFrom::Start(4096 * 6)).unwrap();
            f.write_all(&[0xAB; 64]).unwrap();
        }
        let c = open_checked(&path);
        let ok: String = c.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap();
        assert_eq!(ok, "ok");
        let n: i64 = c.query_row("SELECT COUNT(*) FROM kv", [], |r| r.get(0)).unwrap();
        assert!(n > 100, "kept {n} rows");
        let damaged = std::fs::read_dir(&dir).unwrap().filter_map(Result::ok).any(|e| e.file_name().to_string_lossy().contains("damaged"));
        assert!(damaged, "the damaged file is kept");
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_users_config_is_the_default() {
        let s = Settings::default();
        assert_eq!(s.default_speed, 1.5);
        assert!(!s.remember_speed_per_channel, "every video starts at 1.5x");
        assert_eq!(s.volume, 65.0);
        assert_eq!(s.default_quality, 1080);
        assert_eq!((s.grid_columns, s.channel_grid_columns), (6, 8));
        assert!(s.hide_chat && !s.annotations && !s.hide_comments);
        assert!(!s.jump_ahead, "no AI jump-ahead button");
    }

    #[test]
    fn shorts_never_reach_a_feed() {
        let s = Settings::default();
        let short = VideoItem { id: "a".into(), is_short: true, ..Default::default() };
        let video = VideoItem { id: "b".into(), ..Default::default() };
        assert!(is_filtered(&short, &s));
        assert!(!is_filtered(&video, &s));
    }

    #[test]
    fn only_videos_watched_to_the_end_count_as_completed() {
        use super::is_fully_watched_progress as done;
        assert!(done(600.0, 600.0));
        assert!(done(588.0, 600.0), "98%");
        assert!(done(586.0, 600.0), "95% with under 15s left (end screen)");
        assert!(!done(570.0, 600.0), "95% but 30s left");
        assert!(!done(300.0, 600.0), "half watched stays in the feed");
        assert!(!done(3500.0, 3600.0) && done(3530.0, 3600.0), "long video: 98%");
        assert!(!done(0.0, 600.0) && !done(600.0, 0.0) && !done(10.0, -1.0));
        assert!(!done(f64::NAN, 600.0) && !done(600.0, f64::INFINITY));
    }

    #[test]
    fn original_titles_and_single_row_progress_lookup() {
        super::init();
        let vid = "storeUnitVid01";
        assert_eq!(super::original_title_get(vid), None);
        super::original_title_put(vid, "   ");
        assert_eq!(super::original_title_get(vid), None);
        super::original_title_put(vid, "El título original");
        assert_eq!(super::original_title_get(vid).as_deref(), Some("El título original"));
        super::original_title_put(vid, "El título actualizado");
        assert_eq!(super::original_title_get(vid).as_deref(), Some("El título actualizado"));

        let v = crate::api::types::VideoItem {
            id: vid.into(),
            title: "El título actualizado".into(),
            ..Default::default()
        };
        super::history_add(&v);
        super::history_progress(vid, 125.5, 600.0);
        let got = super::history_progress_for(vid);
        assert_eq!(got, Some((125.5, 600.0)));
        assert_eq!(super::history_progress_for("nonexistent_video_id"), None);
    }

    #[test]
    fn old_settings_json_defaults_new_opt_in_flags_to_false() {
        let s: Settings = serde_json::from_str(r#"{"theme":"dark"}"#).expect("serde default");
        assert!(!s.normalize_volume);
        assert!(!s.video_wheel_volume);
        assert!(!s.hide_home_feed);
        assert!(!s.always_scrollbars);
    }

    #[test]
    fn playlists_cache_invalidates_on_mutations() {
        super::init();
        let id = super::playlist_create("Cache Test PL");
        assert!(super::playlists().iter().any(|p| p.id == id && p.name == "Cache Test PL" && p.count == 0));

        super::playlist_rename(id, "Renamed Cache PL");
        assert!(super::playlists().iter().any(|p| p.id == id && p.name == "Renamed Cache PL"));

        let v = crate::api::types::VideoItem { id: "pl-cache-v1".into(), thumbnail: "https://t/1.jpg".into(), ..Default::default() };
        super::playlist_add(id, &v);
        assert!(super::playlists().iter().any(|p| p.id == id && p.count == 1 && p.thumbnail.as_deref() == Some("https://t/1.jpg")));

        super::playlist_remove(id, &v.id);
        assert!(super::playlists().iter().any(|p| p.id == id && p.count == 0));

        super::playlist_delete(id);
        assert!(!super::playlists().iter().any(|p| p.id == id));

        // Protected built-in playlists (Watch later / Favorites) must keep their items if delete is called.
        if let Some(protected) = super::playlists().into_iter().find(|p| p.protected) {
            let pv = crate::api::types::VideoItem { id: "pl-protected-v1".into(), ..Default::default() };
            super::playlist_add(protected.id, &pv);
            super::playlist_delete(protected.id);
            assert!(super::playlist_contains(protected.id, &pv.id), "protected playlist items must survive delete");
            super::playlist_remove(protected.id, &pv.id);
        }
    }
}

#[cfg(test)]
mod progress_queue_tests {
    use super::*;

    #[test]
    fn queued_progress_writes_land_in_order() {
        let v = crate::api::types::VideoItem { id: "queued-progress".into(), ..Default::default() };
        history_add(&v);
        for i in 1..=50 {
            history_progress_queued(&v.id, i as f64, 100.0, false);
        }
        history_progress_queued(&v.id, 77.0, 100.0, true);
        let got = history_list("", 500).into_iter().find(|h| h.video.id == v.id).map(|h| h.progress);
        assert_eq!(got, Some(77.0));
    }
}
