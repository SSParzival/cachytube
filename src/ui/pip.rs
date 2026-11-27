//! Picture-in-picture: the player in a small always-on-top window that stays
//! visible over other apps.
use crate::player::controller::{Player, player};
use crate::player::view::PlayerView;
use crate::ui::*;

#[derive(Default)]
struct PipWindow(Option<(AnyWindowHandle, WeakEntity<PlayerView>)>);
impl Global for PipWindow {}

pub struct PipView {
    view: Entity<PlayerView>,
}

pub fn handle(cx: &App) -> Option<AnyWindowHandle> {
    cx.try_global::<PipWindow>().and_then(|p| p.0.as_ref().map(|(h, _)| *h))
}

/// Rebinds an open PiP window to the newly active tab's `Player` entity.
pub fn sync_player(p: Entity<Player>, cx: &mut App) {
    let view = cx.try_global::<PipWindow>().and_then(|w| w.0.as_ref().and_then(|(_, v)| v.upgrade()));
    if let Some(view) = view {
        view.update(cx, |v, cx| v.set_player(p, cx));
    }
}

pub fn open(cx: &mut App) {
    if let Some(h) = handle(cx) {
        if h.update(cx, |_, window, _| window.activate_window()).is_ok() {
            return;
        }
    }
    let size = size(px(480.), px(270.));
    let origin = cx
        .primary_display()
        .map(|d| {
            let b = d.bounds();
            point(b.origin.x + b.size.width - size.width - px(24.), b.origin.y + b.size.height - size.height - px(72.))
        })
        .unwrap_or(point(px(80.), px(80.)));
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, size))),
        titlebar: None,
        kind: WindowKind::PopUp,
        is_resizable: true,
        is_minimizable: false,
        window_min_size: Some(gpui_kit::size(px(256.), px(144.))),
        // PiP floats over other apps, so it is rarely the active window (see main.rs)
        inactive_frame_interval: None,
        ..Default::default()
    };
    let mut created_view: Option<WeakEntity<PlayerView>> = None;
    let res = gpui_kit::open_window(opts, cx, |_, cx| {
        let pl = player(cx);
        let view = cx.new(|cx| {
            let mut v = PlayerView::new(pl, false, cx);
            v.pip = true;
            v
        });
        created_view = Some(view.downgrade());
        cx.new(|_| PipView { view })
    });
    match res {
        Ok((h, _)) => {
            if let Some(v) = created_view {
                cx.set_global(PipWindow(Some((h, v))));
            }
        }
        Err(e) => toast(cx, crate::ui::friendly_error(&e.to_string())),
    }
    cx.refresh_windows();
}

pub fn close(window: &mut Window, cx: &mut App) {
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
            // top strip: drag to move, close button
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
