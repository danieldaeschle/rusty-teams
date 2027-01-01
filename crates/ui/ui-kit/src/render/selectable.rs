use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gpui_kit::base::{
    RichCopy, TextSelection, TextSelectionHandle, TextSelectionRegistration, TextSelectionRun,
    Theme,
};
use gpui_kit::*;

use super::blocks::{CODE_PADDING, EMOJI_PLACEHOLDER};
use super::hooks::{open_link, open_profile_link};
use super::link_menu::LinkContextMenu;
use super::link_tooltip::LinkTooltip;
use super::rich_copy::RichText;
use super::spoken_links::{LinkControls, SpokenLink, TextLinks};
use crate::copy_guard::{is_blocked, views_of};

/// No-break space: it stays on the last word's line (GPUI wraps it as glue), and Google Sans Flex has it,
/// unlike the figure space (U+2007), whose fallback font left too little room for the time.
pub(super) const TIME_ROOM: char = '\u{00A0}';
pub(super) const HIT_SLOP: f32 = 12.;

#[derive(Clone)]
pub struct Participant {
    pub(super) handle: TextSelectionHandle,
    pub(super) copied: Rc<RefCell<String>>,
    pub(super) rich: Rc<RefCell<RichCopy>>,
}

impl Participant {
    pub(super) fn retained(
        global_id: Option<&GlobalElementId>,
        text: &SharedString,
        window: &mut Window,
        cx: &mut App,
    ) -> Participant {
        window.with_element_state(
            global_id.expect("selectable text has an element id"),
            |retained: Option<Participant>, _| {
                let participant = retained.unwrap_or_else(|| {
                    let handle = TextSelectionHandle::new(text.clone(), cx);
                    let copied = Rc::new(RefCell::new(String::new()));
                    let source = copied.clone();
                    let views = global_id.map(views_of).unwrap_or_default();
                    let rich = Rc::new(RefCell::new(RichCopy::default()));
                    let rich_source = rich.clone();
                    let rich_views = views.clone();
                    handle.copy_rich_with(
                        move |cx| match rich_views.iter().any(|view| is_blocked(*view, cx)) {
                            true => RichCopy::default(),
                            false => rich_source.borrow().clone(),
                        },
                        cx,
                    );
                    handle.copy_with(
                        move |cx| match views.iter().any(|view| is_blocked(*view, cx)) {
                            true => String::new(),
                            false => source.borrow().clone(),
                        },
                        cx,
                    );
                    Participant {
                        handle,
                        copied,
                        rich,
                    }
                });
                (participant.clone(), participant)
            },
        )
    }
}

pub(super) const PILL_OUTSET: f32 = 3.;
const INLINE_IMAGE_SIZE: f32 = 20.;
pub(super) const PILL_INSET_Y: f32 = 1.;

#[derive(Clone, Debug)]
pub struct Pill {
    pub range: Range<usize>,
    pub fill: Hsla,
    pub border: Option<Hsla>,
    pub radius: Pixels,
}

/// Styled text that takes part in the window text selection, with clickable link ranges.
pub struct SelectableRichText {
    id: ElementId,
    text: SharedString,
    styled_text: StyledText,
    styles: Vec<(Range<usize>, HighlightStyle)>,
    links: Vec<(Range<usize>, String)>,
    spoken_links: TextLinks,
    pills: Vec<Pill>,
    inline_images: Vec<(Range<usize>, Resource)>,
    emoji_glyphs: Vec<Range<usize>>,
    right_to_left: bool,
}

impl SelectableRichText {
    pub fn new(
        id: impl Into<ElementId>,
        text: impl Into<SharedString>,
        highlights: Vec<(Range<usize>, HighlightStyle)>,
    ) -> Self {
        let text = text.into();
        SelectableRichText {
            id: id.into(),
            styled_text: StyledText::new(text.clone()).with_highlights(highlights.clone()),
            styles: highlights,
            text,
            links: Vec::new(),
            spoken_links: TextLinks::default(),
            pills: Vec::new(),
            inline_images: Vec::new(),
            emoji_glyphs: Vec::new(),
            right_to_left: false,
        }
    }

    pub fn right_to_left(mut self, right_to_left: bool) -> Self {
        self.right_to_left = right_to_left;
        self
    }

    fn direction_alignment(&self, window: &Window) -> Option<TextStyleRefinement> {
        (self.right_to_left != mirrored() && window.text_style().text_align == TextAlign::Left)
            .then(|| TextStyleRefinement {
                text_align: Some(TextAlign::Right),
                ..Default::default()
            })
    }

    pub fn links(mut self, links: Vec<(Range<usize>, String)>) -> Self {
        self.links = links;
        self
    }

    pub(super) fn spoken_links(mut self, links: Vec<SpokenLink>) -> Self {
        self.spoken_links = TextLinks::of(links);
        self
    }

    /// Pictures drawn over their text range: Teams' downloaded pictures and bundled ones.
    pub fn inline_images(mut self, images: Vec<(Range<usize>, Resource)>) -> Self {
        self.inline_images = images;
        self
    }

    /// Emoji drawn from `family` as large as an inline image, so they sit at the size of
    /// Teams' pictures beside them. The caller hides their glyphs in the text.
    pub fn emoji_glyphs(mut self, ranges: Vec<Range<usize>>) -> Self {
        self.emoji_glyphs = ranges;
        self
    }

    pub fn font_overrides(mut self, overrides: Vec<(Range<usize>, SharedString)>) -> Self {
        if !overrides.is_empty() {
            let styled_text = std::mem::replace(&mut self.styled_text, StyledText::new(""));
            self.styled_text = styled_text.with_font_family_overrides(overrides);
        }
        self
    }

    pub fn pills(mut self, pills: Vec<Pill>) -> Self {
        self.pills = pills;
        self
    }
}

/// Paints each picture that has loaded and answers the ranges it covered.
fn paint_inline_images(
    images: &[(Range<usize>, Resource)],
    text: &str,
    layout: &TextLayout,
    window: &mut Window,
    cx: &mut App,
) -> Vec<Range<usize>> {
    let mut painted = Vec::new();
    let line_height = layout.line_height();
    for (range, resource) in images {
        let Some(line) = range_lines(text, range.clone(), layout).into_iter().next() else {
            continue;
        };
        let top_center = point(line.left + (line.right - line.left) / 2., line.top);
        if paint_inline_image(resource, top_center, line_height, window, cx) {
            painted.push(range.clone());
        }
    }
    painted
}

/// Paints the picture into a text line, centred below `top_center`. `false` until it has loaded.
/// An animated picture (an org's GIF emoji) shows the frame its clock is at, and the view is
/// woken for the next one. As GPUI's animated `img` (a GIF attachment beside the text), it holds
/// still with reduced motion or while the window is not active; activation refreshes the window.
pub fn paint_inline_image(
    resource: &Resource,
    top_center: Point<Pixels>,
    line_height: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let loaded = match resource {
        Resource::Path(_) => crate::image_memory::bounded_resource(resource, window, cx),
        _ => window.use_asset::<ImgResourceLoader>(resource, cx),
    };
    let Some(Ok(image)) = loaded else {
        return false;
    };
    paint_inline_frames(
        image,
        top_center,
        line_height,
        px(INLINE_IMAGE_SIZE),
        animation_epoch(),
        window,
        cx,
    )
}

/// How long one round of an animated picture takes.
pub(crate) fn round_length(image: &RenderImage) -> Duration {
    (0..image.frame_count())
        .map(|frame| played_delay(Duration::from(image.delay(frame))))
        .sum()
}

/// The animation starts with its first frame at `epoch`.
pub(crate) fn paint_inline_frames(
    image: std::sync::Arc<RenderImage>,
    top_center: Point<Pixels>,
    line_height: Pixels,
    max_side: Pixels,
    epoch: Instant,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    if image.frame_count() == 0 {
        return false;
    }
    let mut frame = 0;
    if image.frame_count() > 1 && !cx.reduce_motion() && window.is_window_active() {
        let delays: Vec<Duration> = (0..image.frame_count())
            .map(|frame| played_delay(Duration::from(image.delay(frame))))
            .collect();
        let elapsed = epoch.elapsed();
        let (shown, remaining) = shown_frame(&delays, elapsed);
        frame = shown;
        if let Some(remaining) = remaining {
            // From the shared clock, so every picture and paint before the same frame boundary
            // asks for the same instant and shares one timer.
            wake_for_next_frame(epoch + elapsed + remaining, window, cx);
        }
    }
    let side = line_height.min(max_side);
    let origin = top_center + point(-side / 2., (line_height - side) / 2.);
    let image_bounds = Bounds::new(origin, size(side, side));
    let _ = window.paint_image(
        image_bounds,
        image_bounds,
        Corners::default(),
        image,
        frame,
        false,
    );
    true
}

/// One clock for every animated inline picture, so the same emoji plays in step wherever it shows.
fn animation_epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// Browsers, where Teams shows these GIFs, play a frame of 10 ms or less for 100 ms.
fn played_delay(delay: Duration) -> Duration {
    if delay <= Duration::from_millis(10) {
        Duration::from_millis(100)
    } else {
        delay
    }
}

/// The frame shown `elapsed` into a looping animation, and how long it stays. A still picture
/// has one frame and nothing to wait for.
fn shown_frame(delays: &[Duration], elapsed: Duration) -> (usize, Option<Duration>) {
    let total: Duration = delays.iter().sum();
    if delays.len() < 2 || total.is_zero() {
        return (0, None);
    }
    let mut into = Duration::from_nanos((elapsed.as_nanos() % total.as_nanos()) as u64);
    for (frame, delay) in delays.iter().enumerate() {
        if into < *delay {
            return (frame, Some(*delay - into));
        }
        into -= *delay;
    }
    (0, Some(delays[0]))
}

thread_local! {
    /// The one wake-up each view waits on, at its earliest frame boundary. An earlier one
    /// replaces it, and dropping the replaced task cancels its timer.
    static FRAME_WAKEUPS: RefCell<HashMap<EntityId, (Instant, Task<()>)>> =
        RefCell::new(HashMap::new());
}

/// Redraws the painting view when its next animation frame is due: a timer, not
/// `request_animation_frame`, which would redraw the whole conversation at the display rate.
/// Once no animated picture is painted (scrolled away, window closed), no new wake-up follows.
fn wake_for_next_frame(due: Instant, window: &Window, cx: &App) {
    let view = window.current_view();
    let waiting =
        FRAME_WAKEUPS.with_borrow(|wakeups| wakeups.get(&view).is_some_and(|(at, _)| *at <= due));
    if waiting {
        return;
    }
    let after = due.saturating_duration_since(Instant::now());
    // Not tied to the window: a view shown in another window keeps animating if this one closes.
    let task = cx.spawn(async move |cx| {
        cx.background_executor().timer(after).await;
        let own = FRAME_WAKEUPS.with_borrow_mut(|wakeups| match wakeups.get(&view) {
            Some((at, _)) if *at == due => wakeups.remove(&view),
            _ => None,
        });
        // This task's own handle: let it go without cancelling the task that is running.
        if let Some((_, task)) = own {
            task.detach();
        }
        cx.update(|cx| cx.notify(view));
    });
    let replaced = FRAME_WAKEUPS.with_borrow_mut(|wakeups| wakeups.insert(view, (due, task)));
    drop(replaced);
}

/// How much larger an emoji glyph is drawn so one emoji is as wide as an inline image, from
/// the width of one emoji at text size. Never smaller: a heading's emoji keep their size.
fn emoji_scale(one_emoji_width: Pixels, side: Pixels) -> f32 {
    if one_emoji_width <= px(0.) {
        return 1.;
    }
    (side / one_emoji_width).max(1.)
}

/// Redraws each emoji glyph centred on its place in the text, scaled so one emoji is as wide
/// as an inline image (`INLINE_IMAGE_SIZE`, at most the line height). The scale comes from a
/// reference emoji, so a sequence the font draws as several glyphs grows wider, not smaller.
fn paint_emoji_glyphs(
    ranges: &[Range<usize>],
    family: &SharedString,
    text: &SharedString,
    layout: &TextLayout,
    window: &mut Window,
    cx: &mut App,
) {
    let line_height = layout.line_height();
    let style = window.text_style();
    let font_size = style.font_size.to_pixels(window.rem_size());
    let side = line_height.min(px(INLINE_IMAGE_SIZE));
    if ranges.is_empty() {
        return;
    }
    let run = |len| TextRun {
        len,
        font: Font {
            family: family.clone(),
            ..style.font()
        },
        color: style.color.opacity(1.),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    const REFERENCE: &str = "\u{1f600}";
    let reference =
        window
            .text_system()
            .shape_line(REFERENCE.into(), font_size, &[run(REFERENCE.len())], None);
    let scaled_size = font_size * emoji_scale(reference.width, side);
    for range in ranges {
        let Some(line) = range_lines(text, range.clone(), layout).into_iter().next() else {
            continue;
        };
        let emoji = SharedString::from(text[range.clone()].to_string());
        let shaped =
            window
                .text_system()
                .shape_line(emoji.clone(), scaled_size, &[run(emoji.len())], None);
        let center_x = line.left + (line.right - line.left) / 2.;
        let origin = point(center_x - shaped.width / 2., line.top);
        let _ = shaped.paint(origin, line_height, TextAlign::Left, None, window, cx);
    }
}

fn paint_pills(pills: &[Pill], text: &str, layout: &TextLayout, window: &mut Window) {
    let line_height = layout.line_height();
    for pill in pills {
        for line in range_lines(text, pill.range.clone(), layout) {
            let line = Bounds::from_corners(
                point(line.left - px(PILL_OUTSET), line.top + px(PILL_INSET_Y)),
                point(
                    line.right + px(PILL_OUTSET),
                    line.top + line_height - px(PILL_INSET_Y),
                ),
            );
            let (border_width, border_color) = match pill.border {
                Some(color) => (px(1.), color),
                None => (px(0.), transparent_black()),
            };
            window.paint_quad(quad(
                line,
                pill.radius,
                pill.fill,
                border_width,
                border_color,
                BorderStyle::Solid,
            ));
        }
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct PillLine {
    pub(super) left: Pixels,
    pub(super) right: Pixels,
    pub(super) top: Pixels,
}

pub(super) fn range_lines(text: &str, range: Range<usize>, layout: &TextLayout) -> Vec<PillLine> {
    match layout.reordered_bounds_for_range(range.clone()) {
        Some(stretches) => stretches
            .into_iter()
            .map(|bounds| PillLine {
                left: bounds.left(),
                right: bounds.right(),
                top: bounds.top(),
            })
            .collect(),
        None => pill_lines(
            text,
            range,
            |index| layout.row_left_for_index(index),
            |index| layout.position_for_index(index),
        ),
    }
}

fn range_areas(text: &str, range: Range<usize>, layout: &TextLayout) -> Vec<Bounds<Pixels>> {
    let height = layout.line_height();
    let lines = range_lines(text, range, layout).into_iter();
    lines
        .map(|line| {
            let end = point(line.right, line.top + height);
            Bounds::from_corners(point(line.left, line.top), end)
        })
        .collect()
}

fn pill_lines(
    text: &str,
    range: Range<usize>,
    row_left: impl Fn(usize) -> Option<Pixels>,
    position: impl Fn(usize) -> Option<Point<Pixels>>,
) -> Vec<PillLine> {
    let mut lines: Vec<PillLine> = Vec::new();
    let Some(slice) = text.get(range.clone()) else {
        return lines;
    };
    let mut before = position(range.start);
    for (offset, character) in slice.char_indices() {
        let after_index = range.start + offset + character.len_utf8();
        let after = position(after_index);
        let (Some(start), Some(end)) = (before, after) else {
            before = after;
            continue;
        };
        before = after;
        if character == '\n' {
            continue;
        }
        // gpui places a wrap-boundary index at the end of the previous line.
        let left = if start.y == end.y {
            start.x
        } else {
            row_left(after_index).unwrap_or(end.x)
        };
        let right = if character.is_whitespace() {
            left
        } else {
            end.x
        };
        match lines.last_mut() {
            Some(line) if line.top == end.y => line.right = right.max(line.right),
            _ => lines.push(PillLine {
                left,
                right,
                top: end.y,
            }),
        }
    }
    lines
}

fn link_at(
    layout: &TextLayout,
    links: &[(Range<usize>, String)],
    position: Point<Pixels>,
) -> Option<String> {
    let index = layout.index_for_position(position).ok()?;
    links
        .iter()
        .find(|(range, _)| range.contains(&index))
        .map(|(_, url)| url.clone())
}

fn selected_bounds(range: Range<usize>, layout: &TextLayout) -> Vec<Bounds<Pixels>> {
    layout
        .reordered_bounds_for_range(range.clone())
        .or_else(|| {
            let start = layout.position_for_index(range.start)?;
            let end = layout.position_for_index(range.end)?;
            Some(selection_quads(
                start,
                end,
                layout.bounds(),
                layout.line_height(),
            ))
        })
        .unwrap_or_default()
}

pub(super) fn horizontal_stretches(
    range: Range<usize>,
    layout: &TextLayout,
) -> Vec<(Pixels, Pixels)> {
    if let Some(stretches) = layout.reordered_bounds_for_range(range.clone()) {
        return stretches
            .into_iter()
            .map(|bounds| (bounds.left(), bounds.right()))
            .collect();
    }
    layout
        .position_for_index(range.start)
        .zip(layout.position_for_index(range.end))
        .map(|(start, end)| (start.x, end.x))
        .into_iter()
        .collect()
}

fn selection_quads(
    start: Point<Pixels>,
    end: Point<Pixels>,
    bounds: Bounds<Pixels>,
    line_height: Pixels,
) -> Vec<Bounds<Pixels>> {
    if start.y == end.y {
        return vec![Bounds::from_corners(
            start,
            point(end.x, end.y + line_height),
        )];
    }
    let mut quads = vec![Bounds::from_corners(
        start,
        point(bounds.right(), start.y + line_height),
    )];
    if end.y > start.y + line_height {
        quads.push(Bounds::from_corners(
            point(bounds.left(), start.y + line_height),
            point(bounds.right(), end.y),
        ));
    }
    quads.push(Bounds::from_corners(
        point(bounds.left(), end.y),
        point(end.x, end.y + line_height),
    ));
    quads
}

impl IntoElement for SelectableRichText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for SelectableRichText {
    type RequestLayoutState = Participant;
    type PrepaintState = (
        Hitbox,
        Option<LinkTooltip>,
        Option<LinkContextMenu>,
        LinkControls,
    );

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let participant = Participant::retained(global_id, &self.text, window, cx);
        let (layout_id, ()) = self
            .styled_text
            .request_layout(global_id, inspector_id, window, cx);
        (layout_id, participant)
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        participant: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let handle = &participant.handle;
        window.with_text_style(self.direction_alignment(window), |window| {
            self.styled_text
                .prepaint(global_id, inspector_id, bounds, &mut (), window, cx);
        });
        let slop = Edges {
            left: px(HIT_SLOP),
            right: px(HIT_SLOP),
            ..Default::default()
        };
        let hitbox = window.insert_hitbox(bounds.extend(slop), HitboxBehavior::Normal);
        let registration = TextSelectionRegistration::new(hitbox.clone(), bounds)
            .with_text_bounds(vec![bounds])
            .with_rendered_element(handle, window, cx);
        handle.register(registration, window, cx);
        let has_links = !self.links.is_empty();
        let menu = LinkContextMenu::prepaint(global_id, has_links, window, cx);
        let menu_open = menu.as_ref().is_some_and(LinkContextMenu::is_open);
        let tooltip = LinkTooltip::prepaint(global_id, has_links && !menu_open, window);
        let layout = self.styled_text.layout();
        let parts_of = |range: &Range<usize>| range_areas(&self.text, range.clone(), layout);
        let controls = LinkControls::prepaint(&self.spoken_links, parts_of, window, cx);
        (hitbox, tooltip, menu, controls)
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        participant: &mut Self::RequestLayoutState,
        (hitbox, tooltip, menu, controls): &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let layout = self.styled_text.layout().clone();
        let projection = participant.handle.update_runs(
            &[TextSelectionRun::new(
                self.text.clone(),
                layout.clone(),
                bounds,
            )],
            cx,
        );
        paint_pills(&self.pills, &self.text, &layout, window);
        let color = Theme::global(cx).tokens.colors.selection;
        let content_end = self.text.trim_end_matches(TIME_ROOM).len();
        let mut copied = String::new();
        let mut rich = RichText::new(&self.text, &self.styles, &self.links);
        for range in projection.ranges().iter().flatten() {
            let end_index = range.end.min(content_end);
            if end_index <= range.start {
                continue;
            }
            copied.push_str(
                &self.text[range.start..end_index]
                    .replace(CODE_PADDING, "")
                    .replace(EMOJI_PLACEHOLDER, ""),
            );
            rich.push(range.start..end_index);
            for quad in selected_bounds(range.start..end_index, &layout) {
                window.paint_quad(fill(quad, color));
            }
        }
        *participant.copied.borrow_mut() = copied;
        *participant.rich.borrow_mut() = rich.finish();
        window.with_text_style(self.direction_alignment(window), |window| {
            self.styled_text.paint(
                global_id,
                inspector_id,
                bounds,
                &mut (),
                &mut (),
                window,
                cx,
            );
        });
        let pictured = paint_inline_images(&self.inline_images, &self.text, &layout, window, cx);
        // An emoji with a bundled picture is drawn from the font only until the picture loads.
        let glyphs: Vec<_> = self
            .emoji_glyphs
            .iter()
            .filter(|range| !pictured.contains(range))
            .cloned()
            .collect();
        paint_emoji_glyphs(
            &glyphs,
            &SharedString::from(crate::theme::EMOJI_FONT_FAMILY),
            &self.text,
            &layout,
            window,
            cx,
        );

        let hovered_link = hitbox.is_hovered(window)
            && link_at(&layout, &self.links, window.mouse_position()).is_some();
        let cursor = if hovered_link {
            CursorStyle::PointingHand
        } else {
            CursorStyle::IBeam
        };
        window.set_cursor_style(cursor, hitbox);
        // gpui-base updates the selection on drag without notifying a view, so nothing redraws.
        window.on_mouse_event(|event: &MouseMoveEvent, phase, window, _| {
            if phase.bubble() && event.pressed_button == Some(MouseButton::Left) {
                window.refresh();
            }
        });
        if self.links.is_empty() {
            return;
        }
        controls.paint(window, cx);
        let links = Rc::new(std::mem::take(&mut self.links));
        let url_at = move |position| link_at(&layout, &links, position);
        if let Some(tooltip) = tooltip {
            tooltip.paint(hitbox, url_at.clone(), window);
        }
        let left_pressed = menu.as_ref().map(|menu| menu.left_pressed());
        if let Some(menu) = menu {
            menu.paint(hitbox, url_at.clone(), window, cx);
        }
        let hover_hitbox = hitbox.clone();
        let hover_url = url_at.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
            let over_link = hover_hitbox.is_hovered(window) && hover_url(event.position).is_some();
            if phase.bubble() && over_link != hovered_link {
                window.refresh();
            }
        });
        let hitbox = hitbox.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if !phase.bubble() || event.button != MouseButton::Left {
                return;
            }
            let pressed_here = left_pressed
                .as_ref()
                .is_none_or(|pressed| pressed.replace(false));
            if !pressed_here || !hitbox.is_hovered(window) {
                return;
            }
            if !TextSelection::selected_text(window, cx).is_empty() {
                return;
            }
            if let Some(url) = url_at(event.position)
                && !open_profile_link(&url, event.position, cx)
            {
                open_link(&url, cx);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::base::TextSelection;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AnyView, AnyWindowHandle, AppContext as _, Bounds, Context, Entity, FontWeight,
        HighlightStyle, InteractiveElement as _, IntoElement, Modifiers, MouseButton,
        ParentElement as _, Point, Render, ScrollHandle, StatefulInteractiveElement as _,
        StyleRefinement, Styled as _, TestAppContext, TextAlign, VisualTestContext, Window,
        WindowBounds, WindowOptions, div, point, px, size,
    };

    use teams_core::Align;

    use super::{PillLine, SelectableRichText, pill_lines, played_delay, shown_frame};
    use crate::render::blocks::{Inline, Script, Segment, StyleFlags};
    use crate::render::{Block, TableCell, render_blocks};
    use std::time::Duration;

    #[test]
    fn an_animated_inline_picture_loops_through_its_frames() {
        let ms = Duration::from_millis;
        let delays = [ms(100), ms(50), ms(200)];
        assert_eq!(shown_frame(&delays, ms(0)), (0, Some(ms(100))));
        assert_eq!(shown_frame(&delays, ms(120)), (1, Some(ms(30))));
        assert_eq!(shown_frame(&delays, ms(150)), (2, Some(ms(200))));
        assert_eq!(shown_frame(&delays, ms(350 + 40)), (0, Some(ms(60))));
        assert_eq!(shown_frame(&[ms(100)], ms(500)), (0, None));
        assert_eq!(shown_frame(&[], ms(500)), (0, None));
    }

    #[test]
    fn a_gif_frame_without_a_real_delay_plays_as_browsers_play_it() {
        assert_eq!(played_delay(Duration::ZERO), Duration::from_millis(100));
        assert_eq!(
            played_delay(Duration::from_millis(10)),
            Duration::from_millis(100)
        );
        assert_eq!(
            played_delay(Duration::from_millis(20)),
            Duration::from_millis(20)
        );
    }

    const TEXT: &str = "plain bold link";

    struct Message {
        align: TextAlign,
    }

    impl Render for Message {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let bold = HighlightStyle {
                font_weight: Some(FontWeight::BOLD),
                ..Default::default()
            };
            div().w(px(400.)).text_align(self.align).child(
                SelectableRichText::new("message", TEXT, vec![(6..10, bold)])
                    .links(vec![(11..15, "https://example.com".to_owned())]),
            )
        }
    }

    fn mount(cx: &mut TestAppContext) -> AnyWindowHandle {
        mount_aligned(TextAlign::Left, cx)
    }

    fn mount_aligned(align: TextAlign, cx: &mut TestAppContext) -> AnyWindowHandle {
        cx.update(gpui_kit::init);
        cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: Point::default(),
                    size: size(px(400.), px(100.)),
                })),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| Message { align }))
                .expect("open test window")
                .0
        })
    }

    /// One line in a box that clips, as in a card, inside a chat that scrolls.
    struct CardLine(ScrollHandle);

    impl Render for CardLine {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let line = SelectableRichText::new("line", TEXT, Vec::new());
            div()
                .id("chat")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&self.0)
                .child(div().h(px(100.)))
                .child(div().overflow_hidden().child(line))
                .child(div().h(px(1000.)))
        }
    }

    #[gpui_kit::test]
    fn selecting_in_a_card_scrolls_only_at_the_edge_of_the_chat(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let scroll = ScrollHandle::new();
        let handle = cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: Point::default(),
                    size: size(px(400.), px(300.)),
                })),
                ..Default::default()
            };
            let scroll = scroll.clone();
            gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| CardLine(scroll)))
                .expect("open test window")
                .0
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let scrolled_with_the_mouse_at = |y: f32, visual: &mut VisualTestContext| {
            let to = point(px(60.), px(y));
            visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            visual.executor().advance_clock(Duration::from_millis(100));
            visual.run_until_parked();
            scroll.offset().y
        };
        let start = point(px(2.), px(108.));
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        assert_eq!(scrolled_with_the_mouse_at(109., &mut visual), px(0.));
        assert_eq!(scrolled_with_the_mouse_at(200., &mut visual), px(0.));
        assert!(scrolled_with_the_mouse_at(298., &mut visual) < px(0.));
    }

    #[test]
    fn emoji_grow_to_picture_size_and_never_shrink() {
        use super::emoji_scale;
        use gpui_kit::px;
        assert_eq!(emoji_scale(px(16.), px(20.)), 1.25);
        assert_eq!(emoji_scale(px(23.), px(20.)), 1.);
        assert_eq!(emoji_scale(px(0.), px(20.)), 1.);
    }
    #[gpui_kit::test]
    fn drag_selects_styled_text_for_copy(cx: &mut TestAppContext) {
        let handle = mount(cx);
        let selected = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.drag(point(px(1.), px(8.)), point(px(399.), px(8.)), cx);
                window.render_frame(cx);
                TextSelection::selected_text(window, cx)
            })
            .unwrap();
        assert_eq!(selected, TEXT);
        assert_eq!(cx.opened_url(), None);
    }

    /// Chat messages one below the other, each drawn the way the chat draws its text.
    struct Messages(Vec<Vec<Block>>);

    impl Render for Messages {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let messages = self.0.iter().enumerate().map(|(index, blocks)| {
                render_blocks(blocks, &format!("message-{index}"), false, cx)
            });
            div().flex().flex_col().w(px(400.)).children(messages)
        }
    }

    /// The messages in a cached view, as the shell shows a conversation.
    struct Shell(Entity<Messages>);

    impl Render for Shell {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let messages = AnyView::from(self.0.clone());
            div()
                .size_full()
                .child(messages.cached(StyleRefinement::default().size_full()))
        }
    }

    /// What a drag from the first message to below the last one copies, and the same drag upwards.
    /// Each drag gets a fresh window, because the order was random per window. It is copied again
    /// after a frame that replays the messages instead of drawing them.
    fn copies_of_a_drag_over(messages: &[Vec<Block>], cx: &mut TestAppContext) -> Vec<String> {
        let (top, bottom) = (point(px(1.), px(1.)), point(px(399.), px(599.)));
        let mut copies = Vec::new();
        for (from, to) in [(top, bottom), (bottom, top)] {
            let (handle, shell) = cx.update(|cx| {
                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Point::default(),
                        size: size(px(400.), px(600.)),
                    })),
                    ..Default::default()
                };
                let messages = cx.new(|_| Messages(messages.to_vec()));
                let shell = cx.new(|_| Shell(messages));
                let window = gpui_kit::open_window(options, cx, |_, _| shell.clone());
                (window.expect("open test window").0, shell)
            });
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.drag(from, to, cx);
                window.render_frame(cx);
                copies.push(TextSelection::selected_text(window, cx));
            })
            .unwrap();
            shell.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| {
                copies.push(TextSelection::selected_text(window, cx));
                window.remove_window();
            })
            .unwrap();
        }
        copies
    }

    const FRESH_WINDOWS: usize = 20;

    #[gpui_kit::test]
    fn copied_messages_keep_the_chat_order(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let paragraph = |text: &str| vec![Block::Paragraph(Inline::plain(text))];
        let messages = ["first", "second", "third"].map(paragraph);
        for _ in 0..FRESH_WINDOWS {
            for copied in copies_of_a_drag_over(&messages, cx) {
                assert_eq!(copied, "first\nsecond\nthird");
            }
        }
    }

    #[gpui_kit::test]
    fn copied_blocks_keep_their_order_inside_a_message(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let paragraph = |text: &str| Block::Paragraph(Inline::plain(text));
        let raised = |text: &str| {
            Block::Paragraph(Inline {
                text: text.to_owned(),
                segments: vec![Segment {
                    range: 0..text.len(),
                    style: StyleFlags {
                        script: Some(Script::Super),
                        ..Default::default()
                    },
                    link: None,
                    emoji: None,
                }],
            })
        };
        let cell = |text: &str| TableCell {
            place: Default::default(),
            inline: Inline::plain(text),
            images: Vec::new(),
            align: Align::default(),
        };
        let messages = [
            vec![paragraph("before")],
            vec![
                Block::Quote(vec![paragraph("quote"), raised("raised quote")]),
                raised("raised"),
                Block::List {
                    ordered: false,
                    start: 1,
                    items: vec![vec![paragraph("one")], vec![paragraph("two")]],
                },
                Block::Code {
                    language: None,
                    code: "code".to_owned(),
                },
                Block::CodeLine {
                    code: "code line".to_owned(),
                },
                Block::Table {
                    header: true,
                    rows: vec![vec![cell("a1"), cell("b1")], vec![cell("a2"), cell("b2")]],
                },
            ],
        ];
        let expected = [
            "before",
            "quote",
            "raised quote",
            "raised",
            "one",
            "two",
            "code",
            "code line",
            "a1",
            "b1",
            "a2",
            "b2",
        ]
        .join("\n");
        for _ in 0..FRESH_WINDOWS {
            for copied in copies_of_a_drag_over(&messages, cx) {
                assert_eq!(copied, expected);
            }
        }
    }

    #[gpui_kit::test]
    fn click_on_a_link_opens_it_but_plain_text_does_not(cx: &mut TestAppContext) {
        let handle = mount(cx);
        let click = |x: f32, cx: &mut TestAppContext| {
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.drag(point(px(x), px(8.)), point(px(x), px(8.)), cx);
            })
            .unwrap();
        };
        click(2., cx);
        assert_eq!(cx.opened_url(), None);
        let link_x = (40..400).map(|x| x as f32).find(|x| {
            click(*x, cx);
            cx.opened_url().is_some()
        });
        assert!(link_x.is_some());
        assert_eq!(cx.opened_url().as_deref(), Some("https://example.com/"));
    }

    #[gpui_kit::test]
    fn a_link_in_right_aligned_text_opens_where_it_is_drawn(cx: &mut TestAppContext) {
        let handle = mount_aligned(TextAlign::Right, cx);
        let click = |x: f32, cx: &mut TestAppContext| {
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.drag(point(px(x), px(8.)), point(px(x), px(8.)), cx);
            })
            .unwrap();
        };
        for empty_x in (2..200).step_by(6) {
            click(empty_x as f32, cx);
        }
        assert_eq!(cx.opened_url(), None);
        click(395., cx);
        assert_eq!(cx.opened_url().as_deref(), Some("https://example.com/"));
    }

    #[test]
    fn pill_wrapped_whole_onto_next_line_paints_only_there() {
        let text = "the code";
        let position = |index: usize| {
            Some(if index <= 4 {
                point(px(index as f32 * 10.), px(0.))
            } else {
                point(px((index - 4) as f32 * 10.), px(20.))
            })
        };
        assert_eq!(
            pill_lines(text, 4..8, |_| Some(px(0.)), position),
            vec![PillLine {
                left: px(0.),
                right: px(40.),
                top: px(20.),
            }]
        );
    }

    #[test]
    fn pill_split_by_a_wrap_paints_one_piece_per_line_without_the_trailing_space() {
        let text = "ab cd";
        let position = |index: usize| {
            Some(if index <= 3 {
                point(px(index as f32 * 10.), px(0.))
            } else {
                point(px((index - 3) as f32 * 10.), px(20.))
            })
        };
        assert_eq!(
            pill_lines(text, 0..5, |_| Some(px(0.)), position),
            vec![
                PillLine {
                    left: px(0.),
                    right: px(20.),
                    top: px(0.),
                },
                PillLine {
                    left: px(0.),
                    right: px(20.),
                    top: px(20.),
                },
            ]
        );
    }
}
