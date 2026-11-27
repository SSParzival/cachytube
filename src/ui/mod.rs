pub mod app;
pub mod cards;
pub mod image_cache;
pub mod pages;
pub mod pip;
pub mod slot;
pub mod widgets;

use gpui_kit::*;
pub use gpui_kit::prelude::*;
use std::sync::Arc;

// ───────────────────────── palette ─────────────────────────

#[derive(Clone, Copy)]
pub struct Pal {
    pub dark: bool,
    pub bg: Hsla,
    pub surface: Hsla,
    pub surface2: Hsla,
    pub hover: Hsla,
    pub border: Hsla,
    pub text: Hsla,
    pub text2: Hsla,
    pub text3: Hsla,
    pub accent: Hsla,
    pub link: Hsla,
    pub chip: Hsla,
    pub chip_active_bg: Hsla,
    pub chip_active_fg: Hsla,
    pub overlay: Hsla,
    /// highlight behind selected text
    pub selection: Hsla,
}

impl Global for Pal {}

/// Bisexual flag colours (stripes 2:1:2).
pub const BI_PINK: u32 = 0xD60270;
pub const BI_PURPLE: u32 = 0x9B4F96;
pub const BI_BLUE: u32 = 0x0038A8;
/// Luminous royal blue for Bisexual Midnight playback bars on AMOLED black (>= 3:1 contrast).
pub const BI_MIDNIGHT_BLUE: u32 = 0x2658D8;

impl Pal {
    /// Dark is "Bisexual Midnight" on AMOLED: pure black surfaces, 1px borders to
    /// separate them, flag colours for the accent, the active chip and links
    /// (lightened only where text needs contrast). Text greys come from the
    /// user's YouTube Enhancer theme (#cfcfcf / #c2c2c2).
    pub fn new(dark: bool, accent: u32) -> Self {
        if dark {
            Self {
                dark,
                bg: rgb(0x000000).into(),
                surface: rgb(0x000000).into(),
                surface2: rgb(0x0a070d).into(),
                hover: rgb(0x2a1a31).into(),
                border: rgb(0x2b1f33).into(),
                text: rgb(0xcfcfcf).into(),
                text2: rgb(0xc2c2c2).into(),
                text3: rgb(0x8c8794).into(),
                accent: rgb(accent).into(),
                link: rgb(0x8aa6f2).into(),
                chip: rgb(0x110b15).into(),
                chip_active_bg: rgb(BI_PURPLE).into(),
                chip_active_fg: rgb(0xffffff).into(),
                overlay: hsla(0., 0., 0., 0.8),
                selection: rgb(BI_MIDNIGHT_BLUE).opacity(0.6).into(),
            }
        } else {
            Self {
                dark,
                bg: rgb(0xf4f3f8).into(),
                surface: rgb(0xffffff).into(),
                surface2: rgb(0xffffff).into(),
                hover: rgb(0xe6e3ef).into(),
                border: rgb(0xdcd8e6).into(),
                text: rgb(0x16132a).into(),
                text2: rgb(0x5a5570).into(),
                text3: rgb(0x77718f).into(),
                accent: rgb(accent).into(),
                link: rgb(BI_BLUE).into(),
                chip: rgb(0xebe8f2).into(),
                chip_active_bg: rgb(BI_PURPLE).into(),
                chip_active_fg: rgb(0xffffff).into(),
                overlay: hsla(0., 0., 0., 0.8),
                selection: rgb(BI_BLUE).opacity(0.28).into(),
            }
        }
    }
}

/// Smooth Bisexual Midnight gradient colour at `t` in `[0.0, 1.0]`
/// (`BI_PINK` -> `BI_PURPLE` -> `BI_MIDNIGHT_BLUE`).
pub fn bi_midnight_color(t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    let lerp_rgb = |a: u32, b: u32, k: f32| -> Rgba {
        let ch = |c: u32, shift: u32| ((c >> shift) & 0xFF) as f32 / 255.0;
        let mix = |x: f32, y: f32| x + (y - x) * k;
        Rgba {
            r: mix(ch(a, 16), ch(b, 16)),
            g: mix(ch(a, 8), ch(b, 8)),
            b: mix(ch(a, 0), ch(b, 0)),
            a: 1.0,
        }
    };
    if t <= 0.5 {
        lerp_rgb(BI_PINK, BI_PURPLE, t * 2.0).into()
    } else {
        lerp_rgb(BI_PURPLE, BI_MIDNIGHT_BLUE, (t - 0.5) * 2.0).into()
    }
}

/// Horizontal Bisexual Midnight gradient fill showing the `[start, end]` part of the
/// full `[0.0, 1.0]` gradient, so pieces split by chapter gaps join seamlessly.
pub fn bi_midnight_bar_fill(start: f32, end: f32) -> Div {
    let a = start.clamp(0.0, 1.0);
    let b = end.clamp(a, 1.0);
    if a < 0.5 && b > 0.5 {
        let span = (b - a).max(f32::EPSILON);
        let mid = ((0.5 - a) / span).clamp(0.0, 1.0);
        div()
            .flex()
            .size_full()
            .child(
                div().h_full().w(relative(mid)).bg(linear_gradient(
                    90.,
                    linear_color_stop(bi_midnight_color(a), 0.),
                    linear_color_stop(bi_midnight_color(0.5), 1.),
                )),
            )
            .child(
                div().h_full().flex_1().bg(linear_gradient(
                    90.,
                    linear_color_stop(bi_midnight_color(0.5), 0.),
                    linear_color_stop(bi_midnight_color(b), 1.),
                )),
            )
    } else {
        div().size_full().bg(linear_gradient(
            90.,
            linear_color_stop(bi_midnight_color(a), 0.),
            linear_color_stop(bi_midnight_color(b), 1.),
        ))
    }
}

/// Thin flag stripe (pink 2, purple 1, blue 2), drawn under the masthead.
pub fn flag_stripe(h: Pixels) -> Div {
    div()
        .flex()
        .w_full()
        .h(h)
        .child(div().h_full().w(relative(0.4)).bg(rgb(BI_PINK)))
        .child(div().h_full().w(relative(0.2)).bg(rgb(BI_PURPLE)))
        .child(div().h_full().w(relative(0.4)).bg(rgb(BI_BLUE)))
}

pub fn pal(cx: &App) -> Pal {
    *cx.global::<Pal>()
}

pub fn apply_theme(window: Option<&mut Window>, cx: &mut App) {
    let s = crate::store::settings_snapshot();
    let dark = match s.theme.as_str() {
        "light" => false,
        "system" => window.as_ref().map(|w| matches!(w.appearance(), WindowAppearance::Dark | WindowAppearance::VibrantDark)).unwrap_or(true),
        _ => true,
    };
    let p = Pal::new(dark, s.accent);
    cx.set_global(p);
    gpui_kit::component::Theme::change(
        if dark { gpui_kit::component::ThemeMode::Dark } else { gpui_kit::component::ThemeMode::Light },
        window,
        cx,
    );
    // text cursor and focus rings follow the accent color
    let t = gpui_kit::component::Theme::global_mut(cx);
    t.caret = p.accent;
    t.ring = p.accent;
    t.selection = p.selection;
    // Sync to gpui-base so SelectableText and TextView pick up the updated selection highlight.
    gpui_kit::component::Theme::sync_base(cx);
    cx.refresh_windows();
}

// ───────────────────────── pointer ─────────────────────────

thread_local! {
    static PLATFORM: std::cell::RefCell<Option<std::rc::Rc<dyn Platform>>> = const { std::cell::RefCell::new(None) };
}

pub fn set_platform(p: std::rc::Rc<dyn Platform>) {
    PLATFORM.with(|s| *s.borrow_mut() = Some(p));
}

/// Hides the mouse pointer until it moves again (over a video left alone).
pub fn hide_cursor() {
    PLATFORM.with(|s| {
        if let Some(p) = s.borrow().as_ref() {
            p.hide_cursor_until_mouse_moves();
        }
    });
}

// ───────────────────────── icons ─────────────────────────

pub fn icon(name: &str) -> Svg {
    svg().path(SharedString::from(format!("icons/{name}.svg"))).flex_none().size_5()
}

// ───────────────────────── background work ─────────────────────────

/// Runs blocking work on a dedicated OS thread and returns a future for its result.
pub fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> impl std::future::Future<Output = T> {
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    async move { rx.await.expect("worker thread panicked") }
}

// ───────────────────────── HTTP client for gpui img() ─────────────────────────

pub struct UreqHttp {
    ua: http_client::http::HeaderValue,
}

impl UreqHttp {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { ua: http_client::http::HeaderValue::from_static(crate::api::http::BROWSER_UA) })
    }
}

impl http_client::HttpClient for UreqHttp {
    fn user_agent(&self) -> Option<&http_client::http::HeaderValue> {
        Some(&self.ua)
    }

    fn proxy(&self) -> Option<&http_client::Url> {
        None
    }

    fn send(
        &self,
        req: http_client::Request<http_client::AsyncBody>,
    ) -> futures::future::BoxFuture<'static, anyhow::Result<http_client::Response<http_client::AsyncBody>>> {
        let uri = req.uri().to_string();
        Box::pin(async move {
            let bytes = blocking(move || crate::api::http::get_bytes(&uri, &[])).await?;
            Ok(http_client::Response::builder()
                .status(200)
                .body(http_client::AsyncBody::from(bytes))?)
        })
    }
}

// ───────────────────────── toasts ─────────────────────────

#[derive(Clone)]
pub struct Toast {
    pub id: u64,
    pub text: SharedString,
    pub action: Option<(SharedString, Arc<dyn Fn(&mut Window, &mut App)>)>,
    /// further buttons after `action`
    pub extra: Vec<(SharedString, Arc<dyn Fn(&mut Window, &mut App)>)>,
}

#[derive(Default)]
pub struct Toasts {
    pub items: Vec<Toast>,
    pub next: u64,
}

impl Global for Toasts {}

/// Opens a web link in the browser. Links from comments, descriptions and release
/// notes are untrusted, so only http(s) goes to the system: never files, network
/// shares or other programs' URL schemes.
pub fn open_web(url: &str) {
    if is_web_url(url) {
        let _ = open::that(url.trim());
    }
}

pub fn is_web_url(url: &str) -> bool {
    let u = url.trim().to_ascii_lowercase();
    (u.starts_with("https://") || u.starts_with("http://")) && !u.contains(char::is_whitespace)
}

pub fn toast(cx: &mut App, text: impl Into<SharedString>) {
    toast_with_action(cx, text, None);
}

pub fn toast_with_action(
    cx: &mut App,
    text: impl Into<SharedString>,
    action: Option<(SharedString, Arc<dyn Fn(&mut Window, &mut App)>)>,
) {
    toast_with_actions(cx, text, action.into_iter().collect());
}

pub fn toast_with_actions(cx: &mut App, text: impl Into<SharedString>, mut actions: Vec<(SharedString, Arc<dyn Fn(&mut Window, &mut App)>)>) {
    let action = if actions.is_empty() { None } else { Some(actions.remove(0)) };
    let t = cx.default_global::<Toasts>();
    t.next += 1;
    let id = t.next;
    t.items.push(Toast { id, text: text.into(), action, extra: actions });
    if t.items.len() > 4 {
        t.items.remove(0);
    }
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(std::time::Duration::from_secs(4)).await;
        let _ = cx.update(|cx| {
            cx.default_global::<Toasts>().items.retain(|x| x.id != id);
            cx.refresh_windows();
        });
    })
    .detach();
}

// ───────────────────────── small builders ─────────────────────────

/// Classic square-cornered icon button.
pub fn icon_button(id: impl Into<ElementId>, name: &str, cx: &App) -> Stateful<Div> {
    let p = pal(cx);
    div()
        .id(id.into())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size_9()
        .rounded_sm()
        .cursor_pointer()
        .text_color(p.text)
        .hover(move |s| s.bg(p.hover))
        .child(icon(name).text_color(p.text))
}

/// Pill button with optional icon.
pub fn pill(id: impl Into<ElementId>, icon_name: Option<&str>, label: impl Into<SharedString>, cx: &App) -> Stateful<Div> {
    let p = pal(cx);
    let label: SharedString = label.into();
    div()
        .id(id.into())
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .h_9()
        .px_4()
        .rounded_sm()
        .border_1()
        .border_color(p.border)
        .bg(p.chip)
        .cursor_pointer()
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.text)
        .hover(move |s| s.bg(p.hover))
        .when_some(icon_name.map(str::to_string), |d, n| d.child(icon(&n).size_4().text_color(p.text)))
        .when(!label.is_empty(), |d| d.child(label))
}

pub fn chip(id: impl Into<ElementId>, label: impl Into<SharedString>, active: bool, cx: &App) -> Stateful<Div> {
    let p = pal(cx);
    div()
        .id(id.into())
        .flex_none()
        .px_3()
        .py_1p5()
        .rounded_sm()
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .when(active, |d| d.bg(p.chip_active_bg).text_color(p.chip_active_fg))
        .when(!active, move |d| d.bg(p.chip).text_color(p.text).hover(move |s| s.bg(p.hover)))
        .child(label.into())
}

pub fn spinner(cx: &App) -> impl IntoElement {
    let p = pal(cx);
    div()
        .flex()
        .w_full()
        .justify_center()
        .py_8()
        .child(
            icon("loader-circle")
                .size_8()
                .text_color(p.text2)
                .with_animation(
                    "spin",
                    Animation::new(std::time::Duration::from_millis(900)).repeat(),
                    |svg, delta| svg.with_transformation(Transformation::rotate(percentage(delta))),
                ),
        )
}

pub fn empty_state(icon_name: &str, title: &str, subtitle: &str, cx: &App) -> Div {
    let p = pal(cx);
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_3()
        .py_20()
        .w_full()
        .child(icon(icon_name).size_16().text_color(p.text3))
        .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(title.to_string()))
        .child(div().text_sm().text_color(p.text2).max_w(px(480.)).text_center().child(subtitle.to_string()))
}

pub fn error_state(err: &str, cx: &App) -> Div {
    empty_state("circle-alert", "Something went wrong", &friendly_error(err), cx)
}

/// One readable line instead of raw HTTP bodies or error chains.
pub fn friendly_error(err: &str) -> String {
    let lower = err.to_ascii_lowercase();
    let status = lower
        .split("http ")
        .nth(1)
        .and_then(|r| r.get(..3))
        .and_then(|c| c.parse::<u16>().ok());
    match status {
        Some(404) => return "This page isn't available.".into(),
        Some(429) => return "YouTube is rate limiting requests. Try again in a minute.".into(),
        Some(s) if (400..500).contains(&s) => return format!("YouTube rejected the request (HTTP {s})."),
        Some(s) if s >= 500 => return format!("YouTube had a problem (HTTP {s}). Try again."),
        _ => {}
    }
    if ["dns", "timed out", "timeout", "connect", "network", "resolve"].iter().any(|k| lower.contains(k)) {
        return "Couldn't reach YouTube. Check your connection.".into();
    }
    if lower.contains("recording is not available") {
        return "This live stream has ended and its recording isn't available.".into();
    }
    if lower.contains("premieres in") || lower.contains("live event will begin") {
        return "This hasn't started yet.".into();
    }
    if lower.contains("members-only") || lower.contains("join this channel") {
        return "This video is for channel members only.".into();
    }
    if lower.contains("private video") {
        return "This video is private.".into();
    }
    let line = err.lines().next().unwrap_or(err).trim();
    // which YouTube client failed is a detail, not news
    let line = ["visionOS: ", "Android VR: ", "Innertube: ", "yt-dlp: "]
        .iter()
        .fold(line, |l, p| l.strip_prefix(p).unwrap_or(l));
    if line.chars().count() > 160 { format!("{}…", line.chars().take(160).collect::<String>()) } else { line.to_string() }
}

pub fn avatar(url: Option<&str>, size: Pixels, name: &str, cx: &App) -> AnyElement {
    let p = pal(cx);
    if crate::store::settings_snapshot().hide_channel_avatars {
        return div().size(size).flex_none().into_any_element();
    }
    match url {
        Some(u) if !u.is_empty() => img(SharedString::from(crate::api::json::limit_avatar(u)))
            .size(size)
            .flex_none()
            .rounded_sm()
            .object_fit(ObjectFit::Cover)
            .with_fallback({
                let n = name.chars().next().unwrap_or('?').to_uppercase().to_string();
                move || div().size_full().rounded_sm().bg(rgb(BI_PURPLE)).flex().items_center().justify_center().text_color(white()).child(n.clone()).into_any_element()
            })
            .into_any_element(),
        _ => div()
            .size(size)
            .flex_none()
            .rounded_sm()
            .bg(p.hover)
            .flex()
            .items_center()
            .justify_center()
            .text_color(p.text)
            .child(name.chars().next().unwrap_or('?').to_uppercase().to_string())
            .into_any_element(),
    }
}

pub fn copy_to_clipboard(text: String, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    toast(cx, "Copied to clipboard");
}

/// The app logo: the same icon as the desktop launcher.
pub fn logo(size: Pixels) -> Img {
    img(SharedString::from("brand/logo.svg")).size(size).flex_none()
}

/// "Cachy" + "Tube" in a box, like the 2005-2017 YouTube wordmark.
pub fn wordmark(cx: &App) -> Div {
    let p = pal(cx);
    div()
        .flex()
        .items_center()
        .gap(px(2.))
        .text_lg()
        .font_weight(FontWeight::BOLD)
        .child(div().text_color(p.text).child("Cachy"))
        .child(div().px(px(4.)).rounded_sm().bg(p.accent).text_color(white()).child("Tube"))
}

#[cfg(test)]
mod theme_tests {
    use super::{BI_BLUE, BI_PINK, BI_PURPLE, Pal};
    use gpui_kit::{Hsla, rgb, white};

    /// WCAG 2 relative luminance of an sRGB colour.
    fn lum(c: Hsla) -> f32 {
        let c = c.to_rgb();
        let ch = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        0.2126 * ch(c.r) + 0.7152 * ch(c.g) + 0.0722 * ch(c.b)
    }

    fn contrast(a: Hsla, b: Hsla) -> f32 {
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    fn hex(c: u32) -> Hsla {
        rgb(c).into()
    }

    #[test]
    fn flag_colours_are_exact() {
        assert_eq!((BI_PINK, BI_PURPLE, BI_BLUE), (0xD60270, 0x9B4F96, 0x0038A8));
    }

    #[test]
    fn midnight_is_the_default_look() {
        let s = crate::store::Settings::default();
        assert_eq!(s.theme, "dark");
        assert_eq!(s.accent, BI_PINK);
        assert!(s.thumb_radius <= 2.0, "classic square thumbnails");
        assert!(!s.ambient_mode, "no glow");
        let p = Pal::new(true, s.accent);
        assert!(p.dark);
        assert_eq!(p.chip_active_bg, hex(BI_PURPLE));
        // AMOLED: the page and the bars are pure black
        assert_eq!((p.bg, p.surface), (hex(0x000000), hex(0x000000)));
        assert_eq!((p.text, p.text2), (hex(0xcfcfcf), hex(0xc2c2c2)));
    }

    #[test]
    fn text_is_readable_in_both_palettes() {
        for dark in [true, false] {
            let p = Pal::new(dark, BI_PINK);
            for (name, fg, bg, min) in [
                ("text/bg", p.text, p.bg, 7.0),
                ("text/surface", p.text, p.surface, 7.0),
                ("text/chip", p.text, p.chip, 7.0),
                ("text/hover", p.text, p.hover, 4.5),
                ("text2/bg", p.text2, p.bg, 4.5),
                ("text2/surface", p.text2, p.surface, 4.5),
                ("link/bg", p.link, p.bg, 4.5),
                ("link/surface", p.link, p.surface, 4.5),
                ("chip active", p.chip_active_fg, p.chip_active_bg, 4.5),
                ("text3/bg", p.text3, p.bg, 3.0),
            ] {
                let c = contrast(fg, bg);
                assert!(c >= min, "{} {name}: {c:.2} < {min}", if dark { "dark" } else { "light" });
            }
        }
    }

    #[test]
    fn white_reads_on_every_accent_choice() {
        // the subscribe button, the "Tube" box and the update button put white text on the accent
        for a in [BI_PINK, BI_PURPLE, 0x3a6fe0, 0xff0033] {
            let c = contrast(white(), hex(a));
            assert!(c >= 3.0, "{a:06x}: {c:.2}");
        }
        assert!(contrast(white(), hex(BI_PINK)) >= 4.5);
    }

    #[test]
    fn selected_text_stands_out_and_stays_readable() {
        for dark in [true, false] {
            let p = Pal::new(dark, BI_PINK);
            // the highlight as drawn: alpha-blended over the page
            let (sel, bg) = (p.selection.to_rgb(), p.bg.to_rgb());
            let mix = |s: f32, b: f32| s * sel.a + b * (1.0 - sel.a);
            let shown: Hsla = gpui_kit::Rgba { r: mix(sel.r, bg.r), g: mix(sel.g, bg.g), b: mix(sel.b, bg.b), a: 1.0 }.into();
            assert!(contrast(shown, p.bg) >= 1.6, "{dark}: highlight must be visible");
            assert!(contrast(p.text, shown) >= 4.5, "{dark}: selected text must stay readable");
        }
    }

    #[test]
    fn playback_bar_runs_pink_purple_midnight_blue() {
        use super::{BI_MIDNIGHT_BLUE, bi_midnight_color};
        assert_eq!(bi_midnight_color(0.0).to_rgb(), hex(BI_PINK).to_rgb());
        assert_eq!(bi_midnight_color(0.5).to_rgb(), hex(BI_PURPLE).to_rgb());
        assert_eq!(bi_midnight_color(1.0).to_rgb(), hex(BI_MIDNIGHT_BLUE).to_rgb());
        // out-of-range positions clamp to the ends
        assert_eq!(bi_midnight_color(-1.0).to_rgb(), bi_midnight_color(0.0).to_rgb());
        assert_eq!(bi_midnight_color(2.0).to_rgb(), bi_midnight_color(1.0).to_rgb());
        // every point of the bar stays visible on the AMOLED page
        let bg = hex(0x000000);
        for i in 0..=20 {
            let c = contrast(bi_midnight_color(i as f32 / 20.0), bg);
            assert!(c >= 3.0, "{i}: {c:.2}");
        }
    }

    #[test]
    fn controls_stand_out_from_the_page() {
        let p = Pal::new(true, BI_PINK);
        assert!(contrast(p.border, p.bg) > 1.2, "borders must show on black");
        assert!(contrast(p.hover, p.bg) > 1.2, "hover must be visible");
        assert!(contrast(p.accent, p.bg) >= 3.0, "accent marks (progress bar) need 3:1");
    }

    #[test]
    fn icon_matches_the_desktop_theme() {
        // same recipe as the user's Sweet-Purple-Filled launchers: 96px AMOLED plate,
        // rx 22, 2.5px flag-gradient outline, glyph in the same gradient
        let svg = include_str!("../../assets/logo.svg");
        for part in ["viewBox=\"0 0 96 96\"", "rx=\"22\"", "stroke-width=\"2.5\"", "#110A16", "#000000", "#D60270", "#AB6EF6", "#608CF6"] {
            assert!(svg.contains(part), "{part} missing");
        }
        assert!(!svg.contains("<image"), "vector only, no embedded bitmap");
    }
}
