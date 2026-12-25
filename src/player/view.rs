//! Video surface + YouTube-style controls.
use super::controller::{Player, PlayerEvent};
use crate::api::json::format_duration;
use crate::api::services;
use crate::store;
use crate::ui::app::{Route, UiState};
use crate::ui::{BI_MIDNIGHT_BLUE, BI_PURPLE, bi_midnight_bar_fill, icon, pal};
use gpui_kit::*;
use gpui_kit::prelude::*;
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq)]
enum Menu {
    Main,
    Quality,
    Speed,
    Captions,
    Audio,
    Rotation,
}

pub struct PlayerView {
    player: Entity<Player>,
    /// Repaints "Stats for nerds" every second while it's open (one task, not one per frame)
    stats_tick: Option<Task<()>>,
    /// hides the controls and the pointer once the mouse rests (replaced on every move)
    idle: Option<Task<()>>,
    pub mini: bool,
    /// shown in the picture-in-picture window
    pub pip: bool,
    show_until: Instant,
    hovering: bool,
    menu: Option<Menu>,
    menu_closed_at: std::time::Instant,
    seek_bounds: Rc<Cell<Bounds<Pixels>>>,
    vol_bounds: Rc<Cell<Bounds<Pixels>>>,
    speed_bounds: Rc<Cell<Bounds<Pixels>>>,
    hover_frac: Option<f32>,
    drag_seek: Option<f32>,
    /// A press near the seek bar started a seek; the click layer ignores it.
    zone_seek: Option<Instant>,
    drag_vol: bool,
    drag_speed: bool,
    last_click: Option<Instant>,
    /// left button held on the video; after a moment it plays at 2x
    press: Option<Instant>,
    press_boosted: bool,
    /// the player's area, for placing annotations over the picture
    area: Rc<Cell<Bounds<Pixels>>>,
    /// the annotation under the pointer (shows a highlight's rollover text)
    hover_annotation: Option<String>,
    _subs: [Subscription; 2],
}

impl PlayerView {
    pub fn new(player: Entity<Player>, mini: bool, cx: &mut Context<Self>) -> Self {
        let subs = Self::follow(&player, cx);
        Self {
            stats_tick: None,
            idle: None,
            player,
            mini,
            pip: false,
            show_until: Instant::now() + Duration::from_secs(3),
            hovering: false,
            menu: None,
            menu_closed_at: std::time::Instant::now() - std::time::Duration::from_secs(5),
            seek_bounds: Rc::new(Cell::new(Bounds::default())),
            vol_bounds: Rc::new(Cell::new(Bounds::default())),
            speed_bounds: Rc::new(Cell::new(Bounds::default())),
            hover_frac: None,
            drag_seek: None,
            zone_seek: None,
            drag_vol: false,
            drag_speed: false,
            last_click: None,
            press: None,
            press_boosted: false,
            area: Rc::new(Cell::new(Bounds::default())),
            hover_annotation: None,
            _subs: subs,
        }
    }

    /// Redraws on the player's state changes and on every new video frame.
    fn follow(player: &Entity<Player>, cx: &mut Context<Self>) -> [Subscription; 2] {
        [
            cx.observe(player, |_, _, cx| cx.notify()),
            cx.subscribe(player, |_, _, ev: &PlayerEvent, cx| {
                if matches!(ev, PlayerEvent::Frame) {
                    cx.notify();
                }
            }),
        ]
    }

    /// Rebinds this view to another tab's live `Player` entity without recreating the view.
    pub fn set_player(&mut self, player: Entity<Player>, cx: &mut Context<Self>) {
        if self.player.entity_id() == player.entity_id() {
            return;
        }
        if std::mem::take(&mut self.press_boosted) {
            self.player.update(cx, |p, _| p.end_boost());
        }
        self.player = player;
        self._subs = Self::follow(&self.player, cx);
        self.menu = None;
        self.drag_seek = None;
        self.drag_vol = false;
        self.drag_speed = false;
        self.hover_frac = None;
        self.zone_seek = None;
        self.press = None;
        self.hover_annotation = None;
        self.stats_tick = None;
        cx.notify();
    }

    fn poke(&mut self, cx: &mut Context<Self>) {
        let hide = Duration::from_millis(store::settings_snapshot().controls_hide_ms.max(800));
        self.show_until = Instant::now() + hide;
        cx.notify();
        self.idle = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(hide + Duration::from_millis(100)).await;
            let _ = this.update(cx, |v, cx| {
                // the pointer goes with the controls, playing or paused; moving it brings both back
                if v.hovering && !v.mini && v.menu.is_none() && v.drag_seek.is_none() {
                    crate::ui::hide_cursor();
                }
                cx.notify();
            });
        }));
    }

    fn frac_in(b: Bounds<Pixels>, x: Pixels) -> f32 {
        let w: f32 = b.size.width.into();
        if w <= 0.0 {
            return 0.0;
        }
        let dx: f32 = (x - b.origin.x).into();
        (dx / w).clamp(0.0, 1.0)
    }

    /// The strip around the seek bar (the bar itself is 3px) where hovering shows the
    /// preview and pressing seeks: the same test for both, so a visible preview always
    /// means a press goes there.
    fn near_seek(sb: Bounds<Pixels>, p: Point<Pixels>) -> bool {
        sb.size.width > px(0.)
            && sb.size.height > px(0.)
            && p.y >= sb.origin.y - SEEK_ABOVE
            && p.y <= sb.origin.y + sb.size.height + SEEK_BELOW
            && p.x >= sb.origin.x
            && p.x <= sb.origin.x + sb.size.width
    }

    /// Ends a seek-bar, volume, or speed drag: seeks to where the bar was let go or saves volume/speed.
    fn end_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(f) = self.drag_seek.take() {
            self.player.update(cx, |p, cx| {
                let d = p.duration;
                p.seek_to(f as f64 * d);
                cx.notify();
            });
        }
        if std::mem::take(&mut self.drag_vol) {
            self.player.read(cx).save_volume();
        }
        if std::mem::take(&mut self.drag_speed) {
            self.player.read(cx).save_speed();
        }
        cx.notify();
    }

    fn controls_visible(&self, paused: bool) -> bool {
        paused || self.menu.is_some() || self.drag_seek.is_some() || Instant::now() < self.show_until
    }
}

/// How far above and below the seek bar a hover previews and a press seeks (below:
/// down to the control row, which keeps its presses for its buttons).
const SEEK_ABOVE: Pixels = px(18.);
const SEEK_BELOW: Pixels = px(8.);

fn speed_label(s: f64) -> String {
    if (s - 1.0).abs() < 0.001 { "Normal".into() } else { format!("{s}") }
}

const SLIDER_MIN: f64 = 0.25;
const SLIDER_MAX: f64 = 2.0;
const SPEED_CHIPS: [f64; 6] = [1.0, 1.25, 1.5, 1.75, 2.0, 3.0];

fn speed_to_frac(speed: f64) -> f32 {
    let speed = speed.clamp(SLIDER_MIN, SLIDER_MAX);
    let f = if speed <= 1.0 {
        (speed - SLIDER_MIN) / (1.0 - SLIDER_MIN) * 0.5
    } else {
        0.5 + (speed - 1.0) / (SLIDER_MAX - 1.0) * 0.5
    };
    f as f32
}

fn frac_to_speed(f: f32) -> f64 {
    let f = f as f64;
    let raw = if f <= 0.5 {
        SLIDER_MIN + f / 0.5 * (1.0 - SLIDER_MIN)
    } else {
        1.0 + (f - 0.5) / 0.5 * (SLIDER_MAX - 1.0)
    };
    ((raw * 20.0).round() / 20.0 * 100.0).round() / 100.0
}

fn chip_label(s: f64) -> String {
    if s.fract() == 0.0 { format!("{s:.1}") } else { format!("{s}") }
}

/// YouTube's "60fps" / "50fps" marker: only high frame rates get the suffix.
fn fps_suffix(fps: f64) -> &'static str {
    if fps >= 57.0 {
        "60"
    } else if fps >= 47.0 {
        "50"
    } else {
        ""
    }
}

/// Quality menu label: "1080p60 HD", "2160p 4K", "4320p60 8K".
fn quality_label(q: u32, fps: f64) -> String {
    let badge = match q {
        4320.. => " 8K",
        2160.. => " 4K",
        720.. => " HD",
        _ => "",
    };
    format!("{q}p{}{badge}", fps_suffix(fps))
}

/// Adjusts `target`'s volume from a scroll wheel event, stopping propagation so
/// the underlying page does not scroll.
fn scroll_volume_of(ev: &ScrollEvent, target: &Entity<Player>, cx: &mut App) -> bool {
    thread_local! {
        static WHEEL_ACC: Cell<f32> = const { Cell::new(0.0) };
    }
    let (dy, is_lines) = match ev.delta {
        ScrollDelta::Lines(p) => (p.y, true),
        ScrollDelta::Pixels(p) => (f32::from(p.y), false),
    };
    if dy == 0.0 {
        return false;
    }
    cx.stop_propagation();
    let step = WHEEL_ACC.with(|cell| {
        let mut acc = cell.get();
        let units = if is_lines { dy } else { dy / 40.0 };
        acc += units;
        let steps = acc.trunc();
        if steps != 0.0 {
            cell.set(acc - steps);
            Some(steps as f64 * 5.0)
        } else {
            cell.set(acc);
            None
        }
    });
    let Some(delta) = step else { return false };
    target.update(cx, |p, cx| {
        if p.muted && delta < 0.0 {
            return false;
        }
        let next = if delta > 0.0 {
            (p.volume + delta).min(p.volume.max(100.0))
        } else {
            (p.volume + delta).max(0.0)
        };
        p.set_volume(next);
        cx.notify();
        true
    })
}

impl Render for PlayerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::perf::add(&crate::perf::VIEW_RENDERS, 1);
        let p = pal(cx);
        let pl = self.player.read(cx);
        let mini = self.mini;
        let paused = pl.paused;
        let time = self.drag_seek.map(|f| f as f64 * pl.duration).unwrap_or(pl.time);
        let duration = pl.duration;
        let frame = pl.frame.clone();
        let loading = pl.loading || pl.buffering || (pl.seeking && pl.paused == false && frame.is_none());
        let error = pl.error.clone().or(pl.init_error.clone());
        let audio_only = pl.audio_only;
        let video = pl.video.clone();
        let mpv = pl.mpv();
        let vsize = pl.video_size;
        let captions = pl.caption.is_some() && !audio_only;
        let show = self.controls_visible(paused) || mini && self.hovering;
        let ui = *cx.global::<UiState>();
        let scale = window.scale_factor();

        // ── video surface ──
        let surface = div()
            .absolute()
            .inset_0()
            .bg(black())
            .child(
                canvas(
                    move |bounds, _, _| {
                        if let Some(m) = &mpv {
                            m.frame_painted();
                            let (vw, vh) = (vsize.0 as f32, vsize.1 as f32);
                            let aw = f32::from(bounds.size.width) * scale;
                            let ah = f32::from(bounds.size.height) * scale;
                            if vw > 0.0 && vh > 0.0 {
                                let (w, h) = render_size(vw, vh, aw, ah, captions);
                                m.set_render_size(w, h);
                            } else {
                                m.set_render_size((aw as u32).min(1280), (ah as u32).min(720));
                            }
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .when_some(frame.filter(|_| !audio_only), |d, f| {
                d.child(img(ImageSource::Render(f)).absolute().size_full().object_fit(ObjectFit::Contain))
            })
            .when(audio_only, |d| {
                d.when_some(video.as_ref().map(|v| v.thumbnail.clone()), |d, t| {
                    d.child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(img(SharedString::from(t)).h(relative(0.7)).rounded_sm().object_fit(ObjectFit::Contain))
                            .child(
                                div()
                                    .absolute()
                                    .top_3()
                                    .left_3()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .px_2()
                                    .py_1()
                                    .rounded_sm()
                                    .bg(hsla(0., 0., 0., 0.6))
                                    .text_xs()
                                    .text_color(white())
                                    .child(icon("headphones").size_4().text_color(white()))
                                    .child("Audio only"),
                            ),
                    )
                })
            });

        let mut root = div()
            .id(if mini { "player-mini" } else { "player-main" })
            .relative()
            .size_full()
            .overflow_hidden()
            .when(self.drag_seek.is_some() || (mini && self.hover_frac.is_some()), |d| d.cursor_pointer())
            .bg(black())
            .when(mini || self.pip, |d| {
                d.on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                    scroll_volume_of(ev, &this.player, cx);
                }))
            })
            .on_hover(cx.listener(|this, h: &bool, _, cx| {
                this.hovering = *h;
                if !*h {
                    this.hover_frac = None;
                }
                cx.notify();
            }))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                // the button was let go somewhere we didn't see
                if this.press_boosted && ev.pressed_button != Some(MouseButton::Left) {
                    this.press_boosted = false;
                    this.press = None;
                    this.player.update(cx, |p, _| p.end_boost());
                }
                if (this.drag_seek.is_some() || this.drag_vol || this.drag_speed) && ev.pressed_button != Some(MouseButton::Left) {
                    this.end_drag(cx);
                }
                if let Some(_) = this.drag_seek {
                    let f = Self::frac_in(this.seek_bounds.get(), ev.position.x);
                    this.drag_seek = Some(f);
                    this.hover_frac = Some(f);
                } else if this.drag_vol {
                    let f = Self::frac_in(this.vol_bounds.get(), ev.position.x);
                    this.player.update(cx, |p, cx| {
                        p.set_volume_live(f as f64 * 100.0);
                        cx.notify();
                    });
                } else if this.drag_speed {
                    let f = Self::frac_in(this.speed_bounds.get(), ev.position.x);
                    this.player.update(cx, |p, cx| {
                        p.set_speed_live(frac_to_speed(f));
                        cx.notify();
                    });
                } else {
                    let sb = this.seek_bounds.get();
                    this.hover_frac = Self::near_seek(sb, ev.position).then(|| Self::frac_in(sb, ev.position.x));
                }
                this.poke(cx);
            }))
            // a press anywhere the seek preview shows (just above/below the
            // thin bar) seeks there, the same as pressing the bar itself. The
            // mini player's strip also seeks this way (#475).
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    // decided from the press itself: a click without a mouse move
                    // since the controls appeared still seeks
                    let paused = this.player.read(cx).paused;
                    if this.drag_seek.is_some()
                        || (!this.mini && !this.controls_visible(paused))
                        || !Self::near_seek(this.seek_bounds.get(), ev.position)
                    {
                        return;
                    }
                    let f = Self::frac_in(this.seek_bounds.get(), ev.position.x);
                    this.drag_seek = Some(f);
                    this.hover_frac = Some(f);
                    this.zone_seek = Some(Instant::now());
                    // a seek isn't a press-and-hold: the controls may swallow this press's
                    // release, which would leave the 2x timer running
                    this.press = None;
                    cx.notify();
                }),
            )
            // the release ends a drag wherever it lands: watched before any element sees it,
            // since the controls stop clicks from reaching the click-to-pause layer
            .when(self.drag_seek.is_some() || self.drag_vol || self.drag_speed, |d| {
                let view = cx.entity().downgrade();
                d.child(
                    canvas(
                        |_, _, _| {},
                        move |_, _, window, _| {
                            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                                if phase == DispatchPhase::Capture && ev.button == MouseButton::Left {
                                    let _ = view.update(cx, |this, cx| this.end_drag(cx));
                                }
                            });
                        },
                    )
                    .absolute()
                    .size_0(),
                )
            })
            .child(surface);

        // click layer: pause / double-click fullscreen
        root = root.child(
            div()
                .id("click-layer")
                .absolute()
                .inset_0()
                .when(store::settings_snapshot().video_wheel_volume && !mini && !self.pip, |layer| {
                    layer.on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                        if scroll_volume_of(ev, &this.player, cx) {
                            this.poke(cx);
                        }
                    }))
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        if this.mini {
                            return;
                        }
                        let at = Instant::now();
                        this.press = Some(at);
                        this.press_boosted = false;
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(Duration::from_millis(450)).await;
                            let _ = this.update(cx, |this, cx| {
                                if this.press == Some(at) && this.drag_seek.is_none() {
                                    this.press_boosted = true;
                                    this.player.update(cx, |p, _| p.start_boost());
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseUpEvent, _, cx| {
                        this.press = None;
                        if this.press_boosted {
                            this.player.update(cx, |p, _| p.end_boost());
                            cx.notify();
                        }
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseUpEvent, _, cx| {
                        this.press = None;
                        if std::mem::take(&mut this.press_boosted) {
                            this.player.update(cx, |p, _| p.end_boost());
                            cx.notify();
                        }
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                        if this.mini {
                            return;
                        }
                        cx.stop_propagation();
                        this.menu = None;
                        let items = context_items(&this.player, cx);
                        crate::ui::app::open_menu(ev.position, items, window, cx);
                    }),
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    // the release that ends a press-and-hold isn't a click
                    if std::mem::take(&mut this.press_boosted) {
                        return;
                    }
                    if this.zone_seek.take().map(|t| t.elapsed() < Duration::from_millis(800)).unwrap_or(false) {
                        return;
                    }
                    if this.menu.is_some() || this.menu_closed_at.elapsed() < std::time::Duration::from_millis(400) {
                        this.menu = None;
                        cx.notify();
                        return;
                    }
                    if this.mini {
                        return_to_player(&this.player, window, cx);
                        return;
                    }
                    let now = Instant::now();
                    let dbl = this.last_click.map(|t| now.duration_since(t) < Duration::from_millis(300)).unwrap_or(false);
                    this.last_click = Some(now);
                    if dbl && store::settings_snapshot().double_click_fullscreen {
                        crate::ui::app::toggle_fullscreen(window, cx);
                        // undo the pause toggle from the first click
                        this.player.update(cx, |p, _| p.toggle_pause());
                    } else {
                        this.player.update(cx, |p, _| p.toggle_pause());
                    }
                    this.poke(cx);
                })),
        );

        if !mini && !audio_only {
            if let Some(layer) = self.render_annotations(time, vsize, cx) {
                root = root.child(layer);
            }
        }

        if self.player.read(cx).boost.is_some() {
            root = root.child(
                div().absolute().top_4().left_0().right_0().flex().justify_center().child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .px_3()
                        .py_1()
                        .rounded_full()
                        .bg(hsla(0., 0., 0., 0.6))
                        .text_color(white())
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("2x")
                        .child(crate::ui::icon("fast-forward").size_4().text_color(white())),
                ),
            );
        }

        // loading / error overlays
        if let Some(e) = error {
            let retry_player = self.player.clone();
            root = root.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .p_6()
                    .bg(hsla(0., 0., 0., 0.85))
                    .child(icon("circle-alert").size_10().text_color(white()))
                    .child(div().text_color(white()).text_center().max_w(px(560.)).text_sm().child(crate::ui::friendly_error(&e)))
                    .when(!mini, |d| {
                        d.child(
                            div()
                                .id("retry")
                                .px_4()
                                .py_2()
                                .rounded_full()
                                .bg(white())
                                .text_color(black())
                                .text_sm()
                                .cursor_pointer()
                                .child("Retry")
                                .on_click(move |_, _, cx| {
                                    retry_player.update(cx, |p, cx| {
                                        if let Some(v) = p.video.clone() {
                                            let t = p.time;
                                            p.play(v, Some(t), cx);
                                        }
                                    });
                                }),
                        )
                    }),
            );
        } else if loading {
            root = root.child(
                div().absolute().inset_0().flex().items_center().justify_center().child(
                    icon("loader-circle").size_12().text_color(white()).with_animation(
                        "player-spin",
                        Animation::new(Duration::from_millis(900)).repeat(),
                        |svg, d| svg.with_transformation(Transformation::rotate(percentage(d))),
                    ),
                ),
            );
        }

        if mini {
            return root.child(self.render_mini_controls(show, paused, time, duration, cx)).into_any_element();
        }

        // SponsorBlock prompt / highlight
        let pl = self.player.read(cx);
        let prompt = pl.sb_prompt.clone();
        let highlight = pl.highlight().cloned().filter(|h| pl.time < h.start && pl.time < 30.0);
        if let Some(seg) = prompt {
            let pp = self.player.clone();
            let end = seg.end;
            root = root.child(
                div()
                    .id("sb-skip")
                    .absolute()
                    .right_4()
                    .bottom(px(84.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .rounded_sm()
                    .bg(hsla(0., 0., 0., 0.75))
                    .border_1()
                    .border_color(hsla(0., 0., 1., 0.3))
                    .text_color(white())
                    .text_sm()
                    .cursor_pointer()
                    .child(div().size_2().rounded_full().bg(rgb(services::sponsor_category_color(&seg.category))))
                    .child(format!("Skip {}", services::sponsor_category_name(&seg.category)))
                    .child(icon("skip-forward").size_4().text_color(white()))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        pp.update(cx, |p, _| p.seek_to(end))
                    }),
            );
        } else if let Some(h) = highlight {
            let pp = self.player.clone();
            let start = h.start;
            root = root.child(
                div()
                    .id("sb-hl")
                    .absolute()
                    .right_4()
                    .bottom(px(84.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .rounded_sm()
                    .bg(hsla(0., 0., 0., 0.75))
                    .text_color(white())
                    .text_sm()
                    .cursor_pointer()
                    .child(icon("sparkles").size_4().text_color(rgb(0xff1684)))
                    .child("Jump to highlight")
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        pp.update(cx, |p, _| p.seek_to(start))
                    }),
            );
        }

        if self.player.read(cx).show_stats {
            root = root.child(self.render_stats(cx));
        }
        if show {
            root = root.child(self.render_controls(time, duration, ui, window, cx));
        }
        if let Some(m) = self.menu {
            root = root.child(self.render_menu(m, cx));
        }
        let _ = p;
        root.into_any_element()
    }
}

/// Items of the menu shown on right-clicking the video.
impl PlayerView {
    /// Archived annotations over the video picture (letterboxing left out).
    fn render_annotations(&mut self, time: f64, vsize: (f64, f64), cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::api::annotations::{Action, Kind};
        if !store::settings_snapshot().annotations {
            return None;
        }
        let list = self.player.read(cx).annotations.clone();
        if list.is_empty() {
            return None;
        }
        let area = self.area.get();
        let (aw, ah) = (f32::from(area.size.width), f32::from(area.size.height));
        // the picture inside the player, as mpv draws it (fit, centered)
        let (vw, vh) = if vsize.0 > 0.0 && vsize.1 > 0.0 { (vsize.0 as f32, vsize.1 as f32) } else { (16.0, 9.0) };
        let k = (aw / vw).min(ah / vh);
        let (pw, ph) = (vw * k, vh * k);
        let (ox, oy) = ((aw - pw) / 2.0, (ah - ph) / 2.0);
        let hovered = self.hover_annotation.clone();
        let rgba = |c: u32, a: f32| {
            let mut c = rgb(c);
            c.a = a.clamp(0.0, 1.0);
            c
        };
        let mut layer = div().absolute().inset_0().overflow_hidden();
        // measures the player so the next frame can place everything
        let cell = self.area.clone();
        layer = layer.child(canvas(move |b, _, _| cell.set(b), |_, _, _, _| {}).absolute().size_full());
        if pw <= 0.0 || ph <= 0.0 {
            return Some(layer.into_any_element());
        }
        for (i, a) in list.iter().enumerate() {
            let shown = a.visible_at(time) || a.rollover_of.as_ref().is_some_and(|p| hovered.as_deref() == Some(p.as_str()));
            if !shown {
                continue;
            }
            let x = ox + a.x / 100.0 * pw;
            let y = oy + a.y / 100.0 * ph;
            let w = (a.w / 100.0 * pw).max(1.0);
            let h = (a.h / 100.0 * ph).max(1.0);
            let font = (a.text_size / 100.0 * ph).max(8.0);
            let is_hovered = hovered.as_deref() == Some(a.id.as_str());
            let mut el = div()
                .id(("annotation", i))
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(w))
                .h(px(h))
                .overflow_hidden()
                .px(px(pw * 0.008))
                .py(px(ph * 0.008))
                .text_size(px(font))
                .line_height(px(font * 1.2))
                .text_color(rgb(a.fg));
            el = match a.kind {
                Kind::Highlight => {
                    // an outline that lights up under the pointer
                    let c = if is_hovered { rgba(a.bg, 0.9) } else { rgba(0x85_7F85, a.bg_alpha.max(0.25)) };
                    el.border(px(2.5)).border_color(c)
                }
                Kind::Note if a.rollover_of.is_some() => el,
                Kind::Note => {
                    let alpha = if is_hovered && a.action.is_some() { 0.9 } else { a.bg_alpha };
                    el.bg(rgba(a.bg, alpha)).when(a.style == "speech" || a.style == "popup", |d| d.rounded(px(ph * 0.008)))
                }
            };
            if !a.text.is_empty() {
                el = el.child(a.text.clone());
            }
            // rollover text never takes the pointer away from its highlight
            if a.rollover_of.is_none() {
                let id = a.id.clone();
                el = el.on_hover(cx.listener(move |this, h: &bool, _, cx| {
                    if *h {
                        this.hover_annotation = Some(id.clone());
                    } else if this.hover_annotation.as_deref() == Some(id.as_str()) {
                        this.hover_annotation = None;
                    }
                    cx.notify();
                }));
            }
            if let Some(action) = a.action.clone().filter(|_| a.rollover_of.is_none()) {
                el = el
                    .cursor_pointer()
                    // keep the press from pausing or starting 2x playback underneath
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        match &action {
                            Action::Seek(t) => {
                                let t = *t;
                                this.player.update(cx, |p, _| p.seek_to(t));
                            }
                            Action::YouTube(url) => {
                                if let Some(route) = crate::ui::app::route_from_link(url) {
                                    crate::ui::app::navigate(route, window, cx);
                                } else {
                                    let _ = open::that_detached(url);
                                }
                            }
                            Action::Web(url) => {
                                this.player.update(cx, |p, _| p.set_paused(true));
                                let _ = open::that_detached(url);
                            }
                        }
                        this.poke(cx);
                    }));
            }
            layer = layer.child(el);
        }
        Some(layer.into_any_element())
    }
}

fn context_items(player: &Entity<Player>, cx: &App) -> Vec<crate::ui::app::MenuItem> {
    use crate::ui::app::MenuItem;
    let pl = player.read(cx);
    let id = pl.video.as_ref().map(|v| v.id.clone()).unwrap_or_default();
    let t = pl.time.max(0.0) as u64;
    let looping = pl.loop_video;
    let stats = pl.show_stats;
    let (p1, p2, p3, p4) = (player.clone(), player.clone(), player.clone(), player.clone());
    let (id1, id2) = (id.clone(), id);
    vec![
        MenuItem::new("repeat", if looping { "Loop: on" } else { "Loop: off" }, move |_, cx| {
            p1.update(cx, |p, cx| {
                p.set_loop(!looping);
                cx.notify()
            })
        }),
        MenuItem::new("link", "Copy video URL", move |_, cx| {
            crate::ui::copy_to_clipboard(format!("https://youtu.be/{id1}"), cx);
            crate::ui::toast(cx, "Link copied");
        }),
        MenuItem::new("clock", "Copy video URL at current time", move |_, cx| {
            crate::ui::copy_to_clipboard(format!("https://youtu.be/{id2}?t={t}"), cx);
            crate::ui::toast(cx, "Link copied");
        }),
        MenuItem::new("camera", "Screenshot", move |_, cx| p2.update(cx, |p, cx| p.screenshot(cx))),
        MenuItem::new("activity", if stats { "Hide stats for nerds" } else { "Stats for nerds" }, move |_, cx| {
            p3.update(cx, |p, cx| {
                p.show_stats = !stats;
                cx.notify()
            })
        }),
    ]
    .into_iter()
    .chain(std::iter::once(MenuItem::new("pause", "Play / pause", move |_, cx| p4.update(cx, |p, cx| {
        p.toggle_pause();
        cx.notify()
    }))))
    .collect()
}

/// The full player for the video `player` plays: its watch page. From the
/// picture-in-picture window, that window closes and the main window comes
/// forward with the owning tab.
fn return_to_player(player: &Entity<Player>, window: &mut Window, cx: &mut App) {
    let Some(v) = player.read(cx).video.clone() else { return };
    let route = Route::Watch { id: v.id, playlist: None, start: None };
    let pip = crate::ui::pip::handle(cx);
    if pip.is_none_or(|h| h.window_id() != window.window_handle().window_id()) {
        crate::ui::app::return_to_player_tab(route, player, window, cx);
        return;
    }
    let main = crate::ui::pip::main_window(cx);
    let player = player.clone();
    crate::ui::pip::close(window, cx);
    if let Some(main) = main {
        let _ = main.update(cx, |_, window, cx| {
            crate::ui::app::restore_window(window);
            window.activate_window();
            crate::ui::app::return_to_player_tab(route, &player, window, cx);
        });
    }
}

/// The mini player's expand button at its top left, also in the
/// picture-in-picture window: back to the full player.
pub(crate) fn expand_button(player: Entity<Player>) -> impl IntoElement {
    div()
        .id("mini-expand")
        .p_1()
        .rounded_full()
        .cursor_pointer()
        .hover(|s| s.bg(hsla(0., 0., 1., 0.2)))
        .child(icon("maximize-2").size_5().text_color(white()))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            return_to_player(&player, window, cx);
        })
}

impl PlayerView {
    fn render_mini_controls(&self, show: bool, paused: bool, time: f64, duration: f64, cx: &mut Context<Self>) -> impl IntoElement {
        let frac = if duration > 0.0 { (time / duration) as f32 } else { 0.0 };
        let pp = self.player.clone();
        let pp2 = self.player.clone();
        let pp3 = self.player.clone();
        let pp4 = self.player.clone();
        let (volume, muted) = {
            let p = self.player.read(cx);
            (p.volume, p.muted)
        };
        let vol_icon = if muted || volume <= 0.0 { "volume-x" } else if volume < 50.0 { "volume-1" } else { "volume-2" };
        let vol_label = if muted { "Muted".to_string() } else { format!("{:.0}%", volume) };
        let active = self.drag_seek.is_some() || self.hover_frac.is_some();
        let seek_b = self.seek_bounds.clone();
        div()
            .absolute()
            .inset_0()
            .when(show, |d| {
                d.bg(hsla(0., 0., 0., 0.4))
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_6()
                            .child(
                                div()
                                    .id("mini-prev")
                                    .cursor_pointer()
                                    .child(icon("skip-back").size_6().text_color(white()))
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        pp3.update(cx, |p, cx| {
                                            if let Some(i) = p.queue_pos.filter(|i| *i > 0) {
                                                p.play_queue_index(i - 1, cx);
                                            } else {
                                                p.seek_to(0.0);
                                            }
                                        })
                                    }),
                            )
                            .child(
                                div()
                                    .id("mini-play")
                                    .cursor_pointer()
                                    .child(icon(if paused { "play" } else { "pause" }).size_10().text_color(white()))
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        pp.update(cx, |p, cx| {
                                            p.toggle_pause();
                                            cx.notify()
                                        })
                                    }),
                            )
                            .child(
                                div()
                                    .id("mini-next")
                                    .cursor_pointer()
                                    .child(icon("skip-forward").size_6().text_color(white()))
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        pp2.update(cx, |p, cx| {
                                            if let Some(i) = p.queue_pos.filter(|i| i + 1 < p.queue.len()) {
                                                p.play_queue_index(i + 1, cx);
                                            }
                                        })
                                    }),
                            ),
                    )
                    .child(
                        div().absolute().bottom_2().left_1().child(
                            div()
                                .id("mini-mute")
                                .flex()
                                .items_center()
                                .gap_1()
                                .px_1()
                                .py(px(2.))
                                .rounded_full()
                                .cursor_pointer()
                                .hover(|s| s.bg(hsla(0., 0., 1., 0.2)))
                                .child(icon(vol_icon).size_4().text_color(white()))
                                .child(div().text_xs().text_color(white()).child(vol_label))
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    pp4.update(cx, |p, cx| {
                                        p.toggle_mute();
                                        cx.notify()
                                    })
                                }),
                        ),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_1()
                            .left_1()
                            .child(expand_button(self.player.clone())),
                    )
                    .child(
                        div().absolute().top_1().right_1().child(
                            div()
                                .id("mini-close")
                                .p_1()
                                .rounded_full()
                                .cursor_pointer()
                                .hover(|s| s.bg(hsla(0., 0., 1., 0.2)))
                                .child(icon("x").size_5().text_color(white()))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.hovering = false;
                                    this.hover_frac = None;
                                    this.drag_seek = None;
                                    this.player.update(cx, |p, cx| p.stop(cx));
                                })),
                        ),
                    )
            })
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .w_full()
                    .h(px(if active { 5. } else { 3. }))
                    .bg(rgba(0x1b1128cc))
                    .child(canvas(move |b, _, _| seek_b.set(b), |_, _, _, _| {}).absolute().size_full())
                    .when(frac > 0.0, |d| {
                        d.child(div().h_full().w(relative(frac)).child(bi_midnight_bar_fill(0.0, 1.0)))
                    }),
            )
    }

    fn render_controls(&mut self, time: f64, duration: f64, ui: UiState, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let pl = self.player.read(cx);
        let paused = pl.paused;
        let volume = pl.volume;
        let muted = pl.muted;
        let segments = pl.segments.clone();
        let chapters = pl.chapters.clone();
        let cache = pl.cache_time;
        let caption_on = pl.caption.is_some();
        let has_captions = pl.streams.as_ref().map(|s| !s.captions.is_empty()).unwrap_or(false);
        let storyboard = pl.storyboard.clone();
        let st = store::settings_snapshot();
        let heatmap = if st.show_heatmap { pl.heatmap.clone() } else { Vec::new() };
        let jump_to = if st.jump_ahead && !self.mini { pl.jump_ahead_target() } else { None };
        let has_next = pl.queue_pos.map(|i| i + 1 < pl.queue.len()).unwrap_or(false);
        let chapter_title = pl.current_chapter().map(|c| c.title.clone());
        let is_live = pl.streams.as_ref().map(|s| s.is_live).unwrap_or(false);
        let sb_show = store::settings_snapshot().sponsorblock;
        let sb_actions = store::settings_snapshot().sb_actions.clone();
        let frac = if duration > 0.0 { (time / duration) as f32 } else { 0.0 };
        let cache_frac = if duration > 0.0 { (cache / duration).min(1.0) as f32 } else { 0.0 };
        let hover = self.hover_frac.filter(|_| duration > 0.0 && self.hovering);
        let seek_b = self.seek_bounds.clone();
        let vol_b = self.vol_bounds.clone();
        let _ = window;
        // Narrow frames (the Shorts player) only get the essential buttons.
        let bar_w = f32::from(self.seek_bounds.get().size.width);
        let narrow = bar_w > 0.0 && bar_w < 560.0;

        // seek bar: one segment per chapter (2px gaps), hovered chapter grows
        let active = hover.is_some() || self.drag_seek.is_some();
        let hover_t = hover.map(|h| h as f64 * duration);
        let mut spans: Vec<(f32, f32)> = Vec::new();
        if duration > 0.0 && !chapters.is_empty() && !store::settings_snapshot().hide_chapters {
            for (i, c) in chapters.iter().enumerate() {
                let a = (c.start / duration).clamp(0.0, 1.0) as f32;
                let b = chapters.get(i + 1).map(|n| (n.start / duration) as f32).unwrap_or(1.0).clamp(a, 1.0);
                if b > a {
                    spans.push((a, b));
                }
            }
            if let Some(first) = spans.first_mut() {
                first.0 = 0.0;
            }
        }
        if spans.is_empty() {
            spans.push((0.0, 1.0));
        }
        let multi = spans.len() > 1;
        let base_h = if active { 5. } else { 3. };
        let mut bar = div()
            .id("seekbar")
            .relative()
            .w_full()
            .h(px(base_h))
            .cursor_pointer()
            .child(canvas(move |b, _, _| seek_b.set(b), |_, _, _, _| {}).absolute().size_full());
        for (i, (a, b)) in spans.iter().copied().enumerate() {
            let w = b - a;
            let local = |f: f32| ((f - a) / w).clamp(0.0, 1.0);
            let hovered_here = hover.map(|h| h >= a && h < b).unwrap_or(false);
            let h_px = if hovered_here && multi { 9. } else { base_h };
            let played_local = local(frac);
            let played_end = a + w * played_local;
            let seg = div()
                .relative()
                .size_full()
                .overflow_hidden()
                .bg(rgba(0x1f142bcc))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .h_full()
                        .w(relative(local(cache_frac)))
                        .bg(rgb(BI_PURPLE).opacity(0.42)),
                )
                .when_some(hover, |d, hv| {
                    d.child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .h_full()
                            .w(relative(local(hv)))
                            .bg(rgb(0xc864b8).opacity(0.45)),
                    )
                })
                .when(played_local > 0.0, |d| {
                    d.child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .h_full()
                            .w(relative(played_local))
                            // the whole flag gradient spans the played part, across chapter gaps
                            .child(bi_midnight_bar_fill(a / frac, played_end / frac)),
                    )
                });
            bar = bar.child(
                div()
                    .absolute()
                    .left(relative(a))
                    .w(relative(w))
                    .bottom(px(-(h_px - base_h) / 2.))
                    .h(px(h_px))
                    .when(multi && i + 1 < spans.len(), |d| d.pr(px(2.)))
                    .child(seg),
            );
        }
        // "Most replayed" graph above the bar while hovering it, like YouTube
        if active && duration > 0.0 && !heatmap.is_empty() {
            let mut graph = div().absolute().left_0().right_0().bottom(px(base_h + 2.)).h(px(34.));
            for (start, len, k) in heatmap.iter().copied() {
                graph = graph.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left(relative((start / duration) as f32))
                        .w(relative((len / duration) as f32))
                        .h(relative(k.clamp(0.04, 1.0)))
                        .bg(rgb(BI_PURPLE).opacity(0.38)),
                );
            }
            bar = bar.child(graph);
        }
        if sb_show && duration > 0.0 {
            for s in &segments {
                if sb_actions.get(&s.category).map(|a| a == "off").unwrap_or(true) {
                    continue;
                }
                let a = (s.start / duration) as f32;
                let w = (((s.end - s.start) / duration) as f32).max(0.004);
                bar = bar.child(
                    div()
                        .absolute()
                        .top_0()
                        .h_full()
                        .left(relative(a))
                        .w(relative(w))
                        .bg(rgb(services::sponsor_category_color(&s.category))),
                );
            }
        }
        bar = bar.child(
            div()
                .absolute()
                .top(px(base_h / 2. - 6.5))
                .left(relative(frac))
                .ml(px(-6.5))
                .size(px(13.))
                .rounded_full()
                .bg(rgb(BI_MIDNIGHT_BLUE))
                .border(px(1.5))
                .border_color(rgba(0xf5e8ffdd))
                .when(!active, |d| d.invisible()),
        );
        let bar = bar.on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let f = Self::frac_in(this.seek_bounds.get(), ev.position.x);
                this.drag_seek = Some(f);
                this.hover_frac = Some(f);
                cx.notify();
            }),
        );

        // hover preview: storyboard frame, chapter title, time
        let preview = hover_t.map(|t| {
            let chap = chapters.iter().rev().find(|c| c.start <= t).map(|c| c.title.clone()).filter(|_| multi);
            let (fw, fh) = storyboard.as_ref().map(|sb| {
                let k = 192.0 / sb.width.max(1) as f32;
                (px(sb.width as f32 * k), px(sb.height as f32 * k))
            }).unwrap_or((px(192.), px(108.)));
            let sb_el = storyboard.as_ref().filter(|_| store::settings_snapshot().show_storyboard).and_then(|sb| {
                let (url, col, row) = sb.frame_at(t, duration)?;
                Some(
                    div()
                        .relative()
                        .w(fw)
                        .h(fh)
                        .overflow_hidden()
                        .rounded_sm()
                        .border_2()
                        .border_color(white())
                        .bg(black())
                        .child(
                            img(SharedString::from(url))
                                .absolute()
                                .left(-(fw * col as f32))
                                .top(-(fh * row as f32))
                                .w(fw * sb.cols as f32)
                                .h(fh * sb.rows as f32),
                        ),
                )
            });
            let b = self.seek_bounds.get();
            let half = fw / 2.;
            let x = (b.size.width * (t / duration.max(0.001)) as f32).max(half).min((b.size.width - half).max(half));
            div()
                .absolute()
                .bottom(px(64.))
                .left(x + px(12.) - half)
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .w(fw)
                .children(sb_el)
                .when_some(chap, |d, c| d.child(div().text_sm().text_color(white()).font_weight(FontWeight::MEDIUM).truncate().max_w_full().child(c)))
                .child(div().text_sm().text_color(white()).font_weight(FontWeight::MEDIUM).child(format_duration(t as u64)))
        });

        let pp = self.player.clone();
        let ctl_btn = |id: &'static str, name: &str| {
            div()
                .id(id)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size_10()
                .rounded_full()
                .cursor_pointer()
                .hover(|s| s.bg(hsla(0., 0., 1., 0.15)))
                .child(icon(name).size_6().text_color(white()))
        };
        let vol_icon = if muted || volume <= 0.0 { "volume-x" } else if volume < 50.0 { "volume-1" } else { "volume-2" };
        let vol_frac = if muted { 0.0 } else { (volume / 100.0).min(1.0) as f32 };
        let time_text = if is_live {
            "● LIVE".to_string()
        } else {
            format!("{} / {}", format_duration(time as u64), format_duration(duration as u64))
        };

        let left = div()
            .flex()
            .items_center()
            .gap_1()
            .child(ctl_btn("c-play", if paused { "play" } else { "pause" }).on_click({
                let pp = pp.clone();
                move |_, _, cx| pp.update(cx, |p, cx| { p.toggle_pause(); cx.notify() })
            }))
            .when(has_next, |d| {
                d.child(ctl_btn("c-next", "skip-forward").on_click(|_, _, cx| crate::ui::app::play_next(cx)))
            })
            .child(
                div()
                    .id("vol-ctl")
                    .flex()
                    .items_center()
                    .group("vol")
                    .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                        if scroll_volume_of(ev, &this.player, cx) {
                            this.poke(cx);
                        }
                    }))
                    .child(ctl_btn("c-mute", vol_icon).on_click({
                        let pp = pp.clone();
                        move |_, _, cx| pp.update(cx, |p, cx| { p.toggle_mute(); cx.notify() })
                    }))
                    .when(!narrow, |d| d.child(
                        div()
                            .id("vol-slider")
                            .relative()
                            .w(px(64.))
                            .h(px(4.))
                            .mx_2()
                            .rounded_full()
                            .bg(rgba(0x2a1b38bb))
                            .cursor_pointer()
                            .child(canvas(move |b, _, _| vol_b.set(b), |_, _, _, _| {}).absolute().size_full())
                            .when(vol_frac > 0.0, |d| {
                                d.child(
                                    div()
                                        .h_full()
                                        .rounded_full()
                                        .overflow_hidden()
                                        .w(relative(vol_frac))
                                        .child(bi_midnight_bar_fill(0.0, 1.0)),
                                )
                            })
                            .child(
                                div()
                                    .absolute()
                                    .top(px(-4.))
                                    .left(relative(vol_frac))
                                    .ml(px(-6.))
                                    .size(px(12.))
                                    .rounded_full()
                                    .bg(rgb(BI_MIDNIGHT_BLUE))
                                    .border_1()
                                    .border_color(rgba(0xf5e8ffdd)),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.drag_vol = true;
                                    let f = Self::frac_in(this.vol_bounds.get(), ev.position.x);
                                    this.player.update(cx, |p, _| p.set_volume_live(f as f64 * 100.0));
                                    cx.notify();
                                }),
                            ),
                    )),
            )
            .child(div().ml_2().text_sm().whitespace_nowrap().text_color(white()).child(time_text))
            .when_some(chapter_title.filter(|_| !narrow && !store::settings_snapshot().hide_chapters), |d, c| {
                d.child(
                    div()
                        .id("c-chapter")
                        .flex()
                        .items_center()
                        .gap_1()
                        .ml_3()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .hover(|s| s.bg(hsla(0., 0., 1., 0.15)))
                        .text_sm()
                        .text_color(white())
                        .child("•")
                        .child(div().max_w(px(260.)).truncate().child(c))
                        .child(icon("chevron-right").size_4().text_color(white()))
                        // opens the chapter list beside the player
                        .on_click(|_, _, cx| {
                            cx.stop_propagation();
                            crate::ui::pages::watch::toggle_chapters(cx);
                        }),
                )
            });

        let right = div()
            .flex()
            .items_center()
            .gap_1()
            .when_some(jump_to.filter(|_| !narrow), |d, t| {
                d.child(
                    div()
                        .id("c-jump")
                        .flex()
                        .items_center()
                        .gap_1()
                        .h_8()
                        .px_3()
                        .mr_1()
                        .rounded_full()
                        .bg(hsla(0., 0., 1., 0.14))
                        .hover(|s| s.bg(hsla(0., 0., 1., 0.24)))
                        .cursor_pointer()
                        .text_sm()
                        .text_color(white())
                        .child(icon("fast-forward").size_4().text_color(white()))
                        .child("Jump ahead")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.player.update(cx, |p, _| p.seek_to(t));
                            this.poke(cx);
                        })),
                )
            })
            .when(has_captions, |d| {
                d.child(
                    ctl_btn("c-cc", if caption_on { "captions" } else { "captions-off" }).on_click(cx.listener(|this, _, _, cx| {
                        let caption = this.player.read(cx).caption;
                        if caption.is_some() {
                            this.player.update(cx, |p, cx| p.set_caption(None, cx));
                        } else {
                            this.menu = Some(Menu::Captions);
                            cx.notify();
                        }
                    })),
                )
            })
            .when(!narrow && !self.player.read(cx).audio_only, |d| {
                d.child(ctl_btn("c-shot", "camera").on_click(cx.listener(|this, _, _, cx| {
                    this.player.update(cx, |p, cx| p.screenshot(cx));
                    this.poke(cx);
                })))
            })
            .child(ctl_btn("c-settings", "settings").on_click(cx.listener(|this, _, _, cx| {
                // a mouse-down here already closed an open menu (outside click); don't reopen it
                let just_closed = this.menu_closed_at.elapsed() < std::time::Duration::from_millis(400);
                this.menu = if this.menu.is_some() || just_closed { None } else { Some(Menu::Main) };
                cx.notify();
            })))
            .when(!self.pip && !narrow, |d| {
                d.child(ctl_btn("c-mini", "picture-in-picture-2").on_click(|_, window, cx| {
                    crate::ui::app::go_back_keep_playing(window, cx);
                }))
            })
            .when(!self.pip && !narrow, |d| {
                d.child(ctl_btn("c-pip", "picture-in-picture").on_click(|_, _, cx| crate::ui::pip::open(cx)))
            })
            .when(!ui.fullscreen && !self.pip && !narrow, |d| {
                d.child(ctl_btn("c-theater", if ui.theater { "rectangle-horizontal" } else { "rectangle-horizontal" }).on_click(|_, _, cx| {
                    cx.global_mut::<UiState>().theater ^= true;
                    cx.refresh_windows();
                }))
            })
            .when(!self.pip, |d| {
                d.child(ctl_btn("c-fs", if ui.fullscreen { "minimize" } else { "maximize" }).on_click(|_, window, cx| {
                    crate::ui::app::toggle_fullscreen(window, cx);
                }))
            });

        let _ = p;
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .flex()
            .flex_col()
            .px_3()
            .pt_10()
            .bg(linear_gradient(
                0.,
                linear_color_stop(
                    hsla(
                        270. / 360.,
                        0.65,
                        0.025,
                        match store::settings_snapshot().controls_shade.as_str() {
                            "light" => 0.48,
                            "strong" => 0.94,
                            _ => 0.78,
                        },
                    ),
                    0.,
                ),
                linear_color_stop(hsla(270. / 360., 0.65, 0.025, 0.), 1.),
            ))
            .children(preview)
            .child(
                div()
                    .id("seek-wrap")
                    .py_2()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(bar),
            )
            .child(
                div()
                    .id("ctl-row")
                    .flex()
                    .items_center()
                    .justify_between()
                    .h_12()
                    // keep clicks on the control row from reaching the click-to-pause layer,
                    // and presses from starting its press-and-hold 2x timer: the row eats
                    // the release, so the layer would think the button is still held
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(left)
                    .child(right),
            )
    }

    /// The "Stats for nerds" panel; refreshes itself every second while open.
    fn render_stats(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.player.read(cx).stats();
        if self.stats_tick.is_none() {
            self.stats_tick = Some(cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(Duration::from_millis(1000)).await;
                let open = this.update(cx, |this, cx| {
                    let open = this.player.read(cx).show_stats;
                    if open {
                        cx.notify();
                    } else {
                        this.stats_tick = None;
                    }
                    open
                });
                if !matches!(open, Ok(true)) {
                    break;
                }
            }));
        }
        let player = self.player.clone();
        div()
            .id("stats")
            .absolute()
            .top_3()
            .left_3()
            .max_w(px(470.))
            .p_3()
            .pr_8()
            .rounded_sm()
            .bg(hsla(0., 0., 0., 0.72))
            .text_xs()
            .text_color(white())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .id("stats-close")
                    .absolute()
                    .top_2()
                    .right_2()
                    .size_5()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(|s| s.bg(hsla(0., 0., 1., 0.15)))
                    .child(icon("x").size_4().text_color(white()))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        player.update(cx, |p, cx| {
                            p.show_stats = false;
                            cx.notify()
                        })
                    }),
            )
            .children(rows.into_iter().map(|(k, v)| {
                div()
                    .flex()
                    .gap_3()
                    .child(div().w(px(130.)).flex_none().text_right().font_weight(FontWeight::SEMIBOLD).child(k))
                    .child(div().flex_1().text_color(hsla(0., 0., 1., 0.85)).child(v))
            }))
    }

    fn render_menu(&mut self, menu: Menu, cx: &mut Context<Self>) -> impl IntoElement {
        let pl = self.player.read(cx);
        let row = |id: SharedString, icon_name: Option<&str>, label: String, value: Option<String>, active: bool| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap_3()
                .px_4()
                .h_10()
                .w_full()
                .cursor_pointer()
                .text_sm()
                .text_color(white())
                .hover(|s| s.bg(hsla(0., 0., 1., 0.1)))
                .child(div().w_5().when_some(icon_name.map(str::to_string), |d, n| d.child(icon(&n).size_5().text_color(white()))).when(active && icon_name.is_none(), |d| d.child(icon("check").size_5().text_color(white()))))
                .child(div().flex_1().child(label))
                .when_some(value, |d, v| d.child(div().text_color(hsla(0., 0., 1., 0.7)).child(v)).child(icon("chevron-right").size_4().text_color(white())))
        };
        let header = |title: &str, cx: &mut Context<Self>| {
            div()
                .id("menu-back")
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .h_10()
                .border_b_1()
                .border_color(hsla(0., 0., 1., 0.2))
                .cursor_pointer()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(white())
                .child(icon("chevron-left").size_5().text_color(white()))
                .child(title.to_string())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.menu = Some(Menu::Main);
                    cx.notify();
                }))
        };
        let mut panel = div()
            .id("player-menu")
            .absolute()
            .right_3()
            .bottom(px(64.))
            .w(px(300.))
            .max_h(px(380.))
            .overflow_y_scroll()
            .py_2()
            .rounded_sm()
            .bg(hsla(0., 0., 0.11, 0.92))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            // any press outside the menu closes it, anywhere in the window
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                if this.menu.is_some() {
                    this.menu = None;
                    this.menu_closed_at = std::time::Instant::now();
                    cx.notify();
                }
            }));
        match menu {
            Menu::Main => {
                let q = if pl.audio_only {
                    "Audio only".to_string()
                } else {
                    let h = pl.current_height();
                    let fps = pl.current_fps();
                    if h > 0 {
                        format!("{h}p{}", fps_suffix(fps))
                    } else {
                        "Auto".into()
                    }
                };
                let caption = pl
                    .caption
                    .and_then(|i| pl.streams.as_ref()?.captions.get(i))
                    .map(|c| c.name.clone())
                    .unwrap_or_else(|| "Off".into());
                let audio_tracks = pl.audio_tracks();
                let audio_only = pl.audio_only;
                let looping = pl.loop_video;
                let speed = pl.speed;
                let rotation = pl.rotation;
                let source = pl.streams.as_ref().map(|s| s.source).unwrap_or("");
                panel = panel
                    .child(row("m-q".into(), Some("sliders-horizontal"), "Quality".into(), Some(q), false).on_click(cx.listener(|t, _, _, cx| { t.menu = Some(Menu::Quality); cx.notify() })))
                    .child(row("m-s".into(), Some("gauge"), "Playback speed".into(), Some(speed_label(speed)), false).on_click(cx.listener(|t, _, _, cx| { t.menu = Some(Menu::Speed); cx.notify() })))
                    .child(row("m-c".into(), Some("captions"), "Subtitles/CC".into(), Some(caption), false).on_click(cx.listener(|t, _, _, cx| { t.menu = Some(Menu::Captions); cx.notify() })))
                    .when(audio_tracks.len() > 1, |d| {
                        let cur = pl.audio_track.clone().unwrap_or_else(|| "Default".into());
                        d.child(row("m-a".into(), Some("languages"), "Audio track".into(), Some(cur), false).on_click(cx.listener(|t, _, _, cx| { t.menu = Some(Menu::Audio); cx.notify() })))
                    })
                    .when(!audio_only, |d| {
                        d.child(
                            row("m-rot".into(), Some("rotate-cw"), "Video rotation".into(), Some(format!("{rotation}°")), false)
                                .on_click(cx.listener(|t, _, _, cx| { t.menu = Some(Menu::Rotation); cx.notify() })),
                        )
                    })
                    .child(
                        row("m-ao".into(), Some("headphones"), "Audio only (background)".into(), Some(if audio_only { "On".into() } else { "Off".into() }), false)
                            .on_click(cx.listener(move |t, _, _, cx| t.player.update(cx, |p, cx| p.set_audio_only(!audio_only, cx)))),
                    )
                    .child({
                        let ambient = store::settings_snapshot().ambient_mode;
                        row("m-amb".into(), Some("sun"), "Ambient mode".into(), Some(if ambient { "On".into() } else { "Off".into() }), false).on_click(cx.listener(move |t, _, _, cx| {
                            store::update_settings(|s| s.ambient_mode = !ambient);
                            t.player.update(cx, |p, cx| {
                                if ambient {
                                    p.ambient = None;
                                }
                                cx.notify()
                            });
                            cx.refresh_windows();
                        }))
                    })
                    .when(!pl.annotations.is_empty(), |d| {
                        let on = store::settings_snapshot().annotations;
                        d.child(row("m-ann".into(), Some("message-square"), "Annotations".into(), Some(if on { "On".into() } else { "Off".into() }), false).on_click(
                            cx.listener(move |_, _, _, cx| {
                                store::update_settings(|s| s.annotations = !on);
                                cx.notify();
                            }),
                        ))
                    })
                    .child(
                        row("m-l".into(), Some("repeat"), "Loop".into(), Some(if looping { "On".into() } else { "Off".into() }), false)
                            .on_click(cx.listener(move |t, _, _, cx| t.player.update(cx, |p, cx| { p.set_loop(!looping); cx.notify() }))),
                    )
                    .child(
                        row("m-stats".into(), Some("activity"), "Stats for nerds".into(), None, false).on_click(cx.listener(|t, _, _, cx| {
                            t.menu = None;
                            t.player.update(cx, |p, cx| {
                                p.show_stats = !p.show_stats;
                                cx.notify()
                            })
                        })),
                    )
                    .child(
                        row("m-shot".into(), Some("camera"), "Screenshot".into(), None, false)
                            .on_click(cx.listener(|t, _, _, cx| { t.menu = None; t.player.update(cx, |p, cx| p.screenshot(cx)) })),
                    )
                    .child(
                        row("m-ext".into(), Some("external-link"), "Open in external player".into(), None, false).on_click(cx.listener(|t, _, _, cx| {
                            t.menu = None;
                            let (id, time) = {
                                let p = t.player.read(cx);
                                (p.video.as_ref().map(|v| v.id.clone()), p.time)
                            };
                            if let Some(id) = id {
                                t.player.update(cx, |p, _| p.set_paused(true));
                                crate::downloads::open_external_at(&id, time, cx);
                            }
                        })),
                    )
                    .child(div().px_4().pt_1().text_xs().text_color(hsla(0., 0., 1., 0.5)).child(format!("Source: {source} • libmpv")));
            }
            Menu::Quality => {
                let cur = pl.quality;
                let quals: Vec<(u32, f64)> = pl.available_qualities().into_iter().map(|q| (q, pl.quality_fps(q))).collect();
                let playing = pl.current_height();
                let playing_fps = pl.current_fps();
                panel = panel.child(header("Quality", cx));
                for (q, fps) in quals {
                    panel = panel.child(
                        row(SharedString::from(format!("q-{q}")), None, quality_label(q, fps), None, q == cur)
                            .on_click(cx.listener(move |t, _, _, cx| {
                                t.menu = None;
                                // set_quality keeps it as the default only when "Remember last quality" is on
                                t.player.update(cx, |p, cx| p.set_quality(q, cx));
                            })),
                    );
                }
                let auto = if cur == 0 && playing > 0 {
                    format!("Auto ({playing}p{})", fps_suffix(playing_fps))
                } else {
                    "Auto".to_string()
                };
                panel = panel.child(row("q-auto".into(), None, auto, None, cur == 0).on_click(cx.listener(|t, _, _, cx| {
                    t.menu = None;
                    t.player.update(cx, |p, cx| p.set_quality(0, cx));
                })));
            }
            Menu::Speed => {
                let cur = pl.speed;
                let frac = speed_to_frac(cur);
                let speed_b = self.speed_bounds.clone();
                let round_btn = |id: &'static str, plus: bool| {
                    let bar = || div().absolute().rounded_full().bg(white());
                    div()
                        .id(id)
                        .relative()
                        .size(px(32.))
                        .flex_none()
                        .rounded_full()
                        .bg(hsla(0., 0., 1., 0.15))
                        .cursor_pointer()
                        .hover(|s| s.bg(hsla(0., 0., 1., 0.25)))
                        .child(bar().left(px(10.)).top(px(15.)).w(px(12.)).h(px(2.)))
                        .when(plus, |d| d.child(bar().left(px(15.)).top(px(10.)).w(px(2.)).h(px(12.))))
                };
                let slider = div()
                    .id("speed-slider")
                    .relative()
                    .flex_1()
                    .h(px(32.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .child(canvas(move |b, _, _| speed_b.set(b), |_, _, _, _| {}).absolute().size_full())
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .h(px(4.))
                            .rounded_full()
                            .bg(hsla(0., 0., 1., 0.2))
                            .child(div().h_full().rounded_full().w(relative(frac)).bg(white()))
                            .child(div().absolute().top(px(-8.)).left(relative(frac)).ml(px(-10.)).size(px(20.)).rounded_full().bg(white())),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.drag_speed = true;
                            let f = Self::frac_in(this.speed_bounds.get(), ev.position.x);
                            this.player.update(cx, |p, cx| {
                                p.set_speed_live(frac_to_speed(f));
                                cx.notify();
                            });
                            cx.notify();
                        }),
                    );
                let chips = div().flex().gap(px(6.)).px_3().pb_3().children(SPEED_CHIPS.iter().map(|&s| {
                    let on = (cur - s).abs() < 0.001;
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .id(SharedString::from(format!("s-{s}")))
                                .w_full()
                                .h(px(30.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .bg(if on { white() } else { hsla(0., 0., 1., 0.15) })
                                .text_color(if on { black() } else { white() })
                                .text_size(px(12.))
                                .font_weight(if on { FontWeight::BOLD } else { FontWeight::MEDIUM })
                                .cursor_pointer()
                                .child(chip_label(s))
                                .on_click(cx.listener(move |t, _, _, cx| {
                                    t.player.update(cx, |p, cx| {
                                        p.set_speed(s);
                                        cx.notify();
                                    })
                                })),
                        )
                        .when(s == 1.0, |d| d.child(div().text_size(px(11.)).text_color(hsla(0., 0., 1., 0.8)).child("Normal")))
                }));
                panel = panel
                    .child(header("Playback speed", cx))
                    .child(div().pt_3().text_center().text_size(px(18.)).font_weight(FontWeight::BOLD).text_color(white()).child(format!("{cur:.2}x")))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .px_4()
                            .py_3()
                            .child(round_btn("s-dec", false).on_click(cx.listener(|t, _, _, cx| {
                                t.player.update(cx, |p, cx| {
                                    let s = p.speed;
                                    p.set_speed((s - 0.05).max(SLIDER_MIN));
                                    cx.notify();
                                })
                            })))
                            .child(slider)
                            .child(round_btn("s-inc", true).on_click(cx.listener(|t, _, _, cx| {
                                t.player.update(cx, |p, cx| {
                                    let s = p.speed;
                                    p.set_speed(s + 0.05);
                                    cx.notify();
                                })
                            }))),
                    )
                    .child(chips);
            }
            Menu::Captions => {
                let cur = pl.caption;
                let tracks = pl.streams.as_ref().map(|s| s.captions.clone()).unwrap_or_default();
                panel = panel.child(header("Subtitles/CC", cx)).child(
                    row("cap-off".into(), None, "Off".into(), None, cur.is_none()).on_click(cx.listener(|t, _, _, cx| {
                        t.menu = None;
                        t.player.update(cx, |p, cx| p.set_caption(None, cx));
                    })),
                );
                for (i, c) in tracks.iter().enumerate() {
                    panel = panel.child(
                        row(SharedString::from(format!("cap-{i}")), None, c.name.clone(), None, cur == Some(i))
                            .on_click(cx.listener(move |t, _, _, cx| {
                                t.menu = None;
                                t.player.update(cx, |p, cx| p.set_caption(Some(i), cx));
                            })),
                    );
                }
            }
            Menu::Audio => {
                let cur = pl.audio_track.clone();
                let tracks = pl.audio_tracks();
                panel = panel.child(header("Audio track", cx));
                for (i, t) in tracks.into_iter().enumerate() {
                    let active = cur.as_deref() == Some(t.as_str());
                    let t2 = t.clone();
                    panel = panel.child(
                        row(SharedString::from(format!("at-{i}")), None, t, None, active).on_click(cx.listener(move |this, _, _, cx| {
                            this.menu = None;
                            let t3 = t2.clone();
                            this.player.update(cx, |p, cx| p.set_audio_track(Some(t3), cx));
                        })),
                    );
                }
            }
            Menu::Rotation => {
                let current = self.player.read(cx).rotation;
                panel = panel.child(header("Video rotation", cx));
                for degrees in [0u16, 90, 180, 270] {
                    panel = panel.child(row(SharedString::from(format!("rotate-{degrees}")), None, format!("{degrees}°"), None, current == degrees).on_click(cx.listener(move |t, _, _, cx| {
                        t.player.update(cx, |p, cx| {
                            p.set_rotation(degrees);
                            cx.notify();
                        });
                        t.menu = None;
                        cx.notify();
                    })));
                }
            }
        }
        div()
            .id("player-menu-wrap")
            .absolute()
            .right_3()
            .bottom(px(64.))
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(panel.relative().right_0().bottom_0())
    }
}

/// Captions are rasterized by mpv into the video frame: past roughly 1080p extra
/// pixels are invisible for text, so caption-driven growth stops there in 64px steps.
const CAPTION_MAX_W: f32 = 1920.0;
const CAPTION_MAX_H: f32 = 1080.0;
const CAPTION_STEP: f32 = 64.0;

/// The size mpv renders a `vw`x`vh` video at in a player `aw`x`ah` device pixels big:
/// up to 4K when the player is that large, or smaller in eighths when the player is
/// smaller. When `captions` are enabled on a low-res stream, grows the frame toward
/// the player's size (capped at 1080p) so subtitles stay sharp.
fn render_size(vw: f32, vh: f32, aw: f32, ah: f32, captions: bool) -> (u32, u32) {
    let max = (3840.0 / vw).min(2160.0 / vh);
    let cap = max.min(1.0);
    // the frame is drawn contained, so the tighter side sets its scale
    let need = (aw / (vw * cap)).min(ah / (vh * cap));
    // in eighths, so resizing the window doesn't change the size every frame
    let mut k = cap * ((need * 8.0).ceil() / 8.0).clamp(0.25, 1.0);
    if captions {
        let screen = (aw / vw).min(ah / vh).min(max).min((CAPTION_MAX_W / vw).min(CAPTION_MAX_H / vh));
        let target = (vh * screen / CAPTION_STEP).ceil() * CAPTION_STEP;
        k = k.max((target / vh).min(max));
    }
    ((vw * k) as u32, (vh * k) as u32)
}

#[cfg(test)]
mod render_size_tests {
    use super::render_size;

    #[test]
    fn renders_at_the_shown_size_in_eighths() {
        // 1440p/4K windows render 1440p/4K streams above 1080p (#370), never upscaling 1080p
        assert_eq!(render_size(1920., 1080., 2560., 1440., false), (1920, 1080));
        assert_eq!(render_size(2560., 1440., 2560., 1440., false), (2560, 1440));
        assert_eq!(render_size(3840., 2160., 3840., 2160., false), (3840, 2160));
        assert_eq!(render_size(3840., 2160., 1920., 1080., false), (1920, 1080));
        // watch page: 1280x720 shown -> 6/8 of 1080p, the next eighth up
        assert_eq!(render_size(1920., 1080., 1280., 720., false), (1440, 810));
        assert_eq!(render_size(1920., 1080., 1300., 731., false), (1440, 810));
        assert_eq!(render_size(1920., 1080., 1450., 816., false), (1680, 945));
        // letterboxed: a 4:3 player shows a 16:9 video by its width
        assert_eq!(render_size(1920., 1080., 960., 960., false), (960, 540));
        // mini player: never below a quarter
        assert_eq!(render_size(1920., 1080., 320., 180., false), (480, 270));
        // small videos are never scaled up without captions
        assert_eq!(render_size(640., 360., 2560., 1440., false), (640, 360));
        assert_eq!(render_size(640., 360., 320., 180., false), (320, 180));
    }

    #[test]
    fn small_resizes_keep_the_size() {
        let at = |w: f32| render_size(1920., 1080., w, w * 9. / 16., false);
        assert_eq!(at(1210.), at(1300.));
        assert_eq!(at(1210.), at(1440.));
        assert_ne!(at(1440.), at(1441.));
    }

    #[test]
    fn low_resolution_captions_render_sharp_in_64px_steps() {
        let (_, h) = render_size(256., 144., 2400., 1350., true);
        assert_eq!(h, 1088);
        assert_eq!(render_size(256., 144., 2400., 1350., false), (256, 144));
        // 4K cap respected even for 8K streams with captions
        assert_eq!(render_size(7680., 4320., 3840., 2160., true), (3840, 2160));
    }
}

#[cfg(test)]
mod quality_label_tests {
    use super::{fps_suffix, quality_label};

    #[test]
    fn marks_high_frame_rates_and_resolutions() {
        assert_eq!(quality_label(1080, 60.0), "1080p60 HD");
        assert_eq!(quality_label(1080, 50.0), "1080p50 HD");
        assert_eq!(quality_label(2160, 59.94), "2160p60 4K");
        assert_eq!(quality_label(4320, 60.0), "4320p60 8K");
        assert_eq!(quality_label(1080, 30.0), "1080p HD");
        assert_eq!(quality_label(480, 0.0), "480p");
        assert_eq!(fps_suffix(50.0), "50");
        assert_eq!(fps_suffix(60.0), "60");
        assert_eq!(fps_suffix(46.9), "");
    }
}

#[cfg(test)]
mod speed_slider_tests {
    use super::{chip_label, frac_to_speed, speed_to_frac};

    #[test]
    fn slider_ends_and_midpoint_snap_to_steps_of_0_05() {
        assert_eq!(frac_to_speed(0.0), 0.25);
        assert_eq!(frac_to_speed(0.5), 1.0);
        assert_eq!(frac_to_speed(1.0), 2.0);
        assert_eq!(speed_to_frac(1.0), 0.5);
        for s in [0.25, 0.65, 0.95, 1.25, 1.5, 2.0] {
            assert_eq!(frac_to_speed(speed_to_frac(s)), s);
        }
        assert_eq!(speed_to_frac(3.0), 1.0);
        assert_eq!(chip_label(1.0), "1.0");
        assert_eq!(chip_label(1.25), "1.25");
    }
}

#[cfg(test)]
mod seek_zone_tests {
    use super::{PlayerView, SEEK_ABOVE, SEEK_BELOW};
    use gpui_kit::{Bounds, point, px, size};

    #[test]
    fn the_press_zone_is_the_preview_zone_around_the_bar() {
        let bar = Bounds::new(point(px(12.), px(645.)), size(px(1256.), px(3.)));
        let at = |x: f32, y: f32| PlayerView::near_seek(bar, point(px(x), px(y)));
        assert!(at(400., 646.), "on the bar");
        assert!(at(400., 645. - f32::from(SEEK_ABOVE)), "top edge of the zone");
        assert!(at(400., 648. + f32::from(SEEK_BELOW)), "bottom edge of the zone");
        assert!(!at(400., 644. - f32::from(SEEK_ABOVE)), "above it: the video");
        assert!(!at(400., 649. + f32::from(SEEK_BELOW)), "below it: the buttons");
        assert!(!at(5., 646.), "left of the bar");
        assert!(!PlayerView::near_seek(Bounds::default(), point(px(0.), px(0.))), "unpainted bar");
    }
}
