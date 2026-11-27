//! The video players live outside the page and app trees (in `app::Shell`) so that
//! video frames only re-render the player itself, never the (cached) views around
//! it. Pages place a `player_slot()` where the video should appear; `SlotFollower`
//! draws the player over that slot in the same frame (it reads the slot bounds
//! during prepaint, after the views that record them).
use gpui_kit::*;
use std::cell::Cell;
use std::rc::Rc;

#[derive(Clone, Default)]
pub struct PlayerSlot(pub Rc<Cell<Option<Bounds<Pixels>>>>);

impl Global for PlayerSlot {}

/// Where the mini player's video goes (inside the mini player's frame).
#[derive(Clone, Default)]
pub struct MiniSlot(pub Rc<Cell<Option<Bounds<Pixels>>>>);

impl Global for MiniSlot {}

/// The page area: the main player is clipped to it, as when it was drawn inside it.
#[derive(Clone, Default)]
pub struct PageClip(pub Rc<Cell<Option<Bounds<Pixels>>>>);

impl Global for PageClip {}

/// Placeholder element that records where the player should be drawn.
pub fn player_slot(cx: &App) -> impl IntoElement {
    slot_canvas(cx.global::<PlayerSlot>().0.clone())
}

/// Fills its parent and records its bounds in `slot` while it is drawn.
pub fn slot_canvas(slot: Rc<Cell<Option<Bounds<Pixels>>>>) -> impl IntoElement {
    canvas(move |b, _, _| slot.set(Some(b)), |_, _, _, _| {}).size_full()
}

pub struct SlotFollower {
    slot: Rc<Cell<Option<Bounds<Pixels>>>>,
    view: AnyView,
    child: Option<AnyElement>,
    clip: Option<Rc<Cell<Option<Bounds<Pixels>>>>>,
}

impl SlotFollower {
    pub fn new(cx: &App, view: AnyView) -> Self {
        Self::with_slot(cx.global::<PlayerSlot>().0.clone(), view)
    }

    /// Follows any slot (e.g. the mini player's frame).
    pub fn with_slot(slot: Rc<Cell<Option<Bounds<Pixels>>>>, view: AnyView) -> Self {
        Self { slot, view, child: None, clip: None }
    }

    /// Draws only inside the bounds `clip` holds (when it holds any).
    pub fn clip(mut self, clip: Rc<Cell<Option<Bounds<Pixels>>>>) -> Self {
        self.clip = Some(clip);
        self
    }

    fn mask(&self) -> Option<ContentMask<Pixels>> {
        self.clip.as_ref().and_then(|c| c.get()).map(|bounds| ContentMask { bounds })
    }
}

impl IntoElement for SlotFollower {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for SlotFollower {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.position = Position::Absolute;
        style.inset.top = px(0.).into();
        style.inset.left = px(0.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        // `player_slot` runs in the preceding sibling subtree's prepaint, so `slot.get()`
        // already holds this exact frame's origin and size — lay out and prepaint directly
        // at those bounds so fullscreen/resize transitions never draw a stale-sized frame.
        let Some(slot) = self.slot.get() else {
            window.request_animation_frame();
            return;
        };
        if slot.size.width <= px(0.) || slot.size.height <= px(0.) {
            return;
        }
        let mut child = div().w(slot.size.width).h(slot.size.height).child(self.view.clone()).into_any_element();
        let avail = Size {
            width: AvailableSpace::Definite(slot.size.width),
            height: AvailableSpace::Definite(slot.size.height),
        };
        let mask = self.mask();
        window.with_content_mask(mask, |window| child.prepaint_as_root(slot.origin, avail, window, cx));
        self.child = Some(child);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let mask = self.mask();
        if let Some(child) = self.child.as_mut() {
            window.with_content_mask(mask, |window| child.paint(window, cx));
        }
    }
}
