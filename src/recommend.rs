//! Recommendations without an account: videos related to what was watched and
//! searched in Cachytube. Everything it starts from is the local history; the
//! only requests are YouTube's ordinary "related videos" and search calls.
use crate::api::innertube;
use crate::api::types::{Item, VideoItem};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

/// Recent videos the feed is built from, and how many come from further back.
const RECENT_SEEDS: usize = 6;
const OLDER_SEEDS: usize = 2;
const SEARCHES: usize = 3;
const PER_CHANNEL: usize = 4;
/// A finished feed is reused for a while; building one takes ~8 requests.
const KEEP: Duration = Duration::from_secs(20 * 60);

fn channel_key(v: &VideoItem) -> String {
    v.channel_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(&v.channel_name)
        .to_string()
}

static CACHE: Mutex<Option<(Vec<Item>, Instant, u64)>> = Mutex::new(None);

/// Whether there's anything to base recommendations on.
pub fn available() -> bool {
    crate::store::settings_snapshot().history_enabled && !crate::store::history_list("", 1).is_empty()
}

/// A fingerprint of the newest history entries, so a fresh watch rebuilds the feed.
fn history_mark() -> u64 {
    crate::store::history_list("", 3).iter().map(|h| h.watched_at as u64).sum()
}

/// Videos related to the local watch and search history, newest interests first,
/// without anything already watched. Empty when there's no history.
pub fn for_you() -> Vec<Item> {
    let mark = history_mark();
    if let Some((items, at, m)) = CACHE.lock().as_ref() {
        if at.elapsed() < KEEP && *m == mark {
            return items.clone();
        }
    }
    let history = crate::store::history_list("", 400);
    if history.is_empty() {
        return Vec::new();
    }
    let watched: HashSet<String> = history
        .iter()
        .filter(|h| crate::store::is_fully_watched_progress(h.progress, h.duration))
        .map(|h| h.video.id.clone())
        .collect();
    // seeds: the latest long videos (one per channel, for variety) plus a couple older ones
    let mut channels = HashSet::new();
    let longs: Vec<&VideoItem> = history
        .iter()
        .map(|h| &h.video)
        .filter(|v| !v.is_short)
        .filter(|v| channels.insert(v.channel_id.clone().unwrap_or_else(|| v.channel_name.clone())))
        .collect();
    let mut seeds: Vec<String> = longs.iter().take(RECENT_SEEDS).map(|v| v.id.clone()).collect();
    {
        use rand::seq::IndexedRandom;
        let older: Vec<&&VideoItem> = longs.iter().skip(RECENT_SEEDS).collect();
        seeds.extend(older.choose_multiple(&mut rand::rng(), OLDER_SEEDS).map(|v| v.id.clone()));
    }
    let queries = crate::store::search_history("", SEARCHES);
    let lists: Vec<Vec<VideoItem>> = std::thread::scope(|s| {
        let mut hs = Vec::new();
        for id in &seeds {
            hs.push(s.spawn(move || innertube::watch_next(id, None).map(|w| videos(w.related)).unwrap_or_default()));
        }
        for q in &queries {
            hs.push(s.spawn(move || {
                innertube::search(q, &Default::default()).map(|p| videos(p.items).into_iter().take(8).collect()).unwrap_or_default()
            }));
        }
        hs.into_iter().map(|h| h.join().unwrap_or_default()).collect()
    });
    // round robin across the lists, so every interest shows up near the top
    let mut out = Vec::new();
    let mut seen = watched;
    let mut per_ch: HashMap<String, usize> = HashMap::new();
    let mut iters: Vec<_> = lists.into_iter().map(|l| l.into_iter()).collect();
    loop {
        let mut any = false;
        for it in iters.iter_mut() {
            // up to two from each list per round
            for _ in 0..2 {
                if let Some(v) = it.next() {
                    any = true;
                    let key = channel_key(&v);
                    if !key.is_empty() && per_ch.get(&key).copied().unwrap_or(0) >= PER_CHANNEL {
                        continue;
                    }
                    if seen.insert(v.id.clone()) {
                        if !key.is_empty() {
                            *per_ch.entry(key).or_default() += 1;
                        }
                        out.push(Item::Video(v));
                    }
                }
            }
        }
        if !any {
            break;
        }
    }
    let out = spread_by_channel(out);
    if !out.is_empty() {
        *CACHE.lock() = Some((out.clone(), Instant::now(), mark));
    }
    out
}

/// Reorders `items` greedily so consecutive videos are from different channels
/// whenever another channel is available, preserving per-channel order.
pub fn spread_by_channel(items: Vec<Item>) -> Vec<Item> {
    let mut q: VecDeque<Item> = items.into();
    let mut out = Vec::with_capacity(q.len());
    let mut last_ch: Option<String> = None;
    while !q.is_empty() {
        let pick = match q.front() {
            Some(Item::Video(v)) => {
                let key = channel_key(v);
                if last_ch.as_deref() == Some(key.as_str()) && !key.is_empty() {
                    q.iter()
                        .position(|it| matches!(it, Item::Video(u) if channel_key(u) != key))
                        .unwrap_or(0)
                } else {
                    0
                }
            }
            _ => 0,
        };
        if let Some(item) = q.remove(pick) {
            if let Item::Video(v) = &item {
                let key = channel_key(v);
                last_ch = (!key.is_empty()).then_some(key);
            }
            out.push(item);
        }
    }
    out
}

fn videos(items: Vec<Item>) -> Vec<VideoItem> {
    items
        .into_iter()
        .filter_map(|i| match i {
            Item::Video(v) if !v.is_short && !v.is_upcoming => Some(v),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod recommend_tests {
    use super::*;

    fn vid(id: &str, ch: &str) -> Item {
        Item::Video(VideoItem {
            id: id.into(),
            channel_name: ch.into(),
            channel_id: Some(format!("UC-{ch}")),
            ..Default::default()
        })
    }

    #[test]
    fn spread_avoids_consecutive_repeats_while_preserving_order() {
        let items = vec![
            vid("a1", "A"),
            vid("a2", "A"),
            vid("a3", "A"),
            vid("b1", "B"),
            vid("c1", "C"),
        ];
        let out: Vec<String> = spread_by_channel(items)
            .into_iter()
            .filter_map(|i| match i {
                Item::Video(v) => Some(v.id),
                _ => None,
            })
            .collect();
        assert_eq!(out, vec!["a1", "b1", "a2", "c1", "a3"]);
    }

    #[test]
    fn spread_handles_empty_and_single_channel() {
        assert!(spread_by_channel(Vec::new()).is_empty());
        let same = vec![vid("1", "A"), vid("2", "A")];
        assert_eq!(spread_by_channel(same).len(), 2);
    }

    #[test]
    fn spread_preserves_non_video_items() {
        let items = vec![
            vid("a1", "A"),
            Item::Playlist(crate::api::types::PlaylistItem { id: "p1".into(), ..Default::default() }),
            vid("a2", "A"),
            vid("b1", "B"),
        ];
        let out = spread_by_channel(items);
        assert!(matches!(&out[0], Item::Video(v) if v.id == "a1"));
        assert!(matches!(&out[1], Item::Playlist(p) if p.id == "p1"));
        assert!(matches!(&out[2], Item::Video(v) if v.id == "b1"));
        assert!(matches!(&out[3], Item::Video(v) if v.id == "a2"));
    }
}
