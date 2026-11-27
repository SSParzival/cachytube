//! Shared page helpers.
use super::*;
use std::cell::RefCell;
use std::rc::Rc;

pub enum Load<T> {
    Loading,
    Ready(T),
    Error(String),
}

impl<T> Load<T> {
    pub fn ready(&self) -> Option<&T> {
        match self {
            Load::Ready(t) => Some(t),
            _ => None,
        }
    }
    pub fn ready_mut(&mut self) -> Option<&mut T> {
        match self {
            Load::Ready(t) => Some(t),
            _ => None,
        }
    }
}

/// A page's scroll position plus its smooth-scroll state. Derefs to the
/// [`ScrollHandle`], so it is used like one.
#[derive(Clone, Default)]
pub struct PageScrollHandle {
    handle: ScrollHandle,
    glide: Rc<RefCell<Glide>>,
}

impl std::ops::Deref for PageScrollHandle {
    type Target = ScrollHandle;
    fn deref(&self) -> &ScrollHandle {
        &self.handle
    }
}

/// A mouse-wheel or keyboard glide towards `target` (offset.y, <= 0).
#[derive(Default)]
struct Glide {
    /// the offset before the wheel event being handled moved it
    before: f32,
    target: f32,
    /// the offset the glide set last; anything else moving the page stops it
    shown: f32,
    running: bool,
    /// the page view, re-rendered on every glide frame
    view: Option<EntityId>,
}

/// How quickly a glide settles: ~63% of the way every TAU seconds.
const GLIDE_TAU: f32 = 0.045;
/// Mouse-wheel notches move a bit further than gpui's line step.
const WHEEL_BOOST: f32 = 1.4;

impl PageScrollHandle {
    fn offset_y(&self) -> f32 {
        self.handle.offset().y.into()
    }

    fn set_offset_y(&self, y: f32) {
        self.handle.set_offset(point(self.handle.offset().x, px(y)));
    }

    fn max_y(&self) -> f32 {
        f32::from(self.handle.max_offset().y).max(0.0)
    }

    /// Glides `delta` pixels (positive towards the top), adding to a glide in progress.
    fn glide_by(&self, delta: f32, window: &mut Window) {
        let now = self.offset_y();
        let mut g = self.glide.borrow_mut();
        let from = if g.running { g.target } else { now };
        g.target = (from + delta).clamp(-self.max_y(), 0.0);
        if !g.running {
            g.running = true;
            g.shown = now;
            let this = self.clone();
            let at = std::time::Instant::now();
            window.on_next_frame(move |window, cx| this.step(at, window, cx));
        }
    }

    fn step(&self, last: std::time::Instant, window: &mut Window, cx: &mut App) {
        let at = std::time::Instant::now();
        let cur = self.offset_y();
        let (next, view) = {
            let mut g = self.glide.borrow_mut();
            if !g.running || (cur - g.shown).abs() > 0.5 {
                // something else moved the page (the scrollbar, a jump to the top): it wins
                g.running = false;
                return;
            }
            // the page may have grown or shrunk since the glide began
            g.target = g.target.clamp(-self.max_y(), 0.0);
            let next = glide_position(cur, g.target, at.duration_since(last).as_secs_f32());
            g.shown = next;
            g.running = next != g.target;
            (next, g.view)
        };
        self.set_offset_y(next);
        if let Some(view) = view {
            cx.notify(view);
        }
        if self.glide.borrow().running {
            let this = self.clone();
            window.on_next_frame(move |window, cx| this.step(at, window, cx));
        }
    }
}

/// Where a glide from `cur` to `target` is after `dt` seconds (exponential ease-out).
fn glide_position(cur: f32, target: f32, dt: f32) -> f32 {
    let gap = target - cur;
    if gap.abs() < 0.5 {
        return target;
    }
    cur + gap * (1.0 - (-dt.min(0.05) / GLIDE_TAU).exp())
}

/// Vertical scroll container used by every page, with a scrollbar that can be
/// dragged (or clicked on its track), mouse-wheel scrolling that glides instead
/// of jumping, and keyboard scrolling (see [`scroll_page_key`]).
pub fn page_scroll(id: &'static str, handle: &PageScrollHandle) -> PageScroll {
    ACTIVE_PAGE.with(|a| *a.borrow_mut() = Some(handle.clone()));
    let wheel = handle.clone();
    PageScroll {
        inner: div()
            .id(id)
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&handle.handle)
            // gpui has already moved the page by the whole step (its listener on this
            // element runs first): put it back and glide there instead. Touchpads
            // scroll smoothly by themselves and pass through.
            .on_scroll(move |ev, window, _| {
                if ev.delta.precise() {
                    wheel.glide.borrow_mut().running = false;
                    return;
                }
                let before = wheel.glide.borrow().before;
                let moved = wheel.offset_y() - before;
                if moved.abs() > 0.01 {
                    wheel.set_offset_y(before);
                    wheel.glide_by(moved * WHEEL_BOOST, window);
                }
            })
            .child(glide_probe(handle.clone())),
        handle: handle.handle.clone(),
    }
}

/// Records the page offset before each wheel event moves it, and the page view to repaint.
fn glide_probe(page: PageScrollHandle) -> impl IntoElement {
    let probe = page.clone();
    canvas(
        move |_, window, _| page.glide.borrow_mut().view = Some(window.current_view()),
        move |_, _, window, _| {
            window.on_mouse_event(move |_: &ScrollEvent, phase, _, _| {
                if phase == DispatchPhase::Capture {
                    let y = probe.offset_y();
                    probe.glide.borrow_mut().before = y;
                }
            });
        },
    )
    .absolute()
    .size_0()
}

/// A page's scroll area. The scrollbar is added after the page's content so it
/// is drawn, and takes clicks, on top of it.
#[derive(IntoElement)]
pub struct PageScroll {
    inner: Stateful<Div>,
    handle: ScrollHandle,
}

impl ParentElement for PageScroll {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.inner.extend(elements)
    }
}

impl RenderOnce for PageScroll {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        use gpui_kit::component::scroll::{ScrollableElement as _, ScrollbarMode};
        // on hover rather than only while scrolling, so it can be found without a wheel
        let mode = if crate::store::settings_snapshot().always_scrollbars { ScrollbarMode::Always } else { ScrollbarMode::Hover };
        if gpui_kit::component::Theme::global(cx).scrollbar_mode != mode {
            gpui_kit::component::Theme::set_scrollbar_mode(mode, cx);
        }
        self.inner.vertical_scrollbar(&self.handle)
    }
}

thread_local! {
    /// the page scroll area drawn last, which is the page on screen
    static ACTIVE_PAGE: RefCell<Option<PageScrollHandle>> = const { RefCell::new(None) };
}

/// Scrolls the page on screen for PageUp/PageDown, Home/End, the arrow keys and
/// Space / Shift+Space. Returns false when the key isn't a scrolling key.
pub fn scroll_page_key(key: &str, shift: bool, window: &mut Window) -> bool {
    let Some(page) = ACTIVE_PAGE.with(|a| a.borrow().clone()) else { return false };
    let view: f32 = page.bounds().size.height.into();
    let step = (view * 0.85).max(100.0);
    let delta = match (key, shift) {
        ("pagedown", _) | ("space", false) => -step,
        ("pageup", _) | ("space", true) => step,
        ("down", _) => -80.0,
        ("up", _) => 80.0,
        ("home", _) => f32::INFINITY,
        ("end", _) => f32::NEG_INFINITY,
        _ => return false,
    };
    page.glide_by(delta, window);
    true
}

/// A scroll area inside a page (queue, chat, chapters). gpui hands a wheel event
/// to every scroll area under the pointer, so without this the page scrolls
/// along with (or instead of) the list the pointer is over.
pub fn nested_scroll(id: impl Into<ElementId>, list: impl IntoElement) -> Stateful<Div> {
    div().id(id).on_scroll(|_, _, cx| cx.stop_propagation()).child(list)
}

/// True when the scroll position is within `margin` of the bottom, or when the
/// page is laid out but its content doesn't fill it (nothing to scroll yet).
pub fn near_bottom(handle: &ScrollHandle, margin: f32) -> bool {
    let off: f32 = (-handle.offset().y).into();
    let max: f32 = handle.max_offset().y.into();
    let laid_out = handle.bounds().size.height > px(0.);
    (max > 0.0 && off >= max - margin) || (laid_out && max <= 0.0)
}

pub fn content_width(cx: &App) -> Pixels {
    let w = cx.global::<crate::ui::app::UiState>().content_width;
    if w <= px(100.) { px(1000.) } else { w }
}

pub fn section_title(text: impl Into<SharedString>, cx: &App) -> Div {
    let p = pal(cx);
    div().text_xl().font_weight(FontWeight::BOLD).text_color(p.text).child(text.into())
}

/// Sets up a "load more" trigger: call from render; spawns `f` when near the bottom.
pub fn maybe_load_more<T: 'static>(
    handle: &ScrollHandle,
    loading: &mut bool,
    has_more: bool,
    cx: &mut Context<T>,
    f: impl FnOnce(&mut T, &mut Context<T>) + 'static,
) {
    if has_more && !*loading && near_bottom(handle, 900.0) {
        *loading = true;
        cx.defer_in_entity(f);
    }
}

pub trait DeferExt<T> {
    fn defer_in_entity(&mut self, f: impl FnOnce(&mut T, &mut Context<T>) + 'static);
}

impl<T: 'static> DeferExt<T> for Context<'_, T> {
    fn defer_in_entity(&mut self, f: impl FnOnce(&mut T, &mut Context<T>) + 'static) {
        let weak = self.entity().downgrade();
        self.defer(move |cx| {
            if let Some(e) = weak.upgrade() {
                e.update(cx, f);
            }
        });
    }
}

// ───────────────────────── rich text (links, timestamps, hashtags) ─────────────────────────

#[derive(Clone)]
pub(crate) enum Token {
    Url(String),
    Time(f64),
    Hashtag(String),
    Handle(String),
}

pub(crate) fn tokenize(text: &str) -> Vec<(std::ops::Range<usize>, Token)> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let at_word_start = i == 0 || !text[..i].chars().last().map(|c| c.is_alphanumeric()).unwrap_or(false);
        if rest.starts_with("http://") || rest.starts_with("https://") {
            let end = rest.find(|c: char| c.is_whitespace() || c == ')' || c == '"').unwrap_or(rest.len());
            let url = rest[..end].trim_end_matches(['.', ',', '!', '?']).to_string();
            out.push((i..i + url.len(), Token::Url(url.clone())));
            i += url.len().max(1);
            continue;
        }
        if at_word_start && bytes[i].is_ascii_digit() {
            let end = rest.find(|c: char| !(c.is_ascii_digit() || c == ':')).unwrap_or(rest.len());
            let cand = &rest[..end];
            if cand.contains(':') && !cand.ends_with(':') && cand.split(':').count() <= 3 && cand.split(':').skip(1).all(|p| p.len() == 2) {
                if let Some(secs) = crate::api::json::parse_duration(cand) {
                    out.push((i..i + end, Token::Time(secs as f64)));
                    i += end;
                    continue;
                }
            }
        }
        if at_word_start && (bytes[i] == b'#' || bytes[i] == b'@') && rest.len() > 1 {
            let end = rest[1..]
                .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-' || c == '.'))
                .map(|e| e + 1)
                .unwrap_or(rest.len());
            let word = rest[..end].trim_end_matches('.');
            if word.len() > 1 {
                let tok = if bytes[i] == b'#' { Token::Hashtag(word.to_string()) } else { Token::Handle(word.to_string()) };
                out.push((i..i + word.len(), tok));
                i += word.len();
                continue;
            }
        }
        i += rest.chars().next().map(|c| c.len_utf8()).unwrap_or(1);
    }
    out
}

/// Escapes text so Markdown shows it literally.
fn md_escape(t: &str, out: &mut String) {
    for c in t.chars() {
        if c.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(c);
    }
}

/// Plain text with links, timestamps, #hashtags and @handles as Markdown links
/// (app-internal schemes for the non-URL ones), line breaks kept.
fn to_markdown(text: &str) -> String {
    let mut md = String::with_capacity(text.len() + 64);
    let mut last = 0;
    for (r, tok) in tokenize(text) {
        md_escape(&text[last..r.start], &mut md);
        let label = &text[r.clone()];
        md.push('[');
        md_escape(label, &mut md);
        md.push_str("](");
        match tok {
            Token::Url(u) => {
                md.push('<');
                md.push_str(&u.replace(['<', '>', ' '], ""));
                md.push('>');
            }
            Token::Time(t) => md.push_str(&format!("st-time:{}", t as u64)),
            Token::Hashtag(h) => md.push_str(&format!("st-tag:{}", crate::api::http::urlencode(&h))),
            Token::Handle(h) => md.push_str(&format!("st-handle:{}", crate::api::http::urlencode(&h))),
        }
        md.push(')');
        last = r.end;
    }
    md_escape(&text[last..], &mut md);
    // single newlines are hard breaks, not spaces
    md.replace("\r\n", "\n").replace('\n', "  \n")
}

fn open_link(url: &str, window: &mut Window, cx: &mut App) {
    if let Some(t) = url.strip_prefix("st-time:") {
        let t: f64 = t.parse().unwrap_or(0.0);
        crate::player::controller::player(cx).update(cx, |p, cx| {
            p.seek_to(t);
            p.set_paused(false);
            cx.notify();
        });
        // back up to the player, like YouTube does
        scroll_page_key("home", false, window);
    } else if let Some(h) = url.strip_prefix("st-tag:") {
        crate::ui::app::navigate(crate::ui::app::Route::Search(crate::api::http::urldecode(h)), window, cx);
    } else if let Some(h) = url.strip_prefix("st-handle:") {
        let url = format!("https://www.youtube.com/{}", crate::api::http::urldecode(h));
        cx.spawn(async move |cx| {
            if let Ok(crate::api::innertube::ResolvedUrl::Channel(id)) = blocking(move || crate::api::innertube::resolve_url(&url)).await {
                let _ = cx.update(|cx| {
                    if let Some(w) = cx.active_window() {
                        let _ = w.update(cx, |_, window, cx| crate::ui::app::navigate(crate::ui::app::Route::Channel(id), window, cx));
                    }
                });
            }
        })
        .detach();
    } else if let Some(r) = crate::api::innertube::parse_youtube_url(url) {
        let route = match r {
            crate::api::innertube::ResolvedUrl::Video(id) => crate::ui::app::Route::Watch { id, playlist: None, start: None },
            crate::api::innertube::ResolvedUrl::Channel(id) => crate::ui::app::Route::Channel(id),
            crate::api::innertube::ResolvedUrl::Playlist(id) => crate::ui::app::Route::Playlist(id),
        };
        crate::ui::app::navigate(route, window, cx);
    } else {
        crate::ui::open_web(url);
    }
}

thread_local! {
    /// Position of the latest left-mouse-down inside the page area, used to tell a
    /// drag-selection (> 4px) apart from a normal click without 1px-jitter false positives.
    static LAST_LMB_DOWN: std::cell::Cell<Option<Point<Pixels>>> = const { std::cell::Cell::new(None) };
    /// Monotonic document order for SelectableLabel participants, never reset: cached
    /// views replay last frame's registrations, so restarting the count would collide.
    static SELECTION_DOC_ORDER: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
}

fn next_selection_order() -> u64 {
    SELECTION_DOC_ORDER.with(|c| {
        let v = c.get();
        c.set(v.saturating_add(1));
        v
    })
}

pub fn record_lmb_down(pos: Point<Pixels>) {
    LAST_LMB_DOWN.with(|c| c.set(Some(pos)));
}

/// Returns true when a click's release position moved > 4px from its mouse-down (drag selection)
/// or is a multi-click (double/triple-click word/line select), so clickable cards do not navigate.
pub fn was_drag_select(ev: &ClickEvent) -> bool {
    if ev.click_count() >= 2 {
        return true;
    }
    let Some(down) = LAST_LMB_DOWN.with(|c| c.get()) else { return false };
    let pos = ev.position();
    let dx: f32 = (pos.x - down.x).into();
    let dy: f32 = (pos.y - down.y).into();
    dx.abs() + dy.abs() > 4.0
}

/// Lightweight selectable plain text that works cleanly under `.line_clamp(...)`,
/// `.truncate()`, and `.cached(...)` pages by registering in the window's active
/// selection scope with the exact laid-out text (`layout.text()`) and projecting
/// on copy even before the post-MouseUp paint runs.
pub struct SelectableLabel {
    id: ElementId,
    text: SharedString,
    styled: StyledText,
    selection_color: Hsla,
}

impl SelectableLabel {
    pub fn new(id: impl Into<ElementId>, text: impl Into<SharedString>, cx: &App) -> Self {
        let text = text.into();
        let selection_color = pal(cx).selection;
        Self {
            id: id.into(),
            styled: StyledText::new(text.clone()),
            text,
            selection_color,
        }
    }
}

struct OwnedLabelSelection {
    handle: gpui_kit::base::TextSelectionHandle,
    last_text: SharedString,
    last_run: std::rc::Rc<std::cell::RefCell<Option<gpui_kit::base::TextSelectionRun>>>,
    _refresh: Subscription,
}

impl IntoElement for SelectableLabel {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for SelectableLabel {
    type RequestLayoutState = (
        gpui_kit::base::TextSelectionHandle,
        std::rc::Rc<std::cell::RefCell<Option<gpui_kit::base::TextSelectionRun>>>,
        u64,
    );
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let owner_view = window.current_view();
        let (handle, last_run) = window.with_element_state(
            global_id.expect("SelectableLabel must have an element id"),
            |retained: Option<OwnedLabelSelection>, _window| {
                let mut retained = retained.unwrap_or_else(|| {
                    let handle = gpui_kit::base::TextSelectionHandle::new(self.text.clone(), cx);
                    let last_run: std::rc::Rc<std::cell::RefCell<Option<gpui_kit::base::TextSelectionRun>>> =
                        std::rc::Rc::new(std::cell::RefCell::new(None));
                    // Project directly from the latest laid-out run on Ctrl+C so copying
                    // right after MouseUp always gets the exact selected substring even
                    // before the next paint pass runs.
                    let copy_run = last_run.clone();
                    let copy_handle = handle.clone();
                    handle.copy_with(
                        move |cx| {
                            let Some(run) = copy_run.borrow().clone() else {
                                return String::new();
                            };
                            let proj = copy_handle.update_runs(&[run.clone()], cx);
                            proj.ranges()
                                .first()
                                .and_then(|r| r.clone())
                                .and_then(|r| run.text().get(r).map(str::to_string))
                                .unwrap_or_default()
                        },
                        cx,
                    );
                    // repaint the page holding this label when its part of the selection changes
                    // (notifying the page is enough; a window refresh would re-render every view)
                    let refresh = handle.subscribe(
                        move |event, cx| {
                            if matches!(
                                event,
                                gpui_kit::base::TextSelectionEvent::SelectionChanged(_)
                                    | gpui_kit::base::TextSelectionEvent::Cleared
                            ) {
                                cx.notify(owner_view);
                            }
                        },
                        cx,
                    );
                    OwnedLabelSelection {
                        handle,
                        last_text: self.text.clone(),
                        last_run,
                        _refresh: refresh,
                    }
                });
                if retained.last_text != self.text {
                    retained.last_text = self.text.clone();
                    retained.handle.set_fallback_copy_text(self.text.clone(), cx);
                }
                ((retained.handle.clone(), retained.last_run.clone()), retained)
            },
        );
        let doc_order = next_selection_order();
        let (layout_id, ()) = self.styled.request_layout(global_id, inspector_id, window, cx);
        (layout_id, (handle, last_run, doc_order))
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let (handle, _, doc_order) = state;
        self.styled.prepaint(global_id, inspector_id, bounds, &mut (), window, cx);
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        // Register in the window's active default selection scope (no custom unactivated scope!)
        let registration = gpui_kit::base::TextSelectionRegistration::new(hitbox.clone(), bounds)
            .with_document_order(*doc_order)
            .with_text_bounds(vec![bounds])
            .with_rendered_element(handle, window, cx);
        handle.register(registration, window, cx);
        hitbox
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (handle, last_run, doc_order) = state;
        window.set_cursor_style(CursorStyle::IBeam, hitbox);
        let layout = self.styled.layout().clone();
        // Match `layout.len()` exactly for both truncated (`truncate()` / ellipsis) and
        // clamped (`line_clamp(n)`) text so gpui-base's selection projection always succeeds.
        let laid = layout.text();
        let shown: SharedString = if laid.len() == layout.len() {
            laid.into()
        } else {
            self.text.clone()
        };
        let run = gpui_kit::base::TextSelectionRun::new(shown, layout.clone(), bounds)
            .with_document_order(*doc_order);
        *last_run.borrow_mut() = Some(run.clone());
        let projection = handle.update_runs(&[run], cx);
        for range in projection.ranges().iter().flatten().cloned() {
            paint_selection_quads(&layout, range, self.selection_color, window);
        }
        self.styled.paint(global_id, inspector_id, bounds, &mut (), &mut (), window, cx);
    }
}

fn paint_selection_quads(layout: &TextLayout, range: std::ops::Range<usize>, color: Hsla, window: &mut Window) {
    let (Some(start), Some(end)) = (layout.position_for_index(range.start), layout.position_for_index(range.end)) else {
        return;
    };
    let line_h = layout.line_height();
    let lb = layout.bounds();
    let mut rects = Vec::new();
    if (start.y - end.y).abs() < px(1.) {
        let x0 = start.x.min(end.x);
        let x1 = start.x.max(end.x);
        if x1 > x0 {
            rects.push(Bounds::new(point(x0, start.y), size(x1 - x0, line_h)));
        }
    } else {
        let (top, bot) = if start.y < end.y { (start, end) } else { (end, start) };
        if lb.right() > top.x {
            rects.push(Bounds::new(top, size(lb.right() - top.x, line_h)));
        }
        let mid_top = top.y + line_h;
        if bot.y > mid_top + px(0.5) {
            rects.push(Bounds::new(point(lb.left(), mid_top), size(lb.size.width, bot.y - mid_top)));
        }
        if bot.x > lb.left() {
            rects.push(Bounds::new(point(lb.left(), bot.y), size(bot.x - lb.left(), line_h)));
        }
    }
    for rect in rects {
        window.paint_quad(PaintQuad {
            bounds: rect,
            background: color.into(),
            corner_radii: Corners::default(),
            border_widths: Edges::default(),
            border_color: transparent_black(),
            border_style: BorderStyle::default(),
        });
    }
}

/// Selectable plain text with I-beam cursor, drag/double-click selection, Ctrl+C copy,
/// and right-click Copy menu (copies active selection or full text).
pub fn selectable_text(id: impl Into<ElementId>, text: impl Into<SharedString>, cx: &App) -> AnyElement {
    let text: SharedString = text.into();
    let copy_full = text.to_string();
    div()
        .cursor_text()
        .child(SelectableLabel::new(id, text, cx))
        .on_mouse_down(MouseButton::Right, move |ev: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            let sel = gpui_kit::base::TextSelection::selected_text(window, cx).trim().to_string();
            let mut items = Vec::new();
            if !sel.is_empty() {
                items.push(crate::ui::app::MenuItem::new("copy", "Copy selected", move |_, cx| {
                    crate::ui::copy_to_clipboard(sel.clone(), cx)
                }));
            }
            let full = copy_full.clone();
            items.push(crate::ui::app::MenuItem::new("copy", "Copy text", move |_, cx| {
                crate::ui::copy_to_clipboard(full.clone(), cx)
            }));
            crate::ui::app::open_menu(ev.position, items, window, cx);
        })
        .into_any_element()
}

/// Selectable text (drag to select, Ctrl+C) with clickable links, timestamps,
/// hashtags and handles. Right-click copies selection or whole text.
pub fn rich_text(id: impl Into<ElementId>, text: String, cx: &App) -> AnyElement {
    rich_text_with(id, text, &[], cx)
}

/// [`rich_text`] with channel emojis (shortcut, image URL) drawn inline as images.
pub fn rich_text_with(id: impl Into<ElementId>, text: String, emojis: &[(String, String)], cx: &App) -> AnyElement {
    let p = pal(cx);
    let urls: Vec<String> = tokenize(&text).into_iter().filter_map(|(_, t)| if let Token::Url(u) = t { Some(u) } else { None }).collect();
    let md = if emojis.is_empty() {
        to_markdown(&text)
    } else {
        // swap each shortcut for a marker the Markdown conversion leaves alone,
        // then the marker for an inline image
        let mut marked = text.clone();
        for (i, (code, _)) in emojis.iter().enumerate() {
            marked = marked.replace(code.as_str(), &format!("\u{E000}{i}\u{E001}"));
        }
        let mut md = to_markdown(&marked);
        for (i, (code, url)) in emojis.iter().enumerate() {
            let alt: String = code.chars().filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_').collect();
            let src: String = url.chars().filter(|c| !matches!(c, '<' | '>' | '"' | ' ')).collect();
            md = md.replace(&format!("\u{E000}{i}\u{E001}"), &format!(r#"<img src="{src}" alt="{alt}" width="18" height="18" />"#));
        }
        md
    };
    let view = gpui_kit::base::TextView::markdown(id, md)
        .selectable(true)
        .on_link_click(|url, _, window, cx| open_link(url, window, cx));
    let copy_text = text.clone();
    let _ = p;
    div()
        .w_full()
        .cursor_text()
        .child(view)
        .on_mouse_down(MouseButton::Right, move |ev: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            let sel = gpui_kit::base::TextSelection::selected_text(window, cx).trim().to_string();
            let t = copy_text.clone();
            let mut items = Vec::new();
            if !sel.is_empty() {
                items.push(crate::ui::app::MenuItem::new("copy", "Copy selected", move |_, cx| {
                    crate::ui::copy_to_clipboard(sel.clone(), cx)
                }));
            }
            items.push(crate::ui::app::MenuItem::new("copy", "Copy all text", move |_, cx| crate::ui::copy_to_clipboard(t.clone(), cx)));
            for u in urls.iter().take(3) {
                let u2 = u.clone();
                let label = if u.chars().count() > 40 { format!("Copy link {}…", u.chars().take(40).collect::<String>()) } else { format!("Copy link {u}") };
                items.push(crate::ui::app::MenuItem::new("link", label, move |_, cx| crate::ui::copy_to_clipboard(u2.clone(), cx)));
            }
            crate::ui::app::open_menu(ev.position, items, window, cx);
        })
        .into_any_element()
}

thread_local! {
    /// long comments the user opened with "Read more"
    static OPEN_COMMENTS: std::cell::RefCell<std::collections::HashSet<SharedString>> = Default::default();
}

const CLAMP_LINES: usize = 5;
const CLAMP_CHARS: usize = 400;

/// The start of a long text (whole lines, then cut at a word), or None when it's short.
pub(crate) fn clamp_text(text: &str, max_lines: usize, max_chars: usize) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = lines.iter().take(max_lines).copied().collect::<Vec<_>>().join("\n");
    let mut cut = lines.len() > max_lines;
    if out.chars().count() > max_chars {
        let end = out.char_indices().nth(max_chars).map(|(i, _)| i).unwrap_or(out.len());
        let end = out[..end].rfind(char::is_whitespace).filter(|&i| i > end / 2).unwrap_or(end);
        out.truncate(end);
        cut = true;
    }
    cut.then(|| format!("{}…", out.trim_end()))
}

/// A comment's text (with channel emojis) and the GIF or sticker posted with it.
/// Long ones are cut to a few lines with "Read more".
pub fn comment_body(id: impl Into<SharedString>, c: &crate::api::types::Comment, cx: &App) -> AnyElement {
    let id: SharedString = id.into();
    let p = pal(cx);
    let open = OPEN_COMMENTS.with(|o| o.borrow().contains(&id));
    let short = clamp_text(&c.text, CLAMP_LINES, CLAMP_CHARS);
    let long = short.is_some();
    let text = if open { c.text.clone() } else { short.unwrap_or_else(|| c.text.clone()) };
    let toggle_id = id.clone();
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(rich_text_with(id.clone(), text, &c.emojis, cx))
        .when(long, |d| {
            d.child(
                div()
                    .id(SharedString::from(format!("{id}-more")))
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text2)
                    .cursor_pointer()
                    .hover(move |s| s.text_color(p.text))
                    .child(if open { "Show less" } else { "Read more" })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        OPEN_COMMENTS.with(|o| {
                            let mut o = o.borrow_mut();
                            if !o.remove(&toggle_id) {
                                o.insert(toggle_id.clone());
                            }
                        });
                        window.refresh();
                    }),
            )
        })
        .when_some(c.image.clone(), |d, (url, ratio)| {
            // at most 200px tall and 240px wide, aspect kept
            let h = (240.0 / ratio).min(200.0);
            let w = h * ratio;
            d.child(crate::ui::image_cache::animated_image(SharedString::from(format!("{id}-img")), url, size(px(w), px(h)), px(2.)))
        })
        .into_any_element()
}

#[cfg(test)]
mod clamp_tests {
    use super::{clamp_text, glide_position};
    #[test]
    fn clamps() {
        assert_eq!(clamp_text("short", 5, 400), None);
        assert_eq!(clamp_text("a\nb\nc", 2, 400).as_deref(), Some("a\nb…"));
        let long = "word ".repeat(200);
        let c = clamp_text(&long, 5, 400).unwrap();
        assert!(c.chars().count() <= 401 && c.ends_with("word…"));
        // multi-byte text is cut on a char boundary
        assert!(clamp_text(&"é".repeat(500), 5, 400).is_some());
    }

    #[test]
    fn glides_ease_out_and_land_exactly() {
        let first = glide_position(0.0, -300.0, 0.016);
        assert!(first < -50.0 && first > -150.0, "a frame covers a good part of the way: {first}");
        // a long stall never overshoots
        assert_eq!(glide_position(0.0, -300.0, 10.0).max(-300.0), glide_position(0.0, -300.0, 10.0));
        let mut y = 0.0;
        for _ in 0..30 {
            y = glide_position(y, -300.0, 0.016);
        }
        assert_eq!(y, -300.0, "settles on the target within half a second");
        assert_eq!(glide_position(-299.8, -300.0, 0.016), -300.0);
    }
}

/// First timestamp ("1:23", "1:02:03") mentioned in a text, in seconds.
pub fn first_timestamp(text: &str) -> Option<f64> {
    tokenize(text).into_iter().find_map(|(_, t)| if let Token::Time(s) = t { Some(s) } else { None })
}
