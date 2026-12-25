use crate::api::types::*;
use crate::store;
use crate::ui::app::{MenuItem, Route, confirm, navigate, open_menu, prompt_text};
use crate::ui::cards::*;
use crate::ui::widgets::*;
use crate::ui::*;
use gpui_kit::component::input::{Input, InputState};
use std::sync::atomic::{AtomicUsize, Ordering};

pub struct FeedPage {
    videos: Vec<VideoItem>,
    profile: Option<i64>,
    refreshing: bool,
    progress: Arc<(AtomicUsize, AtomicUsize)>,
    scroll: PageScrollHandle,
    last_updated: Option<i64>,
    shown: usize,
    /// next page of the account feed, fetched when the list is scrolled to its end
    cont: Option<String>,
    loading_more: bool,
    /// cancellable delayed startup preload (superseded by refresh or profile switch)
    preload_task: Option<Task<()>>,
}

/// How often an open Subscriptions page fetches the feed again.
const AUTO_REFRESH: std::time::Duration = std::time::Duration::from_secs(10 * 60);

impl FeedPage {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut s = Self {
            videos: Vec::new(),
            profile: None,
            refreshing: false,
            progress: Arc::new((AtomicUsize::new(0), AtomicUsize::new(0))),
            scroll: PageScrollHandle::default(),
            last_updated: None,
            shown: 60,
            cont: None,
            loading_more: false,
            preload_task: None,
        };
        s.load_cached();
        s.preload_top(600, cx);
        let stale = s.last_updated.map(|t| crate::api::json::now() - t > 30 * 60).unwrap_or(true);
        if crate::api::auth::signed_in() || (stale && !store::subscriptions().is_empty()) {
            s.refresh(cx);
        }
        // an open page keeps itself current (the app starts here and may stay open for hours)
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(AUTO_REFRESH).await;
            if this.update(cx, |t, cx| t.refresh(cx)).is_err() {
                break;
            }
        })
        .detach();
        s
    }

    fn account(&self) -> bool {
        crate::api::auth::signed_in() && self.profile.is_none()
    }

    fn filter(&self) -> Option<Vec<String>> {
        self.profile.and_then(|id| store::profiles().iter().find(|p| p.id == id).map(|p| p.channels.clone()))
    }

    fn load_cached(&mut self) {
        let f = self.filter();
        let (v, at) = if self.account() { crate::feed::cached_account_feed() } else { crate::feed::cached_feed(f.as_deref()) };
        self.videos = v;
        self.last_updated = at;
    }

    /// Preloads streams and opening segments of the top unwatched videos in this
    /// subscription feed so clicking them starts instantaneously.
    fn preload_top(&mut self, delay_ms: u64, cx: &mut Context<Self>) {
        // Cancel any earlier delayed preload so stale cached IDs never overwrite a
        // fresh feed refresh or profile switch.
        self.preload_task = None;
        if delay_ms > 0 {
            self.preload_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(delay_ms)).await;
                let _ = this.update(cx, |this, cx| {
                    this.preload_task = None;
                    this.preload_top(0, cx);
                });
            }));
            return;
        }
        let s = store::settings_snapshot();
        let ids = crate::feed::select_preload_candidates(&self.videos, &s, |id| is_fully_watched(id, cx), 6);
        if !ids.is_empty() {
            crate::api::streams::preload_subscriptions(ids);
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.refreshing {
            return;
        }
        self.refreshing = true;
        self.progress.0.store(0, Ordering::SeqCst);
        let filter = self.filter();
        let account = self.account();
        self.progress.1.store(if account { 0 } else { store::subscriptions().len() }, Ordering::SeqCst);
        let prog = self.progress.clone();
        // UI ticker for progress
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
                let go = this
                    .update(cx, |t, cx| {
                        cx.notify();
                        t.refreshing
                    })
                    .unwrap_or(false);
                if !go {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let res = blocking(move || {
                // signed in: the account's own subscriptions feed, one request instead of one per channel
                if account {
                    if let Ok((mut v, cont)) = crate::api::auth::subscriptions_videos(4) {
                        if !v.is_empty() {
                            crate::feed::sort_feed(&mut v);
                            crate::feed::save_account_feed(&v);
                            return (v, 0, cont);
                        }
                    }
                }
                let (v, failed) = crate::feed::refresh(filter, move |d, t| {
                    prog.0.store(d, Ordering::SeqCst);
                    prog.1.store(t, Ordering::SeqCst);
                });
                (v, failed, None)
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.refreshing = false;
                this.cont = res.2;
                this.videos = res.0;
                this.last_updated = Some(crate::api::json::now());
                this.preload_top(0, cx);
                if res.1 > 0 {
                    toast(cx, format!("{} channels could not be refreshed", res.1));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

impl FeedPage {
    /// Older videos of the account feed, one page per scroll to the end (like youtube.com).
    fn load_more(&mut self, cx: &mut Context<Self>) {
        let Some(tok) = self.cont.clone() else {
            self.loading_more = false;
            return;
        };
        cx.spawn(async move |this, cx| {
            let res = blocking(move || crate::api::auth::browse_continue(&tok)).await;
            let _ = this.update(cx, |this, cx| {
                this.loading_more = false;
                if let Ok(mut page) = res {
                    this.cont = page.continuation.take();
                    this.videos.extend(crate::api::auth::page_videos(page));
                    crate::feed::sort_feed(&mut this.videos);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for FeedPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let s = store::settings_snapshot();
        if near_bottom(&self.scroll, 800.0) && self.shown < self.videos.len() {
            self.shown += 60;
        }
        let more = self.cont.is_some() && self.shown >= self.videos.len();
        maybe_load_more(&self.scroll, &mut self.loading_more, more, cx, |this, cx| this.load_more(cx));
        let width = content_width(cx);
        let (_, card_w) = grid_columns(width, 300.0);
        if store::subscriptions().is_empty() && !crate::api::auth::signed_in() {
            return page_scroll("feed-scroll", &self.scroll)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .child(empty_state("tv", "No subscriptions yet", "", cx))
                        .child(
                            div()
                                .flex()
                                .gap_3()
                                .child(pill("go-signin", Some("circle-user"), "Sign in", cx).on_click(|_, window, cx| crate::ui::app::open_sign_in(window, cx)))
                                .child(pill("go-import", Some("upload"), "Import subscriptions", cx).on_click(|_, window, cx| navigate(Route::Settings, window, cx))),
                        ),
                )
                .into_any_element();
        }
        let profiles = store::profiles();
        let mut bar = div().flex().items_center().gap_2().flex_wrap().child(chip("pf-all", "All channels", self.profile.is_none(), cx).on_click(cx.listener(|t, _, _, cx| {
            t.profile = None;
            t.load_cached();
            t.preload_top(0, cx);
            cx.notify();
        })));
        for pr in profiles.iter() {
            let id = pr.id;
            bar = bar.child(chip(SharedString::from(format!("pf-{id}")), pr.name.clone(), self.profile == Some(id), cx).on_click(cx.listener(move |t, _, _, cx| {
                t.profile = Some(id);
                t.load_cached();
                t.preload_top(0, cx);
                cx.notify();
            })));
        }
        let (done, total) = (self.progress.0.load(Ordering::SeqCst), self.progress.1.load(Ordering::SeqCst));
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .pb_4()
            .when(!profiles.is_empty(), |d| d.child(bar))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .when_some(self.last_updated.filter(|_| !self.refreshing), |d, t| d.child(div().text_xs().text_color(p.text2).child(format!("Updated {}", crate::api::json::relative_from_ts(t)))))
                    .when(self.refreshing, |d| d.child(div().text_xs().text_color(p.text2).child(if total == 0 { "Refreshing…".to_string() } else { format!("Refreshing {done}/{total}…") })))
                    .child(
                        pill("hide-watched", Some(if s.hide_watched_in_feed { "eye-off" } else { "eye" }), if s.hide_watched_in_feed { "Completed hidden" } else { "Hide completed" }, cx).on_click(|_, _, cx| {
                            store::update_settings(|s| s.hide_watched_in_feed ^= true);
                            cx.refresh_windows();
                        }),
                    )
                    .child(pill("refresh", Some("refresh-cw"), "Refresh", cx).on_click(cx.listener(|t, _, _, cx| t.refresh(cx))))
                    .child(pill("manage", Some("users"), "Manage", cx).on_click(|_, window, cx| navigate(Route::Channels, window, cx))),
            );
        let vids: Vec<&VideoItem> = self
            .videos
            .iter()
            .filter(|v| !store::is_filtered(v, &s))
            .filter(|v| !(s.hide_watched_in_feed && is_fully_watched(&v.id, cx)))
            .collect();
        let total_vids = vids.len();
        let body: AnyElement = if vids.is_empty() && self.refreshing {
            spinner(cx).into_any_element()
        } else if vids.is_empty() {
            empty_state("inbox", "No videos", "", cx).into_any_element()
        } else {
            // group by day buckets like YouTube
            let now = crate::api::json::now();
            let bucket = |v: &VideoItem| -> &'static str {
                let d = if v.is_live { 0 } else { v.published_ts.map(|t| now - t).unwrap_or(i64::MAX) };
                if d < 86400 {
                    "Today"
                } else if d < 2 * 86400 {
                    "Yesterday"
                } else if d < 7 * 86400 {
                    "This week"
                } else if d < 30 * 86400 {
                    "This month"
                } else {
                    "Older"
                }
            };
            let mut col = div().flex().flex_col().gap_8();
            let mut cur: Option<&str> = None;
            let mut group: Vec<AnyElement> = Vec::new();
            for v in vids.iter().take(self.shown) {
                let b = bucket(v);
                if cur != Some(b) {
                    if let Some(c) = cur {
                        col = col.child(div().flex().flex_col().gap_4().child(section_title(c, cx)).child(grid(std::mem::take(&mut group), width)));
                    }
                    cur = Some(b);
                }
                group.push(video_card(v, card_w, true, cx));
            }
            if let Some(c) = cur {
                col = col.child(div().flex().flex_col().gap_4().child(section_title(c, cx)).child(grid(group, width)));
            }
            if self.shown < total_vids || self.loading_more {
                col = col.child(spinner(cx));
            }
            col.into_any_element()
        };
        page_scroll("feed-scroll", &self.scroll).child(div().px_6().pt_4().pb_24().child(header).child(body)).into_any_element()
    }
}

// ───────────────────────── manage channels & profiles ─────────────────────────

pub struct ChannelsPage {
    filter: Entity<InputState>,
    scroll: PageScrollHandle,
    profile: Option<i64>,
}

impl ChannelsPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter channels"));
        cx.observe(&filter, |_, _, cx| cx.notify()).detach();
        Self { filter, scroll: PageScrollHandle::default(), profile: None }
    }
}

impl Render for ChannelsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let q = self.filter.read(cx).value().to_lowercase();
        let subs: Vec<store::Subscription> = store::subscriptions().iter().filter(|s| q.is_empty() || s.name.to_lowercase().contains(&q)).cloned().collect();
        let profiles = store::profiles();
        let cur_profile = self.profile.and_then(|id| profiles.iter().find(|p| p.id == id).cloned());
        let mut pbar = div().flex().items_center().gap_2().flex_wrap().child(chip("mp-none", "All", self.profile.is_none(), cx).on_click(cx.listener(|t, _, _, cx| {
            t.profile = None;
            cx.notify();
        })));
        for pr in profiles.iter() {
            let id = pr.id;
            pbar = pbar.child(
                chip(SharedString::from(format!("mp-{id}")), format!("{} ({})", pr.name, pr.channels.len()), self.profile == Some(id), cx).on_click(cx.listener(move |t, _, _, cx| {
                    t.profile = Some(id);
                    cx.notify();
                })),
            );
        }
        pbar = pbar
            .child(pill("mp-new", Some("plus"), "New profile", cx).on_click(|_, window, cx| {
                prompt_text("New profile", "Profile name (e.g. Music, Tech)", window, cx, |name, _, cx| {
                    let colors = [0x3ea6ff, 0xff4e45, 0x2ba640, 0xffa000, 0xab47bc, 0x26c6da];
                    let c = colors[store::profiles().len() % colors.len()];
                    store::create_profile(&name, c);
                    cx.refresh_windows();
                });
            }))
            .when_some(self.profile, |d, id| {
                d.child(pill("mp-del", Some("trash-2"), "Delete profile", cx).on_click(cx.listener(move |t, _, window, cx| {
                    let ent = cx.entity().downgrade();
                    confirm("Delete profile?", "Channels stay subscribed.", "Delete", window, cx, move |_, cx| {
                        store::delete_profile(id);
                        if let Some(e) = ent.upgrade() {
                            e.update(cx, |t, cx| {
                                t.profile = None;
                                cx.notify();
                            });
                        }
                    });
                    let _ = t;
                })))
            });
        let mut list = div().flex().flex_col().gap_1();
        for s in &subs {
            let cid = s.channel_id.clone();
            let cid2 = s.channel_id.clone();
            let name = s.name.clone();
            let in_profile = cur_profile.as_ref().map(|pr| pr.channels.contains(&s.channel_id));
            let pid = self.profile;
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .px_3()
                    .py_2()
                    .rounded_sm()
                    .hover(move |st| st.bg(p.surface))
                    .child(avatar(s.avatar.as_deref(), px(48.), &s.name, cx))
                    .child(
                        div()
                            .id(SharedString::from(format!("mc-{}", s.channel_id)))
                            .flex_1()
                            .text_base()
                            .text_color(p.text)
                            .cursor_pointer()
                            .child(s.name.clone())
                            .on_click(move |_, window, cx| navigate(Route::Channel(cid.clone()), window, cx)),
                    )
                    .when_some(in_profile.zip(pid), |d, (inp, pid)| {
                        let cid3 = s.channel_id.clone();
                        d.child(
                            pill(SharedString::from(format!("mpt-{}", s.channel_id)), Some(if inp { "square-check" } else { "square" }), "In profile", cx).on_click(move |_, _, cx| {
                                store::set_profile_channel(pid, &cid3, !inp);
                                cx.refresh_windows();
                            }),
                        )
                    })
                    .child(
                        icon_button(SharedString::from(format!("mpm-{}", s.channel_id)), "ellipsis-vertical", cx).on_click(move |ev, window, cx| {
                            let mut items = Vec::new();
                            for pr in store::profiles().iter().cloned() {
                                let member = pr.channels.contains(&cid2);
                                let c = cid2.clone();
                                items.push(MenuItem::new(if member { "square-check" } else { "square" }, format!("Profile: {}", pr.name), move |_, cx| {
                                    store::set_profile_channel(pr.id, &c, !member);
                                    cx.refresh_windows();
                                }));
                            }
                            let c = cid2.clone();
                            let n = name.clone();
                            items.push(MenuItem::new("user-minus", "Unsubscribe", move |_, cx| {
                                store::unsubscribe(&c);
                                crate::ui::cards::sync_subscription(c.clone(), false, cx);
                                toast(cx, format!("Unsubscribed from {n}"));
                                cx.refresh_windows();
                            }));
                            open_menu(ev.position(), items, window, cx);
                        }),
                    ),
            );
        }
        page_scroll("chans-scroll", &self.scroll).child(
            div().flex().justify_center().px_6().pt_6().pb_24().child(
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .w(px(900.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(section_title(format!("Subscriptions ({})", store::subscriptions().len()), cx))
                            .child(div().w(px(260.)).px_3().py_1().rounded_sm().border_1().border_color(p.border).bg(p.bg).child(Input::new(&self.filter).appearance(false).cleanable(true))),
                    )
                    .child(pbar)
                    .child(list),
            ),
        )
    }
}
