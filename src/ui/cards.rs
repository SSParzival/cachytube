//! Video / channel / playlist cards in YouTube desktop style.
use super::*;
use crate::api::types::*;
use crate::store;
use crate::ui::app::{MenuItem, Route, navigate, open_menu};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

// ───────────────────────── watched progress cache ─────────────────────────

#[derive(Default)]
pub struct Watched(pub HashMap<String, (f64, f64)>);
impl Global for Watched {}

pub fn watched_progress(id: &str, cx: &App) -> Option<f32> {
    let (p, d) = *cx.try_global::<Watched>()?.0.get(id)?;
    if d > 0.0 {
        Some((p / d).clamp(0.0, 1.0) as f32)
    } else {
        Some(0.0)
    }
}

/// True only when the video has been watched completely (not merely clicked or half-watched).
pub fn is_fully_watched(id: &str, cx: &App) -> bool {
    cx.try_global::<Watched>()
        .and_then(|w| w.0.get(id).copied())
        .is_some_and(|(p, d)| store::is_fully_watched_progress(p, d))
}

// ───────────────────────── DeArrow & Original-Title lazy lookups ─────────────────────────

fn pending() -> &'static Mutex<HashSet<String>> {
    static P: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    P.get_or_init(Default::default)
}

static DEARROW_REFRESH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn schedule_dearrow_refresh(cx: &mut AsyncApp) {
    if !DEARROW_REFRESH.swap(true, std::sync::atomic::Ordering::SeqCst) {
        cx.spawn(async move |cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(120)).await;
            DEARROW_REFRESH.store(false, std::sync::atomic::Ordering::SeqCst);
            let _ = cx.update(|cx| crate::ui::app::refresh_all_pages(cx));
        })
        .detach();
    }
}

/// Event-driven coalescer for original-title arrivals: sleeps idle until a background
/// worker resolves at least one title, then debounces 120ms and refreshes pages once
/// (0 wakeups/sec when idle).
fn request_original_title(video_id: &str, cx: &mut App) {
    static TX: OnceLock<futures::channel::mpsc::UnboundedSender<()>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
        cx.spawn(async move |cx| {
            use futures::StreamExt;
            while rx.next().await.is_some() {
                cx.background_executor().timer(std::time::Duration::from_millis(120)).await;
                while rx.try_recv().is_ok() {}
                cx.update(|cx| crate::ui::app::refresh_all_pages(cx));
            }
        })
        .detach();
        tx
    });

    static CB: OnceLock<std::sync::Arc<dyn Fn() + Send + Sync>> = OnceLock::new();
    let cb = CB
        .get_or_init(|| {
            let tx = tx.clone();
            std::sync::Arc::new(move || {
                let _ = tx.unbounded_send(());
            })
        })
        .clone();
    crate::api::services::enqueue_original_title(video_id, cb);
}

/// Returns the video's original untranslated title (never YouTube auto-translated),
/// queuing a non-blocking stateless oEmbed lookup on cache miss.
pub fn original_title(v: &VideoItem, cx: &mut App) -> String {
    match crate::api::services::original_title_cached(&v.id) {
        Some(Some(orig)) => orig,
        Some(None) => v.title.clone(),
        None => {
            request_original_title(&v.id, cx);
            v.title.clone()
        }
    }
}

/// Returns (title, thumbnail) with original untranslated titles enforced (and optional DeArrow).
pub fn branded(v: &VideoItem, cx: &mut App) -> (String, String) {
    let s = store::settings_snapshot();
    let base_title = original_title(v, cx);
    if !s.dearrow_titles && !s.dearrow_thumbnails {
        return (base_title, v.thumbnail.clone());
    }
    match crate::api::services::branding_cached(&v.id) {
        Some(Some(b)) => {
            let title = if s.dearrow_titles { b.title.clone().unwrap_or(base_title) } else { base_title };
            let thumb = match (s.dearrow_thumbnails, b.thumbnail_time) {
                (true, Some(t)) => crate::api::services::dearrow_thumbnail_url(&v.id, t),
                _ => v.thumbnail.clone(),
            };
            (title, thumb)
        }
        Some(None) => (base_title, v.thumbnail.clone()),
        None => {
            let id = v.id.clone();
            if pending().lock().insert(id.clone()) {
                cx.spawn(async move |cx| {
                    let id2 = id.clone();
                    blocking(move || crate::api::services::dearrow_branding(&id2)).await;
                    // cached now; dropping the mark lets it be looked up again if the cache is trimmed
                    pending().lock().remove(&id);
                    schedule_dearrow_refresh(cx);
                })
                .detach();
            }
            (base_title, v.thumbnail.clone())
        }
    }
}

// ───────────────────────── shared pieces ─────────────────────────

pub fn meta_line(v: &VideoItem) -> String {
    let s = store::settings_snapshot();
    let mut parts = Vec::new();
    if !s.hide_view_counts {
        if let Some(vw) = &v.views_text {
            parts.push(vw.clone());
        }
    }
    if v.is_live {
        if parts.is_empty() {
            parts.push("LIVE".into());
        }
    } else if let Some(p) = &v.published_text {
        parts.push(p.clone());
    } else if let Some(ts) = v.published_ts {
        parts.push(crate::api::json::relative_from_ts(ts));
    }
    parts.join(" • ")
}

fn badge(v: &VideoItem, cx: &App) -> Option<AnyElement> {
    let _ = cx;
    let (text, bg): (String, Hsla) = if v.is_live {
        ("LIVE".into(), rgb(0xcc0000).into())
    } else if v.is_upcoming {
        ("UPCOMING".into(), hsla(0., 0., 0., 0.8))
    } else {
        (v.duration_text.clone()?, hsla(0., 0., 0., 0.8))
    };
    Some(
        div()
            .absolute()
            .bottom_1()
            .right_1()
            .px_1()
            .rounded_sm()
            .bg(bg)
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(white())
            .child(text)
            .into_any_element(),
    )
}

pub fn thumbnail(v: &VideoItem, url: String, w: Pixels, h: Pixels, radius: Pixels, cx: &App) -> Div {
    let p = pal(cx);
    let progress = watched_progress(&v.id, cx);
    let fb = (url != v.thumbnail && !v.thumbnail.is_empty()).then(|| v.thumbnail.clone());
    let mut thumb = img(SharedString::from(url)).size_full().object_fit(ObjectFit::Cover);
    if let Some(fb) = fb {
        thumb = thumb.with_fallback(move || img(SharedString::from(fb.clone())).size_full().object_fit(ObjectFit::Cover).into_any_element());
    }
    div()
        .relative()
        .w(w)
        .h(h)
        .flex_none()
        .rounded(radius * (store::settings_snapshot().thumb_radius / 12.0))
        .overflow_hidden()
        .bg(p.surface)
        .child(thumb)
        .children(badge(v, cx))
        .when_some(progress.filter(|p| *p > 0.01), |d, pr| {
            d.child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .w_full()
                    .h(px(4.))
                    .bg(rgba(0x160e22cc))
                    .child(div().h_full().w(relative(pr)).child(bi_midnight_bar_fill(0.0, 1.0))),
            )
        })
}

pub fn video_menu_items(v: &VideoItem) -> Vec<MenuItem> {
    let mut items = Vec::new();
    let display_title = crate::api::services::original_title_cached(&v.id)
        .flatten()
        .unwrap_or_else(|| v.title.clone());
    let mut v_orig = v.clone();
    v_orig.title = display_title.clone();
    {
        let route = Route::Watch { id: v.id.clone(), playlist: None, start: None };
        let t = display_title.clone();
        items.push(MenuItem::new("app-window", "Open in new tab", move |window, cx| {
            crate::ui::app::open_in_new_tab_titled(route.clone(), Some(t.clone()), false, window, cx)
        }));
    }
    {
        let t = display_title.clone();
        items.push(MenuItem::new("copy", "Copy title", move |_, cx| {
            copy_to_clipboard(t.clone(), cx);
        }));
    }
    let v1 = v_orig.clone();
    items.push(MenuItem::new("list-plus", "Add to queue", move |_, cx| {
        crate::player::controller::enqueue(v1.clone(), cx);
        toast(cx, "Added to queue");
    }));
    let v2 = v_orig.clone();
    items.push(MenuItem::new("clock", "Save to Watch later", move |_, cx| {
        if let Some(wl) = store::playlists().into_iter().find(|p| p.protected && p.name == "Watch later") {
            store::playlist_add(wl.id, &v2);
            toast(cx, "Saved to Watch later");
        }
    }));
    let v3 = v_orig.clone();
    items.push(MenuItem::new("bookmark", "Save to playlist…", move |window, cx| {
        crate::ui::app::open_save_dialog(v3.clone(), window, cx);
    }));
    let v4 = v_orig;
    items.push(MenuItem::new("download", "Download", move |_, cx| {
        crate::downloads::start(v4.clone(), None, cx);
    }));
    let v5 = v.clone();
    items.push(MenuItem::new("external-link", "Open in external player", move |_, cx| {
        crate::downloads::open_external(&v5.id, cx);
    }));
    let id = v.id.clone();
    items.push(MenuItem::new("link", "Copy link", move |_, cx| {
        copy_to_clipboard(format!("https://www.youtube.com/watch?v={id}"), cx);
    }));
    let id2 = v.id.clone();
    items.push(MenuItem::new("globe", "Open on YouTube", move |_, _| {
        let _ = open::that(format!("https://www.youtube.com/watch?v={id2}#cachytube-browser"));
    }));
    if let Some(cid) = v.channel_id.clone() {
        let name = v.channel_name.clone();
        items.push(MenuItem::new("ban", "Don't recommend channel", move |_, cx| {
            let (cid, name) = (cid.clone(), name.clone());
            store::update_settings(|s| {
                if !s.blocked_channels.iter().any(|(i, _)| *i == cid) {
                    s.blocked_channels.push((cid, name));
                }
            });
            toast(cx, "Channel blocked. Manage in Settings → Content filters");
            cx.refresh_windows();
        }));
    }
    if is_watched_in_history(&v.id) {
        let id3 = v.id.clone();
        items.push(MenuItem::new("eye-off", "Remove from history", move |_, cx| {
            store::history_remove(&id3);
            cx.default_global::<Watched>().0.remove(&id3);
            cx.refresh_windows();
        }));
    }
    items
}

fn is_watched_in_history(id: &str) -> bool {
    store::history_progress_for(id).is_some()
}

fn more_button(id: SharedString, v: &VideoItem, cx: &App) -> Stateful<Div> {
    let p = pal(cx);
    let v = v.clone();
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size_8()
        .rounded_sm()
        .cursor_pointer()
        .hover(move |s| s.bg(p.hover))
        .child(icon("ellipsis-vertical").size_4().text_color(p.text))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |ev, window, cx| {
            cx.stop_propagation();
            open_menu(ev.position(), video_menu_items(&v), window, cx);
        })
}

/// Middle or right click on a video: open it in a tab behind the current one.
fn open_in_background_tab(route: &Route, title: &str) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    let (route, title) = (route.clone(), title.to_string());
    move |_, window, cx| {
        cx.stop_propagation();
        crate::ui::app::open_in_new_tab_titled(route.clone(), Some(title.clone()), false, window, cx);
    }
}

fn watch_route(v: &VideoItem) -> Route {
    Route::Watch { id: v.id.clone(), playlist: None, start: None }
}

// ───────────────────────── grid card (home / subscriptions / channel) ─────────────────────────

/// Starts resolving a video's streams when the pointer rests on its thumbnail,
/// so playback begins almost immediately on click.
fn prefetch_hover(id: &str) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
    let id = id.to_string();
    move |hovered, _, _| {
        if *hovered {
            crate::api::streams::prefetch_on_hover(&id);
        }
    }
}

pub fn video_card(v: &VideoItem, width: Pixels, show_channel: bool, cx: &mut App) -> AnyElement {
    let p = pal(cx);
    let (title, thumb) = branded(v, cx);
    let h = width * (9. / 16.);
    let route = watch_route(v);
    let channel_route = v.channel_id.clone().map(Route::Channel);
    let meta = meta_line(v);
    let show_avatar = show_channel && !store::settings_snapshot().hide_channel_avatars;
    let title_id = SharedString::from(format!("vct-{}", v.id));
    div()
        .id(SharedString::from(format!("vc-{}", v.id)))
        .on_hover(prefetch_hover(&v.id))
        .flex()
        .flex_col()
        .w(width)
        .gap_2()
        .cursor_pointer()
        .group("card")
        .on_mouse_down(MouseButton::Middle, open_in_background_tab(&route, &title))
        .on_mouse_down(MouseButton::Right, open_in_background_tab(&route, &title))
        .on_click(move |ev, window, cx| {
            if !crate::ui::widgets::was_drag_select(ev) && !gpui_kit::base::TextSelection::has_selection(window, cx) {
                navigate(route.clone(), window, cx);
            }
        })
        .child(thumbnail(v, thumb, width, h, px(12.), cx))
        .child(
            div()
                .flex()
                .gap_2()
                .w_full()
                .when(show_avatar, |d| {
                    let cr = channel_route.clone();
                    d.child(
                        div()
                            .id(SharedString::from(format!("va-{}", v.id)))
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                if let Some(r) = cr.clone() {
                                    navigate(r, window, cx);
                                }
                            })
                            .child(avatar(v.channel_avatar.as_deref(), px(34.), &v.channel_name, cx)),
                    )
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text)
                                .line_clamp(2)
                                .cursor_text()
                                .child(crate::ui::widgets::SelectableLabel::new(title_id, title, cx)),
                        )
                        .when(show_channel && !v.channel_name.is_empty(), |d| {
                            let cr = channel_route.clone();
                            d.child(
                                div()
                                    .id(SharedString::from(format!("vn-{}", v.id)))
                                    .text_sm()
                                    .text_color(p.text2)
                                    .hover(move |s| s.text_color(p.text))
                                    .truncate()
                                    .on_click(move |_, window, cx| {
                                        cx.stop_propagation();
                                        if let Some(r) = cr.clone() {
                                            navigate(r, window, cx);
                                        }
                                    })
                                    .child(v.channel_name.clone()),
                            )
                        })
                        .child(div().text_sm().text_color(p.text2).truncate().child(meta)),
                )
                .child(more_button(SharedString::from(format!("vm-{}", v.id)), v, cx)),
        )
        .into_any_element()
}

// ───────────────────────── list row (search results) ─────────────────────────

pub fn video_row(v: &VideoItem, thumb_w: Pixels, cx: &mut App) -> AnyElement {
    let p = pal(cx);
    let (title, thumb) = branded(v, cx);
    let route = watch_route(v);
    let channel_route = v.channel_id.clone().map(Route::Channel);
    let meta = meta_line(v);
    let title_id = SharedString::from(format!("vrt-{}", v.id));
    let snip_id = SharedString::from(format!("vrs-{}", v.id));
    div()
        .id(SharedString::from(format!("vr-{}", v.id)))
        .on_hover(prefetch_hover(&v.id))
        .flex()
        .gap_4()
        .w_full()
        .cursor_pointer()
        .on_mouse_down(MouseButton::Middle, open_in_background_tab(&route, &title))
        .on_mouse_down(MouseButton::Right, open_in_background_tab(&route, &title))
        .on_click(move |ev, window, cx| {
            if !crate::ui::widgets::was_drag_select(ev) && !gpui_kit::base::TextSelection::has_selection(window, cx) {
                navigate(route.clone(), window, cx);
            }
        })
        .child(thumbnail(v, thumb, thumb_w, thumb_w * (9. / 16.), px(12.), cx))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .text_lg()
                                .text_color(p.text)
                                .line_clamp(2)
                                .cursor_text()
                                .child(crate::ui::widgets::SelectableLabel::new(title_id, title, cx)),
                        )
                        .child(more_button(SharedString::from(format!("vrm-{}", v.id)), v, cx)),
                )
                .child(div().text_xs().text_color(p.text2).child(meta))
                .when(!v.channel_name.is_empty(), |d| {
                    let cr = channel_route.clone();
                    d.child(
                        div()
                            .id(SharedString::from(format!("vrc-{}", v.id)))
                            .flex()
                            .items_center()
                            .gap_2()
                            .py_2()
                            .text_xs()
                            .text_color(p.text2)
                            .hover(move |s| s.text_color(p.text))
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                if let Some(r) = cr.clone() {
                                    navigate(r, window, cx);
                                }
                            })
                            .child(avatar(v.channel_avatar.as_deref(), px(24.), &v.channel_name, cx))
                            .child(v.channel_name.clone()),
                    )
                })
                .when_some(v.description_snippet.clone(), |d, s| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(p.text2)
                            .line_clamp(2)
                            .cursor_text()
                            .child(crate::ui::widgets::SelectableLabel::new(snip_id, s, cx)),
                    )
                }),
        )
        .into_any_element()
}

/// Compact row used for related videos / queues.
pub fn compact_row(v: &VideoItem, active: bool, on_click: Option<Arc<dyn Fn(&mut Window, &mut App)>>, cx: &mut App) -> AnyElement {
    let p = pal(cx);
    let (title, thumb) = branded(v, cx);
    let route = watch_route(v);
    let title_id = SharedString::from(format!("crt-{}", v.id));
    div()
        .id(SharedString::from(format!("cr-{}", v.id)))
        .on_hover(prefetch_hover(&v.id))
        .flex()
        .gap_2()
        .w_full()
        .p_1()
        .rounded_sm()
        .cursor_pointer()
        .when(active, |d| d.bg(p.hover))
        .hover(move |s| s.bg(p.surface2))
        .on_mouse_down(MouseButton::Middle, open_in_background_tab(&route, &title))
        .on_mouse_down(MouseButton::Right, open_in_background_tab(&route, &title))
        .on_click(move |ev, window, cx| {
            if crate::ui::widgets::was_drag_select(ev) || gpui_kit::base::TextSelection::has_selection(window, cx) {
                return;
            }
            match &on_click {
                Some(f) => f(window, cx),
                None => navigate(route.clone(), window, cx),
            }
        })
        .child(thumbnail(v, thumb, px(168.), px(94.), px(8.), cx))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .line_clamp(2)
                        .cursor_text()
                        .child(crate::ui::widgets::SelectableLabel::new(title_id, title, cx)),
                )
                .child(div().text_xs().text_color(p.text2).truncate().child(v.channel_name.clone()))
                .child(div().text_xs().text_color(p.text2).truncate().child(meta_line(v))),
        )
        .child(more_button(SharedString::from(format!("crm-{}", v.id)), v, cx))
        .into_any_element()
}

// ───────────────────────── channel & playlist ─────────────────────────

pub fn channel_row(c: &ChannelItem, cx: &mut App) -> AnyElement {
    let p = pal(cx);
    let id = c.id.clone();
    let subscribed = store::is_subscribed(&c.id);
    let c2 = c.clone();
    div()
        .id(SharedString::from(format!("ch-{}", c.id)))
        .flex()
        .items_center()
        .gap_4()
        .w_full()
        .py_2()
        .cursor_pointer()
        .on_click(move |_, window, cx| navigate(Route::Channel(id.clone()), window, cx))
        .child(div().w(px(360.)).flex().justify_center().child(avatar(c.avatar.as_deref(), px(136.), &c.name, cx)))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .gap_1()
                .child(div().text_lg().text_color(p.text).child(c.name.clone()))
                .child(
                    div().text_xs().text_color(p.text2).child(
                        [c.handle.clone(), c.subscribers_text.clone(), c.video_count_text.clone()]
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>()
                            .join(" • "),
                    ),
                )
                .when_some(c.description.clone(), |d, s| d.child(div().text_xs().text_color(p.text2).line_clamp(2).child(s))),
        )
        .child(subscribe_button(SharedString::from(format!("chs-{}", c.id)), &c2, subscribed, cx))
        .into_any_element()
}

/// Mirrors a subscribe/unsubscribe to the signed-in YouTube account.
pub fn sync_subscription(channel_id: String, on: bool, cx: &mut App) {
    if !crate::api::auth::signed_in() || channel_id.is_empty() {
        return;
    }
    cx.spawn(async move |cx| {
        let res = blocking(move || crate::api::auth::subscribe(&channel_id, on)).await;
        if res.is_err() {
            let _ = cx.update(|cx| toast(cx, "Couldn't update the subscription on your YouTube account"));
        }
    })
    .detach();
}

pub fn subscribe_button(id: SharedString, c: &ChannelItem, subscribed: bool, cx: &App) -> AnyElement {
    let p = pal(cx);
    let c = c.clone();
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .h_9()
        .px_4()
        .rounded_sm()
        .cursor_pointer()
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .when(subscribed, |d| d.bg(p.chip).text_color(p.text).hover(move |s| s.bg(p.hover)).child(icon("bell").size_4()).child("Subscribed"))
        .when(!subscribed, |d| d.bg(p.chip_active_bg).text_color(p.chip_active_fg).child("Subscribe"))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            let on = !store::is_subscribed(&c.id);
            if on {
                store::subscribe(&c.id, &c.name, c.avatar.as_deref());
                toast(cx, format!("Subscribed to {}", c.name));
            } else {
                store::unsubscribe(&c.id);
                toast(cx, format!("Unsubscribed from {}", c.name));
            }
            sync_subscription(c.id.clone(), on, cx);
            cx.refresh_windows();
        })
        .into_any_element()
}

pub fn channel_card(c: &ChannelItem, width: Pixels, cx: &mut App) -> AnyElement {
    let p = pal(cx);
    let id = c.id.clone();
    let subscribed = store::is_subscribed(&c.id);
    div()
        .id(SharedString::from(format!("cc-{}", c.id)))
        .flex()
        .flex_col()
        .items_center()
        .gap_2()
        .w(width)
        .py_4()
        .cursor_pointer()
        .on_click(move |_, window, cx| navigate(Route::Channel(id.clone()), window, cx))
        .child(avatar(c.avatar.as_deref(), px(104.), &c.name, cx))
        .child(div().text_base().text_color(p.text).text_center().line_clamp(1).child(c.name.clone()))
        .when_some(c.subscribers_text.clone(), |d, s| d.child(div().text_xs().text_color(p.text2).child(s)))
        .child(subscribe_button(SharedString::from(format!("ccs-{}", c.id)), c, subscribed, cx))
        .into_any_element()
}

pub fn playlist_card(pl: &PlaylistItem, width: Pixels, cx: &mut App) -> AnyElement {
    let p = pal(cx);
    let id = pl.id.clone();
    let h = width * (9. / 16.);
    div()
        .id(SharedString::from(format!("pc-{}", pl.id)))
        .flex()
        .flex_col()
        .w(width)
        .gap_3()
        .cursor_pointer()
        .on_click(move |_, window, cx| navigate(Route::Playlist(id.clone()), window, cx))
        .child(playlist_thumb(pl.thumbnail.clone(), pl.video_count_text.clone(), width, h, cx))
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_base().font_weight(FontWeight::SEMIBOLD).text_color(p.text).line_clamp(2).child(pl.title.clone()))
                .when_some(pl.channel_name.clone(), |d, c| d.child(div().text_sm().text_color(p.text2).truncate().child(c)))
                .child(div().text_sm().text_color(p.text2).child("View full playlist")),
        )
        .into_any_element()
}

pub fn playlist_thumb(thumb: Option<String>, count: Option<String>, w: Pixels, h: Pixels, cx: &App) -> Div {
    let p = pal(cx);
    div()
        .relative()
        .w(w)
        .h(h)
        .pt_2()
        .child(
            div()
                .absolute()
                .top_0()
                .left(px(12.))
                .right(px(12.))
                .h_4()
                .rounded_t_sm()
                .bg(p.hover),
        )
        .child(
            div()
                .relative()
                .size_full()
                .rounded_sm()
                .overflow_hidden()
                .bg(p.surface)
                .when_some(thumb, |d, t| d.child(img(SharedString::from(t)).size_full().object_fit(ObjectFit::Cover)))
                .child(
                    div()
                        .absolute()
                        .bottom_1()
                        .right_1()
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_1()
                        .rounded_sm()
                        .bg(hsla(0., 0., 0., 0.8))
                        .text_xs()
                        .text_color(white())
                        .child(icon("list-video").size_3().text_color(white()))
                        .child(count.unwrap_or_default()),
                ),
        )
}

pub fn playlist_row(pl: &PlaylistItem, cx: &mut App) -> AnyElement {
    let p = pal(cx);
    let id = pl.id.clone();
    div()
        .id(SharedString::from(format!("pr-{}", pl.id)))
        .flex()
        .gap_4()
        .w_full()
        .cursor_pointer()
        .on_click(move |_, window, cx| navigate(Route::Playlist(id.clone()), window, cx))
        .child(playlist_thumb(pl.thumbnail.clone(), pl.video_count_text.clone(), px(360.), px(202.), cx))
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .flex_1()
                .child(div().text_lg().text_color(p.text).line_clamp(2).child(pl.title.clone()))
                .when_some(pl.channel_name.clone(), |d, c| d.child(div().text_xs().text_color(p.text2).child(c)))
                .child(div().text_xs().text_color(p.text2).font_weight(FontWeight::MEDIUM).child("View full playlist")),
        )
        .into_any_element()
}

/// Renders any item in a grid.
pub fn grid_item(item: &Item, width: Pixels, show_channel: bool, cx: &mut App) -> AnyElement {
    match item {
        Item::Video(v) => video_card(v, width, show_channel, cx),
        Item::Channel(c) => channel_card(c, width, cx),
        Item::Playlist(p) => playlist_card(p, width, cx),
    }
}

/// Grid layout: computes columns from available width.
pub fn grid(items: Vec<AnyElement>, _avail: Pixels) -> Div {
    let gy = match store::settings_snapshot().density.as_str() {
        "compact" => 16.,
        "comfortable" => 36.,
        _ => 24.,
    };
    div().flex().flex_wrap().gap_x_4().gap_y(px(gy)).w_full().children(items)
}

pub fn grid_columns(avail: Pixels, min_card: f32) -> (usize, Pixels) {
    grid_columns_fixed(avail, min_card, store::settings_snapshot().grid_columns)
}

/// Columns and card width for `avail`; `cfg` columns, or as many as fit when 0.
pub fn grid_columns_fixed(avail: Pixels, min_card: f32, cfg: u32) -> (usize, Pixels) {
    let cfg = cfg as usize;
    let gap = 16.0;
    let w: f32 = avail.into();
    let cols = if cfg > 0 { cfg } else { (((w + gap) / (min_card + gap)).floor() as usize).clamp(1, 6) };
    let card = (w - gap * (cols as f32 - 1.0)) / cols as f32;
    (cols, px(card.floor() - 1.0))
}
