//! Subscription feed: parallel per-channel fetching with caching (like FreeTube's local feed).
use crate::api::types::*;
use crate::api::{innertube, services};
use crate::store::{self, Subscription};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

pub const VIDEOS_TAB: &str = "EgZ2aWRlb3PyBgQKAjoA";
pub const LIVE_TAB: &str = "EgdzdHJlYW1z8gYECgJ6AA==";

pub fn cached_feed(channel_filter: Option<&[String]>) -> (Vec<VideoItem>, Option<i64>) {
    let subs = store::subscriptions();
    let mut all = Vec::new();
    let mut oldest: Option<i64> = None;
    for s in subs.iter() {
        if let Some(f) = channel_filter {
            if !f.contains(&s.channel_id) {
                continue;
            }
        }
        if let Some((vids, at)) = store::feed_cache_get(&s.channel_id) {
            oldest = Some(oldest.map_or(at, |o: i64| o.min(at)));
            all.extend(vids);
        }
    }
    sort_feed(&mut all);
    (all, oldest)
}

/// Newest first, live streams above everything; drops repeats.
pub fn sort_feed(v: &mut Vec<VideoItem>) {
    v.sort_by_key(|x| std::cmp::Reverse(if x.is_live { i64::MAX } else { x.published_ts.unwrap_or(0) }));
    let mut seen = std::collections::HashSet::new();
    v.retain(|x| seen.insert(x.id.clone()));
}

fn fetch_channel(sub: &Subscription, full: bool, live: bool) -> Option<Vec<VideoItem>> {
    let mut out: Vec<VideoItem> = Vec::new();
    let mut ok = false;
    if full {
        if let Ok(p) = innertube::channel(&sub.channel_id, Some(VIDEOS_TAB)) {
            ok = true;
            // refresh name/avatar in subscription list
            if !p.info.name.is_empty() {
                store::subscribe(&sub.channel_id, &p.info.name, p.info.avatar.as_deref());
            }
            let rss_dates = None::<()>;
            let _ = rss_dates;
            out.extend(p.page.items.into_iter().filter_map(|i| match i {
                Item::Video(v) => Some(v),
                _ => None,
            }));
            {
                if live {
                    if let Ok(t) = innertube::channel(&sub.channel_id, Some(LIVE_TAB)) {
                        out.extend(t.page.items.into_iter().filter_map(|i| match i {
                            Item::Video(mut v) => {
                                if v.channel_name.is_empty() {
                                    v.channel_name = sub.name.clone();
                                }
                                v.channel_id.get_or_insert(sub.channel_id.clone());
                                Some(v)
                            }
                            _ => None,
                        }));
                    }
                }
            }
        }
    }
    if !ok {
        if let Ok((_, vids)) = services::channel_rss(&sub.channel_id) {
            ok = true;
            out = vids;
            out.retain(|v| !v.is_short);
        }
    }
    if !ok {
        return None;
    }
    for v in out.iter_mut() {
        if v.channel_name.is_empty() {
            v.channel_name = sub.name.clone();
        }
        v.channel_id.get_or_insert(sub.channel_id.clone());
        if v.channel_avatar.is_none() {
            v.channel_avatar = sub.avatar.clone();
        }
    }
    Some(out)
}

/// Refreshes the feed for all (or filtered) subscriptions. `progress(done, total)` is called from worker threads.
pub fn refresh(channel_filter: Option<Vec<String>>, progress: impl Fn(usize, usize) + Send + Sync + 'static) -> (Vec<VideoItem>, usize) {
    let s = store::settings_snapshot();
    let full = s.feed_source != "rss";
    let live = s.feed_include_live;
    let subs: Vec<Subscription> = store::subscriptions()
        .iter()
        .filter(|x| channel_filter.as_ref().map(|f| f.contains(&x.channel_id)).unwrap_or(true))
        .cloned()
        .collect();
    let total = subs.len();
    let subs = Arc::new(subs);
    let next = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicUsize::new(0));
    let failed = Arc::new(AtomicUsize::new(0));
    let progress = Arc::new(progress);
    let workers = 8.min(total.max(1));
    let mut handles = Vec::new();
    for _ in 0..workers {
        let (subs, next, done, failed, progress) = (subs.clone(), next.clone(), done.clone(), failed.clone(), progress.clone());
        handles.push(std::thread::spawn(move || {
            loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some(sub) = subs.get(i) else { break };
                match fetch_channel(sub, full, live) {
                    Some(v) => store::feed_cache_put(&sub.channel_id, &v),
                    None => {
                        failed.fetch_add(1, Ordering::SeqCst);
                    }
                }
                let d = done.fetch_add(1, Ordering::SeqCst) + 1;
                progress(d, total);
            }
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    let filter = channel_filter.as_deref();
    let (feed, _) = cached_feed(filter);
    (feed, failed.load(Ordering::SeqCst))
}

/// The signed-in account's feed as last shown, so the page has it before the network answers.
pub fn cached_account_feed() -> (Vec<VideoItem>, Option<i64>) {
    store::kv_get("account_feed")
        .and_then(|s| serde_json::from_str::<(i64, Vec<VideoItem>)>(&s).ok())
        .map(|(at, v)| (v, Some(at)))
        .unwrap_or_default()
}

pub fn save_account_feed(v: &[VideoItem]) {
    let keep = &v[..v.len().min(150)];
    if let Ok(s) = serde_json::to_string(&(crate::api::json::now(), keep)) {
        store::kv_set("account_feed", &s);
    }
}

/// Picks up to `limit` top subscription videos worth preloading for instant startup:
/// skips live streams, upcoming premieres, shorts/filtered items, and videos already
/// watched to completion (partially watched videos stay eligible so resuming is instant).
pub fn select_preload_candidates(
    videos: &[VideoItem],
    settings: &store::Settings,
    is_watched: impl Fn(&str) -> bool,
    limit: usize,
) -> Vec<String> {
    let mut out = Vec::with_capacity(limit.min(videos.len()));
    let mut seen = std::collections::HashSet::new();
    for v in videos {
        if out.len() >= limit {
            break;
        }
        if v.id.is_empty() || v.is_live || v.is_upcoming || store::is_filtered(v, settings) || is_watched(&v.id) {
            continue;
        }
        if seen.insert(v.id.as_str()) {
            out.push(v.id.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{select_preload_candidates, sort_feed};
    use crate::api::types::VideoItem;

    fn v(id: &str, ts: Option<i64>, live: bool) -> VideoItem {
        VideoItem { id: id.into(), published_ts: ts, is_live: live, ..Default::default() }
    }

    #[test]
    fn newest_first_with_live_on_top() {
        // the TV feed comes in "relevance" order: an 11-day-old video before one from 27 minutes ago
        let mut f = vec![v("old", Some(100), false), v("new", Some(900), false), v("live", None, true), v("mid", Some(500), false), v("new", Some(900), false), v("undated", None, false)];
        sort_feed(&mut f);
        let ids: Vec<&str> = f.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(ids, ["live", "new", "mid", "old", "undated"]);
    }

    #[test]
    fn preload_candidates_skip_live_upcoming_shorts_watched_and_duplicates() {
        let s = crate::store::Settings::default();
        let mut upcoming = v("up", Some(1000), false);
        upcoming.is_upcoming = true;
        let mut short = v("sh", Some(950), false);
        short.is_short = true;
        let feed = vec![
            v("live", None, true),
            upcoming,
            short,
            v("done", Some(900), false),
            v("v1", Some(850), false),
            v("v1", Some(850), false),
            v("v2", Some(800), false),
            v("v3", Some(750), false),
            v("v4", Some(700), false),
        ];
        let picked = select_preload_candidates(&feed, &s, |id| id == "done", 3);
        assert_eq!(picked, vec!["v1", "v2", "v3"]);
        assert!(select_preload_candidates(&[], &s, |_| false, 6).is_empty());
        assert!(select_preload_candidates(&feed, &s, |_| false, 0).is_empty());
    }
}
