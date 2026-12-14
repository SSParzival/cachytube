//! Thumbnail/avatar memory: a bounded image cache.
//!
//! gpui keeps every image it has ever decoded unless an image cache is given, so
//! browsing for a while grows memory without limit. This cache keeps recently
//! shown images and frees the rest whenever the user moves to another page, and
//! while one long page is scrolled, the images that went off screen.
use gpui_kit::*;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

/// Web images are decoded no larger than this (Shorts covers come as 1080x1920,
/// but are never drawn that big); every image stays decoded in memory.
const MAX_W: u32 = 1280;
const MAX_H: u32 = 720;

type LoadResult = Result<Arc<RenderImage>, ImageCacheError>;

enum Own {
    Loading(HashSet<EntityId>),
    Done(LoadResult),
}

enum Slot {
    /// app assets (logo SVGs and such): gpui's own loader
    Gpui(ImageCacheItem),
    /// web images: fetched and downscaled here
    Web(Rc<RefCell<Own>>, Task<()>),
}

impl Slot {
    fn get(&self) -> Option<LoadResult> {
        match self {
            Slot::Gpui(i) => i.get(),
            Slot::Web(st, _) => match &*st.borrow() {
                Own::Done(r) => Some(r.clone()),
                Own::Loading(_) => None,
            },
        }
    }

    fn use_image(&self, window: &Window) -> Option<LoadResult> {
        match self {
            Slot::Gpui(i) => i.use_image(window),
            Slot::Web(st, _) => match &mut *st.borrow_mut() {
                Own::Done(r) => Some(r.clone()),
                Own::Loading(views) => {
                    views.insert(window.current_view());
                    None
                }
            },
        }
    }

    fn new(resource: &Resource, cx: &mut App) -> Self {
        let url = match resource {
            Resource::Uri(u) if u.starts_with("http") => u.to_string(),
            _ => return Slot::Gpui(ImageCacheItem::new(resource, cx)),
        };
        let state = Rc::new(RefCell::new(Own::Loading(HashSet::default())));
        let work = cx.background_executor().spawn(async move { fetch_decode(&url) });
        let weak = Rc::downgrade(&state);
        let task = cx.spawn(async move |cx| {
            let result = work.await.map_err(|e| ImageCacheError::Other(Arc::new(e)));
            let Some(state) = weak.upgrade() else { return };
            let prev = std::mem::replace(&mut *state.borrow_mut(), Own::Done(result));
            if let Own::Loading(views) = prev {
                cx.update(|cx| {
                    for v in views {
                        cx.notify(v);
                    }
                });
            }
        });
        Slot::Web(state, task)
    }
}

/// Video thumbnails (YouTube's or DeArrow's) are only ever drawn as cards (about
/// 370px wide on a 2560px screen with 6 columns), so they are kept at 480x270: a
/// quarter of the memory of a 1280x720 one. Banners and other images keep the larger limit.
fn max_size(url: &str) -> (u32, u32) {
    if url.contains("ytimg.com/vi") || url.contains("dearrow-thumb.ajay.app/") { (480, 270) } else { (MAX_W, MAX_H) }
}

const MAX_CONCURRENT_DECODES: usize = 8;

/// Bounds concurrent image downloads/decodes so fast scrolling through multi-column
/// feeds never spikes peak RSS with dozens of simultaneous full-size RGBA buffers.
struct DecodeGate {
    max: usize,
    active: parking_lot::Mutex<usize>,
    cv: parking_lot::Condvar,
}

impl DecodeGate {
    const fn new(max: usize) -> Self {
        Self {
            max,
            active: parking_lot::Mutex::new(0),
            cv: parking_lot::Condvar::new(),
        }
    }

    fn acquire(&self) -> DecodePermit<'_> {
        let mut active = self.active.lock();
        while *active >= self.max {
            self.cv.wait(&mut active);
        }
        *active += 1;
        DecodePermit(self)
    }
}

struct DecodePermit<'a>(&'a DecodeGate);

impl Drop for DecodePermit<'_> {
    fn drop(&mut self) {
        let mut active = self.0.active.lock();
        *active = active.saturating_sub(1);
        self.0.cv.notify_one();
    }
}

static DECODE_GATE: DecodeGate = DecodeGate::new(MAX_CONCURRENT_DECODES);

/// Downloads an image and decodes it (BGRA, like gpui), shrinking oversized ones.
fn fetch_decode(url: &str) -> anyhow::Result<Arc<RenderImage>> {
    let _permit = DECODE_GATE.acquire();
    let bytes = crate::api::http::get_bytes(url, &[])?;
    if let Some(frames) = animated(&bytes) {
        return Ok(Arc::new(RenderImage::new(frames)));
    }
    let img = image::load_from_memory(&bytes)?;
    let (w, h) = (img.width(), img.height());
    let (max_w, max_h) = max_size(url);
    let mut rgba = if w > max_w || h > max_h {
        let k = (max_w as f32 / w as f32).min(max_h as f32 / h as f32);
        let (nw, nh) = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
        let small = image::imageops::resize(&img.into_rgba8(), nw, nh, image::imageops::FilterType::Triangle);
        // the full-size decode just freed is several times the kept image
        crate::mem::trim_soon();
        small
    } else {
        img.into_rgba8()
    };
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    Ok(Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(rgba)])))
}

/// Animated images are kept this small (they're drawn at most 240px wide), cut
/// off after this many frames, and shrunk further to fit a memory budget, so one
/// GIF can't take much memory.
const ANIM_MAX: u32 = 240;
const ANIM_FRAMES: usize = 150;
const ANIM_BUDGET: f32 = 6.0 * 1024.0 * 1024.0;

/// Every frame of an animated GIF or WebP (BGRA, scaled down), or None for a still image.
fn animated(bytes: &[u8]) -> Option<smallvec::SmallVec<[image::Frame; 1]>> {
    use image::AnimationDecoder;
    use std::io::Cursor;
    let frames: Vec<image::Frame> = match image::guess_format(bytes).ok()? {
        image::ImageFormat::Gif => image::codecs::gif::GifDecoder::new(Cursor::new(bytes)).ok()?.into_frames().take(ANIM_FRAMES).collect::<Result<_, _>>().ok()?,
        image::ImageFormat::WebP => {
            let d = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes)).ok()?;
            if !d.has_animation() {
                return None;
            }
            d.into_frames().take(ANIM_FRAMES).collect::<Result<_, _>>().ok()?
        }
        _ => return None,
    };
    if frames.len() < 2 {
        return None;
    }
    // long animations keep every other frame, each shown twice as long
    let step = if frames.len() > 40 { 2 } else { 1 };
    let count = frames.len().div_ceil(step);
    let (fw, fh) = frames[0].buffer().dimensions();
    let fit = (ANIM_BUDGET / (count as f32 * 4.0 * fw.max(1) as f32 * fh.max(1) as f32)).sqrt();
    let k = (ANIM_MAX as f32 / fw.max(1) as f32).min(ANIM_MAX as f32 / fh.max(1) as f32).min(fit).min(1.0);
    Some(
        frames
            .into_iter()
            .step_by(step)
            .map(|f| {
                // a frame time of 0-10 ms means "default" in GIFs; browsers show those for 100 ms
                let (n, d) = f.delay().numer_denom_ms();
                let (n, d) = if d == 0 || n as f32 / (d as f32) <= 10.0 { (100, 1) } else { (n, d) };
                let delay = image::Delay::from_numer_denom_ms(n * step as u32, d);
                let buf = f.into_buffer();
                let (w, h) = buf.dimensions();
                let mut buf = if k < 1.0 {
                    image::imageops::resize(&buf, ((w as f32 * k) as u32).max(1), ((h as f32 * k) as u32).max(1), image::imageops::FilterType::Triangle)
                } else {
                    buf
                };
                for px in buf.chunks_exact_mut(4) {
                    px.swap(0, 2);
                }
                image::Frame::from_parts(buf, 0, 0, delay)
            })
            .collect(),
    )
}

/// Decoded images above this are freed, least recently shown first.
const BUDGET_BYTES: usize = 48 * 1024 * 1024;

/// On the current page, an image last drawn this long before the newest draw has
/// scrolled off screen (everything on screen is drawn in the same frame).
const OFF_SCREEN_AFTER: std::time::Duration = std::time::Duration::from_secs(1);

struct Entry {
    item: Slot,
    /// navigation generation in which it was last drawn
    used_gen: u64,
    /// render counter when it was last drawn (orders entries of the same generation)
    used_tick: u64,
    /// when it was last drawn
    used_at: std::time::Instant,
    bytes: usize,
}

pub struct LruImageCache {
    items: HashMap<u64, Entry>,
    gen_: u64,
    tick: u64,
    /// sum of `bytes` over `items`
    total: usize,
    /// a trim of the current page is scheduled
    trim_pending: bool,
}

#[derive(Clone)]
pub struct Images(pub Entity<LruImageCache>);
impl Global for Images {}

pub fn init(cx: &mut App) -> Entity<LruImageCache> {
    let e = cx.new(|_| LruImageCache { items: HashMap::new(), gen_: 0, tick: 0, total: 0, trim_pending: false });
    cx.set_global(Images(e.clone()));
    // STREAMTUBE_IMAGE_STATS=<file>: write what the cache holds every few seconds (diagnostics)
    if let Some(path) = std::env::var_os("STREAMTUBE_IMAGE_STATS") {
        let e2 = e.clone();
        cx.spawn(async move |cx| loop {
            cx.background_executor().timer(std::time::Duration::from_secs(4)).await;
            let line = cx.update(|cx| {
                let c = e2.read(cx);
                let mut sizes: Vec<(usize, String)> = c
                    .items
                    .values()
                    .filter_map(|e| e.item.get().and_then(|r| r.ok()).map(|i| (size_of(&i), format!("{:?}", i.size(0)))))
                    .collect();
                sizes.sort_by(|a, b| b.0.cmp(&a.0));
                let total: usize = sizes.iter().map(|s| s.0).sum();
                format!("images={} decoded={}MB largest={:?}\n", sizes.len(), total / 1048576, sizes.iter().take(5).map(|s| &s.1).collect::<Vec<_>>())
            });
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
                let _ = f.write_all(line.as_bytes());
            }
        })
        .detach();
    }
    e
}

fn key(r: &Resource) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    r.hash(&mut h);
    h.finish()
}

fn size_of(img: &Arc<RenderImage>) -> usize {
    let s = img.size(0);
    (s.width.0.max(0) as usize) * (s.height.0.max(0) as usize) * 4 * img.frame_count().max(1)
}

impl ImageCache for LruImageCache {
    fn load(&mut self, resource: &Resource, window: &mut Window, cx: &mut App) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        self.tick += 1;
        let (g, t, now) = (self.gen_, self.tick, std::time::Instant::now());
        let e = self.items.entry(key(resource)).or_insert_with(|| Entry {
            item: Slot::new(resource, cx),
            used_gen: g,
            used_tick: t,
            used_at: now,
            bytes: 0,
        });
        e.used_gen = g;
        e.used_tick = t;
        e.used_at = now;
        let r = e.item.use_image(window);
        if e.bytes == 0 {
            if let Some(Ok(img)) = &r {
                e.bytes = size_of(img);
                self.total += e.bytes;
            }
        }
        // Scrolling a long page draws new images without navigating, so free what
        // went off screen shortly after (once the scroll settles into a frame).
        if self.total > BUDGET_BYTES && !self.trim_pending {
            if let Some(images) = cx.try_global::<Images>().map(|i| i.0.clone()) {
                self.trim_pending = true;
                cx.spawn(async move |cx| {
                    cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
                    let _ = cx.update(|cx| {
                        let freed = images.update(cx, |c, cx| {
                            c.trim_pending = false;
                            c.trim_off_screen(cx)
                        });
                        if freed {
                            crate::mem::trim_soon();
                            crate::ui::app::refresh_all_pages(cx);
                        }
                    });
                })
                .detach();
            }
        }
        r
    }
}

/// Computes keys to evict (least recently shown first) until `total <= budget * 3 / 4`.
fn eviction_keys(
    entries: &[(u64, u64, u64, std::time::Instant, usize)],
    mut total: usize,
    budget: usize,
    cur_gen: u64,
    newest: Option<std::time::Instant>,
    include_off_screen: bool,
) -> Vec<u64> {
    if total <= budget {
        return Vec::new();
    }
    let mut old: Vec<(u64, u64, u64, usize)> = entries
        .iter()
        .filter(|&&(_, used_gen, _, used_at, _)| {
            used_gen < cur_gen
                || (include_off_screen && newest.is_some_and(|n| used_at + OFF_SCREEN_AFTER < n))
        })
        .map(|&(k, used_gen, used_tick, _, bytes)| (used_gen, used_tick, k, bytes))
        .collect();
    old.sort_unstable();
    let target = budget * 3 / 4;
    let mut out = Vec::new();
    for (_, _, k, bytes) in old {
        if total <= target {
            break;
        }
        total = total.saturating_sub(bytes);
        out.push(k);
    }
    out
}

impl LruImageCache {
    /// Frees images not drawn on the current page until the cache is within budget.
    fn trim(&mut self, cx: &mut App) -> bool {
        self.trim_where(false, cx)
    }

    /// Like `trim`, and also frees images of the current page that were scrolled
    /// off screen (not drawn in the newest frame).
    fn trim_off_screen(&mut self, cx: &mut App) -> bool {
        self.trim_where(true, cx)
    }

    fn trim_where(&mut self, include_off_screen: bool, cx: &mut App) -> bool {
        if self.total <= BUDGET_BYTES {
            return false;
        }
        let newest = include_off_screen.then(|| self.items.values().map(|e| e.used_at).max()).flatten();
        let entries: Vec<(u64, u64, u64, std::time::Instant, usize)> = self
            .items
            .iter()
            .map(|(&k, e)| (k, e.used_gen, e.used_tick, e.used_at, e.bytes))
            .collect();
        let keys = eviction_keys(&entries, self.total, BUDGET_BYTES, self.gen_, newest, include_off_screen);
        let mut freed = false;
        for k in keys {
            if let Some(e) = self.items.remove(&k) {
                self.total = self.total.saturating_sub(e.bytes);
                if let Some(Ok(img)) = e.item.get() {
                    cx.drop_image(img, None);
                }
                freed = true;
            }
        }
        freed
    }
}

/// Called when the user navigates: images drawn from now on belong to the new page.
/// A moment later (once the new page has drawn), images over budget are freed and
/// the pages kept for Back/Forward are told to redraw, so they reload what they need.
pub fn on_navigate(cx: &mut App) {
    let Some(images) = cx.try_global::<Images>().map(|i| i.0.clone()) else { return };
    images.update(cx, |c, _| c.gen_ += 1);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(std::time::Duration::from_millis(1500)).await;
        let _ = cx.update(|cx| {
            let freed = images.update(cx, |c, cx| c.trim(cx));
            if freed {
                crate::mem::trim_soon();
                crate::ui::app::refresh_all_pages(cx);
            }
        });
    })
    .detach();
}

// ───────────────────────── animated images ─────────────────────────

/// A GIF or animated WebP (a comment's image) drawn at its own frame rate and only
/// while on screen. gpui's `img` asks for a new frame on every display refresh while
/// any animated image exists, re-rendering the whole page 60 times a second even
/// when the image is scrolled away or shows 10 frames a second.
pub struct AnimatedImage {
    id: ElementId,
    uri: SharedUri,
    size: Size<Pixels>,
    radius: Pixels,
}

pub fn animated_image(id: impl Into<ElementId>, uri: impl Into<SharedUri>, size: Size<Pixels>, radius: Pixels) -> AnimatedImage {
    AnimatedImage { id: id.into(), uri: uri.into(), size, radius }
}

/// When the animation started, and the redraw already asked for.
struct AnimClock {
    start: std::time::Instant,
    wake: Option<std::time::Instant>,
}

/// The frame showing `elapsed` into a loop with these frame times, and how long it stays.
fn frame_at(delays: &[std::time::Duration], elapsed: std::time::Duration) -> (usize, std::time::Duration) {
    let total: std::time::Duration = delays.iter().sum();
    if delays.is_empty() || total.is_zero() {
        return (0, std::time::Duration::MAX);
    }
    let mut t = std::time::Duration::from_nanos((elapsed.as_nanos() % total.as_nanos()) as u64);
    for (i, d) in delays.iter().enumerate() {
        if t < *d {
            return (i, *d - t);
        }
        t -= *d;
    }
    (0, delays[0])
}

impl IntoElement for AnimatedImage {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for AnimatedImage {
    type RequestLayoutState = ();
    type PrepaintState = Option<(Arc<RenderImage>, usize)>;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = self.size.width.into();
        style.size.height = self.size.height.into();
        style.flex_shrink = 0.;
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let images = cx.try_global::<Images>()?.0.clone();
        let resource = Resource::Uri(self.uri.clone());
        let data = images.update(cx, |c, cx| c.load(&resource, window, cx))?.ok()?;
        let frames = data.frame_count();
        let animate = frames > 1 && window.is_window_active() && !cx.reduce_motion() && window.content_mask().bounds.intersects(&bounds);
        let view = window.current_view();
        let frame = window.with_element_state(id?, |clock: Option<AnimClock>, window| {
            let now = std::time::Instant::now();
            let mut clock = clock.unwrap_or(AnimClock { start: now, wake: None });
            if !animate {
                return (0, clock);
            }
            let delays: Vec<std::time::Duration> = (0..frames).map(|i| data.delay(i).into()).collect();
            let (frame, left) = frame_at(&delays, now - clock.start);
            // one pending redraw at a time, at the moment the next frame is due
            if clock.wake.is_none_or(|w| w <= now) && left != std::time::Duration::MAX {
                clock.wake = Some(now + left);
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor().timer(left).await;
                        let _ = cx.update(|_, cx| cx.notify(view));
                    })
                    .detach();
            }
            (frame, clock)
        });
        Some((data, frame))
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        state: &mut Self::PrepaintState,
        window: &mut Window,
        _: &mut App,
    ) {
        if let Some((data, frame)) = state.take() {
            let _ = window.paint_image(bounds, bounds, Corners::all(self.radius), data, frame, false);
        }
    }
}

#[cfg(test)]
mod anim_tests {
    use super::frame_at;
    use std::time::Duration;

    #[test]
    fn frames_follow_their_own_delays_and_loop() {
        let ms = Duration::from_millis;
        let d = [ms(100), ms(50), ms(200)];
        assert_eq!(frame_at(&d, ms(0)), (0, ms(100)));
        assert_eq!(frame_at(&d, ms(120)), (1, ms(30)));
        assert_eq!(frame_at(&d, ms(150)), (2, ms(200)));
        assert_eq!(frame_at(&d, ms(350 + 10)), (0, ms(90)), "loops");
        assert_eq!(frame_at(&[], ms(5)).0, 0);
        assert_eq!(frame_at(&[Duration::ZERO], ms(5)), (0, Duration::MAX), "no timing: stays still");
    }
}

#[cfg(test)]
mod tests {
    use super::{DecodeGate, MAX_H, MAX_W, OFF_SCREEN_AFTER, eviction_keys, max_size};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    #[test]
    fn thumbnails_are_kept_small_and_banners_sharp() {
        assert_eq!(max_size("https://i.ytimg.com/vi/aqz-KE-bpKQ/hq720.jpg"), (480, 270));
        assert_eq!(max_size("https://i.ytimg.com/vi_webp/aqz-KE-bpKQ/maxresdefault.webp"), (480, 270));
        assert_eq!(max_size("https://yt3.googleusercontent.com/banner=w2560"), (MAX_W, MAX_H));
        let dearrow = crate::api::services::dearrow_thumbnail_url("aqz-KE-bpKQ", 12.5);
        assert_eq!(max_size(&dearrow), (480, 270), "DeArrow thumbnails are card thumbnails too");
    }

    #[test]
    fn eviction_keys_trims_off_screen_items_down_to_three_quarters_budget() {
        let now = Instant::now();
        let old_time = now - OFF_SCREEN_AFTER - Duration::from_millis(200);
        // 4 items of 30 each = 120 > budget 100 (target 75)
        let entries = vec![
            (1, 1, 1, old_time, 30), // scrolled off-screen, oldest
            (2, 1, 2, old_time, 30), // scrolled off-screen, second oldest
            (3, 1, 3, now, 30),      // visible in newest frame
            (4, 1, 4, now, 30),      // visible in newest frame
        ];
        // Without off-screen flag, nothing in current gen=1 is evicted.
        assert!(eviction_keys(&entries, 120, 100, 1, Some(now), false).is_empty());
        // With off-screen flag, evicts keys 1 and 2 (120 -> 60 <= 75), keeping 3 and 4.
        assert_eq!(eviction_keys(&entries, 120, 100, 1, Some(now), true), vec![1, 2]);
        // Under budget: nothing evicted.
        assert!(eviction_keys(&entries, 90, 100, 1, Some(now), true).is_empty());
    }

    #[test]
    fn decode_gate_caps_concurrency() {
        let gate = Arc::new(DecodeGate::new(3));
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut hs = Vec::new();
        for _ in 0..12 {
            let (gate, active, peak) = (gate.clone(), active.clone(), peak.clone());
            hs.push(std::thread::spawn(move || {
                let _p = gate.acquire();
                let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(cur, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(15));
                active.fetch_sub(1, Ordering::SeqCst);
            }));
        }
        for h in hs {
            h.join().unwrap();
        }
        assert!(peak.load(Ordering::SeqCst) <= 3);
    }
}
