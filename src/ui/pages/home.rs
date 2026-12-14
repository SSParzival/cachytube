use crate::api::innertube::{self, EXPLORE};
use crate::api::types::*;
use crate::store;
use crate::ui::cards::*;
use crate::ui::widgets::*;
use crate::ui::*;

/// Marks continuations of the signed-in home feed (they need the TV client).
const ACCOUNT: &str = "acct:";
/// Marks continuations of the home feed loaded with the browser sign-in.
const WEB: &str = "web:";

/// Videos at the top of the last home load. A refresh moves them down so it
/// actually shows something new (YouTube returns much the same first page).
static LAST_TOP: parking_lot::Mutex<Vec<String>> = parking_lot::Mutex::new(Vec::new());

fn freshen(items: Vec<Item>) -> Vec<Item> {
    use rand::seq::SliceRandom;
    let last: std::collections::HashSet<String> = LAST_TOP.lock().iter().cloned().collect();
    let id = |i: &Item| if let Item::Video(v) = i { Some(v.id.clone()) } else { None };
    let (mut fresh, mut seen): (Vec<Item>, Vec<Item>) = items.into_iter().partition(|i| id(i).map(|x| !last.contains(&x)).unwrap_or(true));
    let mut rng = rand::rng();
    // keep the feed's rough order but mix it within small windows
    for chunk in fresh.chunks_mut(8) {
        chunk.shuffle(&mut rng);
    }
    seen.shuffle(&mut rng);
    fresh.append(&mut seen);
    *LAST_TOP.lock() = fresh.iter().take(24).filter_map(id).collect();
    fresh
}

/// Where the home feed comes from, so a cached feed is only shown for the same source.
fn feed_source() -> &'static str {
    if crate::api::web::connected() {
        "web"
    } else if crate::api::auth::signed_in() {
        "account"
    } else {
        "local"
    }
}

/// The home feed from the last session, shown at once when the app starts while
/// the new one loads. Kept for three days.
fn cached_home() -> Option<Vec<Item>> {
    let v: serde_json::Value = serde_json::from_str(&store::kv_get("home_cache")?).ok()?;
    if v.get("source")?.as_str()? != feed_source() || crate::api::json::now() - v.get("at")?.as_i64()? > 3 * 24 * 3600 {
        return None;
    }
    let items: Vec<Item> = serde_json::from_value(v.get("items")?.clone()).ok()?;
    (!items.is_empty()).then_some(items)
}

fn save_home(items: &[Item]) {
    let v = serde_json::json!({
        "source": feed_source(),
        "at": crate::api::json::now(),
        "items": items.iter().take(60).collect::<Vec<_>>(),
    });
    store::kv_set("home_cache", &v.to_string());
}

/// Only the first home load of a session starts from the cache.
static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub struct HomePage {
    items: Load<Vec<Item>>,
    continuation: Option<String>,
    loading_more: bool,
    scroll: PageScrollHandle,
    serial: u64,
}

impl HomePage {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut s = Self { items: Load::Loading, continuation: None, loading_more: false, scroll: PageScrollHandle::default(), serial: 0 };
        s.load(cx);
        s
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        if store::settings_snapshot().hide_home_feed {
            self.items = Load::Ready(Vec::new());
            self.continuation = None;
            return;
        }
        self.items = Load::Loading;
        self.continuation = None;
        self.serial += 1;
        let serial = self.serial;
        // at startup, show the last feed right away instead of a spinner
        let mut from_cache = false;
        if !STARTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
            if let Some(items) = cached_home() {
                self.items = Load::Ready(items);
                from_cache = true;
            }
        }
        cx.spawn(async move |this, cx| {
            let res = blocking(move || -> anyhow::Result<(Vec<Item>, Option<String>)> {
                if crate::api::web::connected() {
                    // the account's home feed exactly as youtube.com builds it
                    for _ in 0..2 {
                        match crate::api::web::home() {
                            Ok(p) if !p.items.is_empty() => return Ok((freshen(p.items), p.continuation.map(|c| format!("{WEB}{c}")))),
                            _ => std::thread::sleep(std::time::Duration::from_millis(400)),
                        }
                    }
                }
                if crate::api::auth::signed_in() {
                    // YouTube's own recommendations for the account (a failed request is
                    // retried once before falling back, so the feed stays personal)
                    let home = crate::api::auth::home().ok().filter(|p| !p.items.is_empty()).or_else(|| {
                        std::thread::sleep(std::time::Duration::from_millis(400));
                        crate::api::auth::home().ok()
                    });
                    if let Some(p) = home {
                        if !p.items.is_empty() {
                            // shown as soon as the first page is in; the next page loads
                            // when scrolling, instead of making the start wait for it
                            return Ok((freshen(p.items), p.continuation.map(|c| format!("{ACCOUNT}{c}"))));
                        }
                    }
                }
                if crate::recommend::available() {
                    // no account: videos related to what was watched and searched here,
                    // with new uploads from local subscriptions mixed in
                    let mut picks = crate::recommend::for_you();
                    if !picks.is_empty() {
                        if !store::subscriptions().is_empty() {
                            let (feed, _) = crate::feed::cached_feed(None);
                            let mut subs = feed.into_iter().take(30).map(Item::Video);
                            let mut out = Vec::new();
                            for (i, it) in picks.drain(..).enumerate() {
                                out.push(it);
                                if i % 3 == 2 {
                                    out.extend(subs.next());
                                }
                            }
                            picks = out;
                        }
                        return Ok((freshen(picks), None));
                    }
                }
                let subs = store::subscriptions();
                if !subs.is_empty() {
                    let (mut feed, oldest) = crate::feed::cached_feed(None);
                    let stale = oldest.map(|o| crate::api::json::now() - o > 3600).unwrap_or(true);
                    if feed.is_empty() || stale {
                        feed = crate::feed::refresh(None, |_, _| {}).0;
                    }
                    // only the subscriptions: popular videos from unrelated channels mixed
                    // in here read as random videos in the feed
                    let items: Vec<Item> = feed.into_iter().take(80).map(Item::Video).collect();
                    return Ok((freshen(items), None));
                }
                // no subscriptions: popular from several categories, interleaved
                let lists: Vec<Vec<Item>> = std::thread::scope(|s| {
                    let hs: Vec<_> = EXPLORE
                        .iter()
                        .take(4)
                        .map(|(_, id)| s.spawn(move || innertube::explore(id).map(|p| p.items).unwrap_or_default()))
                        .collect();
                    hs.into_iter().map(|h| h.join().unwrap_or_default()).collect()
                });
                let mut out = Vec::new();
                let mut iters: Vec<_> = lists.into_iter().map(|l| l.into_iter().filter(|i| matches!(i, Item::Video(_)))).collect();
                let mut seen = std::collections::HashSet::new();
                loop {
                    let mut any = false;
                    for it in iters.iter_mut() {
                        if let Some(x) = it.next() {
                            any = true;
                            if let Item::Video(v) = &x {
                                if seen.insert(v.id.clone()) {
                                    out.push(x);
                                }
                            }
                        }
                    }
                    if !any {
                        break;
                    }
                }
                Ok((freshen(out), None))
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                if this.serial != serial {
                    return;
                }
                crate::perf::mark("home feed fetched");
                match res {
                    Ok((items, cont)) => {
                        let items = crate::recommend::spread_by_channel(items);
                        if !items.is_empty() {
                            save_home(&items);
                        }
                        // the cached feed stays if the user is already scrolling through it
                        let scrolled = this.scroll.offset().y < px(-40.);
                        if !(from_cache && scrolled) {
                            this.items = Load::Ready(items);
                        }
                        this.continuation = cont;
                    }
                    Err(_) if from_cache => {}
                    Err(e) => this.items = Load::Error(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn load_more(&mut self, cx: &mut Context<Self>) {
        let Some(tok) = self.continuation.clone() else {
            self.loading_more = false;
            return;
        };
        cx.spawn(async move |this, cx| {
            let res = blocking(move || {
                if let Some(t) = tok.strip_prefix(WEB) {
                    return crate::api::web::browse_continue(t).map(|mut p| {
                        p.continuation = p.continuation.map(|c| format!("{WEB}{c}"));
                        p
                    });
                }
                match tok.strip_prefix(ACCOUNT) {
                    Some(t) => crate::api::auth::browse_continue(t).map(|mut p| {
                        p.continuation = p.continuation.map(|c| format!("{ACCOUNT}{c}"));
                        p
                    }),
                    None => innertube::browse_continue(&tok),
                }
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.loading_more = false;
                if let Ok(p) = res {
                    if let Some(items) = this.items.ready_mut() {
                        items.extend(p.items);
                    }
                    this.continuation = p.continuation;
                } else {
                    this.continuation = None;
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for HomePage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = store::settings_snapshot();
        let has_more = self.continuation.is_some();
        maybe_load_more(&self.scroll, &mut self.loading_more, has_more, cx, |this, cx| this.load_more(cx));
        let width = content_width(cx);
        let (_, card_w) = grid_columns(width, 300.0);
        let body: AnyElement = if s.hide_home_feed {
            empty_state("eye-off", "Home feed is hidden", "Turn off 'Hide home feed' in Settings to see recommendations again", cx).into_any_element()
        } else {
            match &self.items {
                Load::Loading => spinner(cx).into_any_element(),
                Load::Error(e) => error_state(e, cx).into_any_element(),
                Load::Ready(items) => {
                    let items: Vec<Item> = items
                        .iter()
                        .filter(|i| match i {
                            Item::Video(v) => !store::is_filtered(v, &s) && !(s.hide_watched_in_feed && is_fully_watched(&v.id, cx)),
                            _ => true,
                        })
                        .cloned()
                        .collect();
                    if items.is_empty() {
                        empty_state("tv", "Nothing here yet", "", cx).into_any_element()
                    } else {
                        let videos = items;
                        let mut col = div().flex().flex_col().gap_8();
                        let cards: Vec<AnyElement> = videos.iter().map(|i| grid_item(i, card_w, true, cx)).collect();
                        let split = cards.len().min(12);
                        let mut cards = cards.into_iter();
                        col = col.child(grid(cards.by_ref().take(split).collect(), width));
                        col = col.child(grid(cards.collect(), width));
                        if self.loading_more {
                            col = col.child(spinner(cx));
                        }
                        col.into_any_element()
                    }
                }
            }
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(page_scroll("home-scroll", &self.scroll).child(div().px_6().pt_2().pb_24().child(body)))
    }
}
