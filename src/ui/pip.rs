//! Picture-in-picture: the player in a small always-on-top window that stays
//! visible over other apps.
use crate::player::controller::{Player, player};
use crate::player::view::PlayerView;
use crate::ui::*;

#[derive(Default)]
struct PipWindow(Option<(AnyWindowHandle, WeakEntity<PlayerView>, WeakEntity<PipView>)>);
impl Global for PipWindow {}

pub struct PipView {
    view: Entity<PlayerView>,
    player: Entity<Player>,
    _bounds: Subscription,
    save_bounds: Option<Task<()>>,
}

const BOUNDS_KEY: &str = "pip_window";
const DEFAULT_SIZE: Size<Pixels> = Size { width: px(480.), height: px(270.) };
const MIN_SIZE: Size<Pixels> = Size { width: px(256.), height: px(144.) };

fn save_bounds(window: &Window, cx: &App) {
    let b = window.bounds();
    if b.size.width < MIN_SIZE.width || b.size.height < MIN_SIZE.height {
        return;
    }
    let display = window.display(cx).and_then(|d| d.uuid().ok()).map(|id| id.to_string());
    let v = serde_json::json!({
        "x": f32::from(b.origin.x), "y": f32::from(b.origin.y),
        "w": f32::from(b.size.width), "h": f32::from(b.size.height),
        "display": display,
    });
    crate::store::kv_set(BOUNDS_KEY, &v.to_string());
}

fn saved_bounds(cx: &App) -> Option<(Bounds<Pixels>, DisplayId)> {
    let v: serde_json::Value = serde_json::from_str(&crate::store::kv_get(BOUNDS_KEY)?).ok()?;
    let f = |k: &str| v.get(k).and_then(|x| x.as_f64()).map(|x| px(x as f32));
    let b = Bounds::new(point(f("x")?, f("y")?), size(f("w")?, f("h")?));
    if b.size.width < MIN_SIZE.width || b.size.height < MIN_SIZE.height {
        return None;
    }
    let display = match v.get("display").and_then(|d| d.as_str()) {
        Some(id) => cx.displays().into_iter().find(|d| d.uuid().is_ok_and(|u| u.to_string() == id))?,
        None => cx.primary_display()?,
    };
    display.bounds().contains(&b.center()).then(|| (b, display.id()))
}

fn default_bounds(cx: &App) -> Bounds<Pixels> {
    let size = DEFAULT_SIZE;
    let origin = cx
        .primary_display()
        .map(|d| {
            let b = d.bounds();
            point(b.origin.x + b.size.width - size.width - px(24.), b.origin.y + b.size.height - size.height - px(72.))
        })
        .unwrap_or(point(px(80.), px(80.)));
    Bounds::new(origin, size)
}

pub fn handle(cx: &App) -> Option<AnyWindowHandle> {
    cx.try_global::<PipWindow>().and_then(|p| p.0.as_ref().map(|(h, _, _)| *h))
}

/// Clears the PiP global if its window was closed externally (e.g. Alt+F4 or WM close),
/// so `handle(cx)` never stays stale after the PiP window is gone.
pub fn clear_if_closed(cx: &mut App) {
    if let Some(h) = handle(cx) {
        if !cx.windows().contains(&h) {
            cx.set_global(PipWindow(None));
        }
    }
}

/// The main app window: any open window that isn't the picture-in-picture one.
/// Works while the app is minimized or behind another app, when `cx.active_window()` is `None`.
pub fn main_window(cx: &App) -> Option<AnyWindowHandle> {
    let pip = handle(cx);
    cx.windows().into_iter().find(|w| Some(*w) != pip)
}

/// Rebinds an open PiP window to the newly active tab's `Player` entity.
pub fn sync_player(p: Entity<Player>, cx: &mut App) {
    let entry = cx.try_global::<PipWindow>().and_then(|w| w.0.as_ref().map(|(_, v, pv)| (v.upgrade(), pv.upgrade())));
    if let Some((view, pip_view)) = entry {
        if let Some(view) = view {
            let p2 = p.clone();
            view.update(cx, |v, cx| v.set_player(p2, cx));
        }
        if let Some(pip_view) = pip_view {
            pip_view.update(cx, |pv, cx| {
                pv.player = p;
                cx.notify();
            });
        }
    }
}

pub fn open(cx: &mut App) {
    if let Some(h) = handle(cx) {
        if h.update(cx, |_, window, _| window.activate_window()).is_ok() {
            return;
        }
    }
    let (bounds, display_id) = match saved_bounds(cx) {
        Some((b, display)) => (b, Some(display)),
        None => (default_bounds(cx), None),
    };
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id,
        titlebar: None,
        kind: WindowKind::PopUp,
        is_resizable: true,
        is_minimizable: false,
        window_min_size: Some(MIN_SIZE),
        // PiP floats over other apps, so it is rarely the active window (see main.rs)
        inactive_frame_interval: None,
        ..Default::default()
    };
    let mut created: Option<(WeakEntity<PlayerView>, WeakEntity<PipView>)> = None;
    let res = gpui_kit::open_window(opts, cx, |window, cx| {
        let pl = player(cx);
        let view = cx.new(|cx| {
            let mut v = PlayerView::new(pl.clone(), false, cx);
            v.pip = true;
            v
        });
        let pv = cx.new(|cx| {
            let _bounds = cx.observe_window_bounds(window, |this: &mut PipView, window, cx| {
                this.save_bounds = Some(cx.spawn_in(window, async move |_, cx| {
                    cx.background_executor().timer(std::time::Duration::from_millis(300)).await;
                    let _ = cx.update(|window, cx| save_bounds(window, cx));
                }));
            });
            PipView { view: view.clone(), player: pl, _bounds, save_bounds: None }
        });
        created = Some((view.downgrade(), pv.downgrade()));
        pv
    });
    match res {
        Ok((h, _)) => {
            if let Some((v, pv)) = created {
                cx.set_global(PipWindow(Some((h, v, pv))));
            }
        }
        Err(e) => toast(cx, crate::ui::friendly_error(&e.to_string())),
    }
    cx.refresh_windows();
}

pub fn close(window: &mut Window, cx: &mut App) {
    save_bounds(window, cx);
    cx.set_global(PipWindow(None));
    window.remove_window();
    cx.refresh_windows();
}

impl Render for PipView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("pip")
            .group("pip")
            .relative()
            .size_full()
            .bg(black())
            .child(self.view.clone())
            // top strip: expand button, drag to move, close button
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(32.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .invisible()
                    .group_hover("pip", |s| s.visible())
                    .bg(linear_gradient(180., linear_color_stop(hsla(0., 0., 0., 0.6), 0.), linear_color_stop(hsla(0., 0., 0., 0.), 1.)))
                    .child(div().pl_1().child(crate::player::view::expand_button(self.player.clone())))
                    .child(div().id("pip-drag").flex_1().h_full().window_control_area(WindowControlArea::Drag))
                    .child(
                        div()
                            .id("pip-close")
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(32.))
                            .cursor_pointer()
                            .hover(|s| s.bg(hsla(0., 0., 1., 0.15)))
                            .child(icon("x").size_4().text_color(white()))
                            .on_click(|_, window, cx| {
                                cx.stop_propagation();
                                close(window, cx);
                            }),
                    ),
            )
    }
}
