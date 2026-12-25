#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod api;
mod assets;
mod perf;
mod recommend;
mod downloads;
mod feed;
mod import;
mod links;
mod locale;
mod mem;
mod mpris;
mod player;
mod store;
mod ui;
mod updater;

use gpui_kit::*;

/// Window placement from the last session (size, position, maximized), or a
/// centered default sized to the screen.
fn main() {
    perf::mark("main");
    // the local stream proxy must never be reached through the user's proxy
    // SAFETY: set before any other thread starts
    unsafe {
        std::env::set_var("no_proxy", "127.0.0.1,localhost,::1");
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost,::1");
    }
    perf::init();
    store::init();
    perf::mark("store");
    // one running app: a second launch (e.g. a clicked streamtube: link) hands over and exits
    let arg = std::env::args().nth(1).unwrap_or_default();
    if links::forward_to_running(&arg) {
        return;
    }
    let incoming = links::listen();
    perf::mark("links");
    // kept to hide the pointer over an idle video (gpui only does that while typing)
    let platform = gpui_kit::platform::current_platform(false);
    ui::set_platform(platform.clone());
    gpui_kit::Application::with_platform(platform)
        .with_assets(assets::Assets)
        .with_http_client(ui::UreqHttp::new())
        .run(|cx: &mut App| {
            perf::mark("gpui running");
            gpui_kit::init(cx);
            perf::mark("gpui_kit init");
            cx.set_global(ui::Pal::new(true, store::settings_snapshot().accent));
            ui::apply_theme(None, cx);
            player::controller::init(cx);
            perf::mark("player init");
            // start before opening the window so initial publishes are never dropped
            let mut media = mpris::start();
            let opts = WindowOptions {
                // always opens maximized; the size it restores to is 80% of the screen
                window_bounds: Some(WindowBounds::Maximized({
                    let screen = cx.primary_display().map(|d| d.bounds().size).unwrap_or(size(px(1600.), px(900.)));
                    Bounds::centered(None, size(screen.width * 0.8, screen.height * 0.8), cx)
                })),
                titlebar: Some(TitlebarOptions { title: Some("Cachytube".into()), appears_transparent: true, ..Default::default() }),
                window_min_size: Some(size(px(720.), px(480.))),
                // GPUI draws an inactive window at most ~30 times a second: a video watched
                // on one monitor while working on the other ran at a quarter of 2x 60 fps.
                // Frames are only drawn when something changed, so idle costs nothing.
                inactive_frame_interval: None,
                // matches cachytube.desktop, so KDE shows the right icon and pins it
                app_id: Some("cachytube".into()),
                ..Default::default()
            };
            gpui_kit::open_window(opts, cx, |window, cx| {
                ui::apply_theme(Some(window), cx);
                let app = cx.new(|cx| ui::app::AppView::new(window, cx));
                cx.new(|_| ui::app::Shell::new(app))
            })
            .expect("failed to open window");
            perf::mark("window open");
            // Pre-warm visitor data and libmpv in the background so the first video starts immediately.
            api::streams::prewarm_visitor();
            player::controller::prewarm(cx);
            links::register_scheme();
            perf::mark("icon");
            if let Some(mut rx) = incoming {
                cx.spawn(async move |cx| {
                    use futures::StreamExt;
                    while let Some(arg) = rx.next().await {
                        let _ = cx.update(|cx| {
                            let pip = ui::pip::handle(cx);
                            let Some(main) = cx.windows().into_iter().find(|w| Some(*w) != pip) else { return };
                            let _ = main.update(cx, |_, window, cx| {
                                ui::app::restore_window(window);
                                window.activate_window();
                                ui::app::open_external_link(&arg, window, cx);
                            });
                        });
                    }
                })
                .detach();
            }
            // desktop media controls: panel, window preview, media and headphone keys
            cx.spawn(async move |cx| {
                use futures::StreamExt;
                while let Some(cmd) = media.next().await {
                    cx.update(|cx| ui::app::media_command(cmd, cx));
                }
            })
            .detach();
            cx.on_window_closed(|cx, _| {
                // clear stale PiP handle if the PiP window itself was closed via the WM
                ui::pip::clear_if_closed(cx);
                // the picture-in-picture window alone doesn't keep the app running
                let pip = ui::pip::handle(cx);
                if cx.windows().iter().all(|w| Some(*w) == pip) {
                    ui::app::save_session_tabs(cx);
                    player::controller::save_and_shutdown_all(cx);
                    cx.quit();
                }
            })
            .detach();
        });
}
