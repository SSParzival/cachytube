//! MPRIS: the desktop's media controls drive the active player. Plasma shows them
//! on the window preview and in the media widget, and routes the keyboard's and
//! headphones' play/pause/next keys to them.
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::mpsc;
use std::time::Instant;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

/// What the desktop asks the player to do.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Command {
    PlayPause,
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    /// relative, in seconds
    Seek(f64),
    /// absolute, in seconds
    SetPosition(f64),
    /// 0.0 - 1.0
    SetVolume(f64),
    SetRate(f64),
    Raise,
}

/// What the player shows the desktop.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    pub video_id: String,
    pub title: String,
    pub artist: String,
    pub art_url: String,
    /// seconds
    pub length: f64,
    pub position: f64,
    pub playing: bool,
    pub rate: f64,
    /// 0.0 - 1.0
    pub volume: f64,
    pub can_next: bool,
    /// a picture is shown (not audio only)
    pub video: bool,
}

impl State {
    fn has_track(&self) -> bool {
        !self.video_id.is_empty()
    }

    fn can_seek(&self) -> bool {
        self.length > 0.0
    }

    fn effective_rate(&self) -> f64 {
        if self.rate > 0.0 { self.rate } else { 1.0 }
    }

    fn status(&self) -> &'static str {
        match (self.has_track(), self.playing) {
            (false, _) => "Stopped",
            (true, true) => "Playing",
            (true, false) => "Paused",
        }
    }

    fn diff(&self, next: &State) -> Changed {
        let can_seek = self.can_seek() != next.can_seek();
        Changed {
            playback_status: self.status() != next.status(),
            metadata: self.video_id != next.video_id
                || self.title != next.title
                || self.artist != next.artist
                || self.art_url != next.art_url
                || (self.length - next.length).abs() > 0.5
                || can_seek,
            rate: self.effective_rate() != next.effective_rate(),
            volume: (self.volume - next.volume).abs() > 0.005,
            can_go_next: self.can_next != next.can_next,
            can_track: self.has_track() != next.has_track(),
            can_seek,
            inhibit: inhibit_wanted(self) != inhibit_wanted(next),
        }
    }

    /// The position now, running on from the last report while playing.
    fn position_now(&self, reported_at: Instant) -> f64 {
        let run = if self.playing { reported_at.elapsed().as_secs_f64() * self.rate } else { 0.0 };
        (self.position + run).min(self.length.max(self.position))
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Changed {
    playback_status: bool,
    metadata: bool,
    rate: bool,
    volume: bool,
    can_go_next: bool,
    can_track: bool,
    can_seek: bool,
    inhibit: bool,
}

impl Changed {
    fn any(&self) -> bool {
        self.playback_status
            || self.metadata
            || self.rate
            || self.volume
            || self.can_go_next
            || self.can_track
            || self.can_seek
            || self.inhibit
    }
}

struct Shared {
    state: State,
    at: Instant,
    commands: futures::channel::mpsc::UnboundedSender<Command>,
    /// wakes the D-Bus thread to announce changes
    changes: mpsc::Sender<Change>,
}

enum Change {
    Properties,
    Seeked(i64),
}

static SHARED: Mutex<Option<Shared>> = Mutex::new(None);

const PATH: &str = "/org/mpris/MediaPlayer2";

/// Starts the D-Bus service; commands arrive on the returned channel. Without a
/// session bus (or if registering fails) the app simply has no media controls.
pub fn start() -> futures::channel::mpsc::UnboundedReceiver<Command> {
    let (cmd_tx, cmd_rx) = futures::channel::mpsc::unbounded();
    let (change_tx, change_rx) = mpsc::channel();
    *SHARED.lock() = Some(Shared { state: State::default(), at: Instant::now(), commands: cmd_tx, changes: change_tx });
    let spawned = std::thread::Builder::new().name("mpris".into()).spawn(move || {
        if let Err(e) = serve(change_rx) {
            eprintln!("[mpris] media controls unavailable: {e}");
        }
    });
    if let Err(e) = spawned {
        eprintln!("[mpris] media controls unavailable: {e}");
    }
    cmd_rx
}

fn serve(changes: mpsc::Receiver<Change>) -> zbus::Result<()> {
    let builder = zbus::blocking::connection::Builder::session()?.serve_at(PATH, Root)?.serve_at(PATH, Player)?;
    // a second running copy (separate profile) takes an instance-qualified name, as the spec asks
    let conn = match builder.name("org.mpris.MediaPlayer2.cachytube")?.build() {
        Ok(c) => c,
        Err(_) => zbus::blocking::connection::Builder::session()?
            .serve_at(PATH, Root)?
            .serve_at(PATH, Player)?
            .name(format!("org.mpris.MediaPlayer2.cachytube.instance{}", std::process::id()))?
            .build()?,
    };
    let player = conn.object_server().interface::<_, Player>(PATH)?;
    let mut inhibit = Inhibitor::default();
    let mut announced = State::default();
    for change in changes {
        let emitter = player.signal_emitter();
        let iface = player.get();
        match change {
            Change::Seeked(us) => {
                futures::executor::block_on(Player::seeked(emitter, us))?;
            }
            Change::Properties => {
                let curr = read(|s, _| s.clone());
                let diff = announced.diff(&curr);
                if diff.inhibit {
                    inhibit.apply(&conn, inhibit_wanted(&curr));
                }
                futures::executor::block_on(emit_changed(&iface, emitter, &diff))?;
                announced = curr;
            }
        }
    }
    Ok(())
}

async fn emit_changed(iface: &Player, emitter: &SignalEmitter<'_>, d: &Changed) -> zbus::Result<()> {
    // Emit capabilities and metadata before PlaybackStatus so observers react with up-to-date state.
    if d.can_track {
        iface.can_play_changed(emitter).await?;
        iface.can_pause_changed(emitter).await?;
        iface.can_go_previous_changed(emitter).await?;
    }
    if d.can_seek {
        iface.can_seek_changed(emitter).await?;
    }
    if d.can_go_next {
        iface.can_go_next_changed(emitter).await?;
    }
    if d.metadata {
        iface.metadata_changed(emitter).await?;
    }
    if d.rate {
        iface.rate_changed(emitter).await?;
    }
    if d.volume {
        iface.volume_changed(emitter).await?;
    }
    if d.playback_status {
        iface.playback_status_changed(emitter).await?;
    }
    Ok(())
}

/// Reports the active player's state; announces what changed (cheap when nothing did).
pub fn publish(next: State) {
    let mut guard = SHARED.lock();
    let Some(shared) = guard.as_mut() else { return };
    let prev = std::mem::replace(&mut shared.state, next);
    let expected = prev.position_now(shared.at);
    shared.at = Instant::now();
    let s = &shared.state;
    if prev.diff(s).any() {
        let _ = shared.changes.send(Change::Properties);
    }
    // a jump the desktop couldn't have predicted from the rate: a seek
    if s.video_id == prev.video_id && (s.position - expected).abs() > 1.5 {
        let _ = shared.changes.send(Change::Seeked(micros(s.position)));
    }
}

/// What to keep the desktop from doing: (blank or lock the screen, suspend).
fn inhibit_wanted(s: &State) -> (bool, bool) {
    let playing = s.playing && !s.video_id.is_empty();
    (playing && s.video, playing)
}

/// Cookies of the inhibitions held while playing. Plasma drops them by itself when
/// the app's D-Bus connection closes, so a crash never leaves the screen awake.
#[derive(Default)]
struct Inhibitor {
    screen: Option<u32>,
    sleep: Option<u32>,
}

/// (service, object, interface): screen blanking and locking (KWin), suspend (PowerDevil)
const SCREEN: [&str; 3] = ["org.freedesktop.ScreenSaver", "/org/freedesktop/ScreenSaver", "org.freedesktop.ScreenSaver"];
const SLEEP: [&str; 3] =
    ["org.freedesktop.PowerManagement", "/org/freedesktop/PowerManagement/Inhibit", "org.freedesktop.PowerManagement.Inhibit"];

impl Inhibitor {
    fn apply(&mut self, conn: &zbus::blocking::Connection, (screen, sleep): (bool, bool)) {
        hold(conn, &mut self.screen, screen, SCREEN);
        hold(conn, &mut self.sleep, sleep, SLEEP);
    }
}

fn hold(conn: &zbus::blocking::Connection, cookie: &mut Option<u32>, want: bool, [dest, path, iface]: [&str; 3]) {
    match (want, *cookie) {
        (true, None) => match conn.call_method(Some(dest), path, Some(iface), "Inhibit", &("Cachytube", "Playing a video")) {
            Ok(reply) => *cookie = reply.body().deserialize::<u32>().ok(),
            Err(e) => eprintln!("[mpris] {iface}.Inhibit failed: {e}"),
        },
        (false, Some(c)) => {
            *cookie = None;
            if let Err(e) = conn.call_method(Some(dest), path, Some(iface), "UnInhibit", &(c,)) {
                eprintln!("[mpris] {iface}.UnInhibit failed: {e}");
            }
        }
        _ => {}
    }
}

fn send(cmd: Command) {
    if let Some(s) = SHARED.lock().as_ref() {
        let _ = s.commands.unbounded_send(cmd);
    }
}

fn read<T>(f: impl FnOnce(&State, Instant) -> T) -> T {
    let guard = SHARED.lock();
    match guard.as_ref() {
        Some(s) => f(&s.state, s.at),
        None => f(&State::default(), Instant::now()),
    }
}

fn micros(secs: f64) -> i64 {
    (secs.max(0.0) * 1_000_000.0) as i64
}

/// D-Bus object paths allow only [A-Za-z0-9_]; video ids also use '-'.
fn track_id(video_id: &str) -> String {
    let safe: String = video_id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    if safe.is_empty() { "/org/mpris/MediaPlayer2/TrackList/NoTrack".into() } else { format!("/org/cachytube/track/v{safe}") }
}

fn metadata(s: &State) -> HashMap<String, OwnedValue> {
    let mut m = HashMap::new();
    let mut put = |k: &str, v: Value<'_>| {
        if let Ok(v) = OwnedValue::try_from(v) {
            m.insert(k.to_string(), v);
        }
    };
    if let Ok(p) = ObjectPath::try_from(track_id(&s.video_id)) {
        put("mpris:trackid", Value::from(p));
    }
    if s.video_id.is_empty() {
        return m;
    }
    put("xesam:title", Value::from(s.title.as_str()));
    put("xesam:artist", Value::from(vec![s.artist.clone()]));
    put("xesam:url", Value::from(format!("https://www.youtube.com/watch?v={}", s.video_id)));
    if !s.art_url.is_empty() {
        put("mpris:artUrl", Value::from(s.art_url.as_str()));
    }
    if s.length > 0.0 {
        put("mpris:length", Value::from(micros(s.length)));
    }
    m
}

struct Root;

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    fn raise(&self) {
        send(Command::Raise);
    }

    fn quit(&self) {}

    #[zbus(property)]
    fn can_quit(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn can_raise(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn identity(&self) -> String {
        "Cachytube".into()
    }

    /// matches cachytube.desktop, so Plasma ties the controls to the app's window
    #[zbus(property)]
    fn desktop_entry(&self) -> String {
        "cachytube".into()
    }

    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

struct Player;

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    fn next(&self) {
        send(Command::Next);
    }

    fn previous(&self) {
        send(Command::Previous);
    }

    fn pause(&self) {
        send(Command::Pause);
    }

    fn play_pause(&self) {
        send(Command::PlayPause);
    }

    fn stop(&self) {
        send(Command::Stop);
    }

    fn play(&self) {
        send(Command::Play);
    }

    fn seek(&self, offset: i64) {
        send(Command::Seek(offset as f64 / 1_000_000.0));
    }

    fn set_position(&self, track: ObjectPath<'_>, position: i64) {
        // the spec ignores requests for a track that is no longer current
        if read(|s, _| track_id(&s.video_id)) == track.as_str() {
            send(Command::SetPosition(position as f64 / 1_000_000.0));
        }
    }

    fn open_uri(&self, _uri: String) {}

    #[zbus(signal)]
    async fn seeked(emitter: &SignalEmitter<'_>, position: i64) -> zbus::Result<()>;

    #[zbus(property)]
    fn playback_status(&self) -> String {
        read(|s, _| s.status().to_string())
    }

    #[zbus(property)]
    fn rate(&self) -> f64 {
        read(|s, _| s.effective_rate())
    }

    /// the spec asks a rate of 0 to act as Pause
    #[zbus(property)]
    fn set_rate(&mut self, rate: f64) {
        send(if rate > 0.0 { Command::SetRate(rate.clamp(0.25, 4.0)) } else { Command::Pause });
    }

    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        read(|s, _| metadata(s))
    }

    #[zbus(property)]
    fn volume(&self) -> f64 {
        read(|s, _| s.volume)
    }

    #[zbus(property)]
    fn set_volume(&mut self, volume: f64) {
        send(Command::SetVolume(volume.clamp(0.0, 1.0)));
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        read(|s, at| micros(s.position_now(at)))
    }

    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        0.25
    }

    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        4.0
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        read(|s, _| s.can_next)
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        read(|s, _| s.has_track())
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        read(|s, _| s.has_track())
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        read(|s, _| s.has_track())
    }

    #[zbus(property)]
    fn can_seek(&self) -> bool {
        read(|s, _| s.can_seek())
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_control(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{State, inhibit_wanted, metadata, track_id};

    #[test]
    fn track_ids_are_valid_object_paths() {
        for id in ["dQw4w9WgXcQ", "a-b_c-D", ""] {
            assert!(zbus::zvariant::ObjectPath::try_from(track_id(id)).is_ok(), "{id}");
        }
        assert_ne!(track_id("a-b"), track_id("a_c"));
    }

    #[test]
    fn status_and_metadata_follow_the_video() {
        let mut s = State::default();
        assert_eq!(s.status(), "Stopped");
        assert_eq!(metadata(&s).len(), 1, "only the no-track id");
        s = State { video_id: "dQw4w9WgXcQ".into(), title: "T".into(), artist: "A".into(), length: 212.0, rate: 1.0, ..State::default() };
        assert_eq!(s.status(), "Paused");
        s.playing = true;
        assert_eq!(s.status(), "Playing");
        let m = metadata(&s);
        for k in ["mpris:trackid", "xesam:title", "xesam:artist", "xesam:url", "mpris:length"] {
            assert!(m.contains_key(k), "{k}");
        }
    }

    #[test]
    fn inhibits_while_playing_and_the_screen_only_with_a_picture() {
        let mut s = State { video_id: "x".into(), playing: true, video: true, ..State::default() };
        assert_eq!(inhibit_wanted(&s), (true, true));
        s.video = false;
        assert_eq!(inhibit_wanted(&s), (false, true), "audio only: the screen may blank");
        s.playing = false;
        assert_eq!(inhibit_wanted(&s), (false, false));
        let stopped = State { playing: true, video: true, ..State::default() };
        assert_eq!(inhibit_wanted(&stopped), (false, false), "no video loaded");
    }

    #[test]
    fn position_runs_on_while_playing_only() {
        let at = std::time::Instant::now() - std::time::Duration::from_secs(2);
        let mut s = State { video_id: "x".into(), position: 10.0, length: 100.0, rate: 1.5, playing: true, ..State::default() };
        assert!((s.position_now(at) - 13.0).abs() < 0.1);
        s.playing = false;
        assert_eq!(s.position_now(at), 10.0);
    }

    #[test]
    fn diff_tracks_capability_and_property_changes() {
        use super::Changed;

        let stopped = State::default();
        let playing = State {
            video_id: "dQw4w9WgXcQ".into(),
            title: "T".into(),
            artist: "A".into(),
            length: 212.0,
            playing: true,
            rate: 1.0,
            video: true,
            ..State::default()
        };
        assert_eq!(
            stopped.diff(&playing),
            Changed {
                playback_status: true,
                metadata: true,
                can_track: true,
                can_seek: true,
                inhibit: true,
                ..Changed::default()
            }
        );

        let paused = State { playing: false, ..playing.clone() };
        let only_status_and_inhibit = Changed { playback_status: true, inhibit: true, ..Changed::default() };
        assert_eq!(playing.diff(&paused), only_status_and_inhibit);
        assert_eq!(paused.diff(&playing), only_status_and_inhibit);

        assert_eq!(
            playing.diff(&stopped),
            Changed {
                playback_status: true,
                metadata: true,
                can_track: true,
                can_seek: true,
                inhibit: true,
                ..Changed::default()
            }
        );

        let no_len = State { length: 0.0, ..playing.clone() };
        let short_len = State { length: 0.3, ..no_len.clone() };
        assert_eq!(
            no_len.diff(&short_len),
            Changed { metadata: true, can_seek: true, ..Changed::default() }
        );

        let faster = State { rate: 1.75, ..playing.clone() };
        assert_eq!(playing.diff(&faster), Changed { rate: true, ..Changed::default() });

        let tiny_vol = State { volume: 0.004, ..playing.clone() };
        assert!(!playing.diff(&tiny_vol).any());
        let real_vol = State { volume: 0.01, ..playing.clone() };
        assert_eq!(playing.diff(&real_vol), Changed { volume: true, ..Changed::default() });

        let with_next = State { can_next: true, ..playing.clone() };
        assert_eq!(playing.diff(&with_next), Changed { can_go_next: true, ..Changed::default() });

        let audio_only = State { video: false, ..playing.clone() };
        assert_eq!(playing.diff(&audio_only), Changed { inhibit: true, ..Changed::default() });
    }
}
