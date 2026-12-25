//! Application shell: routing, top bar, sidebar, overlays, keyboard shortcuts.
use super::pages::watch::WatchPage;
use super::pages::*;
use super::*;
use crate::api::innertube;
use crate::api::types::VideoItem;
use crate::player::controller::{Player, player};
use crate::player::view::PlayerView;
use crate::store;
use gpui_kit::component::input::{Input, InputEvent, InputState};

// ───────────────────────── routes ─────────────────────────

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Route {
    Home,
    Subscriptions,
    Channels,
    History,
    Library,
    LocalPlaylist(i64),
    Playlist(String),
    Search(String),
    Channel(String),
    Watch { id: String, playlist: Option<String>, start: Option<f64> },
    Settings,
    Downloads,
}

impl Route {
    fn title(&self) -> String {
        match self {
            Route::Home => "Home".into(),
            Route::Subscriptions => "Subscriptions".into(),
            Route::Channels => "Channels".into(),
            Route::History => "History".into(),
            Route::Library => "Playlists".into(),
            Route::LocalPlaylist(_) | Route::Playlist(_) => "Playlist".into(),
            Route::Search(q) => q.clone(),
            Route::Channel(_) => "Channel".into(),
            Route::Watch { .. } => "Watch".into(),
            Route::Settings => "Settings".into(),
            Route::Downloads => "Downloads".into(),
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct UiState {
    pub theater: bool,
    pub fullscreen: bool,
    pub sidebar_open: bool,
    pub content_width: Pixels,
    pub viewport: Size<Pixels>,
}
impl Global for UiState {}

pub struct AppHandle(pub WeakEntity<AppView>);
impl Global for AppHandle {}

/// The page a YouTube (or `streamtube:`) link opens, if it's one we understand.
pub fn route_from_link(arg: &str) -> Option<Route> {
    let arg = crate::links::normalize(arg);
    let search_arg = arg
        .contains("/results?")
        .then(|| arg.split(['?', '&']).find_map(|kv| kv.strip_prefix("search_query=")))
        .flatten()
        .map(|q| crate::api::http::urldecode(&q.replace('+', " ")))
        .filter(|q| !q.trim().is_empty());
    let param = |key: &str| {
        arg.split(['?', '&', '#']).skip(1).find_map(|kv| kv.strip_prefix(key).and_then(|v| v.strip_prefix('='))).map(str::to_string)
    };
    search_arg.map(Route::Search).or_else(|| {
        innertube::parse_youtube_url(&arg).map(|r| match r {
            // a shared position (t=90, t=1m30s) and the playlist it's played from
            innertube::ResolvedUrl::Video(id) => Route::Watch {
                id,
                playlist: param("list").filter(|l| !l.is_empty()),
                start: param("t").or_else(|| param("start")).and_then(|t| parse_link_time(&t)).filter(|t| *t > 0.0),
            },
            innertube::ResolvedUrl::Channel(id) => Route::Channel(id),
            innertube::ResolvedUrl::Playlist(id) => Route::Playlist(id),
        })
    })
}

/// "90", "90s", "1m30s" or "1h2m3s" in seconds.
fn parse_link_time(t: &str) -> Option<f64> {
    if let Ok(s) = t.trim_end_matches('s').parse::<f64>() {
        return Some(s);
    }
    let (mut total, mut num) = (0.0, String::new());
    for c in t.chars() {
        if c.is_ascii_digit() || c == '.' {
            num.push(c);
        } else {
            let n: f64 = num.parse().ok()?;
            num.clear();
            total += n * match c {
                'h' => 3600.0,
                'm' => 60.0,
                's' => 1.0,
                _ => return None,
            };
        }
    }
    (num.is_empty()).then_some(total)
}

#[cfg(test)]
mod link_tests {
    use super::{MAX_TABS, Route, SavedSession, SavedTab, load_saved_tabs, parse_link_time, route_from_link};

    #[test]
    fn links_keep_time_and_playlist() {
        let r = route_from_link("streamtube://open?url=https%3A%2F%2Fwww.youtube.com%2Fwatch%3Fv%3DdQw4w9WgXcQ%26t%3D1m30s%26list%3DPL123");
        assert!(matches!(r, Some(Route::Watch { ref id, playlist: Some(ref l), start: Some(s) }) if id == "dQw4w9WgXcQ" && l == "PL123" && s == 90.0), "{r:?}");
        let r = route_from_link("https://youtu.be/dQw4w9WgXcQ?t=42");
        assert!(matches!(r, Some(Route::Watch { start: Some(s), playlist: None, .. }) if s == 42.0), "{r:?}");
        let r = route_from_link("https://www.youtube.com/watch?v=dQw4w9WgXcQ");
        assert!(matches!(r, Some(Route::Watch { start: None, playlist: None, .. })), "{r:?}");
        assert_eq!(parse_link_time("1h2m3s"), Some(3723.0));
        assert_eq!(parse_link_time("abc"), None);
    }

    #[test]
    fn saved_tabs_roundtrip_preserves_multiple_videos_lazily() {
        crate::store::init();
        let session = SavedSession {
            active: 1,
            tabs: vec![
                SavedTab {
                    route: Route::Watch { id: "vidA".into(), playlist: None, start: None },
                    title: Some("Vídeo Original A".into()),
                    resume_time: Some(42.5),
                },
                SavedTab {
                    route: Route::Watch { id: "vidB".into(), playlist: Some("PL1".into()), start: None },
                    title: Some("Vídeo Original B".into()),
                    resume_time: Some(180.0),
                },
                SavedTab {
                    route: Route::Search("rust gpui".into()),
                    title: None,
                    resume_time: None,
                },
            ],
        };
        crate::store::kv_set("session_tabs", &serde_json::to_string(&session).unwrap());
        let (tabs, active, next_id) = load_saved_tabs();
        assert_eq!(tabs.len(), 3);
        assert_eq!(active, 1);
        assert_eq!(next_id, 4);
        assert!(tabs.iter().all(|t| t.page.is_none()), "restored tabs must stay lazy to save RAM");
        assert_eq!(tabs[0].title.as_deref(), Some("Vídeo Original A"));
        assert!(matches!(&tabs[0].route, Route::Watch { id, start: Some(s), .. } if id == "vidA" && (*s - 42.5).abs() < 0.01));
        assert!(matches!(&tabs[1].route, Route::Watch { id, playlist: Some(pl), start: Some(s) } if id == "vidB" && pl == "PL1" && (*s - 180.0).abs() < 0.01));
        assert_eq!(tabs[2].search_query, "rust gpui");

        // Edge case: > MAX_TABS & out-of-bounds active index are clamped safely.
        let overflow = SavedSession {
            active: 999,
            tabs: (0..20)
                .map(|i| SavedTab {
                    route: Route::Watch { id: format!("v{i}"), playlist: None, start: None },
                    title: Some(format!("T{i}")),
                    resume_time: None,
                })
                .collect(),
        };
        crate::store::kv_set("session_tabs", &serde_json::to_string(&overflow).unwrap());
        let (tabs, active, _) = load_saved_tabs();
        assert_eq!(tabs.len(), MAX_TABS);
        assert_eq!(active, MAX_TABS - 1);

        // Edge case: corrupt JSON falls back cleanly to a single default tab.
        crate::store::kv_set("session_tabs", "{corrupt");
        let (tabs, active, _) = load_saved_tabs();
        assert_eq!(tabs.len(), 1);
        assert_eq!(active, 0);
        assert_eq!(tabs[0].route, Route::Subscriptions);
    }

    #[test]
    fn pause_matching_tabs_updates_parked_and_lazy_watch_tabs() {
        use crate::api::types::VideoItem;
        use crate::player::controller::PlaybackSnapshot;
        let mk_tab = |id: u64, route: Route, playback: Option<PlaybackSnapshot>| super::Tab {
            id,
            route,
            title: None,
            page: None,
            history: Vec::new(),
            forward: Vec::new(),
            playback,
            search_query: String::new(),
        };
        let snap = PlaybackSnapshot {
            video: VideoItem { id: "vid1".into(), title: "V1".into(), ..Default::default() },
            time: 12.0,
            duration: 300.0,
            paused: false,
            quality: 1080,
            audio_track: None,
            audio_only: false,
            speed: 1.5,
            queue: Vec::new(),
            queue_pos: None,
        };
        let mut tabs = vec![
            mk_tab(1, Route::Watch { id: "vid1".into(), playlist: None, start: None }, Some(snap)),
            mk_tab(2, Route::Watch { id: "vid1".into(), playlist: None, start: None }, None),
            mk_tab(3, Route::Watch { id: "vid2".into(), playlist: None, start: Some(5.0) }, None),
            mk_tab(4, Route::Subscriptions, None),
        ];

        assert!(super::pause_matching_tabs(&mut tabs, "vid1", 95.5));
        let p0 = tabs[0].playback.as_ref().expect("parked snapshot kept");
        assert!(p0.paused, "stopping mini-player marks parked watch tab paused");
        assert!((p0.time - 95.5).abs() < 0.001);
        assert!(matches!(&tabs[1].route, Route::Watch { start: Some(s), .. } if (*s - 95.5).abs() < 0.001));
        assert!(matches!(&tabs[2].route, Route::Watch { start: Some(s), .. } if (*s - 5.0).abs() < 0.001));
        assert!(!super::pause_matching_tabs(&mut tabs, "missing", 30.0));
    }

    #[test]
    fn clamp_mini_keeps_miniplayer_below_topbar_and_window_close() {
        // Dragging all the way to the top-right corner of a 1920x1080 window must keep
        // the miniplayer strictly below the 50px topbar (and 82px topbar+tabs) so
        // #mini-close can never overlap #win-close (WindowControlArea::Close).
        let (r, b, w) = super::clamp_mini((0.0, 2000.0, 400.0), 1920.0, 1080.0, super::MINI_TOP_CLEARANCE_BASE);
        let h = w * 9.0 / 16.0 + 52.0;
        let top = 1080.0 - b - h;
        assert!(r >= 8.0);
        assert!(top >= 58.0 - 0.01, "expected top >= 58px to clear topbar/#win-close, got {top}");

        let (_, b_tabs, w_tabs) = super::clamp_mini((0.0, 2000.0, 400.0), 1920.0, 1080.0, super::MINI_TOP_CLEARANCE_TABS);
        let top_tabs = 1080.0 - b_tabs - (w_tabs * 9.0 / 16.0 + 52.0);
        assert!(top_tabs >= 90.0 - 0.01, "expected top >= 90px with tab bar, got {top_tabs}");
    }

    #[test]
    fn miniplayer_stop_with_parked_watch_tab_does_not_panic_or_share_player_across_tabs() {
        use gpui_kit::*;
        let _lock = crate::player::controller::gpui_test_lock();
        let platform = gpui_kit::platform::current_platform(true);
        gpui_kit::Application::with_platform(platform)
            .with_assets(crate::assets::Assets)
            .run(|cx: &mut App| {
                crate::store::init();
                gpui_kit::init(cx);
                cx.set_global(crate::ui::Pal::new(true, crate::store::settings_snapshot().accent));
                crate::ui::apply_theme(None, cx);
                crate::player::controller::init(cx);

                // Seed cached StreamInfo stubs so WatchPage does not stall on live YouTube.
                let opts = WindowOptions::default();
                let (win, _) = gpui_kit::open_window(opts, cx, |window, cx| {
                    let app = cx.new(|cx| super::AppView::new(window, cx));
                    cx.new(|_| super::Shell::new(app))
                })
                .expect("open headless window");

                let app = cx.global::<super::AppHandle>().0.upgrade().expect("AppHandle set");

                // 1) Open Video 1 in Tab 1, simulate active playback, then open & switch to Tab 2
                //    so Tab 1 is parked with `playback: Some(snap)` and Video 1 plays in miniplayer.
                win.update(cx, |_, window, cx| {
                    app.update(cx, |a, cx| {
                        a.go(Route::Watch { id: "headless_v1".into(), playlist: None, start: None }, window, cx);
                    });
                })
                .unwrap();
                let pl1 = crate::player::controller::player(cx);
                pl1.update(cx, |p, _| {
                    p.video = Some(crate::api::types::VideoItem {
                        id: "headless_v1".into(),
                        title: "Video 1".into(),
                        ..Default::default()
                    });
                    p.time = 77.5;
                    p.duration = 300.0;
                    p.paused = false;
                });
                win.update(cx, |_, window, cx| {
                    app.update(cx, |a, cx| {
                        a.new_tab(Route::Subscriptions, true, window, cx);
                    });
                })
                .unwrap();

                // Verify Tab 1 is parked with playback snapshot and pl1 is still the active miniplayer.
                assert_eq!(app.read(cx).tabs.len(), 2);
                assert_eq!(app.read(cx).active_tab, 1);
                assert!(app.read(cx).tabs[0].playback.is_some());
                assert_eq!(crate::player::controller::player(cx).entity_id(), pl1.entity_id());

                // 2) Exact #mini-close action: `player.update(cx, |p, cx| p.stop(cx))`.
                //    Previously panicked with a GPUI re-entrant entity lease inside persist_tabs!
                pl1.update(cx, |p, cx| p.stop(cx));

                assert!(pl1.read(cx).video.is_none());
                let parked = app.read(cx).tabs[0].playback.as_ref().expect("parked snapshot kept");
                assert!(parked.paused, "stopping miniplayer marks parked Watch tab paused");
                assert!((parked.time - 77.5).abs() < 0.001);
                assert!(!cx.windows().is_empty(), "main window must stay open after closing miniplayer");

                // 3) Opening Video 2 on Tab 2 must NOT steal Tab 1's parked WatchPage's Player entity.
                win.update(cx, |_, window, cx| {
                    app.update(cx, |a, cx| {
                        a.go(Route::Watch { id: "headless_v2".into(), playlist: None, start: None }, window, cx);
                    });
                })
                .unwrap();
                let pl2 = crate::player::controller::player(cx);
                assert_ne!(
                    pl2.entity_id(),
                    pl1.entity_id(),
                    "opening a new video after #mini-close must not steal parked Tab 1's Player"
                );

                // 4) Switch to Tab 3 (Video 3) and close Tab 1: Tab 2's pl2 must remain alive/not shut down.
                win.update(cx, |_, window, cx| {
                    app.update(cx, |a, cx| {
                        a.new_tab(Route::Watch { id: "headless_v3".into(), playlist: None, start: None }, true, window, cx);
                        a.close_tab(0, window, cx);
                    });
                })
                .unwrap();
                assert!(pl1.read(cx).is_shut_down(), "closing Tab 1 shuts down Tab 1's inactive Player");
                assert!(!pl2.read(cx).is_shut_down(), "closing Tab 1 must NOT shut down Tab 2's Player");

                crate::player::controller::save_and_shutdown_all(cx);
                cx.spawn(async move |cx| {
                    cx.update(|cx| cx.quit());
                })
                .detach();
            });
    }
}

pub fn navigate(route: Route, window: &mut Window, cx: &mut App) {
    // Ctrl+click (Cmd+click) on any card or link opens it in a new tab, like a browser
    if window.modifiers().secondary(cx) {
        open_in_new_tab(route, false, window, cx);
        return;
    }
    if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
        app.update(cx, |a, cx| a.go(route, window, cx));
    }
}

/// Opens a page in a new tab, in the background unless `switch` is set.
pub fn open_in_new_tab(route: Route, switch: bool, window: &mut Window, cx: &mut App) {
    open_in_new_tab_titled(route, None, switch, window, cx);
}

/// Opens a page in a new tab with a known initial title (e.g. a video's original title).
pub fn open_in_new_tab_titled(route: Route, title: Option<String>, switch: bool, window: &mut Window, cx: &mut App) {
    if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
        app.update(cx, |a, cx| a.new_tab_titled(route, title, switch, window, cx));
    }
}

/// Updates the tab label (and window title if active) for the tab owning `page_id`.
pub fn set_tab_title_for_page(page_id: EntityId, title: String, cx: &mut App) {
    if title.trim().is_empty() {
        return;
    }
    if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
        app.update(cx, |a, cx| {
            let mut changed = false;
            if a.page.entity_id() == page_id {
                if let Some(t) = a.tabs.get_mut(a.active_tab) {
                    if t.title.as_deref() != Some(title.as_str()) {
                        t.title = Some(title.clone());
                        changed = true;
                    }
                }
            } else {
                for t in &mut a.tabs {
                    if t.page.as_ref().map(|p| p.entity_id()) == Some(page_id) {
                        if t.title.as_deref() != Some(title.as_str()) {
                            t.title = Some(title.clone());
                            changed = true;
                        }
                        break;
                    }
                }
            }
            if changed {
                a.persist_tabs(cx);
                if a.page.entity_id() == page_id {
                    let win_title = format!("{title} - Cachytube");
                    if let Some(w) = crate::ui::pip::main_window(cx).or_else(|| cx.active_window()) {
                        let _ = w.update(cx, |_, window, _| window.set_window_title(&win_title));
                    }
                }
                cx.notify();
            }
        });
    }
}

fn pause_matching_tabs(tabs: &mut [Tab], video_id: &str, time: f64) -> bool {
    let mut changed = false;
    for t in tabs {
        if let Route::Watch { id, start, .. } = &mut t.route {
            if id == video_id {
                if let Some(snap) = t.playback.as_mut() {
                    snap.time = time;
                    snap.paused = true;
                    changed = true;
                } else if time > 1.0 {
                    *start = Some(time);
                    changed = true;
                }
            }
        }
    }
    changed
}

/// Syncs any Watch tab matching `video_id` after playback is explicitly stopped
/// (e.g. closing the mini-player), so returning to that tab doesn't rewind or auto-resume.
pub fn sync_tab_playback_paused(video_id: &str, time: f64, cx: &mut App) {
    if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
        app.update(cx, |a, cx| {
            a.mini_drag = None;
            a.mini_dragged = false;
            if pause_matching_tabs(&mut a.tabs, video_id, time) {
                a.persist_tabs(cx);
            }
            cx.notify();
        });
    }
}

/// Toggles the chapters panel on the currently active WatchPage (per-tab state).
pub fn toggle_active_watch_chapters(cx: &mut App) {
    if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
        let page = app.read(cx).page.clone();
        if let Ok(watch) = page.downcast::<WatchPage>() {
            watch.update(cx, |w, cx| w.toggle_chapters_panel(cx));
        }
    }
}

/// Persists open tabs before exit so the next session restores them cleanly.
pub fn save_session_tabs(cx: &App) {
    if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
        app.read(cx).persist_tabs(cx);
    }
}

/// Opens a YouTube link forwarded from the OS / browser / another launch.
/// Uses a new tab when the current tab is already on a Watch page so clicking a link
/// externally doesn't discard the video you were watching. Also resolves `@handle` /
/// `/c/` / `/user/` channel links asynchronously.
pub fn open_external_link(arg: &str, window: &mut Window, cx: &mut App) {
    let norm = crate::links::normalize(arg);
    if let Some(route) = route_from_link(&norm) {
        let on_watch = cx
            .try_global::<AppHandle>()
            .and_then(|h| h.0.upgrade())
            .is_some_and(|a| matches!(a.read(cx).route, Route::Watch { .. }));
        if on_watch {
            open_in_new_tab(route, true, window, cx);
        } else {
            navigate(route, window, cx);
        }
        return;
    }
    let lower = norm.to_ascii_lowercase();
    if (lower.contains("youtube.com/@") || lower.contains("youtube.com/c/") || lower.contains("youtube.com/user/"))
        && crate::ui::is_web_url(&norm)
    {
        let url = norm;
        cx.spawn(async move |cx| {
            if let Ok(resolved) = blocking(move || innertube::resolve_url(&url)).await {
                let route = match resolved {
                    innertube::ResolvedUrl::Video(id) => Route::Watch { id, playlist: None, start: None },
                    innertube::ResolvedUrl::Channel(id) => Route::Channel(id),
                    innertube::ResolvedUrl::Playlist(id) => Route::Playlist(id),
                };
                let _ = cx.update(|cx| {
                    let pip = crate::ui::pip::handle(cx);
                    if let Some(main) = cx.windows().into_iter().find(|w| Some(*w) != pip) {
                        let _ = main.update(cx, |_, window, cx| {
                            let on_watch = cx
                                .try_global::<AppHandle>()
                                .and_then(|h| h.0.upgrade())
                                .is_some_and(|a| matches!(a.read(cx).route, Route::Watch { .. }));
                            if on_watch {
                                open_in_new_tab(route.clone(), true, window, cx);
                            } else {
                                navigate(route.clone(), window, cx);
                            }
                        });
                    }
                });
            }
        })
        .detach();
    }
}

/// Leaves the watch page while keeping playback (mini player).
pub fn go_back_keep_playing(window: &mut Window, cx: &mut App) {
    if cx.global::<UiState>().fullscreen {
        toggle_fullscreen(window, cx);
    }
    if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
        app.update(cx, |a, cx| {
            let active_pl = player(cx).entity_id();
            while matches!(a.history.last(), Some((Route::Watch { .. }, _, _))) {
                if let Some((_, dropped, _)) = a.history.pop() {
                    release_page(dropped, active_pl, cx);
                }
            }
            if a.history.is_empty() {
                a.go(Route::Subscriptions, window, cx);
            } else {
                a.back(window, cx);
            }
        });
    }
}

/// Switches to an existing tab holding `player`'s video, or opens `route` in the active tab.
pub(crate) fn return_to_player_tab(route: Route, player: &Entity<Player>, window: &mut Window, cx: &mut App) {
    let vid = player.read(cx).video.as_ref().map(|v| v.id.clone());
    if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
        let mut handled = false;
        if let Some(vid) = vid {
            app.update(cx, |a, cx| {
                let idx = a.tabs.iter().enumerate().position(|(i, t)| {
                    let r = if i == a.active_tab { &a.route } else { &t.route };
                    matches!(r, Route::Watch { id, .. } if id == &vid)
                        || t.playback.as_ref().is_some_and(|s| s.video.id == vid)
                });
                if let Some(idx) = idx {
                    if idx != a.active_tab {
                        a.switch_tab(idx, window, cx);
                        handled = true;
                    } else if matches!(a.route, Route::Watch { ref id, .. } if id == &vid) {
                        handled = true;
                    }
                }
            });
        }
        if !handled {
            navigate(route, window, cx);
        }
    }
}

/// Also called from inside the app view (the F key, leaving a watch page), so the
/// app view's own bookkeeping is deferred: updating it there would panic and close the app.
pub fn toggle_fullscreen(window: &mut Window, cx: &mut App) {
    let target = !cx.global::<UiState>().fullscreen;
    window.toggle_fullscreen();
    cx.global_mut::<UiState>().fullscreen = target;
    let at = std::time::Instant::now();
    cx.defer(move |cx| {
        if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
            app.update(cx, |a, cx| {
                a.fullscreen_grace = Some((target, at));
                cx.notify();
            });
        }
    });
    cx.refresh_windows();
}

/// Rebinds every player view (main, mini, PiP) to the active player after a tab's player takes over.
pub fn rebind_player(cx: &mut App) {
    let p = player(cx);
    if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
        app.update(cx, |a, cx| a.bind_player(p.clone(), cx));
    }
    crate::ui::pip::sync_player(p, cx);
}

/// Called by the player when the queue advances so the watch page follows.
/// Deferred: queue shortcuts (Shift+N / Shift+P) reach it while the app view is being updated.
pub fn sync_watch_route(id: String, cx: &mut App) {
    cx.defer(move |cx| {
        if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
            app.update(cx, |a, cx| {
                if let Route::Watch { .. } = a.route {
                    a.pending_watch_sync = Some(id);
                    cx.notify();
                }
            });
        }
    });
}

/// A media key, the panel's media controls or the window preview's buttons.
pub fn media_command(cmd: crate::mpris::Command, cx: &mut App) {
    use crate::mpris::Command;
    if cmd == Command::Raise {
        let pip = crate::ui::pip::handle(cx);
        if let Some(main) = cx.windows().into_iter().find(|w| Some(*w) != pip) {
            let _ = main.update(cx, |_, window, _| {
                restore_window(window);
                window.activate_window();
            });
        }
        return;
    }
    if cmd == Command::Next {
        play_next(cx);
        return;
    }
    let p = player(cx);
    if p.read(cx).video.is_none() {
        return;
    }
    p.update(cx, |p, cx| {
        match cmd {
            Command::PlayPause => p.toggle_pause(),
            // after the end, Play starts over (headphones send Play to a stopped player)
            Command::Play if p.eof => p.toggle_pause(),
            Command::Play => p.set_paused(false),
            Command::SetRate(r) => p.set_speed(r),
            Command::Pause | Command::Stop => p.set_paused(true),
            Command::Previous => match p.queue_pos.filter(|i| *i > 0) {
                Some(i) => p.play_queue_index(i - 1, cx),
                None => p.seek_to(0.0),
            },
            Command::Seek(by) => {
                let t = (p.time + by).clamp(0.0, p.duration.max(0.0));
                p.seek_to(t);
            }
            Command::SetPosition(t) => p.seek_to(t.clamp(0.0, p.duration.max(0.0))),
            Command::SetVolume(v) => p.set_volume(v * 100.0),
            Command::Next | Command::Raise => {}
        }
        cx.notify();
    });
}

fn mini_video(p: &Player) -> Option<&crate::api::types::VideoItem> {
    p.video.as_ref().filter(|_| !p.eof || p.loop_video)
}

fn shown_video(p: &Player) -> Option<(String, String)> {
    mini_video(p).map(|v| (v.id.clone(), v.title.clone()))
}

/// The window's root. GPUI renders the root view on every frame it draws, and a view
/// that notifies dirties every view above it, so the players are drawn here, beside the
/// cached `AppView`: a video frame re-renders this thin view and the player only, while
/// the top bar, sidebar, tabs and page are reused as drawn.
pub struct Shell {
    app: Entity<AppView>,
}

impl Shell {
    pub fn new(app: Entity<AppView>) -> Self {
        Self { app }
    }
}

impl Render for Shell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let a = self.app.read(cx);
        let watch = matches!(a.route, Route::Watch { .. });
        let fullscreen = watch && cx.global::<UiState>().fullscreen;
        // fullscreen: drawn straight at the window's size, no slot to follow
        let full = fullscreen.then(|| div().absolute().inset_0().child(a.main_view.clone()));
        let clip = cx.global::<crate::ui::slot::PageClip>().0.clone();
        let main = (watch && !fullscreen).then(|| crate::ui::slot::SlotFollower::new(cx, a.main_view.clone().into()).clip(clip));
        // the same conditions as `AppView::render_mini_player`
        let mini = (!watch && mini_video(player(cx).read(cx)).is_some())
            .then(|| crate::ui::slot::SlotFollower::with_slot(cx.global::<crate::ui::slot::MiniSlot>().0.clone(), a.mini_view.clone().into()));
        div()
            // the players' images (an audio-only cover) share the window's bounded cache
            .image_cache(a.images.clone())
            .size_full()
            .relative()
            .child(AnyView::from(self.app.clone()).cached(StyleRefinement::default().size_full()))
            .children(full)
            .children(main)
            .children(mini)
    }
}

/// What the desktop's media controls show for this player.
fn media_state(p: &Player) -> crate::mpris::State {
    let Some(v) = &p.video else { return crate::mpris::State::default() };
    crate::mpris::State {
        video_id: v.id.clone(),
        title: v.title.clone(),
        artist: v.channel_name.clone(),
        art_url: crate::api::innertube::default_thumb(&v.id),
        length: p.duration,
        position: p.time,
        playing: !p.paused && !p.eof && p.error.is_none(),
        rate: p.speed,
        volume: if p.muted { 0.0 } else { p.volume / 100.0 },
        can_next: p.queue_pos.is_some_and(|i| i + 1 < p.queue.len()),
        video: !p.audio_only,
    }
}

pub fn play_next(cx: &mut App) {
    let p = player(cx);
    let (pos, len) = {
        let pl = p.read(cx);
        (pl.queue_pos, pl.queue.len())
    };
    if let Some(i) = pos.filter(|i| i + 1 < len) {
        p.update(cx, |p, cx| p.play_queue_index(i + 1, cx));
    }
}

// ───────────────────────── menus & dialogs ─────────────────────────

#[derive(Clone)]
pub struct MenuItem {
    pub icon: &'static str,
    pub label: SharedString,
    pub action: Arc<dyn Fn(&mut Window, &mut App)>,
}

impl MenuItem {
    pub fn new(icon: &'static str, label: impl Into<SharedString>, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        Self { icon, label: label.into(), action: Arc::new(f) }
    }
}

#[derive(Default)]
pub struct OpenMenu(pub Option<(Point<Pixels>, Vec<MenuItem>)>);
impl Global for OpenMenu {}

pub fn open_menu(pos: Point<Pixels>, items: Vec<MenuItem>, _window: &mut Window, cx: &mut App) {
    cx.set_global(OpenMenu(Some((pos, items))));
    cx.refresh_windows();
}

pub enum Dialog {
    SignIn,
    /// signing in to youtube.com in a browser, so watches reach the account
    WebSignIn,
    SaveToPlaylist(VideoItem),
    TextPrompt { title: String, placeholder: String, on_submit: Arc<dyn Fn(String, &mut Window, &mut App)> },
    Confirm { title: String, body: String, confirm: String, on_confirm: Arc<dyn Fn(&mut Window, &mut App)> },
    /// a newer version is on GitHub
    Update,
}

/// Pulls the account's watch history (videos watched on other devices, with resume
/// positions) into the local history, then refreshes progress bars.
pub fn sync_account_history(cx: &mut App) {
    if !crate::api::auth::signed_in() || !store::settings_snapshot().history_enabled {
        return;
    }
    cx.spawn(async move |cx| {
        let res = blocking(|| {
            let _ = crate::api::auth::sync_search_history();
            crate::api::auth::sync_history(3)
        })
        .await;
        if res.is_ok() {
            let _ = cx.update(|cx| {
                cx.set_global(crate::ui::cards::Watched(store::progress_map()));
                cx.refresh_windows();
            });
        }
    })
    .detach();
}

/// State of the TV device-code sign-in shown in the sign-in dialog.
#[derive(Default)]
pub struct LoginFlow {
    code: Option<crate::api::auth::DeviceCode>,
    error: Option<String>,
    attempt: u64,
}

/// State of the browser sign-in dialog.
#[derive(Default)]
pub struct WebLoginFlow {
    error: Option<String>,
    browser: Option<String>,
    cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    attempt: u64,
}

static EXPIRED_TOAST_SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn open_web_sign_in(cx: &mut App) {
    EXPIRED_TOAST_SHOWN.store(false, std::sync::atomic::Ordering::SeqCst);
    if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
        app.update(cx, |a, cx| a.start_web_sign_in(cx));
    }
}

/// Connects the browser session from a cookies.txt file the user picks.
pub fn import_web_cookies(cx: &mut App) {
    let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Use cookies".into()) });
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(paths))) = rx.await else { return };
        let Some(path) = paths.into_iter().next() else { return };
        let res = blocking(move || crate::api::web::import_cookies_txt(&path)).await;
        let _ = cx.update(|cx| {
            if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
                app.update(cx, |a, cx| {
                    if matches!(a.dialog, Some(Dialog::WebSignIn)) {
                        if let Some(c) = a.web_login.cancel.take() {
                            c.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        a.dialog = None;
                    }
                    cx.notify();
                });
            }
            match res {
                Ok(name) => toast(cx, format!("Connected as {name}. What you watch now shows in your YouTube history.")),
                Err(e) => toast(cx, crate::ui::friendly_error(&format!("{e:#}"))),
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

pub fn disconnect_web(cx: &mut App) {
    EXPIRED_TOAST_SHOWN.store(false, std::sync::atomic::Ordering::SeqCst);
    crate::api::web::disconnect();
    toast(cx, "Browser sign-in disconnected");
    cx.refresh_windows();
}

pub fn open_sign_in(_window: &mut Window, cx: &mut App) {
    if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
        app.update(cx, |a, cx| a.start_sign_in(cx));
    }
}

pub fn sign_out(cx: &mut App) {
    crate::api::auth::sign_out();
    toast(cx, "Signed out");
    if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
        app.update(cx, |a, cx| {
            a.reload_page = true;
            cx.notify();
        });
    }
}

pub fn open_save_dialog(v: VideoItem, window: &mut Window, cx: &mut App) {
    open_dialog(Dialog::SaveToPlaylist(v), window, cx);
}

pub fn open_dialog(d: Dialog, window: &mut Window, cx: &mut App) {
    if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
        app.update(cx, |a, cx| {
            a.dialog_input.update(cx, |i, cx| i.set_value("", window, cx));
            if let Dialog::TextPrompt { .. } = &d {
                let fh = a.dialog_input.read(cx).focus_handle(cx);
                window.focus(&fh, cx);
            }
            a.dialog = Some(d);
            cx.notify();
        });
    }
}

pub fn prompt_text(title: &str, placeholder: &str, window: &mut Window, cx: &mut App, f: impl Fn(String, &mut Window, &mut App) + 'static) {
    open_dialog(
        Dialog::TextPrompt { title: title.into(), placeholder: placeholder.into(), on_submit: Arc::new(f) },
        window,
        cx,
    );
}

pub fn confirm(title: &str, body: &str, confirm: &str, window: &mut Window, cx: &mut App, f: impl Fn(&mut Window, &mut App) + 'static) {
    open_dialog(
        Dialog::Confirm { title: title.into(), body: body.into(), confirm: confirm.into(), on_confirm: Arc::new(f) },
        window,
        cx,
    );
}

// ───────────────────────── AppView ─────────────────────────

/// A tab in the window. Active tab fields (`route`, `page`, `history`, `forward`)
/// live on `AppView` while shown and are parked back into `tabs[active_tab]` when
/// switching away. Per-tab `title`, `playback`, and `search_query` always live here.
#[derive(Clone)]
struct Tab {
    id: u64,
    route: Route,
    title: Option<String>,
    /// built the first time the tab is shown; a video opened in the background
    /// is built at once and preloaded paused until the tab is shown
    page: Option<AnyView>,
    history: Vec<(Route, AnyView, Option<String>)>,
    forward: Vec<(Route, AnyView, Option<String>)>,
    /// saved video playback state (position, paused, quality, speed, queue)
    playback: Option<crate::player::controller::PlaybackSnapshot>,
    search_query: String,
}

#[derive(Clone)]
struct ClosedTab {
    route: Route,
    title: Option<String>,
    playback: Option<crate::player::controller::PlaybackSnapshot>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedSession {
    active: usize,
    tabs: Vec<SavedTab>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedTab {
    route: Route,
    title: Option<String>,
    resume_time: Option<f64>,
}

/// At most this many tabs; more would only hold pages nobody looks at.
const MAX_TABS: usize = 12;

pub struct AppView {
    /// every tab in order; the entry at `active_tab` holds the active tab's
    /// metadata (`title`, `playback`, `search_query`) while live route/page live below
    tabs: Vec<Tab>,
    active_tab: usize,
    next_tab_id: u64,
    closed_tabs: Vec<ClosedTab>,
    /// grace window after `toggle_fullscreen` while compositor applies async Configure
    fullscreen_grace: Option<(bool, std::time::Instant)>,
    pub route: Route,
    /// space is down: released quickly it toggles pause, held it plays at 2x
    space_down: bool,
    page: AnyView,
    pub history: Vec<(Route, AnyView, Option<String>)>,
    forward: Vec<(Route, AnyView, Option<String>)>,
    search: Entity<InputState>,
    suggestions: Vec<String>,
    history_suggestions: Vec<String>,
    show_suggestions: bool,
    suggestion_serial: u64,
    sel_suggestion: Option<usize>,
    ignore_search_change: bool,
    mini_view: Entity<PlayerView>,
    /// Mini player placement: distance from the window's right and bottom edges, and width
    mini_geom: (f32, f32, f32),
    mini_drag: Option<MiniDrag>,
    /// the last press on the mini player's title moved it (so its click doesn't open the video)
    mini_dragged: bool,
    main_view: Entity<PlayerView>,
    /// bounded cache for every thumbnail and avatar in this window
    images: Entity<crate::ui::image_cache::LruImageCache>,
    /// the playing video as the app shows it (mini player, tab title): the cached app
    /// re-renders when that changes, never for a video frame
    shown_video: Option<(String, String)>,
    dialog: Option<Dialog>,
    dialog_input: Entity<InputState>,
    focus: FocusHandle,
    pending_watch_sync: Option<String>,
    login: LoginFlow,
    web_login: WebLoginFlow,
    reload_page: bool,
    /// slide-over sidebar on the watch page
    drawer_open: bool,
    /// sidebar subscriptions list: all channels instead of the first few
    subs_expanded: bool,
    /// downloads dropdown under the topbar button
    dl_panel: bool,
    /// follows the active player (rebound when another tab's player takes over)
    player_sub: Subscription,
    _subs: Vec<Subscription>,
}

impl AppView {
    /// Re-renders the app only when the playing video changes; the player views are
    /// drawn outside it (see `Shell`) and re-render themselves for every frame.
    fn observe_player(p: &Entity<Player>, cx: &mut Context<Self>) -> Subscription {
        cx.observe(p, |this: &mut Self, p, cx| {
            crate::mpris::publish(media_state(p.read(cx)));
            let shown = shown_video(p.read(cx));
            if shown != this.shown_video {
                this.shown_video = shown;
                cx.notify();
            }
        })
    }

    /// Points the main and mini player views at the active player.
    fn bind_player(&mut self, p: Entity<Player>, cx: &mut Context<Self>) {
        self.main_view.update(cx, |v, cx| v.set_player(p.clone(), cx));
        self.mini_view.update(cx, |v, cx| v.set_player(p.clone(), cx));
        self.player_sub = Self::observe_player(&p, cx);
        self.shown_video = shown_video(p.read(cx));
        crate::mpris::publish(media_state(p.read(cx)));
        cx.notify();
    }

    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.set_global(AppHandle(cx.entity().downgrade()));
        let sidebar_open = store::kv_get("sidebar_open").and_then(|s| s.parse().ok()).unwrap_or(true);
        cx.set_global(UiState { sidebar_open, theater: true, ..Default::default() });
        cx.set_global(OpenMenu::default());
        crate::downloads::load_history(cx);
        cx.set_global(crate::ui::cards::Watched(store::progress_map()));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search or paste a YouTube link"));
        let dialog_input = cx.new(|cx| InputState::new(window, cx));
        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(&search, window, |this: &mut Self, state, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { .. } => {
                let q = if let Some(i) = this.sel_suggestion {
                    this.all_suggestions().get(i).cloned().unwrap_or_default()
                } else {
                    state.read(cx).value().to_string()
                };
                this.submit_search(q, window, cx);
            }
            InputEvent::Change => {
                if this.ignore_search_change {
                    this.ignore_search_change = false;
                    return;
                }
                this.sel_suggestion = None;
                let q = state.read(cx).value().to_string();
                this.update_suggestions(q, cx);
            }
            InputEvent::Focus => {
                this.show_suggestions = true;
                let q = state.read(cx).value().to_string();
                this.update_suggestions(q, cx);
            }
            InputEvent::Blur => {
                // delay so clicks on suggestions register
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(std::time::Duration::from_millis(200)).await;
                    let _ = this.update(cx, |a, cx| {
                        a.show_suggestions = false;
                        cx.notify();
                    });
                })
                .detach();
            }
        }));
        subs.push(cx.subscribe_in(&dialog_input, window, |this: &mut Self, state, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                let v = state.read(cx).value().to_string();
                if let Some(Dialog::TextPrompt { on_submit, .. }) = this.dialog.take() {
                    if !v.trim().is_empty() {
                        on_submit(v.trim().to_string(), window, cx);
                    }
                }
                cx.notify();
            }
        }));
        let p = player(cx);
        let player_sub = Self::observe_player(&p, cx);
        // "Background play" off: pause when the window is minimized, resume when restored
        // a hold-for-2x can't outlive the window losing focus (the key/button release goes elsewhere)
        subs.push(cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            if !window.is_window_active() {
                this.space_down = false;
                player(cx).update(cx, |p, cx| {
                    p.end_boost();
                    cx.notify();
                });
            }
        }));
        subs.push(window.observe_window_visibility({
            let paused_by_us = std::rc::Rc::new(std::cell::Cell::new(false));
            move |vis, window, cx| {
                let pl = player(cx);
                if !vis.is_visible() {
                    if store::settings_snapshot().background_play || crate::ui::pip::handle(cx).is_some() || !window_minimized(window) {
                        return;
                    }
                    if !pl.read(cx).paused && pl.read(cx).video.is_some() {
                        pl.update(cx, |p, cx| {
                            p.set_paused(true);
                            cx.notify();
                        });
                        paused_by_us.set(true);
                    }
                } else if paused_by_us.replace(false) {
                    pl.update(cx, |p, cx| {
                        p.set_paused(false);
                        cx.notify();
                    });
                }
            }
        }));
        subs.push(cx.observe_window_appearance(window, |_, window, cx| {
            if store::settings_snapshot().theme == "system" {
                apply_theme(Some(window), cx);
            }
        }));
        let mini_view = cx.new(|cx| PlayerView::new(p.clone(), true, cx));
        let main_view = cx.new(|cx| PlayerView::new(p.clone(), false, cx));
        let images = crate::ui::image_cache::init(cx);
        cx.set_global(crate::ui::slot::PlayerSlot::default());
        cx.set_global(crate::ui::slot::MiniSlot::default());
        cx.set_global(crate::ui::slot::PageClip::default());
        // the app is a cached view (see `Shell`): it re-renders when it notifies, when a
        // window refresh is asked for, or when a global it draws from changes
        for sub in [
            cx.observe_global::<Pal>(|_, cx| cx.notify()),
            cx.observe_global::<UiState>(|_, cx| cx.notify()),
            cx.observe_global::<OpenMenu>(|_, cx| cx.notify()),
            cx.observe_global::<Toasts>(|_, cx| cx.notify()),
        ] {
            sub.detach();
        }
        // a YouTube link passed on the command line opens directly; otherwise restore saved tabs
        let raw_arg = std::env::args().nth(1).unwrap_or_default();
        let arg_route = route_from_link(&raw_arg);
        let (mut tabs, active_tab, next_tab_id) = if let Some(r) = arg_route.clone() {
            (
                vec![Tab {
                    id: 1,
                    route: r,
                    title: None,
                    page: None,
                    history: Vec::new(),
                    forward: Vec::new(),
                    playback: None,
                    search_query: String::new(),
                }],
                0usize,
                2u64,
            )
        } else {
            load_saved_tabs()
        };
        if arg_route.is_none() && !raw_arg.is_empty() {
            let lower = raw_arg.to_ascii_lowercase();
            if lower.contains("youtube.com/@") || lower.contains("youtube.com/c/") || lower.contains("youtube.com/user/") {
                open_external_link(&raw_arg, window, cx);
            }
        }
        let start = tabs[active_tab].route.clone();
        crate::perf::mark("app shell");
        let page = build_page(&start, window, cx);
        // Active tab's live view lives in `self.page`; keep `tabs[active_tab].page = None`
        // while active so replaced pages are freed immediately on navigation/refresh.
        crate::perf::mark("start page");
        crate::updater::check_on_startup(cx);
        if !matches!(start, Route::Subscriptions) {
            // Even when session restore opens on another tab, politely preload top cached
            // subscription videos once the initial route settles (yields to any active load).
            cx.spawn(async move |_, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(1500)).await;
                let _ = cx.update(|cx| {
                    let videos = if crate::api::auth::signed_in() {
                        crate::feed::cached_account_feed().0
                    } else {
                        crate::feed::cached_feed(None).0
                    };
                    let s = store::settings_snapshot();
                    let ids = crate::feed::select_preload_candidates(
                        &videos,
                        &s,
                        |id| crate::ui::cards::is_fully_watched(id, cx),
                        6,
                    );
                    if !ids.is_empty() {
                        crate::api::streams::preload_subscriptions(ids);
                    }
                });
            })
            .detach();
        }
        if let Route::Search(q) = &start {
            let q = q.clone();
            tabs[active_tab].search_query = q.clone();
            search.update(cx, |st, cx| st.set_value(q, window, cx));
        }
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // keep the local subscription list (sidebar, local feed) in step with the
        // account: immediately when it's empty, otherwise once a day
        if crate::api::auth::signed_in() {
            sync_account_history(cx);
            let last = store::kv_get("subs_synced_at").and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
            if store::subscriptions().is_empty() || crate::api::json::now() - last > 24 * 3600 {
                cx.spawn(async move |this, cx| {
                    let res = blocking(crate::api::auth::sync_subscriptions).await;
                    if res.is_ok() {
                        store::kv_set("subs_synced_at", &crate::api::json::now().to_string());
                    }
                    let _ = this.update(cx, |_, cx| cx.notify());
                })
                .detach();
            }
        }
        Self {
            tabs,
            active_tab,
            next_tab_id,
            closed_tabs: Vec::new(),
            fullscreen_grace: None,
            route: start,
            page,
            history: Vec::new(),
            forward: Vec::new(),
            search,
            suggestions: Vec::new(),
            history_suggestions: Vec::new(),
            show_suggestions: false,
            suggestion_serial: 0,
            sel_suggestion: None,
            ignore_search_change: false,
            mini_view,
            mini_geom: load_mini_geom(),
            mini_drag: None,
            mini_dragged: false,
            main_view,
            images,
            shown_video: None,
            dialog: None,
            dialog_input,
            focus,
            pending_watch_sync: None,
            login: LoginFlow::default(),
            web_login: WebLoginFlow::default(),
            reload_page: false,
            drawer_open: false,
            subs_expanded: false,
            dl_panel: false,
            space_down: false,
            player_sub,
            _subs: subs,
        }
    }

    fn start_sign_in(&mut self, cx: &mut Context<Self>) {
        use crate::api::auth::{self, PollResult};
        use std::time::{Duration, Instant};
        self.login.attempt += 1;
        let attempt = self.login.attempt;
        self.login.code = None;
        self.login.error = None;
        self.dialog = Some(Dialog::SignIn);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let fail = |this: &WeakEntity<Self>, cx: &mut AsyncApp, msg: String| {
                let _ = this.update(cx, |t, cx| {
                    if t.login.attempt == attempt {
                        t.login.error = Some(msg);
                        cx.notify();
                    }
                });
            };
            let dc = match blocking(auth::start_login).await {
                Ok(dc) => dc,
                Err(e) => return fail(&this, cx, crate::ui::friendly_error(&e.to_string())),
            };
            let deadline = Instant::now() + Duration::from_secs(dc.expires_in);
            let mut interval = dc.interval.max(3);
            let _ = this.update(cx, |t, cx| {
                if t.login.attempt == attempt {
                    t.login.code = Some(dc.clone());
                    cx.notify();
                }
            });
            let mut errors = 0;
            loop {
                cx.background_executor().timer(Duration::from_secs(interval)).await;
                let waiting = this
                    .update(cx, |t, _| t.login.attempt == attempt && matches!(t.dialog, Some(Dialog::SignIn)))
                    .unwrap_or(false);
                if !waiting {
                    return;
                }
                if Instant::now() > deadline {
                    return fail(&this, cx, "The code expired. Try again.".into());
                }
                let d = dc.clone();
                match blocking(move || auth::poll_login(&d)).await {
                    Ok(PollResult::Pending) => errors = 0,
                    Ok(PollResult::SlowDown) => interval += 2,
                    Ok(PollResult::Done(acc)) => {
                        let _ = this.update(cx, |t, cx| {
                            t.dialog = None;
                            t.login.code = None;
                            t.reload_page = true;
                            toast(cx, format!("Signed in as {}", acc.name));
                            cx.notify();
                        });
                        // bring the account's history and subscriptions to this device
                        let _ = cx.update(|cx| sync_account_history(cx));
                        let res = blocking(auth::sync_subscriptions).await;
                        let _ = this.update(cx, |t, cx| {
                            if let Ok(n) = res {
                                if n > 0 {
                                    toast(cx, format!("Added {n} subscriptions from your account"));
                                    t.reload_page = true;
                                    cx.notify();
                                }
                            }
                        });
                        return;
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        // network hiccups don't end the sign-in; a refusal from Google does
                        errors += 1;
                        let refused = msg.contains("expired") || msg.contains("cancelled") || msg.contains("failed");
                        if !refused && errors < 4 {
                            continue;
                        }
                        return fail(&this, cx, crate::ui::friendly_error(&msg));
                    }
                }
            }
        })
        .detach();
    }

    fn start_web_sign_in(&mut self, cx: &mut Context<Self>) {
        use std::sync::atomic::{AtomicBool, Ordering};
        if let Some(c) = self.web_login.cancel.take() {
            c.store(true, Ordering::Relaxed);
        }
        self.web_login.attempt += 1;
        let attempt = self.web_login.attempt;
        let cancel = Arc::new(AtomicBool::new(false));
        self.web_login.cancel = Some(cancel.clone());
        self.web_login.error = None;
        self.web_login.browser = crate::api::web::browser_name();
        self.dialog = Some(Dialog::WebSignIn);
        cx.notify();
        // closing the dialog any way at all stops the sign-in and closes the browser
        let watch = cancel.clone();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(std::time::Duration::from_millis(700)).await;
            if watch.load(Ordering::Relaxed) {
                return;
            }
            let open = this.update(cx, |t, _| t.web_login.attempt == attempt && matches!(t.dialog, Some(Dialog::WebSignIn))).unwrap_or(false);
            if !open {
                watch.store(true, Ordering::Relaxed);
                return;
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let c2 = cancel.clone();
            let res = blocking(move || crate::api::web::browser_sign_in(c2)).await;
            let _ = this.update(cx, |t, cx| {
                if t.web_login.attempt != attempt {
                    return;
                }
                t.web_login.cancel = None;
                match res {
                    Ok(name) => {
                        if matches!(t.dialog, Some(Dialog::WebSignIn)) {
                            t.dialog = None;
                        }
                        toast(cx, format!("Connected as {name}. What you watch now shows in your YouTube history."));
                        cx.refresh_windows();
                    }
                    Err(e) => {
                        if !cancel.load(Ordering::Relaxed) {
                            t.web_login.error = Some(crate::ui::friendly_error(&format!("{e:#}")));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_web_sign_in(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let browser = self.web_login.browser.clone().unwrap_or_else(|| "browser".into());
        let mut col = div().flex().flex_col().gap_4().child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(icon("history").size_6().text_color(p.text))
                .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).text_color(p.text).child("Connect your YouTube history")),
        );
        let cookies_link = div()
            .id("wsi-cookies")
            .text_xs()
            .text_color(p.link)
            .cursor_pointer()
            .hover(|s| s.underline())
            .child("Use a cookies.txt file instead")
            .on_click(|_, _, cx| import_web_cookies(cx));
        let cancel = pill("wsi-cancel", None, "Cancel", cx).on_click(cx.listener(|this, _, _, cx| {
            if let Some(c) = this.web_login.cancel.take() {
                c.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            this.dialog = None;
            cx.notify();
        }));
        if let Some(err) = &self.web_login.error {
            col = col.child(div().text_sm().text_color(p.text2).child(err.clone())).child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(cookies_link)
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(cancel)
                            .child(pill("wsi-retry", Some("refresh-cw"), "Try again", cx).on_click(cx.listener(|this, _, _, cx| this.start_web_sign_in(cx)))),
                    ),
            );
        } else {
            col = col
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .text_sm()
                        .text_color(p.text2)
                        .child(format!("Sign in to YouTube in the {browser} window that opened. It closes by itself when you're done."))
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.text3)
                                .child("Videos you watch in Cachytube then show in your YouTube history, and your phone and TV resume them where you stopped. The window uses its own empty profile, which is deleted afterwards."),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(div().flex().items_center().gap_2().child(spinner(cx)).child(div().text_xs().text_color(p.text3).child("Waiting for sign-in…")))
                        .child(cancel),
                )
                .child(cookies_link);
        }
        col.into_any_element()
    }

    fn render_sign_in(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let mut col = div().flex().flex_col().gap_4().child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(icon("circle-user").size_6().text_color(p.text))
                .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).text_color(p.text).child("Sign in to YouTube")),
        );
        if let Some(err) = &self.login.error {
            col = col.child(div().text_sm().text_color(p.text2).child(err.clone())).child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(pill("si-cancel", None, "Cancel", cx).on_click(cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    })))
                    .child(pill("si-retry", Some("refresh-cw"), "Try again", cx).on_click(cx.listener(|this, _, _, cx| this.start_sign_in(cx)))),
            );
        } else if let Some(dc) = &self.login.code {
            let code = dc.user_code.clone();
            let url = dc.verification_url.clone();
            let shown_url = url.trim_start_matches("https://").trim_start_matches("http://").trim_start_matches("www.").to_string();
            let code2 = code.clone();
            let url2 = url.clone();
            col = col
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .text_sm()
                        .text_color(p.text2)
                        .child(
                            div().flex().gap_1().child("1. On any device, go to").child(
                                div()
                                    .id("si-url")
                                    .text_color(p.link)
                                    .cursor_pointer()
                                    .hover(|s| s.underline())
                                    .child(shown_url)
                                    .on_click(move |_, _, _| {
                                        let _ = open::that(&url2);
                                    }),
                            ),
                        )
                        .child("2. Enter this code and pick your account"),
                )
                .child(
                    div()
                        .id("si-code")
                        .flex()
                        .items_center()
                        .justify_center()
                        .py_4()
                        .rounded_sm()
                        .border_1()
                        .border_color(p.border)
                        .bg(p.bg)
                        .cursor_pointer()
                        .hover(move |s| s.bg(p.hover))
                        .text_2xl()
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.text)
                        .child(code.clone())
                        .on_click(move |_, _, cx| copy_to_clipboard(code2.clone(), cx)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(div().text_xs().text_color(p.text3).child("Waiting for approval…"))
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(pill("si-cancel", None, "Cancel", cx).on_click(cx.listener(|this, _, _, cx| {
                                    this.dialog = None;
                                    cx.notify();
                                })))
                                .child(pill("si-open", Some("external-link"), "Copy code & open", cx).bg(p.link).text_color(white()).on_click(
                                    move |_, _, cx| {
                                        copy_to_clipboard(code.clone(), cx);
                                        let _ = open::that(&url);
                                    },
                                )),
                        ),
                );
        } else {
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .py_4()
                    .child(spinner(cx))
                    .child(div().text_sm().text_color(p.text2).child("Getting a code…")),
            );
        }
        col.into_any_element()
    }

    fn account_button(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        if !crate::api::auth::signed_in() {
            return div()
                .id("sign-in")
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .h_9()
                .px_3()
                .ml_2()
                .rounded_sm()
                .border_1()
                .border_color(p.border)
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.link)
                .cursor_pointer()
                .hover(move |s| s.bg(p.hover))
                .child(icon("circle-user").size_5().text_color(p.link))
                .child("Sign in")
                .on_click(cx.listener(|this, _, _, cx| this.start_sign_in(cx)))
                .into_any_element();
        }
        let acc = crate::api::auth::account().unwrap_or_default();
        div()
            .id("account")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size_10()
            .ml_1()
            .rounded_full()
            .cursor_pointer()
            .hover(move |s| s.bg(p.hover))
            .child(crate::ui::avatar(acc.avatar.as_deref(), px(30.), &acc.name, cx))
            .on_click(move |ev, window, cx| {
                let label = match &acc.handle {
                    Some(h) => format!("{}  ·  {}", acc.name, h),
                    None => acc.name.clone(),
                };
                let handle = acc.handle.clone();
                let items = vec![
                    MenuItem::new("circle-user", label, |_, _| {}),
                    MenuItem::new("square-user", "Your channel", move |_, cx| {
                        let Some(h) = handle.clone() else {
                            toast(cx, "Channel handle unknown");
                            return;
                        };
                        let url = format!("https://www.youtube.com/{}", if h.starts_with('@') { h } else { format!("@{h}") });
                        cx.spawn(async move |cx| {
                            let res = blocking(move || innertube::resolve_url(&url)).await;
                            let _ = cx.update(|cx| match res {
                                Ok(innertube::ResolvedUrl::Channel(id)) => {
                                    if let Some(w) = cx.active_window() {
                                        let _ = w.update(cx, |_, window, cx| navigate(Route::Channel(id), window, cx));
                                    }
                                }
                                _ => toast(cx, "Could not open your channel"),
                            });
                        })
                        .detach();
                    }),
                    MenuItem::new("history", "History", |window, cx| navigate(Route::History, window, cx)),
                    MenuItem::new("list-video", "Playlists", |window, cx| navigate(Route::Library, window, cx)),
                    MenuItem::new("download", "Downloads", |window, cx| navigate(Route::Downloads, window, cx)),
                    MenuItem::new("settings", "Settings", |window, cx| navigate(Route::Settings, window, cx)),
                    MenuItem::new("refresh-cw", "Sync subscriptions", |_, cx| {
                        cx.spawn(async move |cx| {
                            let res = blocking(crate::api::auth::sync_subscriptions).await;
                            let _ = cx.update(|cx| {
                                match res {
                                    Ok(0) => toast(cx, "Subscriptions are up to date"),
                                    Ok(n) => toast(cx, format!("Added {n} subscriptions")),
                                    Err(e) => toast(cx, crate::ui::friendly_error(&e.to_string())),
                                }
                                cx.refresh_windows();
                            });
                        })
                        .detach();
                    }),
                    MenuItem::new("users", "Switch account", |_, cx| {
                        sign_out(cx);
                        if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
                            app.update(cx, |a, cx| a.start_sign_in(cx));
                        }
                    }),
                    MenuItem::new("log-out", "Sign out", |_, cx| sign_out(cx)),
                ];
                open_menu(ev.position(), items, window, cx);
            })
            .into_any_element()
    }

    pub fn go(&mut self, route: Route, window: &mut Window, cx: &mut Context<Self>) {
        // items without a known channel/video/playlist have nothing to open
        match &route {
            Route::Channel(id) | Route::Playlist(id) | Route::Watch { id, .. } if id.is_empty() => return,
            _ => {}
        }
        cx.set_global(OpenMenu(None));
        crate::ui::image_cache::on_navigate(cx);
        self.drawer_open = false;
        if route == self.route {
            // re-navigating to the same place refreshes it (like clicking Home again)
            if !matches!(route, Route::Watch { .. }) {
                self.page = build_page(&route, window, cx);
                cx.notify();
            }
            return;
        }
        if cx.global::<UiState>().fullscreen && !matches!(route, Route::Watch { .. }) {
            toggle_fullscreen(window, cx);
        }
        // Suspend background tickers/live-chat if navigating away from a WatchPage,
        // and sync any Watch tab matching the currently playing mini-player video before replacing playback.
        if let Ok(watch) = self.page.clone().downcast::<WatchPage>() {
            watch.update(cx, |w, _| w.deactivate());
        }
        if matches!(&route, Route::Watch { .. }) {
            self.sync_playing_tab_snapshot(cx);
        }
        let page = build_page(&route, window, cx);
        let old_title = self.tabs.get(self.active_tab).and_then(|t| t.title.clone());
        let old_route = std::mem::replace(&mut self.route, route);
        let old_page = std::mem::replace(&mut self.page, page);
        // Don't keep stale watch pages in history for the same video
        self.history.push((old_route, old_page, old_title));
        let active_pl = player(cx).entity_id();
        if self.history.len() > 40 {
            let (_, dropped, _) = self.history.remove(0);
            release_page(dropped, active_pl, cx);
        }
        for (_, dropped, _) in self.forward.drain(..) {
            release_page(dropped, active_pl, cx);
        }
        if let Some(cur) = self.tabs.get_mut(self.active_tab) {
            cur.route = self.route.clone();
            cur.page = None;
            cur.title = match &self.route {
                Route::Watch { id, .. } => crate::api::services::original_title_cached(id).flatten(),
                _ => None,
            };
            cur.playback = None;
            if let Route::Search(q) = &self.route {
                cur.search_query = q.clone();
            }
        }
        self.persist_tabs(cx);
        let title = self.tab_label(self.active_tab, cx);
        window.set_window_title(&format!("{title} - Cachytube"));
        window.focus(&self.focus, cx);
        cx.notify();
    }

    // ───── tabs ─────

    pub fn new_tab(&mut self, route: Route, switch: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.new_tab_titled(route, None, switch, window, cx);
    }

    pub fn new_tab_titled(&mut self, route: Route, title: Option<String>, switch: bool, window: &mut Window, cx: &mut Context<Self>) {
        match &route {
            Route::Channel(id) | Route::Playlist(id) | Route::Watch { id, .. } if id.is_empty() => return,
            _ => {}
        }
        cx.set_global(OpenMenu(None));
        if self.tabs.len() >= MAX_TABS {
            toast(cx, format!("You can have up to {MAX_TABS} tabs open"));
            return;
        }
        let resolved_title = match &route {
            Route::Watch { id, .. } => crate::api::services::original_title_cached(id).flatten().or(title),
            _ => title,
        };
        // A video opened behind the current tab is preloaded (paused) on its own
        // player, so switching to it shows the first frame and plays at once.
        let page = match &route {
            Route::Watch { id, playlist, start } if !switch => {
                Some(cx.new(|cx| WatchPage::new(id.clone(), playlist.clone(), *start, true, window, cx)).into())
            }
            _ => None,
        };
        let search_query = match &route {
            Route::Search(q) => q.clone(),
            _ => String::new(),
        };
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        // right after the current tab, like a browser
        let at = self.active_tab + 1;
        self.tabs.insert(
            at,
            Tab {
                id,
                route,
                title: resolved_title,
                page,
                history: Vec::new(),
                forward: Vec::new(),
                playback: None,
                search_query,
            },
        );
        self.persist_tabs(cx);
        if switch {
            self.switch_tab(at, window, cx);
        } else {
            toast(cx, "Opened in a new tab");
            cx.notify();
        }
    }

    /// Updates the saved `PlaybackSnapshot` of any Watch tab matching the currently
    /// playing video (e.g. if the video kept playing in the mini-player while on another tab).
    fn sync_playing_tab_snapshot(&mut self, cx: &mut Context<Self>) {
        let pl = player(cx);
        let Some(snap) = pl.read(cx).snapshot() else { return };
        pl.update(cx, |p, _| p.save_progress(true));
        for (i, t) in self.tabs.iter_mut().enumerate() {
            let route = if i == self.active_tab { &self.route } else { &t.route };
            if matches!(route, Route::Watch { id, .. } if id == &snap.video.id) {
                if !snap.video.title.is_empty() {
                    t.title = Some(snap.video.title.clone());
                }
                t.playback = Some(snap.clone());
            }
        }
    }

    pub fn switch_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() || index == self.active_tab {
            return;
        }
        cx.set_global(OpenMenu(None));
        crate::ui::image_cache::on_navigate(cx);
        self.drawer_open = false;
        // Refresh the playback snapshot of whichever Watch tab owns the active player
        // (covers both leaving a Watch tab AND leaving a non-Watch tab with an active mini-player).
        self.sync_playing_tab_snapshot(cx);
        // Suspend tickers/live-chat on the leaving WatchPage so parked tabs stay 0% CPU/network.
        if let Ok(watch) = self.page.clone().downcast::<WatchPage>() {
            watch.update(cx, |w, _| w.deactivate());
        }
        let leaving_search = self.search.read(cx).value().to_string();
        // park the shown tab
        let cur = &mut self.tabs[self.active_tab];
        cur.route = self.route.clone();
        cur.page = Some(self.page.clone());
        cur.history = std::mem::take(&mut self.history);
        cur.forward = std::mem::take(&mut self.forward);
        cur.search_query = leaving_search;
        // and show the other one
        self.active_tab = index;
        let next = self.tabs[index].clone();
        self.route = next.route.clone();
        self.history = next.history;
        self.forward = next.forward;
        let next_search = next.search_query.clone();
        self.search.update(cx, |st, cx| st.set_value(next_search, window, cx));
        // Preserve already-built WatchPages (scroll offset, comments, replies, UI state)
        // and re-activate their saved video snapshot cleanly on the shared mpv instance.
        self.page = match next.page {
            Some(p) => {
                if matches!(self.route, Route::Watch { .. }) {
                    if let Ok(watch) = p.clone().downcast::<WatchPage>() {
                        let snap = next.playback.clone();
                        watch.update(cx, |w, cx| w.activate(snap, cx));
                    }
                }
                p
            }
            None => {
                let mut route = self.route.clone();
                if let (Route::Watch { start, .. }, Some(snap)) = (&mut route, &next.playback) {
                    if start.is_none() && snap.time > 0.5 {
                        *start = Some(snap.time);
                    }
                }
                let built = build_page(&route, window, cx);
                // If restoring a full playback snapshot (e.g. Ctrl+Shift+T), restore pause/quality/speed/queue too.
                if let (Route::Watch { .. }, Some(snap)) = (&route, next.playback.clone()) {
                    player(cx).update(cx, |p, cx| p.restore_snapshot(snap, cx));
                }
                built
            }
        };
        // Active tab's live view lives in `self.page`; avoid holding a second reference in `tabs[index].page`.
        self.tabs[index].page = None;
        if cx.global::<UiState>().fullscreen && !matches!(self.route, Route::Watch { .. }) {
            toggle_fullscreen(window, cx);
        }
        self.persist_tabs(cx);
        let title = self.tab_label(self.active_tab, cx);
        window.set_window_title(&format!("{title} - Cachytube"));
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() < 2 || index >= self.tabs.len() {
            return;
        }
        // Capture closed tab for Ctrl+Shift+T reopen
        let closed = if index == self.active_tab {
            let snap = if let Route::Watch { id, .. } = &self.route {
                player(cx).read(cx).snapshot().filter(|s| &s.video.id == id)
            } else {
                None
            };
            ClosedTab {
                route: self.route.clone(),
                title: self.tabs[index].title.clone(),
                playback: snap.or_else(|| self.tabs[index].playback.clone()),
            }
        } else {
            ClosedTab {
                route: self.tabs[index].route.clone(),
                title: self.tabs[index].title.clone(),
                playback: self.tabs[index].playback.clone(),
            }
        };
        self.closed_tabs.push(closed);
        if self.closed_tabs.len() > MAX_TABS {
            self.closed_tabs.remove(0);
        }
        if index == self.active_tab {
            // show the neighbour first, then drop this one
            let to = if index + 1 < self.tabs.len() { index + 1 } else { index - 1 };
            self.switch_tab(to, window, cx);
        }
        let removed = self.tabs.remove(index);
        release_tab(removed, player(cx).entity_id(), cx);
        if index < self.active_tab {
            self.active_tab -= 1;
        }
        self.persist_tabs(cx);
        cx.notify();
    }

    pub fn reopen_closed_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(closed) = self.closed_tabs.pop() else { return };
        if self.tabs.len() >= MAX_TABS {
            toast(cx, format!("You can have up to {MAX_TABS} tabs open"));
            return;
        }
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let at = self.active_tab + 1;
        self.tabs.insert(
            at,
            Tab {
                id,
                route: closed.route,
                title: closed.title,
                page: None,
                history: Vec::new(),
                forward: Vec::new(),
                playback: closed.playback,
                search_query: String::new(),
            },
        );
        self.switch_tab(at, window, cx);
    }

    fn duplicate_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        let route = if index == self.active_tab { self.route.clone() } else { self.tabs[index].route.clone() };
        let title = self.tabs[index].title.clone();
        self.new_tab_titled(route, title, true, window, cx);
    }

    fn close_other_tabs(&mut self, keep_index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if keep_index >= self.tabs.len() {
            return;
        }
        if keep_index != self.active_tab {
            self.switch_tab(keep_index, window, cx);
        }
        let keep_id = self.tabs[self.active_tab].id;
        let active_pl = player(cx).entity_id();
        let mut kept = Vec::with_capacity(1);
        for t in self.tabs.drain(..) {
            if t.id == keep_id {
                kept.push(t);
            } else {
                release_tab(t, active_pl, cx);
            }
        }
        self.tabs = kept;
        self.active_tab = 0;
        self.persist_tabs(cx);
        cx.notify();
    }

    fn close_tabs_right(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index + 1 >= self.tabs.len() {
            return;
        }
        if self.active_tab > index {
            self.switch_tab(index, window, cx);
        }
        let active_pl = player(cx).entity_id();
        for dropped in self.tabs.drain(index + 1..) {
            release_tab(dropped, active_pl, cx);
        }
        self.persist_tabs(cx);
        cx.notify();
    }

    fn persist_tabs(&self, cx: &App) {
        let p = player(cx).read(cx);
        let saved: Vec<SavedTab> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let route = if i == self.active_tab { self.route.clone() } else { t.route.clone() };
                let resume_time = match &route {
                    Route::Watch { id, start, .. } => {
                        if p.video.as_ref().is_some_and(|v| &v.id == id) {
                            (p.time > 1.0).then_some(p.time)
                        } else if let Some(snap) = &t.playback {
                            (snap.time > 1.0).then_some(snap.time)
                        } else {
                            *start
                        }
                    }
                    _ => None,
                };
                SavedTab {
                    route,
                    title: t.title.clone(),
                    resume_time,
                }
            })
            .collect();
        let session = SavedSession { active: self.active_tab, tabs: saved };
        if let Ok(json) = serde_json::to_string(&session) {
            store::kv_set("session_tabs", &json);
        }
    }

    fn cycle_tab(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.tabs.len() as isize;
        if n > 1 {
            let i = (self.active_tab as isize + step).rem_euclid(n) as usize;
            self.switch_tab(i, window, cx);
        }
    }

    /// A short name for a tab's page (prefers original title for Watch tabs).
    fn tab_label(&self, index: usize, cx: &App) -> String {
        let Some(tab) = self.tabs.get(index) else { return "Cachytube".into() };
        let route = if index == self.active_tab { &self.route } else { &tab.route };
        match route {
            Route::Watch { id, .. } => {
                if let Some(Some(orig)) = crate::api::services::original_title_cached(id) {
                    return orig;
                }
                if let Some(t) = tab.title.as_deref().filter(|t| !t.is_empty()) {
                    return t.to_string();
                }
                let p = player(cx).read(cx);
                p.video
                    .as_ref()
                    .filter(|v| &v.id == id && !v.title.is_empty())
                    .map(|v| v.title.clone())
                    .or_else(|| tab.playback.as_ref().map(|s| s.video.title.clone()).filter(|t| !t.is_empty()))
                    .unwrap_or_else(|| "Video".into())
            }
            Route::Channel(id) => tab
                .title
                .clone()
                .filter(|t| !t.is_empty())
                .or_else(|| store::subscriptions().iter().find(|s| &s.channel_id == id).map(|s| s.name.clone()))
                .unwrap_or_else(|| "Channel".into()),
            Route::Playlist(_) | Route::LocalPlaylist(_) => tab.title.clone().filter(|t| !t.is_empty()).unwrap_or_else(|| "Playlist".into()),
            r => r.title(),
        }
    }

    fn tab_icon(route: &Route) -> &'static str {
        match route {
            Route::Home => "house",
            Route::Subscriptions | Route::Channels => "tv",
            Route::History => "history",
            Route::Library | Route::LocalPlaylist(_) | Route::Playlist(_) => "list-video",
            Route::Search(_) => "search",
            Route::Channel(_) => "circle-user",
            Route::Watch { .. } => "play",
            Route::Settings => "settings",
            Route::Downloads => "download",
        }
    }

    fn render_tabs(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = pal(cx);
        let active_player = player(cx);
        let playing_active = {
            let pl = active_player.read(cx);
            pl.video.is_some() && !pl.paused
        };
        let can_close = self.tabs.len() > 1;
        let mut strip = div()
            .id("tabs")
            .flex()
            .flex_none()
            .items_end()
            .gap(px(2.))
            .h(px(32.))
            .px_2()
            .bg(p.bg)
            .border_b_1()
            .border_color(p.border)
            .overflow_x_scroll();
        for i in 0..self.tabs.len() {
            let active = i == self.active_tab;
            let route = if active { self.route.clone() } else { self.tabs[i].route.clone() };
            let id = self.tabs[i].id;
            let label = self.tab_label(i, cx);
            // the tab whose page owns the active player (several tabs may show the same video)
            let page = if active { Some(&self.page) } else { self.tabs[i].page.as_ref() };
            let is_playing_tab = page
                .and_then(|v| v.clone().downcast::<WatchPage>().ok())
                .is_some_and(|w| w.read(cx).player_id() == active_player.entity_id());
            let tab_ico = if is_playing_tab && playing_active { "volume-2" } else { Self::tab_icon(&route) };
            let total_tabs = self.tabs.len();
            strip = strip.child(
                div()
                    .id(("tab", id))
                    .relative()
                    .flex()
                    // tabs shrink like a browser's so all MAX_TABS fit before the strip scrolls
                    .flex_initial()
                    .items_center()
                    .gap_2()
                    .h(px(28.))
                    .pl_2p5()
                    .pr_1()
                    .max_w(px(220.))
                    .min_w(px(96.))
                    .rounded_t_sm()
                    .border_t_1()
                    .border_l_1()
                    .border_r_1()
                    .border_color(if active { p.border } else { transparent_black() })
                    .cursor_pointer()
                    .when(active, |d| d.bg(p.surface2))
                    .when(!active, |d| d.hover(|d| d.bg(p.hover)))
                    .when(active, |d| {
                        d.child(div().absolute().top_0().left_0().right_0().h(px(2.)).bg(p.accent))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(i) = this.tabs.iter().position(|t| t.id == id) {
                            this.switch_tab(i, window, cx);
                        }
                    }))
                    // middle click closes, like a browser tab
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, window, cx| {
                            if let Some(i) = this.tabs.iter().position(|t| t.id == id) {
                                this.close_tab(i, window, cx);
                            }
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |_this, ev: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            let mut items = vec![
                                MenuItem::new("plus", "New tab", move |window, cx| {
                                    if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
                                        app.update(cx, |a, cx| a.new_tab(Route::Subscriptions, true, window, cx));
                                    }
                                }),
                                MenuItem::new("copy", "Duplicate tab", move |window, cx| {
                                    if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
                                        app.update(cx, |a, cx| {
                                            if let Some(idx) = a.tabs.iter().position(|t| t.id == id) {
                                                a.duplicate_tab(idx, window, cx);
                                            }
                                        });
                                    }
                                }),
                            ];
                            if total_tabs > 1 {
                                items.push(MenuItem::new("x", "Close tab", move |window, cx| {
                                    if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
                                        app.update(cx, |a, cx| {
                                            if let Some(idx) = a.tabs.iter().position(|t| t.id == id) {
                                                a.close_tab(idx, window, cx);
                                            }
                                        });
                                    }
                                }));
                                items.push(MenuItem::new("x", "Close other tabs", move |window, cx| {
                                    if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
                                        app.update(cx, |a, cx| {
                                            if let Some(idx) = a.tabs.iter().position(|t| t.id == id) {
                                                a.close_other_tabs(idx, window, cx);
                                            }
                                        });
                                    }
                                }));
                                if i + 1 < total_tabs {
                                    items.push(MenuItem::new("x", "Close tabs to the right", move |window, cx| {
                                        if let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) {
                                            app.update(cx, |a, cx| {
                                                if let Some(idx) = a.tabs.iter().position(|t| t.id == id) {
                                                    a.close_tabs_right(idx, window, cx);
                                                }
                                            });
                                        }
                                    }));
                                }
                            }
                            open_menu(ev.position, items, window, cx);
                        }),
                    )
                    .child(icon(tab_ico).size_3p5().text_color(if active || is_playing_tab { p.accent } else { p.text2 }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_xs()
                            .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                            .text_color(if active { p.text } else { p.text2 })
                            .child(label),
                    )
                    .when(can_close, |d| {
                        d.child(
                            div()
                                .id(("tab-close", id))
                                .flex()
                                .flex_none()
                                .items_center()
                                .justify_center()
                                .size(px(20.))
                                .rounded_sm()
                                .hover(|d| d.bg(p.hover))
                                .child(icon("x").size_3().text_color(p.text2))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    if let Some(i) = this.tabs.iter().position(|t| t.id == id) {
                                        this.close_tab(i, window, cx);
                                    }
                                })),
                        )
                    }),
            );
        }
        strip = strip.child(
            div()
                .id("tab-new")
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(26.))
                .mb(px(1.))
                .rounded_sm()
                .cursor_pointer()
                .hover(|d| d.bg(p.hover))
                .child(icon("plus").size_3p5().text_color(p.text2))
                .on_click(cx.listener(|this, _, window, cx| this.new_tab(Route::Subscriptions, true, window, cx))),
        );
        Some(strip.into_any_element())
    }

    pub fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((r, p, prev_title)) = self.history.pop() {
            if let Ok(watch) = self.page.clone().downcast::<WatchPage>() {
                watch.update(cx, |w, _| w.deactivate());
            }
            let cur_title = self.tabs.get(self.active_tab).and_then(|t| t.title.clone());
            let cur_r = std::mem::replace(&mut self.route, r);
            let cur_p = std::mem::replace(&mut self.page, p);
            self.forward.push((cur_r, cur_p, cur_title));
            if let Route::Watch { .. } = &self.route {
                if let Ok(watch) = self.page.clone().downcast::<WatchPage>() {
                    watch.update(cx, |w, cx| w.activate(None, cx));
                }
            } else if cx.global::<UiState>().fullscreen {
                toggle_fullscreen(window, cx);
            }
            if let Some(cur) = self.tabs.get_mut(self.active_tab) {
                cur.route = self.route.clone();
                cur.page = None;
                cur.playback = None;
                cur.title = prev_title;
            }
            self.persist_tabs(cx);
            let title = self.tab_label(self.active_tab, cx);
            window.set_window_title(&format!("{title} - Cachytube"));
            cx.notify();
        }
    }

    pub fn forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((r, p, next_title)) = self.forward.pop() {
            if let Ok(watch) = self.page.clone().downcast::<WatchPage>() {
                watch.update(cx, |w, _| w.deactivate());
            }
            let cur_title = self.tabs.get(self.active_tab).and_then(|t| t.title.clone());
            let cur_r = std::mem::replace(&mut self.route, r);
            let cur_p = std::mem::replace(&mut self.page, p);
            self.history.push((cur_r, cur_p, cur_title));
            if let Route::Watch { .. } = &self.route {
                if let Ok(watch) = self.page.clone().downcast::<WatchPage>() {
                    watch.update(cx, |w, cx| w.activate(None, cx));
                }
            } else if cx.global::<UiState>().fullscreen {
                toggle_fullscreen(window, cx);
            }
            if let Some(cur) = self.tabs.get_mut(self.active_tab) {
                cur.route = self.route.clone();
                cur.page = None;
                cur.playback = None;
                cur.title = next_title;
            }
            self.persist_tabs(cx);
            let title = self.tab_label(self.active_tab, cx);
            window.set_window_title(&format!("{title} - Cachytube"));
            cx.notify();
        }
    }

    fn all_suggestions(&self) -> Vec<String> {
        let mut v = self.history_suggestions.clone();
        for s in &self.suggestions {
            if !v.contains(s) {
                v.push(s.clone());
            }
        }
        v.truncate(14);
        v
    }

    fn update_suggestions(&mut self, q: String, cx: &mut Context<Self>) {
        self.show_suggestions = true;
        self.history_suggestions = store::search_history(&q, if q.is_empty() { 10 } else { 4 });
        self.suggestion_serial += 1;
        let serial = self.suggestion_serial;
        if q.trim().is_empty() || q.contains("youtu") {
            self.suggestions.clear();
            cx.notify();
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(150)).await;
            let still = this.update(cx, |a, _| a.suggestion_serial == serial).unwrap_or(false);
            if !still {
                return;
            }
            let res = blocking(move || innertube::suggestions(&q).unwrap_or_default()).await;
            let _ = this.update(cx, |a, cx| {
                if a.suggestion_serial == serial {
                    a.suggestions = res;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn submit_search(&mut self, q: String, window: &mut Window, cx: &mut Context<Self>) {
        let q = q.trim().to_string();
        if q.is_empty() {
            return;
        }
        self.show_suggestions = false;
        self.sel_suggestion = None;
        self.search.update(cx, |s, cx| s.set_value(q.clone(), window, cx));
        window.focus(&self.focus, cx);
        // Direct links
        if let Some(r) = innertube::parse_youtube_url(&q) {
            let route = match r {
                innertube::ResolvedUrl::Video(id) => {
                    let t = q.split(['?', '&']).find_map(|kv| kv.strip_prefix("t=")).and_then(|t| t.trim_end_matches('s').parse::<f64>().ok());
                    let list = q.split(['?', '&']).find_map(|kv| kv.strip_prefix("list=")).map(str::to_string);
                    Route::Watch { id, playlist: list, start: t }
                }
                innertube::ResolvedUrl::Channel(id) => Route::Channel(id),
                innertube::ResolvedUrl::Playlist(id) => Route::Playlist(id),
            };
            self.go(route, window, cx);
            return;
        }
        if q.contains("youtube.com/") || q.starts_with('@') {
            let url = if q.starts_with('@') { format!("https://www.youtube.com/{q}") } else { q.clone() };
            cx.spawn_in(window, async move |this, cx| {
                let r = blocking(move || innertube::resolve_url(&url)).await;
                let _ = this.update_in(cx, |a, window, cx| match r {
                    Ok(innertube::ResolvedUrl::Channel(id)) => a.go(Route::Channel(id), window, cx),
                    Ok(innertube::ResolvedUrl::Playlist(id)) => a.go(Route::Playlist(id), window, cx),
                    Ok(innertube::ResolvedUrl::Video(id)) => a.go(Route::Watch { id, playlist: None, start: None }, window, cx),
                    Err(e) => toast(cx, format!("Could not open link: {}", crate::ui::friendly_error(&e.to_string()))),
                });
            })
            .detach();
            return;
        }
        store::search_history_add(&q);
        self.go(Route::Search(q), window, cx);
    }

    /// Reloads the current page (the watch page keeps the player going).
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.set_global(OpenMenu(None));
        if let Ok(watch) = self.page.clone().downcast::<WatchPage>() {
            watch.update(cx, |w, _| w.deactivate());
        }
        if let Route::Watch { id, playlist, .. } = self.route.clone() {
            let t = player(cx).read(cx).time;
            self.route = Route::Watch { id, playlist, start: Some(t) };
        }
        self.page = build_page(&self.route, window, cx);
        cx.notify();
    }

    fn render_dl_button(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let (active, prog) = crate::downloads::summary(cx);
        let open = self.dl_panel;
        let mut btn = div()
            .id("dl")
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size_9()
            .rounded_sm()
            .cursor_pointer()
            .when(open, |d| d.bg(p.hover))
            .hover(move |s| s.bg(p.hover))
            .on_click(cx.listener(|this, _, _, cx| {
                this.dl_panel ^= true;
                cx.notify();
            }));
        if active > 0 {
            btn = btn
                .child(icon("arrow-down-to-line").size_5().text_color(p.accent))
                // progress track under the icon
                .child(
                    div()
                        .absolute()
                        .left(px(8.))
                        .right(px(8.))
                        .bottom(px(4.))
                        .h(px(2.))
                        .bg(p.border)
                        .child(div().h_full().bg(p.accent).w(relative(prog.clamp(0.04, 1.0)))),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(1.))
                        .right(px(0.))
                        .min_w(px(15.))
                        .h(px(15.))
                        .px(px(3.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .bg(p.accent)
                        .text_size(px(10.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(white())
                        .child(active.to_string()),
                );
        } else {
            btn = btn.child(icon("download").text_color(p.text));
        }
        btn.into_any_element()
    }

    fn render_dl_panel(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.dl_panel {
            return None;
        }
        use crate::downloads::{self, JobStatus};
        let p = pal(cx);
        // read only: `default_global` counts as a write and would notify this view again
        let mut jobs = cx.try_global::<downloads::Downloads>().map(|d| d.jobs.lock().clone()).unwrap_or_default();
        jobs.reverse();
        let small_btn = |id: SharedString, ic: &'static str, tip: &'static str| {
            let _ = tip;
            div()
                .id(id)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size_7()
                .rounded_full()
                .cursor_pointer()
                .hover(move |s| s.bg(p.hover))
                .child(icon(ic).size_4().text_color(p.text2))
        };
        let mut list = div().id("dlp-list").flex().flex_col().max_h(px(420.)).overflow_y_scroll().py_1();
        if jobs.is_empty() {
            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .py_8()
                    .child(icon("download").size_8().text_color(p.text3))
                    .child(div().text_sm().text_color(p.text2).child("No downloads yet")),
            );
        }
        for j in jobs.iter().take(50) {
            let id = j.id;
            let orig = crate::api::services::original_title_cached(&j.video.id).flatten();
            let title = orig
                .filter(|t| !t.is_empty())
                .or_else(|| (!j.video.title.is_empty()).then(|| j.video.title.clone()))
                .unwrap_or_else(|| j.video.id.clone());
            let (line, color, running) = match &j.status {
                JobStatus::Queued => ("Waiting…".to_string(), p.text2, true),
                JobStatus::Running => (format!("{:.0}%  {}", j.progress * 100.0, j.detail.split("at").nth(1).map(|s| format!("· {}", s.trim())).unwrap_or_default()), p.text2, true),
                JobStatus::Done(path) => (
                    std::fs::metadata(path).map(|m| format!("{:.1} MB · {}", m.len() as f64 / 1e6, j.format)).unwrap_or_else(|_| "File missing".into()),
                    p.text2,
                    false,
                ),
                JobStatus::Failed(e) => (format!("Failed: {e}"), rgb(0xff4e45).into(), false),
                JobStatus::Cancelled => ("Cancelled".into(), p.text2, false),
            };
            let done_path = if let JobStatus::Done(pth) = &j.status { Some(pth.clone()) } else { None };
            let open_path = done_path.clone();
            let mut row = div()
                .id(SharedString::from(format!("dlp-{id}")))
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_2()
                .mx_1()
                .rounded_sm()
                .hover(move |s| s.bg(p.hover))
                .when(open_path.is_some(), |d| d.cursor_pointer())
                .on_click(move |_, _, cx| {
                    if let Some(pth) = &open_path {
                        downloads::open_file(pth, cx);
                    }
                })
                .child(
                    div()
                        .flex_none()
                        .w(px(72.))
                        .h(px(40.))
                        .rounded_sm()
                        .overflow_hidden()
                        .bg(p.chip)
                        .child(img(j.video.thumbnail.clone()).size_full().object_fit(ObjectFit::Cover)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(p.text).truncate().child(title))
                        .child(div().text_xs().text_color(color).truncate().child(line))
                        .when(running, |d| {
                            d.child(
                                div()
                                    .mt_1()
                                    .h(px(3.))
                                    .w_full()
                                    .rounded_full()
                                    .bg(p.border)
                                    .child(div().h_full().rounded_full().bg(p.accent).w(relative(j.progress.clamp(0.02, 1.0)))),
                            )
                        }),
                );
            if running {
                row = row.child(small_btn(SharedString::from(format!("dlp-c-{id}")), "x", "Cancel").on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    downloads::cancel(id, cx)
                }));
            } else {
                if let Some(pth) = done_path.clone() {
                    row = row.child(small_btn(SharedString::from(format!("dlp-f-{id}")), "folder-open", "Show in folder").on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        reveal_in_folder(&pth, cx);
                    }));
                    row = row.child(small_btn(SharedString::from(format!("dlp-d-{id}")), "trash-2", "Delete file").on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        downloads::delete_file(id, cx)
                    }));
                }
                row = row.child(small_btn(SharedString::from(format!("dlp-r-{id}")), "x", "Remove from list").on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    downloads::remove(id, cx)
                }));
            }
            list = list.child(row);
        }
        let footer_btn = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .px_3()
                .py_1p5()
                .rounded_sm()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.link)
                .cursor_pointer()
                .hover(move |s| s.bg(p.hover))
                .child(label)
        };
        let has_finished = jobs.iter().any(|j| !matches!(j.status, JobStatus::Running | JobStatus::Queued));
        Some(
            deferred(
                div()
                    .absolute()
                    .inset_0()
                    .child(
                        div().id("dlp-scrim").absolute().inset_0().occlude().on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.dl_panel = false;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        div()
                            .id("dlp")
                            .occlude()
                            .absolute()
                            .top(px(50.))
                            .right(px(150.))
                            .w(px(400.))
                            .rounded_sm()
                            .bg(p.surface2)
                            .border_1()
                            .border_color(p.border)
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .px_4()
                                    .pt_3()
                                    .pb_2()
                                    .child(div().text_base().font_weight(FontWeight::SEMIBOLD).text_color(p.text).child("Downloads"))
                                    .when(has_finished, |d| {
                                        d.child(footer_btn("dlp-clear", "Clear list").on_click(|_, _, cx| downloads::clear_history(cx)))
                                    }),
                            )
                            .child(list)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .px_2()
                                    .py_2()
                                    .border_t_1()
                                    .border_color(p.border)
                                    .child(footer_btn("dlp-folder", "Open folder").on_click(|_, _, _| {
                                        let d = store::settings_snapshot().download_dir.clone();
                                        let _ = std::fs::create_dir_all(&d);
                                        let _ = open::that(d);
                                    }))
                                    .child(footer_btn("dlp-page", "Open downloads page").on_click(cx.listener(|this, _, window, cx| {
                                        this.dl_panel = false;
                                        this.go(Route::Downloads, window, cx)
                                    }))),
                            ),
                    ),
            )
            .with_priority(3)
            .into_any_element(),
        )
    }

    // ───── keyboard ─────

    fn on_key_up(&mut self, ev: &KeyUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if ev.keystroke.key != "space" || !std::mem::take(&mut self.space_down) {
            return;
        }
        player(cx).update(cx, |pl, cx| {
            if pl.boost.is_some() {
                pl.end_boost();
            } else {
                pl.toggle_pause();
            }
            cx.notify();
        });
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let search_focused = self.search.read(cx).focus_handle(cx).is_focused(window);
        let dialog_focused = self.dialog_input.read(cx).focus_handle(cx).is_focused(window);
        let k = ev.keystroke.key.as_str();
        let m = &ev.keystroke.modifiers;
        if k == "f5" || (m.control && k == "r" && !search_focused && !dialog_focused) {
            self.refresh(window, cx);
            return;
        }
        // tabs: Ctrl+T new, Ctrl+Shift+T reopen closed, Ctrl+W close, Ctrl+Tab / Ctrl+Shift+Tab next / previous, Ctrl+1..9 pick
        if m.control && !m.alt {
            match k {
                "t" if !m.shift => {
                    self.new_tab(Route::Subscriptions, true, window, cx);
                    return;
                }
                "t" if m.shift => {
                    self.reopen_closed_tab(window, cx);
                    return;
                }
                "w" if !m.shift && self.tabs.len() > 1 => {
                    self.close_tab(self.active_tab, window, cx);
                    return;
                }
                "tab" => {
                    self.cycle_tab(if m.shift { -1 } else { 1 }, window, cx);
                    return;
                }
                "pageup" | "pagedown" if self.tabs.len() > 1 => {
                    self.cycle_tab(if k == "pageup" { -1 } else { 1 }, window, cx);
                    return;
                }
                d if self.tabs.len() > 1 && matches!(d, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9") => {
                    let n: usize = d.parse().unwrap_or(1);
                    // Ctrl+9 is the last tab, as in browsers
                    let i = if n == 9 { self.tabs.len() - 1 } else { (n - 1).min(self.tabs.len() - 1) };
                    self.switch_tab(i, window, cx);
                    return;
                }
                _ => {}
            }
        }
        if k == "escape" && self.dl_panel {
            self.dl_panel = false;
            cx.notify();
            return;
        }
        if k == "escape" {
            if self.dialog.is_some() {
                self.dialog = None;
                cx.notify();
                return;
            }
            if cx.global::<OpenMenu>().0.is_some() {
                cx.set_global(OpenMenu(None));
                cx.notify();
                return;
            }
            if search_focused {
                self.show_suggestions = false;
                window.focus(&self.focus, cx);
                cx.notify();
                return;
            }
            if cx.global::<UiState>().fullscreen {
                toggle_fullscreen(window, cx);
                return;
            }
        }
        if search_focused || dialog_focused {
            if search_focused && (k == "down" || k == "up") {
                let n = self.all_suggestions().len();
                if n > 0 {
                    let sel = match (self.sel_suggestion, k) {
                        (None, "down") => 0,
                        (None, _) => n - 1,
                        (Some(i), "down") => (i + 1) % n,
                        (Some(i), _) => (i + n - 1) % n,
                    };
                    self.sel_suggestion = Some(sel);
                    if let Some(text) = self.all_suggestions().get(sel).cloned() {
                        self.ignore_search_change = true;
                        self.search.update(cx, |s, cx| s.set_value(text, window, cx));
                    }
                    cx.notify();
                }
            }
            return;
        }
        if m.alt && k == "left" {
            self.back(window, cx);
            return;
        }
        if m.alt && k == "right" {
            self.forward(window, cx);
            return;
        }
        if m.control && (k == "l" || k == "k") || k == "/" {
            let fh = self.search.read(cx).focus_handle(cx);
            window.focus(&fh, cx);
            return;
        }
        // Ctrl+Left / Ctrl+Right: previous / next chapter (not while typing)
        if m.control && !m.shift && (k == "left" || k == "right") && window.focused(cx).map(|f| f == self.focus).unwrap_or(true) {
            let p = player(cx);
            if p.read(cx).video.is_some() {
                p.update(cx, |pl: &mut Player, cx| {
                    if pl.seek_chapter(if k == "right" { 1 } else { -1 }) {
                        cx.notify();
                    }
                });
            }
            return;
        }
        if m.control || m.platform || m.alt {
            return;
        }
        // typing in a text field (chat, filters, channel search...) isn't a shortcut
        if window.focused(cx).map(|f| f != self.focus).unwrap_or(false) {
            return;
        }
        // scrolling from the keyboard: PageUp/PageDown everywhere; the arrows,
        // Home/End and Space too on pages without a big player (on the watch page
        // they seek, change the volume and pause)
        let watching = matches!(self.route, Route::Watch { .. });
        let scroll_key = matches!(k, "pageup" | "pagedown")
            || (!watching && matches!(k, "up" | "down" | "home" | "end"))
            || (!watching && k == "space" && mini_video(player(cx).read(cx)).is_none());
        if scroll_key && crate::ui::widgets::scroll_page_key(k, m.shift, window) {
            return;
        }
        let p = player(cx);
        if p.read(cx).video.is_none() {
            return;
        }
        let step = store::settings_snapshot().seek_step;
        let held = ev.is_held;
        if k == "space" {
            self.space_down = true;
        }
        let handled = p.update(cx, |pl: &mut Player, cx| {
            let handled = match (k, m.shift) {
                ("space", _) => {
                    // acted on at release (tap) or while held (2x)
                    if held {
                        pl.start_boost();
                        cx.notify();
                    }
                    true
                }
                ("k", false) => {
                    pl.toggle_pause();
                    true
                }
                ("i", true) => {
                    pl.show_stats = !pl.show_stats;
                    cx.notify();
                    true
                }
                ("j", false) => {
                    pl.seek_by(-10.0);
                    true
                }
                ("l", false) => {
                    pl.seek_by(10.0);
                    true
                }
                ("left", _) => {
                    pl.seek_by(-step);
                    true
                }
                ("right", _) => {
                    pl.seek_by(step);
                    true
                }
                ("up", _) => {
                    let v = pl.volume;
                    pl.set_volume(v + 5.0);
                    true
                }
                ("down", _) => {
                    let v = pl.volume;
                    pl.set_volume(v - 5.0);
                    true
                }
                ("m", false) => {
                    pl.toggle_mute();
                    true
                }
                ("c", false) => {
                    let next = if pl.caption.is_some() {
                        None
                    } else {
                        let lang = store::settings_snapshot().captions_lang.clone();
                        pl.streams.as_ref().and_then(|s| {
                            s.captions.iter().position(|c| c.lang.starts_with(&lang)).or(if s.captions.is_empty() { None } else { Some(0) })
                        })
                    };
                    pl.set_caption(next, cx);
                    true
                }
                (",", false) if pl.paused => {
                    pl.frame_step(false);
                    true
                }
                (".", false) if pl.paused => {
                    pl.frame_step(true);
                    true
                }
                (",", true) | ("<", _) => {
                    let s = pl.speed;
                    pl.set_speed(s - 0.25);
                    crate::ui::toast(cx, format!("Speed {:.2}x", pl.speed));
                    true
                }
                (".", true) | (">", _) => {
                    let s = pl.speed;
                    pl.set_speed(s + 0.25);
                    crate::ui::toast(cx, format!("Speed {:.2}x", pl.speed));
                    true
                }
                ("home", _) => {
                    pl.seek_to(0.0);
                    true
                }
                ("end", _) => {
                    let d = pl.duration;
                    pl.seek_to(d - 1.0);
                    true
                }
                (d, false) if d.len() == 1 && d.chars().all(|c| c.is_ascii_digit()) => {
                    let n: f64 = d.parse().unwrap();
                    let dur = pl.duration;
                    pl.seek_to(dur * n / 10.0);
                    true
                }
                ("p", true) => {
                    if let Some(i) = pl.queue_pos.filter(|i| *i > 0) {
                        pl.play_queue_index(i - 1, cx);
                    }
                    true
                }
                ("a", false) => {
                    let a = !pl.audio_only;
                    pl.set_audio_only(a, cx);
                    true
                }
                _ => false,
            };
            cx.notify();
            handled
        });
        if handled {
            return;
        }
        match (k, m.shift) {
            ("f", false) => toggle_fullscreen(window, cx),
            ("t", false) => {
                cx.global_mut::<UiState>().theater ^= true;
                gpui_kit::App::notify(&mut *cx, self.page.entity_id());
                cx.notify();
            }
            ("i", false) => {
                if matches!(self.route, Route::Watch { .. }) {
                    if self.history.is_empty() {
                        self.go(Route::Home, window, cx);
                    } else {
                        self.back(window, cx);
                    }
                } else if let Some(v) = p.read(cx).video.clone() {
                    self.open_or_switch_watch_tab(v.id, window, cx);
                }
            }
            ("n", true) => play_next(cx),
            _ => {}
        }
    }

    // ───── chrome ─────

    fn render_topbar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // KWin draws the title bar (minimize, maximize, close, resize): no second set here
        let ssd = matches!(window.window_decorations(), Decorations::Server);
        let maximized = window.is_maximized();
        let p = pal(cx);
        let can_back = !self.history.is_empty();
        let can_forward = !self.forward.is_empty();
        let suggestions = if self.show_suggestions { self.all_suggestions() } else { Vec::new() };
        let hist: std::collections::HashSet<String> = self.history_suggestions.iter().cloned().collect();
        let sel = self.sel_suggestion;
        div()
            .id("topbar")
            .flex()
            .flex_none()
            .items_center()
            .relative()
            .h(px(50.))
            .pl_3()
            .bg(p.surface)
            .child(div().absolute().left_0().right_0().bottom_0().child(crate::ui::flag_stripe(px(3.))))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(icon_button("menu", "menu", cx).on_click(cx.listener(|this, _, _, cx| {
                        if matches!(this.route, Route::Watch { .. }) {
                            this.drawer_open ^= true;
                        } else {
                            let ui = cx.global_mut::<UiState>();
                            ui.sidebar_open ^= true;
                            store::kv_set("sidebar_open", &ui.sidebar_open.to_string());
                        }
                        cx.refresh_windows();
                    })))
                    .child(
                        icon_button("back", "arrow-left", cx)
                            .when(!can_back, |d| d.opacity(0.35))
                            .on_click(cx.listener(|this, _, window, cx| this.back(window, cx))),
                    )
                    .child(
                        icon_button("forward", "arrow-right", cx)
                            .when(!can_forward, |d| d.opacity(0.35))
                            .on_click(cx.listener(|this, _, window, cx| this.forward(window, cx))),
                    )
                    .child(icon_button("refresh", "rotate-cw", cx).on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))))
                    .child(
                        div()
                            .id("logo")
                            .flex()
                            .items_center()
                            .gap_1()
                            .ml_2()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| this.go(Route::Subscriptions, window, cx)))
                            .child(crate::ui::logo(px(26.)))
                            .child(crate::ui::wordmark(cx)),
                    ),
            )
            // only the empty gaps move the window: gpui reports the first matching control
            // area, so a drag area around the buttons would swallow their clicks
            .child(drag_gap("drag-l"))
            .child(
                div()
                    .relative()
                    .flex()
                    .items_center()
                    // YouTube-width search box that gives way on narrow windows
                    .flex_shrink(1.)
                    .min_w(px(220.))
                    .w(px(640.))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .h_10()
                            .items_center()
                            .pl_4()
                            .rounded_l_sm()
                            .border_1()
                            .border_color(p.border)
                            .bg(p.bg)
                            .child(Input::new(&self.search).appearance(false).cleanable(true)),
                    )
                    .child(
                        div()
                            .id("search-btn")
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(64.))
                            .h_10()
                            .rounded_r_sm()
                            .border_1()
                            .border_l_0()
                            .border_color(p.border)
                            .bg(p.chip)
                            .cursor_pointer()
                            .hover(move |s| s.bg(p.hover))
                            .child(icon("search").text_color(p.text))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let q = this.search.read(cx).value().to_string();
                                this.submit_search(q, window, cx);
                            })),
                    )
                    .when(!suggestions.is_empty(), |d| {
                        d.child(
                            deferred(
                                div()
                                    .id("suggestions")
                                    .absolute()
                                    .top(px(44.))
                                    .left_0()
                                    .right(px(64.))
                                    .py_2()
                                    .rounded_sm()
                                    .bg(p.surface2)
                                    .border_1()
                                    .border_color(p.border)
                                    .children(suggestions.into_iter().enumerate().map(|(i, s)| {
                                        let is_hist = hist.contains(&s);
                                        let s2 = s.clone();
                                        let s3 = s.clone();
                                        div()
                                            .id(SharedString::from(format!("sug-{i}")))
                                            .flex()
                                            .items_center()
                                            .gap_3()
                                            .px_4()
                                            .py_1p5()
                                            .cursor_pointer()
                                            .when(sel == Some(i), |d| d.bg(p.hover))
                                            .hover(move |st| st.bg(p.hover))
                                            .child(icon(if is_hist { "history" } else { "search" }).size_4().text_color(p.text2))
                                            .child(div().flex_1().min_w_0().truncate().text_color(p.text).font_weight(FontWeight::MEDIUM).child(s))
                                            .when(is_hist, |d| {
                                                d.child(
                                                    div()
                                                        .id(SharedString::from(format!("sugx-{i}")))
                                                        .flex_none()
                                                        .text_xs()
                                                        .text_color(p.link)
                                                        .child("Remove")
                                                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            store::search_history_remove(&s3);
                                                            let q = this.search.read(cx).value().to_string();
                                                            this.update_suggestions(q, cx);
                                                        })),
                                                )
                                            })
                                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| {
                                                this.submit_search(s2.clone(), window, cx);
                                            }))
                                    })),
                            )
                            .with_priority(2),
                        )
                    }),
            )
            .child(drag_gap("drag-r"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(self.render_dl_button(cx))
                    .child(icon_button("settings", "settings", cx).on_click(cx.listener(|this, _, window, cx| this.go(Route::Settings, window, cx))))
                    .child(self.account_button(cx))
                    .child(div().id("drag-c").w_3().h(px(50.)).window_control_area(WindowControlArea::Drag))
                    .when(!ssd, |d| d.child(window_controls(maximized, cx))),
            )
    }

    fn render_sidebar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal(cx);
        let ui = *cx.global::<UiState>();
        let route = self.route.clone();
        let is_watch = matches!(route, Route::Watch { .. });
        if !ui.sidebar_open && !is_watch {
            // compact rail
            let rail = |id: &'static str, ic: &'static str, label: &'static str, r: Route, active: bool, cx: &mut Context<Self>| {
                div()
                    .id(id)
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1p5()
                    .py_3p5()
                    .w(px(64.))
                    .rounded_sm()
                    .cursor_pointer()
                    .when(active, |d| d.bg(p.chip))
                    .hover(move |s| s.bg(p.hover))
                    .child(icon(ic).size_5().text_color(if active { p.accent } else { p.text }))
                    .child(div().text_size(px(10.)).text_color(p.text).child(label))
                    .on_click(cx.listener(move |this, _, window, cx| this.go(r.clone(), window, cx)))
            };
            return div()
                .flex()
                .flex_col()
                .flex_none()
                .gap_1()
                .w(px(72.))
                .px_1()
                .pt_1()
                .child(rail("r-home", "house", "Home", Route::Home, route == Route::Home, cx))
                .child(rail("r-subs", "tv", "Subscriptions", Route::Subscriptions, route == Route::Subscriptions, cx))
                .child(rail("r-you", "circle-user", "You", Route::Library, route == Route::Library, cx))
                .child(rail("r-dl", "download", "Downloads", Route::Downloads, route == Route::Downloads, cx))
                .into_any_element();
        }
        // one row: icon (or avatar) + label, YouTube-like density
        let row = |id: SharedString, lead: AnyElement, label: String, active: bool| {
            div()
                .id(id)
                .flex()
                .flex_none()
                .items_center()
                .gap_5()
                .px_3()
                .h(px(38.))
                .rounded_sm()
                .cursor_pointer()
                .text_sm()
                .text_color(p.text)
                .when(active, |d| d.bg(p.chip).font_weight(FontWeight::MEDIUM))
                .hover(move |s| s.bg(p.hover))
                .child(div().flex().flex_none().items_center().justify_center().size(px(24.)).child(lead))
                .child(div().flex_1().min_w_0().truncate().child(label))
        };
        let ic = |name: &str, active: bool| -> AnyElement {
            icon(name).size_5().text_color(if active { p.accent } else { p.text }).into_any_element()
        };
        let entry = |id: &'static str, name: &'static str, label: &str, r: Route, active: bool, cx: &mut Context<Self>| {
            row(id.into(), ic(name, active), label.to_string(), active)
                .on_click(cx.listener(move |this, _, window, cx| this.go(r.clone(), window, cx)))
        };
        let heading = |title: &str| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .px_3()
                .pt_1()
                .pb_1()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(title.to_string())
        };
        let sep = || div().flex_none().mx_3().my_3().h(px(1.)).bg(p.border);

        let mut col = div()
            .id("sidebar")
            .flex()
            .flex_col()
            .flex_none()
            .w(px(232.))
            .h_full()
            .px_2()
            .pt_1()
            .pb_4()
            .overflow_y_scroll()
            .child(entry("s-home", "house", "Home", Route::Home, route == Route::Home, cx))
            .child(entry("s-subs", "tv", "Subscriptions", Route::Subscriptions, route == Route::Subscriptions, cx))
            .child(sep())
            .child(
                heading("You").id("s-you").cursor_pointer().rounded_sm().h(px(38.)).hover(move |s| s.bg(p.hover)).child(icon("chevron-right").size_4().text_color(p.text)).on_click(
                    cx.listener(|this, _, window, cx| this.go(Route::Library, window, cx)),
                ),
            )
            .child(entry("s-hist", "history", "History", Route::History, route == Route::History, cx))
            .child(entry("s-pl", "list-video", "Playlists", Route::Library, route == Route::Library, cx));
        for pl in store::playlists().into_iter().filter(|p| p.protected) {
            let name = if pl.name == "Watch later" { "clock" } else { "thumbs-up" };
            let active = route == Route::LocalPlaylist(pl.id);
            let id = pl.id;
            col = col.child(
                row(SharedString::from(format!("s-lp-{id}")), ic(name, active), pl.name.clone(), active)
                    .on_click(cx.listener(move |this, _, window, cx| this.go(Route::LocalPlaylist(id), window, cx))),
            );
        }
        col = col.child(entry("s-dl", "download", "Downloads", Route::Downloads, route == Route::Downloads, cx));

        let subs = store::subscriptions();
        if !subs.is_empty() {
            const SHOWN: usize = 7;
            col = col.child(sep()).child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pr_1()
                    .child(heading("Subscriptions"))
                    .child(
                        div()
                            .id("s-manage")
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .text_xs()
                            .text_color(p.text2)
                            .cursor_pointer()
                            .hover(move |s| s.bg(p.hover).text_color(p.text))
                            .child("Manage")
                            .on_click(cx.listener(|this, _, window, cx| this.go(Route::Channels, window, cx))),
                    ),
            );
            let n = if self.subs_expanded { subs.len() } else { subs.len().min(SHOWN) };
            for sub in subs.iter().take(n) {
                let cid = sub.channel_id.clone();
                let active = route == Route::Channel(cid.clone());
                col = col.child(
                    row(SharedString::from(format!("s-sub-{}", sub.channel_id)), avatar(sub.avatar.as_deref(), px(24.), &sub.name, cx), sub.name.clone(), active)
                        .on_click(cx.listener(move |this, _, window, cx| this.go(Route::Channel(cid.clone()), window, cx))),
                );
            }
            if subs.len() > SHOWN {
                let expanded = self.subs_expanded;
                col = col.child(
                    row(
                        "s-subs-more".into(),
                        icon(if expanded { "chevron-up" } else { "chevron-down" }).size_5().text_color(p.text).into_any_element(),
                        if expanded { "Show fewer".into() } else { format!("Show {} more", subs.len() - SHOWN) },
                        false,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.subs_expanded ^= true;
                        cx.notify();
                    })),
                );
            }
        }
        col = col
            .child(sep())
            .child(entry("s-set", "settings", "Settings", Route::Settings, route == Route::Settings, cx));
        col.into_any_element()
    }

    /// The sidebar as a slide-over on the watch page.
    fn render_drawer(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.drawer_open || !matches!(self.route, Route::Watch { .. }) {
            return None;
        }
        let p = pal(cx);
        let side = self.render_sidebar(cx);
        Some(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .top(px(50.))
                .flex()
                .child(
                    div()
                        .id("drawer")
                        .h_full()
                        .bg(p.bg)
                        .border_r_1()
                        .border_color(p.border)
                        .occlude()
                        .child(side),
                )
                .child(
                    div()
                        .id("drawer-scrim")
                        .flex_1()
                        .h_full()
                        .bg(hsla(0., 0., 0., 0.45))
                        .occlude()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.drawer_open = false;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    fn open_or_switch_watch_tab(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let idx = self.tabs.iter().enumerate().position(|(i, t)| {
            let r = if i == self.active_tab { &self.route } else { &t.route };
            matches!(r, Route::Watch { id: tid, .. } if tid == &id)
                || t.playback.as_ref().is_some_and(|s| s.video.id == id)
        });
        if let Some(idx) = idx.filter(|&i| i != self.active_tab) {
            self.switch_tab(idx, window, cx);
        } else {
            self.go(Route::Watch { id, playlist: None, start: None }, window, cx);
        }
    }

    fn mini_top_clearance(&self) -> f32 {
        if self.tabs.len() > 1 { MINI_TOP_CLEARANCE_TABS } else { MINI_TOP_CLEARANCE_BASE }
    }

    fn render_mini_player(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = pal(cx);
        let pl = player(cx);
        let video = mini_video(pl.read(cx)).cloned()?;
        if matches!(self.route, Route::Watch { .. }) {
            return None;
        }
        let id = video.id.clone();
        let (right, bottom, w) = self.mini_geom;
        let h = w * 9.0 / 16.0;
        let start = |resize: bool| {
            cx.listener(move |this: &mut Self, ev: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let (right, bottom, w) = this.mini_geom;
                this.mini_drag = Some(MiniDrag { resize, start: ev.position, right, bottom, w, moved: false });
                cx.notify();
            })
        };
        Some(
            div()
                .absolute()
                .right(px(right))
                .bottom(px(bottom))
                .w(px(w))
                .rounded_sm()
                .overflow_hidden()
                .bg(p.surface2)
                .border_1()
                .border_color(p.border)
                // the video itself is drawn over this slot by `Shell`
                .child(div().w_full().h(px(h)).child(crate::ui::slot::slot_canvas(cx.global::<crate::ui::slot::MiniSlot>().0.clone())))
                .child(
                    div()
                        .id("mini-info")
                        .flex()
                        .flex_col()
                        .px_3()
                        .py_2()
                        // drag to move; a click without dragging opens the video
                        .cursor_grab()
                        .on_mouse_down(MouseButton::Left, start(false))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if std::mem::take(&mut this.mini_dragged) {
                                return;
                            }
                            this.open_or_switch_watch_tab(id.clone(), window, cx);
                        }))
                        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(p.text).truncate().child(
                            crate::api::services::original_title_cached(&video.id)
                                .flatten()
                                .unwrap_or_else(|| video.title.clone()),
                        ))
                        .child(div().text_xs().text_color(p.text2).truncate().child(video.channel_name.clone())),
                )
                // resize from the top and left edges (the player is anchored bottom-right);
                // keep the top-right close button clear so closing never starts a resize drag
                // deferred: above the video, which `Shell` draws over this view
                .child(deferred(div().id("mini-resize-top").absolute().top_0().left(px(12.)).right(px(36.)).h(px(6.)).cursor(CursorStyle::ResizeUpDown).on_mouse_down(MouseButton::Left, start(true))))
                .child(deferred(div().id("mini-resize-left").absolute().top_0().left_0().bottom_0().w(px(6.)).cursor(CursorStyle::ResizeLeftRight).on_mouse_down(MouseButton::Left, start(true))))
                .child(deferred(div().id("mini-resize-corner").absolute().top_0().left_0().size(px(12.)).cursor(CursorStyle::ResizeUpLeftDownRight).on_mouse_down(MouseButton::Left, start(true))))
                .into_any_element(),
        )
    }

    /// While the mini player is dragged: a layer over the whole window that follows
    /// the pointer (so nothing underneath reacts) and ends the drag on release.
    fn render_mini_drag(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.mini_drag.as_ref()?;
        Some(
            div()
                .id("mini-drag")
                .absolute()
                .inset_0()
                .occlude()
                .cursor(if self.mini_drag.as_ref().is_some_and(|d| d.resize) { CursorStyle::ResizeUpLeftDownRight } else { CursorStyle::ClosedHand })
                .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                    let Some(d) = this.mini_drag.as_mut() else { return };
                    if ev.pressed_button != Some(MouseButton::Left) {
                        this.end_mini_drag(cx);
                        return;
                    }
                    let dx: f32 = (ev.position.x - d.start.x).into();
                    let dy: f32 = (ev.position.y - d.start.y).into();
                    if dx.abs() + dy.abs() > 4.0 {
                        d.moved = true;
                    }
                    let vp = window.viewport_size();
                    let (vw, vh): (f32, f32) = (vp.width.into(), vp.height.into());
                    let (right, bottom, w) = if d.resize {
                        // the edge moved furthest decides (the top edge in width units)
                        let delta = if dx.abs() >= (dy * 16.0 / 9.0).abs() { dx } else { dy * 16.0 / 9.0 };
                        let w = (d.w - delta).clamp(MINI_MIN_W, (vw - d.right - 8.0).max(MINI_MIN_W).min(MINI_MAX_W));
                        (d.right, d.bottom, w)
                    } else {
                        (d.right - dx, d.bottom - dy, d.w)
                    };
                    let top_clear = this.mini_top_clearance();
                    this.mini_geom = clamp_mini((right, bottom, w), vw, vh, top_clear);
                    cx.notify();
                }))
                .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.end_mini_drag(cx)))
                .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, cx| this.end_mini_drag(cx)))
                .into_any_element(),
        )
    }

    fn end_mini_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(d) = self.mini_drag.take() {
            self.mini_dragged = d.moved;
            let (r, b, w) = self.mini_geom;
            store::kv_set("mini_geom", &format!("{r:.0},{b:.0},{w:.0}"));
        }
        cx.notify();
    }

    fn render_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = pal(cx);
        let (pos, items) = cx.global::<OpenMenu>().0.clone()?;
        Some(
            deferred(
                anchored().position(pos).snap_to_window_with_margin(px(8.)).child(
                    div()
                        .id("ctx-menu")
                        .occlude()
                        .min_w(px(240.))
                        .py_2()
                        .rounded_sm()
                        .bg(p.surface2)
                        .border_1()
                        .border_color(p.border)
                        .on_mouse_down_out(|_, _, cx| {
                            cx.set_global(OpenMenu(None));
                            cx.refresh_windows();
                        })
                        .children(items.into_iter().enumerate().map(|(i, it)| {
                            let act = it.action.clone();
                            div()
                                .id(SharedString::from(format!("mi-{i}")))
                                .flex()
                                .items_center()
                                .gap_4()
                                .px_4()
                                .h_9()
                                .cursor_pointer()
                                .text_sm()
                                .text_color(p.text)
                                .hover(move |s| s.bg(p.hover))
                                .child(icon(it.icon).size_5().text_color(p.text))
                                .child(it.label.clone())
                                .on_click(move |_, window, cx| {
                                    cx.set_global(OpenMenu(None));
                                    act(window, cx);
                                    cx.refresh_windows();
                                })
                        })),
                ),
            )
            .with_priority(3)
            .into_any_element(),
        )
    }

    fn render_update(&mut self, cx: &mut Context<Self>) -> AnyElement {
        use crate::updater::Status;
        let p = pal(cx);
        let Some(status) = cx.try_global::<crate::updater::Updates>().map(|u| u.status.clone()) else {
            return div().into_any_element();
        };
        let (rel, progress) = match status {
            Status::Available(r) => (r, None),
            Status::Downloading(r, f) => (r, Some(f)),
            _ => {
                return div().p_5().text_sm().text_color(p.text2).child("No update available").into_any_element();
            }
        };
        // release notes are Markdown; long ones are cut at a line break
        let mut notes = strip_download_section(&rel.notes.replace("\r\n", "\n"));
        if notes.chars().count() > 1400 {
            let cut: String = notes.chars().take(1400).collect();
            notes = cut.rsplit_once('\n').map(|(a, _)| a.to_string()).unwrap_or(cut) + "\n\n…";
        }
        let has_installer = cfg!(windows) && rel.asset.is_some();
        let size = rel.asset.as_ref().map(|a| a.size).filter(|s| *s > 0).map(|s| format!("{:.0} MB", s as f64 / 1_048_576.0));
        let version = rel.name.trim_start_matches("Cachytube").trim().trim_start_matches('v').to_string();
        let mut meta = vec![format!("You have {}", crate::updater::current_version())];
        if rel.prerelease {
            meta.push("Pre-release".into());
        }
        if let Some(sz) = size {
            meta.push(sz);
        }

        let hero = div()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .bg(p.surface)
                    .border_b_1()
                    .border_color(p.border)
                    .child(crate::ui::logo(px(32.)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(div().text_base().font_weight(FontWeight::BOLD).text_color(p.text).child(format!("Cachytube {version}")))
                            .child(div().text_xs().text_color(p.text2).child(meta.join("  ·  "))),
                    ),
            );

        let mut body = div().flex().flex_col().gap_3().p_4();
        if !notes.trim().is_empty() {
            body = body.child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(p.text2).child("Release notes")).child(
                div()
                    .id("upd-notes")
                    .when(notes.len() > 280, |d| d.h(px(230.)))
                    .flex_none()
                    .overflow_y_scroll()
                    .pr_2()
                    .text_sm()
                    .text_color(p.text)
                    .child(gpui_kit::base::TextView::markdown("upd-notes-md", notes).selectable(true).on_link_click(|url, _, _, _| {
                        open_web(url.as_ref());
                    })),
            );
        }
        if let Some(f) = progress {
            let f = f.clamp(0.0, 1.0);
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .text_sm()
                            .child(div().text_color(p.text).font_weight(FontWeight::MEDIUM).child(if f >= 0.999 { "Installing…" } else { "Downloading…" }))
                            .child(div().text_color(p.text2).child(format!("{:.0}%", f * 100.0))),
                    )
                    .child(
                        div().relative().w_full().h(px(8.)).rounded_full().overflow_hidden().bg(p.hover).child(
                            div()
                                .relative()
                                .h_full()
                                .rounded_full()
                                .w(relative(f.max(0.02)))
                                .bg(p.accent),
                        ),
                    )
                    .child(div().text_xs().text_color(p.text2).child("Cachytube restarts by itself when it's done.")),
            );
            return div().flex().flex_col().child(hero).child(body).into_any_element();
        }
        body = body.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .pt_1()
                .child(
                    div()
                        .flex()
                        .gap_4()
                        .text_sm()
                        .text_color(p.text2)
                        .child(div().id("upd-skip").cursor_pointer().hover(|s| s.text_color(p.text)).child("Skip this version").on_click(cx.listener(|this, _, _, cx| {
                            crate::updater::skip(cx);
                            this.dialog = None;
                            cx.notify();
                        })))
                        .child(div().id("upd-later").cursor_pointer().hover(|s| s.text_color(p.text)).child("Later").on_click(cx.listener(|this, _, _, cx| {
                            this.dialog = None;
                            cx.notify();
                        }))),
                )
                .child(
                    div()
                        .id("upd-go")
                        .flex()
                        .items_center()
                        .gap_2()
                        .h(px(36.))
                        .px_4()
                        .rounded_sm()
                        .cursor_pointer()
                        .bg(p.accent)
                        .hover(|s| s.opacity(0.92))
                        .active(|s| s.opacity(0.8))
                        .text_color(white())
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(icon(if has_installer { "download" } else { "external-link" }).size_4().text_color(white()))
                        .child(if has_installer { "Update now" } else { "Download" })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !has_installer {
                                this.dialog = None;
                            }
                            crate::updater::install(cx);
                            cx.notify();
                        })),
                ),
        );
        div().flex().flex_col().child(hero).child(body).into_any_element()
    }

    fn confirm_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Dialog::Confirm { on_confirm, .. }) = self.dialog.take() {
            window.defer(cx, move |window, cx| on_confirm(window, cx));
        }
        cx.notify();
    }

    fn render_dialog(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = pal(cx);
        let d = self.dialog.as_ref()?;
        let wide = matches!(d, Dialog::SignIn | Dialog::WebSignIn);
        let hero = matches!(d, Dialog::Update);
        let body: AnyElement = match d {
            Dialog::SignIn => self.render_sign_in(cx),
            Dialog::WebSignIn => self.render_web_sign_in(cx),
            Dialog::SaveToPlaylist(v) => {
                let v = v.clone();
                let pls = store::playlists();
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_base().font_weight(FontWeight::SEMIBOLD).text_color(p.text).pb_2().child("Save video to…"))
                    .children(pls.into_iter().map(|pl| {
                        let contains = store::playlist_contains(pl.id, &v.id);
                        let v2 = v.clone();
                        div()
                            .id(SharedString::from(format!("dlg-pl-{}", pl.id)))
                            .flex()
                            .items_center()
                            .gap_3()
                            .py_2()
                            .px_2()
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(move |s| s.bg(p.hover))
                            .child(icon(if contains { "square-check" } else { "square" }).text_color(p.text))
                            .child(div().flex_1().text_sm().text_color(p.text).child(pl.name.clone()))
                            .child(icon(if pl.protected { "lock" } else { "globe-lock" }).size_4().text_color(p.text3))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                if store::playlist_contains(pl.id, &v2.id) {
                                    store::playlist_remove(pl.id, &v2.id);
                                    toast(cx, format!("Removed from {}", pl.name));
                                } else {
                                    store::playlist_add(pl.id, &v2);
                                    toast(cx, format!("Saved to {}", pl.name));
                                }
                                cx.notify();
                            }))
                    }))
                    .child(
                        div()
                            .id("dlg-new")
                            .flex()
                            .items_center()
                            .gap_3()
                            .mt_2()
                            .py_2()
                            .px_2()
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(move |s| s.bg(p.hover))
                            .child(icon("plus").text_color(p.text))
                            .child(div().text_sm().text_color(p.text).child("Create new playlist"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let v3 = v.clone();
                                this.dialog = None;
                                cx.notify();
                                let v4 = v3.clone();
                                cx.defer_in(window, move |_, window, cx| {
                                    prompt_text("New playlist", "Playlist name", window, cx, move |name, _, cx| {
                                        let id = store::playlist_create(&name);
                                        store::playlist_add(id, &v4);
                                        toast(cx, format!("Saved to {name}"));
                                    });
                                });
                            })),
                    )
                    .into_any_element()
            }
            Dialog::TextPrompt { title, .. } => div()
                .flex()
                .flex_col()
                .gap_4()
                .child(div().text_base().font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(title.clone()))
                .child(div().border_b_1().border_color(p.text2).pb_1().child(Input::new(&self.dialog_input).appearance(false)))
                .child(
                    div().flex().justify_end().gap_2().child(pill("dlg-cancel", None, "Cancel", cx).on_click(cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }))).child(
                        pill("dlg-ok", None, "Create", cx).bg(p.link).text_color(white()).on_click(cx.listener(|this, _, window, cx| {
                            let v = this.dialog_input.read(cx).value().to_string();
                            if let Some(Dialog::TextPrompt { on_submit, .. }) = this.dialog.take() {
                                if !v.trim().is_empty() {
                                    on_submit(v.trim().to_string(), window, cx);
                                }
                            }
                            cx.notify();
                        })),
                    ),
                )
                .into_any_element(),
            Dialog::Update => self.render_update(cx),
            Dialog::Confirm { title, body, confirm, .. } => div()
                .flex()
                .flex_col()
                .gap_4()
                .child(div().text_base().font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(title.clone()))
                .child(div().text_sm().text_color(p.text2).child(body.clone()))
                .child(
                    div().flex().justify_end().gap_2().child(pill("dlg-cancel", None, "Cancel", cx).on_click(cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }))).child(
                        pill("dlg-ok", None, confirm.clone(), cx).bg(rgb(0xcc0000)).text_color(white()).on_click(cx.listener(|this, _, window, cx| {
                            this.confirm_dialog(window, cx);
                        })),
                    ),
                )
                .into_any_element(),
        };
        Some(
            deferred(
                div()
                    .id("dialog-backdrop")
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(hsla(0., 0., 0., 0.5))
                    .occlude()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .id("dialog")
                            .w(px(if hero { 460. } else if wide { 420. } else { 380. }))
                            .max_h(px(if hero { 580. } else { 520. }))
                            .when(!hero, |d| d.overflow_y_scroll().p_4())
                            .when(hero, |d| d.overflow_hidden())
                            .rounded_sm()
                            .border_1()
                            .border_color(p.border)
                            .bg(p.surface2)
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(body),
                    ),
            )
            .with_priority(4)
            .into_any_element(),
        )
    }

    fn render_toasts(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let toasts = cx.try_global::<Toasts>().map(|t| t.items.clone()).unwrap_or_default();
        div()
            .absolute()
            .left_4()
            .bottom_4()
            .flex()
            .flex_col()
            .gap_2()
            .children(toasts.into_iter().map(|t| {
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .px_3()
                    .py_2()
                    .rounded_sm()
                    .border_1()
                    .border_color(p.border)
                    .bg(p.surface2)
                    .text_sm()
                    .text_color(p.text)
                    .child(t.text.clone())
                    .when_some(t.action.clone(), |d, (label, f)| {
                        let id = t.id;
                        d.child(
                            div()
                                .id(SharedString::from(format!("toast-{id}")))
                                .text_color(p.link)
                                .font_weight(FontWeight::SEMIBOLD)
                                .cursor_pointer()
                                .child(label)
                                .on_click(move |_, window, cx| {
                                    f(window, cx);
                                    cx.default_global::<Toasts>().items.retain(|x| x.id != id);
                                    cx.refresh_windows();
                                }),
                        )
                    })
                    .children(t.extra.clone().into_iter().enumerate().map(|(i, (label, f))| {
                        let id = t.id;
                        div()
                            .id(SharedString::from(format!("toast-{id}-{i}")))
                            .text_color(p.link)
                            .font_weight(FontWeight::SEMIBOLD)
                            .cursor_pointer()
                            .child(label)
                            .on_click(move |_, window, cx| {
                                f(window, cx);
                                cx.default_global::<Toasts>().items.retain(|x| x.id != id);
                                cx.refresh_windows();
                            })
                    }))
            }))
    }
}

impl Render for AppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::perf::add(&crate::perf::APP_RENDERS, 1);
        {
            static FIRST: std::sync::Once = std::sync::Once::new();
            FIRST.call_once(|| crate::perf::mark("first frame"));
        }
        if crate::api::web::expired() && !EXPIRED_TOAST_SHOWN.swap(true, std::sync::atomic::Ordering::SeqCst) {
            crate::ui::toast_with_actions(
                cx,
                "YouTube browser session expired. Reconnect to sync watch history.",
                vec![("Connect".into(), Arc::new(|_, cx| open_web_sign_in(cx)))],
            );
        }
        if std::mem::take(&mut self.reload_page) {
            // account changed: feeds that depend on it are rebuilt (the watch page keeps playing)
            if matches!(self.route, Route::Home | Route::Subscriptions | Route::Channels) {
                self.page = build_page(&self.route, window, cx);
            }
        }
        if let Some(id) = self.pending_watch_sync.take() {
            if let Route::Watch { id: cur, .. } = &self.route {
                if *cur != id {
                    if let Ok(watch) = self.page.clone().downcast::<WatchPage>() {
                        watch.update(cx, |w, _| w.deactivate());
                    }
                    let old_title = self.tabs.get(self.active_tab).and_then(|t| t.title.clone());
                    let r = Route::Watch { id: id.clone(), playlist: None, start: None };
                    let page = build_page(&r, window, cx);
                    let old = std::mem::replace(&mut self.route, r);
                    let old_page = std::mem::replace(&mut self.page, page);
                    self.history.push((old, old_page, old_title));
                    let active_pl = player(cx).entity_id();
                    if self.history.len() > 40 {
                        let (_, dropped, _) = self.history.remove(0);
                        release_page(dropped, active_pl, cx);
                    }
                    for (_, dropped, _) in self.forward.drain(..) {
                        release_page(dropped, active_pl, cx);
                    }
                    if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                        tab.route = self.route.clone();
                        tab.page = None;
                        tab.playback = None;
                        tab.title = crate::api::services::original_title_cached(&id).flatten();
                    }
                    self.persist_tabs(cx);
                    let title = self.tab_label(self.active_tab, cx);
                    window.set_window_title(&format!("{title} - Cachytube"));
                }
            }
        }
        let p = pal(cx);
        let scale = store::settings_snapshot().ui_scale.clamp(0.75, 1.5);
        if (f32::from(window.rem_size()) - 16.0 * scale).abs() > 0.01 {
            window.set_rem_size(px(16.0 * scale));
        }
        let vp = window.viewport_size();
        // Keep UiState.fullscreen synced with compositor-driven fullscreen changes (e.g. WM shortcuts)
        // once any pending toggle_fullscreen grace window has settled.
        let win_fs = window.is_fullscreen();
        if let Some((target, since)) = self.fullscreen_grace {
            if win_fs == target || since.elapsed() > std::time::Duration::from_millis(450) {
                self.fullscreen_grace = None;
            }
        }
        // globals are written only on a change: a write notifies their observers, this view among them
        if self.fullscreen_grace.is_none() && cx.global::<UiState>().fullscreen != win_fs {
            cx.global_mut::<UiState>().fullscreen = win_fs;
        }
        let ui = *cx.global::<UiState>();
        let is_watch = matches!(self.route, Route::Watch { .. });
        let sidebar_w = if is_watch {
            0.0
        } else if ui.sidebar_open {
            232.0
        } else {
            72.0
        };
        let content_width = vp.width - px(sidebar_w) - px(48.);
        if ui.viewport != vp || ui.content_width != content_width {
            let u = cx.global_mut::<UiState>();
            u.viewport = vp;
            u.content_width = content_width;
        }
        let fullscreen = ui.fullscreen && is_watch;
        let mut root = div()
            .image_cache(self.images.clone())
            .id("app-root")
            .track_focus(&self.focus)
            .key_context("StreamTube")
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(p.bg)
            .text_color(p.text)
            .on_key_down(cx.listener(Self::on_key))
            .on_key_up(cx.listener(Self::on_key_up))
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, window, cx| this.back(window, cx)),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, window, cx| this.forward(window, cx)),
            );
        if fullscreen {
            // `Shell` draws the player straight at the window's size over this backdrop
            // (no slot to follow, no WatchPage layout: no fullscreen resize artifacts)
            root = root.child(div().size_full().bg(black()));
        } else {
            let page_id = self.page.entity_id();
            let clip = cx.global::<crate::ui::slot::PageClip>().0.clone();
            let page_area = div()
                .relative()
                .overflow_hidden()
                // the main player, drawn over this area by `Shell`, is clipped to it
                .child(div().absolute().inset_0().child(crate::ui::slot::slot_canvas(clip)))
                .child(
                    // Wrap ONLY the cached page (not SlotFollower!) so dragging text in
                    // comments/titles repaints live selection highlights while scrubbing the
                    // video player never invalidates WatchPage.
                    div()
                        .size_full()
                        .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, _, cx| {
                            crate::ui::widgets::record_lmb_down(ev.position);
                            cx.notify(page_id);
                        })
                        .on_mouse_move(move |ev: &MouseMoveEvent, _, cx| {
                            if ev.pressed_button == Some(MouseButton::Left) {
                                cx.notify(page_id);
                            }
                        })
                        .on_mouse_up(MouseButton::Left, move |_, _, cx| cx.notify(page_id))
                        .child(self.page.clone().cached(StyleRefinement::default().size_full())),
                );
            let sidebar = if is_watch {
                // on watch pages the sidebar is an overlay drawer (like YouTube)
                None
            } else {
                Some(self.render_sidebar(cx))
            };
            root = root.child(self.render_topbar(window, cx)).children(self.render_tabs(cx)).child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .children(sidebar)
                    .child(page_area.flex_1().min_w_0().h_full()),
            );
            {
                // a smaller window keeps the mini player on screen and below the top bar / #win-close
                let vp = window.viewport_size();
                let top_clear = self.mini_top_clearance();
                self.mini_geom = clamp_mini(self.mini_geom, vp.width.into(), vp.height.into(), top_clear);
            }
            if mini_video(player(cx).read(cx)).is_none() {
                self.mini_drag = None;
                self.mini_dragged = false;
            }
            // deferred: drawn above the players, which `Shell` draws over this view
            root = root.children(self.render_mini_player(cx)).children(self.render_mini_drag(cx).map(deferred));
            root = root.children(self.render_drawer(cx).map(deferred));
        }
        root = root.children(self.render_dl_panel(cx));
        root = root.children(self.render_menu(cx)).children(self.render_dialog(cx)).child(deferred(self.render_toasts(cx)));
        root
    }
}

/// Maximizes, or restores a maximized window.
pub fn toggle_maximize(window: &mut Window) {
    if !window.is_maximized() {
        window.zoom_window();
        return;
    }
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        #[link(name = "user32")]
        unsafe extern "system" {
            fn ShowWindowAsync(hwnd: isize, cmd: i32) -> i32;
        }
        if let Ok(h) = HasWindowHandle::window_handle(&*window) {
            if let RawWindowHandle::Win32(w) = h.as_raw() {
                const SW_RESTORE: i32 = 9;
                unsafe { ShowWindowAsync(w.hwnd.get(), SW_RESTORE) };
            }
        }
    }
}

/// Release notes without their "Download" section (the app installs the update itself).
fn strip_download_section(notes: &str) -> String {
    let mut out = Vec::new();
    let mut skipping = false;
    for line in notes.lines() {
        if line.starts_with("## ") {
            skipping = line.trim_start_matches('#').trim().eq_ignore_ascii_case("download");
        }
        if !skipping {
            out.push(line);
        }
    }
    out.join("\n").trim().to_string()
}

/// Brings a minimized window back (leaves maximized/normal windows as they are).
pub fn restore_window(window: &mut Window) {
    if !window_minimized(window) {
        return;
    }
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        #[link(name = "user32")]
        unsafe extern "system" {
            fn ShowWindowAsync(hwnd: isize, cmd: i32) -> i32;
        }
        if let Ok(h) = HasWindowHandle::window_handle(&*window) {
            if let RawWindowHandle::Win32(w) = h.as_raw() {
                const SW_RESTORE: i32 = 9;
                unsafe { ShowWindowAsync(w.hwnd.get(), SW_RESTORE) };
            }
        }
    }
}

/// Empty top-bar space that moves the window (with snap and double-click maximize).
fn drag_gap(id: &'static str) -> impl IntoElement {
    div().id(id).flex_1().min_w(px(24.)).h_full().window_control_area(WindowControlArea::Drag)
}

/// Minimize / maximize / close, drawn in the top bar when the compositor doesn't
/// draw a title bar.
fn window_controls(maximized: bool, cx: &App) -> impl IntoElement {
    let p = pal(cx);
    let btn = |id: &'static str, icon_name: &'static str, area: WindowControlArea, close: bool| {
        div()
            .id(id)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .w(px(46.))
            .h_full()
            .text_color(p.text)
            .window_control_area(area)
            .when(close, |d| d.hover(|s| s.bg(rgb(0xc42b1c)).text_color(white())))
            .when(!close, move |d| d.hover(move |s| s.bg(p.hover)))
            .child(icon(icon_name).size_4().text_color(p.text))
            // Handle the click ourselves too: Windows only routes it to the caption button
            // when its hit test caught up with the cursor, which isn't always the case.
            // Stopping propagation keeps Windows from acting on it a second time.
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                match area {
                    WindowControlArea::Min => window.minimize_window(),
                    WindowControlArea::Max => toggle_maximize(window),
                    WindowControlArea::Close => window.remove_window(),
                    WindowControlArea::Drag => {}
                }
            })
    };
    div()
        .flex()
        .h_full()
        .self_start()
        .child(btn("win-min", "minus", WindowControlArea::Min, false))
        .child(btn("win-max", if maximized { "copy" } else { "square" }, WindowControlArea::Max, false))
        .child(btn("win-close", "x", WindowControlArea::Close, true))
}

fn build_page(route: &Route, window: &mut Window, cx: &mut App) -> AnyView {
    match route {
        Route::Home => cx.new(|cx| home::HomePage::new(window, cx)).into(),
        Route::Subscriptions => cx.new(|cx| subscriptions::FeedPage::new(window, cx)).into(),
        Route::Channels => cx.new(|cx| subscriptions::ChannelsPage::new(window, cx)).into(),
        Route::History => cx.new(|cx| library::HistoryPage::new(window, cx)).into(),
        Route::Library => cx.new(|cx| library::LibraryPage::new(window, cx)).into(),
        Route::LocalPlaylist(id) => cx.new(|cx| playlist::PlaylistPage::local(*id, window, cx)).into(),
        Route::Playlist(id) => cx.new(|cx| playlist::PlaylistPage::remote(id.clone(), window, cx)).into(),
        Route::Search(q) => cx.new(|cx| search::SearchPage::new(q.clone(), window, cx)).into(),
        Route::Channel(id) => cx.new(|cx| channel::ChannelPage::new(id.clone(), window, cx)).into(),
        Route::Watch { id, playlist, start } => {
            cx.new(|cx| watch::WatchPage::new(id.clone(), playlist.clone(), *start, false, window, cx)).into()
        }
        Route::Settings => cx.new(|cx| settings::SettingsPage::new(window, cx)).into(),
        Route::Downloads => cx.new(|cx| downloads::DownloadsPage::new(window, cx)).into(),
    }
}

/// Shows a file selected in the system file manager.
pub fn reveal_in_folder(path: &str, cx: &mut App) {
    if !std::path::Path::new(path).exists() {
        toast(cx, "File not found (moved or deleted)");
        return;
    }
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer").arg(format!("/select,{path}")).spawn();
    }
    #[cfg(not(windows))]
    {
        if let Some(d) = std::path::Path::new(path).parent() {
            let _ = open::that(d);
        }
    }
}

/// Redraws every built page across all tabs (active, parked, back and forward history).
/// Pages are cached views, so a settings or original-title update only shows after their
/// entities are notified.
pub fn refresh_all_pages(cx: &mut App) {
    let Some(app) = cx.try_global::<AppHandle>().and_then(|h| h.0.upgrade()) else { return };
    let ids: Vec<EntityId> = {
        let a = app.read(cx);
        let mut ids = Vec::new();
        ids.push(a.page.entity_id());
        ids.extend(a.history.iter().map(|(_, v, _)| v.entity_id()));
        ids.extend(a.forward.iter().map(|(_, v, _)| v.entity_id()));
        for t in &a.tabs {
            if let Some(p) = &t.page {
                ids.push(p.entity_id());
            }
            ids.extend(t.history.iter().map(|(_, v, _)| v.entity_id()));
            ids.extend(t.forward.iter().map(|(_, v, _)| v.entity_id()));
        }
        ids
    };
    for id in ids {
        cx.notify(id);
    }
    cx.notify(app.entity_id());
    cx.refresh_windows();
}

/// Deactivates and shuts down any inactive `WatchPage` inside a discarded view so
/// its libmpv engine and GPU atlas frames are freed cleanly instead of leaked.
fn release_page(view: AnyView, active_player_id: EntityId, cx: &mut App) {
    if let Ok(watch) = view.downcast::<WatchPage>() {
        watch.update(cx, |w, cx| w.shutdown_if_inactive(active_player_id, cx));
    }
}

fn release_tab(tab: Tab, active_player_id: EntityId, cx: &mut App) {
    if let Some(p) = tab.page {
        release_page(p, active_player_id, cx);
    }
    for (_, p, _) in tab.history {
        release_page(p, active_player_id, cx);
    }
    for (_, p, _) in tab.forward {
        release_page(p, active_player_id, cx);
    }
}

fn load_saved_tabs() -> (Vec<Tab>, usize, u64) {
    if let Some(raw) = store::kv_get("session_tabs") {
        if let Ok(session) = serde_json::from_str::<SavedSession>(&raw) {
            if !session.tabs.is_empty() {
                let mut tabs = Vec::with_capacity(session.tabs.len().min(MAX_TABS));
                let mut next_id = 1u64;
                for st in session.tabs.into_iter().take(MAX_TABS) {
                    let mut route = st.route;
                    if let (Route::Watch { start, .. }, Some(t)) = (&mut route, st.resume_time) {
                        if t > 1.0 {
                            *start = Some(t);
                        }
                    }
                    let search_query = match &route {
                        Route::Search(q) => q.clone(),
                        _ => String::new(),
                    };
                    tabs.push(Tab {
                        id: next_id,
                        route,
                        title: st.title,
                        page: None,
                        history: Vec::new(),
                        forward: Vec::new(),
                        playback: None,
                        search_query,
                    });
                    next_id += 1;
                }
                let active = session.active.min(tabs.len() - 1);
                return (tabs, active, next_id);
            }
        }
    }
    (
        vec![Tab {
            id: 1,
            route: Route::Subscriptions,
            title: None,
            page: None,
            history: Vec::new(),
            forward: Vec::new(),
            playback: None,
            search_query: String::new(),
        }],
        0,
        2,
    )
}

/// True when the window is minimized (iconic). Elsewhere a hidden window counts as minimized.
fn window_minimized(window: &Window) -> bool {
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        #[link(name = "user32")]
        unsafe extern "system" {
            fn IsIconic(hwnd: isize) -> i32;
        }
        if let Ok(h) = HasWindowHandle::window_handle(window) {
            if let RawWindowHandle::Win32(w) = h.as_raw() {
                return unsafe { IsIconic(w.hwnd.get()) } != 0;
            }
        }
        false
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        true
    }
}

struct MiniDrag {
    resize: bool,
    start: Point<Pixels>,
    right: f32,
    bottom: f32,
    w: f32,
    moved: bool,
}

const MINI_MIN_W: f32 = 260.0;
const MINI_MAX_W: f32 = 960.0;
/// Topbar (50px) + margin so the mini player never overlaps `#win-close` (`WindowControlArea::Close`).
const MINI_TOP_CLEARANCE_BASE: f32 = 58.0;
/// Topbar (50px) + tab bar (32px) + margin when multiple tabs are open.
const MINI_TOP_CLEARANCE_TABS: f32 = 90.0;

/// Keeps the mini player (right, bottom, width) inside a vw x vh window and below `top_clearance`.
fn clamp_mini((right, bottom, w): (f32, f32, f32), vw: f32, vh: f32, top_clearance: f32) -> (f32, f32, f32) {
    let w = w.clamp(MINI_MIN_W, MINI_MAX_W).min((vw - 16.0).max(MINI_MIN_W));
    // video plus the title strip
    let h = w * 9.0 / 16.0 + 52.0;
    let right = right.clamp(8.0, (vw - w - 8.0).max(8.0));
    let bottom = bottom.clamp(8.0, (vh - h - top_clearance).max(8.0));
    (right, bottom, w)
}

fn load_mini_geom() -> (f32, f32, f32) {
    store::kv_get("mini_geom")
        .and_then(|s| {
            let v: Vec<f32> = s.split(',').filter_map(|x| x.parse().ok()).collect();
            (v.len() == 3).then(|| (v[0], v[1], v[2]))
        })
        .map(|(r, b, w)| (r.max(8.0), b.max(8.0), w.clamp(MINI_MIN_W, MINI_MAX_W)))
        .unwrap_or((16.0, 16.0, 400.0))
}
