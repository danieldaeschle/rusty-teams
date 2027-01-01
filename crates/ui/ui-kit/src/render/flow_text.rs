use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::base::{TextSelection, TextSelectionRegistration, TextSelectionRun, Theme};
use gpui_kit::*;

use super::blocks::CODE_PADDING;
use super::hooks::open_profile_link;
use super::link_menu::LinkContextMenu;
use super::link_tooltip::LinkTooltip;
use super::rich_copy::RichText;
use super::selectable::{
    HIT_SLOP, PILL_INSET_Y, PILL_OUTSET, Participant, Pill, TIME_ROOM, horizontal_stretches,
};
use super::spoken_links::{LinkControls, SpokenLink, TextLinks};

const WRAP_TOLERANCE: f32 = 0.5;
const TEXT_EDGE_TOLERANCE: f32 = 1.;

#[derive(Clone)]
pub struct FlowSegment {
    pub range: Range<usize>,
    pub highlight: HighlightStyle,
    pub family: Option<SharedString>,
    pub scale: f32,
    pub raise: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Measured {
    width: Pixels,
    baseline: Pixels,
}

#[derive(Debug, Clone, PartialEq)]
struct Piece {
    range: Range<usize>,
    scale: f32,
    raise: f32,
    width: Pixels,
    baseline: Pixels,
    height: Pixels,
}

#[derive(Debug, Clone, PartialEq)]
struct Fragment {
    range: Range<usize>,
    scale: f32,
    origin: Point<Pixels>,
    size: Size<Pixels>,
    line: usize,
}

#[derive(Debug, Clone, PartialEq)]
struct Line {
    top: Pixels,
    height: Pixels,
}

#[derive(Debug, Clone, PartialEq, Default)]
struct FlowLayout {
    fragments: Vec<Fragment>,
    lines: Vec<Line>,
    size: Size<Pixels>,
    wrap_width: Option<Pixels>,
}

#[derive(Clone)]
struct Typography {
    style: TextStyle,
    font_size: Pixels,
    line_height: Pixels,
    rem_size: Pixels,
}

impl Typography {
    fn capture(window: &Window) -> Typography {
        let style = window.text_style();
        let rem_size = window.rem_size();
        Typography {
            font_size: style.font_size.to_pixels(rem_size),
            line_height: style.line_height.to_pixels(style.font_size, rem_size),
            rem_size,
            style,
        }
    }
}

struct Atom {
    word: Range<usize>,
    space: Range<usize>,
}

fn hard_lines(text: &str) -> Vec<Range<usize>> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (newline, _) in text.match_indices('\n') {
        lines.push(start..newline);
        start = newline + 1;
    }
    lines.push(start..text.len());
    lines
}

fn atoms(text: &str, line: Range<usize>) -> Vec<Atom> {
    let mut atoms = Vec::new();
    let mut index = line.start;
    while index < line.end {
        let word_end = text[index..line.end]
            .find(' ')
            .map_or(line.end, |offset| index + offset);
        let space_end = word_end
            + text[word_end..line.end]
                .bytes()
                .take_while(|byte| *byte == b' ')
                .count();
        atoms.push(Atom {
            word: index..word_end,
            space: word_end..space_end,
        });
        index = space_end;
    }
    atoms
}

fn style_spans(segments: &[FlowSegment], range: &Range<usize>) -> Vec<(Range<usize>, f32, f32)> {
    let mut spans: Vec<(Range<usize>, f32, f32)> = Vec::new();
    for segment in segments {
        let start = segment.range.start.max(range.start);
        let end = segment.range.end.min(range.end);
        if start >= end {
            continue;
        }
        match spans.last_mut() {
            Some((last, scale, raise))
                if *scale == segment.scale && *raise == segment.raise && last.end == start =>
            {
                last.end = end;
            }
            _ => spans.push((start..end, segment.scale, segment.raise)),
        }
    }
    spans
}

fn build_lines(
    text: &str,
    segments: &[FlowSegment],
    wrap_width: Option<Pixels>,
    base_line_height: Pixels,
    measure: &mut impl FnMut(&Range<usize>, f32) -> Measured,
) -> Vec<Vec<Piece>> {
    let mut pieces_of = |range: &Range<usize>| -> Vec<Piece> {
        style_spans(segments, range)
            .into_iter()
            .map(|(range, scale, raise)| {
                let measured = measure(&range, scale);
                Piece {
                    range,
                    scale,
                    raise,
                    width: measured.width,
                    baseline: measured.baseline,
                    height: base_line_height * scale,
                }
            })
            .collect()
    };
    let mut lines = Vec::new();
    for hard_line in hard_lines(text) {
        let mut line: Vec<Piece> = Vec::new();
        let mut width = Pixels::ZERO;
        for atom in atoms(text, hard_line) {
            let word = pieces_of(&atom.word);
            let space = pieces_of(&atom.space);
            let word_width: Pixels = word.iter().map(|piece| piece.width).sum();
            let space_width: Pixels = space.iter().map(|piece| piece.width).sum();
            let overflows =
                wrap_width.is_some_and(|limit| width + word_width > limit + px(WRAP_TOLERANCE));
            if overflows && !line.is_empty() {
                lines.push(std::mem::take(&mut line));
                width = Pixels::ZERO;
            }
            match wrap_width {
                // A link or a rule wider than the line breaks between characters, as a browser
                // breaks it with overflow-wrap.
                Some(limit) if word_width > limit + px(WRAP_TOLERANCE) => {
                    let mut start = atom.word.start;
                    while start < atom.word.end {
                        let rest = start..atom.word.end;
                        let end = longest_fit(text, rest, limit - width, &mut pieces_of);
                        let piece = pieces_of(&(start..end));
                        width += piece.iter().map(|piece| piece.width).sum::<Pixels>();
                        line.extend(piece);
                        if end < atom.word.end {
                            lines.push(std::mem::take(&mut line));
                            width = Pixels::ZERO;
                        }
                        start = end;
                    }
                }
                _ => {
                    line.extend(word);
                    width += word_width;
                }
            }
            line.extend(space);
            width += space_width;
        }
        lines.push(line);
    }
    lines
}

/// The end of the longest run from `range.start` that fits `room`, at least one grapheme, so an
/// emoji sequence or a letter with its accent is never split across lines.
fn longest_fit(
    text: &str,
    range: Range<usize>,
    room: Pixels,
    pieces_of: &mut impl FnMut(&Range<usize>) -> Vec<Piece>,
) -> usize {
    use unicode_segmentation::UnicodeSegmentation as _;
    let ends: Vec<usize> = text[range.clone()]
        .grapheme_indices(true)
        .skip(1)
        .map(|(offset, _)| range.start + offset)
        .chain(std::iter::once(range.end))
        .collect();
    let fits = |end: usize, pieces_of: &mut dyn FnMut(&Range<usize>) -> Vec<Piece>| {
        let width: Pixels = pieces_of(&(range.start..end))
            .iter()
            .map(|piece| piece.width)
            .sum();
        width <= room + px(WRAP_TOLERANCE)
    };
    let (mut low, mut high) = (0, ends.len() - 1);
    while low < high {
        let middle = (low + high).div_ceil(2);
        if fits(ends[middle], pieces_of) {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    ends[low]
}

fn place(
    lines: Vec<Vec<Piece>>,
    base: Measured,
    base_line_height: Pixels,
    base_font_size: Pixels,
    wrap_width: Option<Pixels>,
) -> FlowLayout {
    let mut layout = FlowLayout {
        wrap_width,
        ..FlowLayout::default()
    };
    let mut top = Pixels::ZERO;
    for (line_index, pieces) in lines.into_iter().enumerate() {
        let mut ascent = base.baseline;
        let mut descent = base_line_height - base.baseline;
        for piece in &pieces {
            let raise = base_font_size * piece.raise;
            ascent = ascent.max(piece.baseline + raise);
            descent = descent.max(piece.height - piece.baseline - raise);
        }
        let mut x = Pixels::ZERO;
        let mut fragments: Vec<(Fragment, f32)> = Vec::new();
        for piece in pieces {
            let raise = base_font_size * piece.raise;
            match fragments.last_mut() {
                Some((fragment, last_raise))
                    if fragment.scale == piece.scale
                        && *last_raise == piece.raise
                        && fragment.range.end == piece.range.start =>
                {
                    fragment.range.end = piece.range.end;
                    fragment.size.width += piece.width;
                }
                _ => fragments.push((
                    Fragment {
                        range: piece.range.clone(),
                        scale: piece.scale,
                        origin: point(x, top + ascent - piece.baseline - raise),
                        size: size(piece.width, piece.height),
                        line: line_index,
                    },
                    piece.raise,
                )),
            }
            x += piece.width;
        }
        layout.size.width = layout.size.width.max(x);
        layout.lines.push(Line {
            top,
            height: ascent + descent,
        });
        layout
            .fragments
            .extend(fragments.into_iter().map(|(fragment, _)| fragment));
        top += ascent + descent;
    }
    layout.size.height = top;
    if let Some(limit) = wrap_width {
        layout.size.width = layout.size.width.min(limit);
    }
    layout
}

fn text_runs(style: &TextStyle, segments: &[FlowSegment], range: &Range<usize>) -> Vec<TextRun> {
    let mut runs = Vec::new();
    let mut covered = range.start;
    for segment in segments {
        let start = segment.range.start.max(range.start);
        let end = segment.range.end.min(range.end);
        if start >= end {
            continue;
        }
        if covered < start {
            runs.push(style.clone().to_run(start - covered));
        }
        let mut run = style
            .clone()
            .highlight(segment.highlight)
            .to_run(end - start);
        if let Some(family) = &segment.family {
            run.font.family = family.clone();
        }
        runs.push(run);
        covered = end;
    }
    if covered < range.end {
        runs.push(style.clone().to_run(range.end - covered));
    }
    runs
}

fn compute_layout(
    text: &str,
    segments: &[FlowSegment],
    typography: &Typography,
    wrap_width: Option<Pixels>,
    window: &mut Window,
) -> FlowLayout {
    let mut measure = |range: &Range<usize>, scale: f32| {
        let runs = text_runs(&typography.style, segments, range);
        let line = window.text_system().shape_line_by_hash(
            text_hash(&text[range.clone()]),
            range.end - range.start,
            typography.font_size * scale,
            &runs,
            None,
            || SharedString::from(text[range.clone()].to_owned()),
        );
        let height = typography.line_height * scale;
        Measured {
            width: line.width(),
            baseline: (height - line.ascent - line.descent) / 2. + line.ascent,
        }
    };
    let strut = {
        let runs = vec![typography.style.clone().to_run(1)];
        let line = window.text_system().shape_line_by_hash(
            text_hash(" "),
            1,
            typography.font_size,
            &runs,
            None,
            || " ".into(),
        );
        Measured {
            width: Pixels::ZERO,
            baseline: (typography.line_height - line.ascent - line.descent) / 2. + line.ascent,
        }
    };
    let lines = build_lines(
        text,
        segments,
        wrap_width,
        typography.line_height,
        &mut measure,
    );
    place(
        lines,
        strut,
        typography.line_height,
        typography.font_size,
        wrap_width,
    )
}

const LAYOUT_CACHE: usize = 64;

thread_local! {
    static LAYOUTS: RefCell<(HashMap<u64, Rc<FlowLayout>>, VecDeque<u64>)> =
        RefCell::new((HashMap::new(), VecDeque::new()));
}

fn text_hash(text: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn pixel_bits(pixels: Pixels) -> u32 {
    f32::from(pixels).to_bits()
}

fn layout_key(
    text: &str,
    segments: &[FlowSegment],
    typography: &Typography,
    wrap_width: Option<Pixels>,
) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    wrap_width.map(pixel_bits).hash(&mut hasher);
    pixel_bits(typography.font_size).hash(&mut hasher);
    pixel_bits(typography.line_height).hash(&mut hasher);
    pixel_bits(typography.rem_size).hash(&mut hasher);
    typography.style.font_weight.0.to_bits().hash(&mut hasher);
    typography.style.font_family.hash(&mut hasher);
    for segment in segments {
        segment.range.hash(&mut hasher);
        segment.scale.to_bits().hash(&mut hasher);
        segment.raise.to_bits().hash(&mut hasher);
        segment.family.hash(&mut hasher);
        segment.highlight.hash(&mut hasher);
    }
    hasher.finish()
}

fn cached_layout(
    text: &str,
    segments: &[FlowSegment],
    typography: &Typography,
    wrap_width: Option<Pixels>,
    window: &mut Window,
) -> Rc<FlowLayout> {
    let key = layout_key(text, segments, typography, wrap_width);
    if let Some(hit) = LAYOUTS.with(|cache| cache.borrow().0.get(&key).cloned()) {
        return hit;
    }
    let layout = Rc::new(compute_layout(
        text, segments, typography, wrap_width, window,
    ));
    LAYOUTS.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.0.insert(key, layout.clone());
        cache.1.push_back(key);
        while cache.1.len() > LAYOUT_CACHE {
            if let Some(old) = cache.1.pop_front() {
                cache.0.remove(&old);
            }
        }
    });
    layout
}

pub struct FlowText {
    id: ElementId,
    text: SharedString,
    segments: Vec<FlowSegment>,
    links: Vec<(Range<usize>, String)>,
    spoken_links: TextLinks,
    pills: Vec<Pill>,
}

impl FlowText {
    pub fn new(
        id: impl Into<ElementId>,
        text: impl Into<SharedString>,
        segments: Vec<FlowSegment>,
    ) -> Self {
        FlowText {
            id: id.into(),
            text: text.into(),
            segments,
            links: Vec::new(),
            spoken_links: TextLinks::default(),
            pills: Vec::new(),
        }
    }

    pub fn links(mut self, links: Vec<(Range<usize>, String)>) -> Self {
        self.links = links;
        self
    }

    pub(super) fn spoken_links(mut self, links: Vec<SpokenLink>) -> Self {
        self.spoken_links = TextLinks::of(links);
        self
    }

    pub fn pills(mut self, pills: Vec<Pill>) -> Self {
        self.pills = pills;
        self
    }
}

pub struct FlowRequest {
    participant: Participant,
    typography: Typography,
    measured: Rc<RefCell<Option<Rc<FlowLayout>>>>,
}

struct PaintedFragment {
    element: AnyElement,
    layout: TextLayout,
    fragment: Fragment,
    bounds: Bounds<Pixels>,
    band: Bounds<Pixels>,
}

pub struct FlowPrepaint {
    hitbox: Hitbox,
    link_controls: LinkControls,
    fragments: Vec<PaintedFragment>,
    lines: Vec<Line>,
    tooltip: Option<LinkTooltip>,
    menu: Option<LinkContextMenu>,
}

impl IntoElement for FlowText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl FlowText {
    fn fragment_text(&self, fragment: &Fragment) -> SharedString {
        SharedString::from(self.text[fragment.range.clone()].to_owned())
    }

    fn fragment_styled_text(&self, fragment: &Fragment) -> StyledText {
        let mut highlights = Vec::new();
        let mut families = Vec::new();
        for segment in &self.segments {
            let start = segment.range.start.max(fragment.range.start);
            let end = segment.range.end.min(fragment.range.end);
            if start >= end {
                continue;
            }
            let local = start - fragment.range.start..end - fragment.range.start;
            // gpui applies a font override only to a run that lies inside it: a piece with its
            // own font gets a run of its own.
            if segment.highlight != HighlightStyle::default() || segment.family.is_some() {
                highlights.push((local.clone(), segment.highlight));
            }
            if let Some(family) = &segment.family {
                families.push((local, family.clone()));
            }
        }
        let styled = StyledText::new(self.fragment_text(fragment)).with_highlights(highlights);
        if families.is_empty() {
            styled
        } else {
            styled.with_font_family_overrides(families)
        }
    }

    fn lay_out_fragment(
        &self,
        fragment: &Fragment,
        area: Bounds<Pixels>,
        typography: &Typography,
        window: &mut Window,
        cx: &mut App,
    ) -> (AnyElement, TextLayout) {
        let styled = self.fragment_styled_text(fragment);
        let text_layout = styled.layout().clone();
        let mut element = styled.into_any_element();
        let mut style = typography.style.clone();
        style.font_size = (typography.font_size * fragment.scale).into();
        style.line_height = area.size.height.into();
        style.white_space = WhiteSpace::Nowrap;
        window.with_rem_size(Some(typography.rem_size), |window| {
            window.with_text_style(Some(style.subtract(&Default::default())), |window| {
                element.prepaint_as_root(
                    area.origin,
                    size(
                        AvailableSpace::Definite(area.size.width),
                        AvailableSpace::Definite(area.size.height),
                    ),
                    window,
                    cx,
                );
            });
        });
        (element, text_layout)
    }

    fn link_at(
        prepaint: &[PaintedFragment],
        links: &[(Range<usize>, String)],
        position: Point<Pixels>,
    ) -> Option<String> {
        prepaint.iter().find_map(|painted| {
            let index = painted.layout.index_for_position(position).ok()?;
            let global = painted.fragment.range.start + index;
            links
                .iter()
                .find(|(range, _)| range.contains(&global))
                .map(|(_, url)| url.clone())
        })
    }

    fn range_areas(fragments: &[PaintedFragment], range: &Range<usize>) -> Vec<Bounds<Pixels>> {
        let mut areas = Vec::new();
        for painted in fragments {
            let offset = painted.fragment.range.start;
            let start = range.start.max(offset);
            let end = range.end.min(painted.fragment.range.end);
            if start >= end {
                continue;
            }
            let (top, bottom) = (painted.bounds.top(), painted.bounds.bottom());
            let stretches = horizontal_stretches(start - offset..end - offset, &painted.layout);
            areas.extend(
                stretches
                    .into_iter()
                    .map(|(from, to)| Bounds::from_corners(point(from, top), point(to, bottom))),
            );
        }
        areas
    }

    fn paint_pills(&self, prepaint: &[PaintedFragment], window: &mut Window) {
        for pill in &self.pills {
            for painted in prepaint {
                let start = pill.range.start.max(painted.fragment.range.start);
                let end = pill.range.end.min(painted.fragment.range.end);
                if start >= end {
                    continue;
                }
                let offset = painted.fragment.range.start;
                let stretches = horizontal_stretches(start - offset..end - offset, &painted.layout);
                let last = stretches.len().saturating_sub(1);
                let (border_width, border_color) = match pill.border {
                    Some(color) => (px(1.), color),
                    None => (px(0.), transparent_black()),
                };
                for (index, (from, to)) in stretches.into_iter().enumerate() {
                    let left = if index == 0 && start == pill.range.start {
                        from - px(PILL_OUTSET)
                    } else {
                        from
                    };
                    let right = if index == last && end == pill.range.end {
                        to + px(PILL_OUTSET)
                    } else {
                        to
                    };
                    let area = Bounds::from_corners(
                        point(left, painted.bounds.top() + px(PILL_INSET_Y)),
                        point(right, painted.bounds.bottom() - px(PILL_INSET_Y)),
                    );
                    window.paint_quad(quad(
                        area,
                        pill.radius,
                        pill.fill,
                        border_width,
                        border_color,
                        BorderStyle::Solid,
                    ));
                }
            }
        }
    }
}

fn extend_to_line_end(
    stretches: &mut Vec<(Pixels, Pixels)>,
    text_right: Pixels,
    line_right: Pixels,
) {
    match stretches.last_mut() {
        Some((_, right)) if *right + px(TEXT_EDGE_TOLERANCE) >= text_right => *right = line_right,
        _ => stretches.push((text_right, line_right)),
    }
}

impl Element for FlowText {
    type RequestLayoutState = FlowRequest;
    type PrepaintState = FlowPrepaint;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let participant = Participant::retained(global_id, &self.text, window, cx);
        let typography = Typography::capture(window);
        let measured: Rc<RefCell<Option<Rc<FlowLayout>>>> = Rc::default();
        let text = self.text.clone();
        let segments = self.segments.clone();
        let layout_id = window.request_measured_layout(Default::default(), {
            let typography = typography.clone();
            let measured = measured.clone();
            move |known_dimensions, available_space, window, _| {
                let wrap_width = known_dimensions.width.or(match available_space.width {
                    AvailableSpace::Definite(width) => Some(width),
                    _ => None,
                });
                let layout = cached_layout(&text, &segments, &typography, wrap_width, window);
                let size = layout.size;
                *measured.borrow_mut() = Some(layout);
                size
            }
        });
        (
            layout_id,
            FlowRequest {
                participant,
                typography,
                measured,
            },
        )
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let typography = request.typography.clone();
        let measured = request.measured.borrow().clone();
        let layout = match measured {
            Some(layout)
                if layout.wrap_width.is_some_and(|width| {
                    (width - bounds.size.width).abs() < px(WRAP_TOLERANCE)
                }) =>
            {
                layout
            }
            _ => cached_layout(
                &self.text,
                &self.segments,
                &typography,
                Some(bounds.size.width),
                window,
            ),
        };
        let mut fragments = Vec::with_capacity(layout.fragments.len());
        for fragment in &layout.fragments {
            let band = Bounds::new(
                point(
                    bounds.origin.x + fragment.origin.x,
                    bounds.origin.y + layout.lines[fragment.line].top,
                ),
                size(fragment.size.width, layout.lines[fragment.line].height),
            );
            let origin = bounds.origin + fragment.origin;
            let glyphs = Bounds::new(origin, fragment.size);
            let (element, glyphs_layout) =
                self.lay_out_fragment(fragment, glyphs, &typography, window, cx);
            let layout = if glyphs == band {
                glyphs_layout
            } else {
                self.lay_out_fragment(fragment, band, &typography, window, cx)
                    .1
            };
            fragments.push(PaintedFragment {
                element,
                layout,
                fragment: fragment.clone(),
                bounds: glyphs,
                band,
            });
        }
        let slop = Edges {
            left: px(HIT_SLOP),
            right: px(HIT_SLOP),
            ..Default::default()
        };
        let hitbox = window.insert_hitbox(bounds.extend(slop), HitboxBehavior::Normal);
        let registration = TextSelectionRegistration::new(hitbox.clone(), bounds)
            .with_text_bounds(fragments.iter().map(|painted| painted.band).collect())
            .with_rendered_element(&request.participant.handle, window, cx);
        request
            .participant
            .handle
            .register(registration, window, cx);
        let has_links = !self.links.is_empty();
        let menu = LinkContextMenu::prepaint(global_id, has_links, window, cx);
        let menu_open = menu.as_ref().is_some_and(LinkContextMenu::is_open);
        let parts_of = |range: &Range<usize>| Self::range_areas(&fragments, range);
        let link_controls = LinkControls::prepaint(&self.spoken_links, parts_of, window, cx);
        FlowPrepaint {
            hitbox,
            link_controls,
            fragments,
            lines: layout.lines.clone(),
            tooltip: LinkTooltip::prepaint(global_id, has_links && !menu_open, window),
            menu,
        }
    }

    fn paint(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let participant = &request.participant;
        let runs: Vec<TextSelectionRun> = prepaint
            .fragments
            .iter()
            .enumerate()
            .map(|(order, painted)| {
                TextSelectionRun::new(
                    self.fragment_text(&painted.fragment),
                    painted.layout.clone(),
                    painted.band,
                )
                .with_document_order(order as u64)
            })
            .collect();
        let projection = participant.handle.update_runs(&runs, cx);
        self.paint_pills(&prepaint.fragments, window);

        let color = Theme::global(cx).tokens.colors.selection;
        let content_end = self.text.trim_end_matches(TIME_ROOM).len();
        let ranges = projection.ranges();
        let mut copied = String::new();
        let styles: Vec<_> = match ranges.iter().any(Option::is_some) {
            true => (self.segments.iter())
                .map(|segment| (segment.range.clone(), segment.highlight))
                .collect(),
            false => Vec::new(),
        };
        let mut rich = RichText::new(&self.text, &styles, &self.links);
        let mut previous_end: Option<usize> = None;
        for (index, painted) in prepaint.fragments.iter().enumerate() {
            let Some(Some(range)) = ranges.get(index) else {
                continue;
            };
            let offset = painted.fragment.range.start;
            let end_index = (offset + range.end).min(content_end);
            let start_index = offset + range.start;
            if end_index <= start_index {
                continue;
            }
            if let Some(end) = previous_end
                && self.text[end..start_index].contains('\n')
            {
                copied.push('\n');
                rich.push_line_break();
            }
            rich.push(start_index..end_index);
            previous_end = Some(end_index);
            copied.push_str(&self.text[start_index..end_index].replace(CODE_PADDING, ""));
            let mut stretches =
                horizontal_stretches(range.start..end_index - offset, &painted.layout);
            let line = &prepaint.lines[painted.fragment.line];
            let top = bounds.top() + line.top;
            let reaches_line_end = end_index >= painted.fragment.range.end
                && prepaint
                    .fragments
                    .get(index + 1)
                    .is_some_and(|next| next.fragment.line != painted.fragment.line)
                && ranges.iter().skip(index + 1).any(Option::is_some);
            if reaches_line_end {
                extend_to_line_end(&mut stretches, painted.bounds.right(), bounds.right());
            }
            for (left, right) in stretches {
                window.paint_quad(fill(
                    Bounds::from_corners(point(left, top), point(right, top + line.height)),
                    color,
                ));
            }
        }
        *participant.copied.borrow_mut() = copied;
        *participant.rich.borrow_mut() = rich.finish();

        for painted in prepaint.fragments.iter_mut() {
            painted.element.paint(window, cx);
        }

        let hovered_link = prepaint.hitbox.is_hovered(window)
            && Self::link_at(&prepaint.fragments, &self.links, window.mouse_position()).is_some();
        let cursor = if hovered_link {
            CursorStyle::PointingHand
        } else {
            CursorStyle::IBeam
        };
        window.set_cursor_style(cursor, &prepaint.hitbox);
        if !self.links.is_empty() {
            prepaint.link_controls.paint(window, cx);
            let hover_layouts = Rc::new(
                prepaint
                    .fragments
                    .iter()
                    .map(|painted| (painted.layout.clone(), painted.fragment.range.start))
                    .collect::<Vec<_>>(),
            );
            let hover_links = Rc::new(std::mem::take(&mut self.links));
            let url_at = {
                let (layouts, links) = (hover_layouts.clone(), hover_links.clone());
                move |position| {
                    layouts
                        .iter()
                        .find_map(|(layout, start): &(TextLayout, usize)| {
                            let index = layout.index_for_position(position).ok()?;
                            links
                                .iter()
                                .find(|(range, _)| range.contains(&(start + index)))
                                .map(|(_, url)| url.clone())
                        })
                }
            };
            if let Some(tooltip) = &prepaint.tooltip {
                tooltip.paint(&prepaint.hitbox, url_at.clone(), window);
            }
            let left_pressed = prepaint.menu.as_ref().map(|menu| menu.left_pressed());
            if let Some(menu) = &mut prepaint.menu {
                menu.paint(&prepaint.hitbox, url_at.clone(), window, cx);
            }
            let hover_hitbox = prepaint.hitbox.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
                let over_link = hover_hitbox.is_hovered(window)
                    && hover_layouts.iter().any(|(layout, start)| {
                        layout
                            .index_for_position(event.position)
                            .is_ok_and(|index| {
                                hover_links
                                    .iter()
                                    .any(|(range, _)| range.contains(&(start + index)))
                            })
                    });
                if phase.bubble() && over_link != hovered_link {
                    window.refresh();
                }
            });
            window.on_mouse_event(|event: &MouseMoveEvent, phase, window, _| {
                if phase.bubble() && event.pressed_button == Some(MouseButton::Left) {
                    window.refresh();
                }
            });
            let hitbox = prepaint.hitbox.clone();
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
                    super::hooks::open_link(&url, cx);
                }
            });
            return;
        }
        window.on_mouse_event(|event: &MouseMoveEvent, phase, window, _| {
            if phase.bubble() && event.pressed_button == Some(MouseButton::Left) {
                window.refresh();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use gpui_kit::base::TextSelection;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AnyWindowHandle, AppContext as _, Bounds, Context, HighlightStyle, IntoElement, Modifiers,
        MouseButton, ParentElement as _, Pixels, Point, Render, Styled as _, TestAppContext,
        VisualTestContext, Window, WindowBounds, WindowOptions, div, point, px, size,
    };

    use super::{
        FlowLayout, FlowSegment, FlowText, Measured, build_lines, extend_to_line_end, place,
    };

    const BASE_HEIGHT: f32 = 20.;

    fn segment(range: Range<usize>, scale: f32, raise: f32) -> FlowSegment {
        FlowSegment {
            range,
            highlight: HighlightStyle::default(),
            family: None,
            scale,
            raise,
        }
    }

    fn measure(range: &Range<usize>, scale: f32) -> Measured {
        Measured {
            width: px(range.len() as f32 * 10. * scale),
            baseline: px(BASE_HEIGHT * scale * 0.8),
        }
    }

    fn layout(text: &str, segments: &[FlowSegment], wrap: Option<f32>) -> FlowLayout {
        let wrap_width = wrap.map(px);
        let lines = build_lines(text, segments, wrap_width, px(BASE_HEIGHT), &mut measure);
        place(
            lines,
            Measured {
                width: Pixels::ZERO,
                baseline: px(BASE_HEIGHT * 0.8),
            },
            px(BASE_HEIGHT),
            px(14.),
            wrap_width,
        )
    }

    #[test]
    fn a_highlight_to_the_line_end_skips_unselected_letters() {
        let mut up_to_the_edge = vec![(px(0.), px(69.5))];
        extend_to_line_end(&mut up_to_the_edge, px(70.), px(200.));
        assert_eq!(up_to_the_edge, [(px(0.), px(200.))]);

        let mut before_other_letters = vec![(px(40.), px(50.))];
        extend_to_line_end(&mut before_other_letters, px(70.), px(200.));
        assert_eq!(
            before_other_letters,
            [(px(40.), px(50.)), (px(70.), px(200.))]
        );
    }

    #[test]
    fn words_wrap_at_the_width_and_keep_their_trailing_space_on_the_line() {
        let text = "aaa bbb ccc";
        let flow = layout(text, &[segment(0..11, 1., 0.)], Some(75.));
        let ranges: Vec<_> = flow.fragments.iter().map(|f| f.range.clone()).collect();
        assert_eq!(ranges, vec![0..8, 8..11]);
        assert_eq!(flow.fragments[1].origin.y, px(BASE_HEIGHT));
        assert_eq!(flow.size.height, px(2. * BASE_HEIGHT));
    }

    #[test]
    fn a_word_wider_than_the_line_keeps_each_letter_with_its_accent() {
        // "e" plus a combining acute, three times: 30 px each; a 40 px line could take "e" + accent
        // + the next "e" if it broke between code points.
        let text = "e\u{301}e\u{301}e\u{301}";
        let flow = layout(text, &[segment(0..text.len(), 1., 0.)], Some(40.));
        let ranges: Vec<_> = flow.fragments.iter().map(|f| f.range.clone()).collect();
        assert_eq!(ranges, vec![0..3, 3..6, 6..9]);
    }

    #[test]
    fn a_word_wider_than_the_line_breaks_between_characters() {
        let text = "go https://example.com/x";
        let flow = layout(text, &[segment(0..text.len(), 1., 0.)], Some(100.));
        let ranges: Vec<_> = flow.fragments.iter().map(|f| f.range.clone()).collect();
        assert_eq!(ranges, vec![0..3, 3..13, 13..23, 23..24]);
        assert!(flow.size.width <= px(100.));
    }

    #[test]
    fn a_word_is_never_split_across_scale_changes_when_wrapping() {
        let text = "aa H2O";
        let segments = [
            segment(0..4, 1., 0.),
            segment(4..5, 0.75, -0.2),
            segment(5..6, 1., 0.),
        ];
        let flow = layout(text, &segments, Some(45.));
        let lines: Vec<_> = flow.fragments.iter().map(|f| f.line).collect();
        assert_eq!(lines, vec![0, 1, 1, 1]);
    }

    #[test]
    fn a_subscript_hangs_below_the_baseline_and_a_superscript_rises_above_it() {
        let text = "x2";
        let sub = layout(
            text,
            &[segment(0..1, 1., 0.), segment(1..2, 0.75, -0.2)],
            None,
        );
        let sup = layout(
            text,
            &[segment(0..1, 1., 0.), segment(1..2, 0.75, 0.35)],
            None,
        );
        let baseline = |flow: &FlowLayout, index: usize, scale: f32| {
            flow.fragments[index].origin.y + px(BASE_HEIGHT * scale * 0.8)
        };
        assert!(baseline(&sub, 1, 0.75) > baseline(&sub, 0, 1.));
        assert!(baseline(&sup, 1, 0.75) < baseline(&sup, 0, 1.));
        assert!(sup.size.height >= px(BASE_HEIGHT));
    }

    #[test]
    fn large_text_makes_its_line_taller_and_small_text_does_not_shrink_it() {
        let text = "ab";
        let large = layout(text, &[segment(0..1, 1., 0.), segment(1..2, 1.5, 0.)], None);
        let small = layout(
            text,
            &[segment(0..1, 1., 0.), segment(1..2, 0.75, 0.)],
            None,
        );
        assert_eq!(large.size.height, px(BASE_HEIGHT * 1.5));
        assert_eq!(small.size.height, px(BASE_HEIGHT));
    }

    #[test]
    fn a_newline_starts_a_line_and_belongs_to_no_fragment() {
        let flow = layout("ab\ncd", &[segment(0..5, 1., 0.)], None);
        let ranges: Vec<_> = flow.fragments.iter().map(|f| f.range.clone()).collect();
        assert_eq!(ranges, vec![0..2, 3..5]);
        assert_eq!(flow.lines.len(), 2);
    }

    struct Message;

    const TEXT: &str = "H2O big link end";

    impl Render for Message {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().w(px(400.)).text_size(px(14.)).child(
                FlowText::new(
                    "flow",
                    TEXT,
                    vec![
                        segment(0..1, 1., 0.),
                        segment(1..2, 0.75, -0.2),
                        segment(2..4, 1., 0.),
                        segment(4..7, 1.5, 0.),
                        segment(7..16, 1., 0.),
                    ],
                )
                .links(vec![(8..12, "https://example.com".to_owned())]),
            )
        }
    }

    fn mount(cx: &mut TestAppContext) -> AnyWindowHandle {
        cx.update(gpui_kit::init);
        cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: Point::default(),
                    size: size(px(400.), px(100.)),
                })),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| Message))
                .expect("open test window")
                .0
        })
    }

    /// Where `text` breaks on a line `width` wide.
    fn breaks_at(wrapper: &mut gpui_kit::LineWrapper, text: &str, width: f32) -> Vec<usize> {
        use gpui_kit::{IndentAdjustment, LineFragment};
        wrapper
            .wrap_line(
                &[LineFragment::text(text)],
                px(width),
                IndentAdjustment::NoIndent,
            )
            .map(|boundary| boundary.ix)
            .collect()
    }

    /// The narrowest width, in half pixels, that holds `text` on one line.
    fn narrowest_fit(wrapper: &mut gpui_kit::LineWrapper, text: &str) -> f32 {
        (1..2000)
            .map(|step| step as f32 * 0.5)
            .find(|width| breaks_at(wrapper, text, *width).is_empty())
            .expect("the text fits somewhere")
    }

    /// Where `text` breaks when it is one step too narrow to fit on a line.
    fn breaks_when_a_hair_too_narrow(cx: &mut TestAppContext, text: &str) -> Vec<usize> {
        cx.update(|cx| {
            let mut wrapper = cx
                .text_system()
                .line_wrapper(gpui_kit::font("Sans"), px(16.));
            let fits = narrowest_fit(&mut wrapper, text);
            breaks_at(&mut wrapper, text, fits - 0.5)
        })
    }

    /// French sets a no-break space before `?`; the mark must wrap with its word, not
    /// alone (the line wrapper in vendor/gpui-pre).
    #[gpui_kit::test]
    fn a_mark_after_a_no_break_space_wraps_with_its_word(cx: &mut TestAppContext) {
        assert_eq!(
            breaks_when_a_hair_too_narrow(cx, "aa bbbb\u{a0}?"),
            [3],
            "the line breaks before `bbbb`, not before `?`"
        );
    }

    #[gpui_kit::test]
    fn every_no_break_glue_character_holds_the_next_mark(cx: &mut TestAppContext) {
        for text in ["aa bbbb\u{202f}?", "aa bbbb\u{2011}/", "aa bbbb\u{a0}("] {
            assert_eq!(
                breaks_when_a_hair_too_narrow(cx, text),
                [3],
                "{text:?} breaks before `bbbb`"
            );
        }
    }

    /// A line break earlier in the text does not loosen the hold, also when the character
    /// that overflowed the line before is the no-break space itself, with a mark or a word
    /// after it.
    #[gpui_kit::test]
    fn the_hold_survives_an_earlier_line_break(cx: &mut TestAppContext) {
        // The text, the piece that must stay whole, and where a break would split it.
        const CASES: [(&str, &str, usize); 2] = [
            ("? bbbb\u{a0}? c", "bbbb\u{a0}?", 8),
            ("bb \u{a0}bb c", "\u{a0}bb", 5),
        ];
        cx.update(|cx| {
            let mut wrapper = cx
                .text_system()
                .line_wrapper(gpui_kit::font("Sans"), px(16.));
            for (text, piece, split) in CASES {
                // From the width that holds the piece, so no break is forced inside it.
                let mut width = narrowest_fit(&mut wrapper, piece);
                loop {
                    let breaks = breaks_at(&mut wrapper, text, width);
                    assert!(!breaks.contains(&split), "{text:?}: {breaks:?} at {width}");
                    if breaks.is_empty() {
                        break;
                    }
                    width += 0.5;
                }
            }
        });
    }

    /// Truncation to a number of lines counts its lines by the same rule. The mark's word
    /// moves to the second line whole, so two lines no longer hold a text that they held
    /// when the mark wrapped alone.
    #[gpui_kit::test]
    fn truncation_wraps_a_mark_after_a_no_break_space_with_its_word(cx: &mut TestAppContext) {
        const FIRST_LINE: &str = "aa bbbb\u{a0}?";
        const TEXT: &str = "aa bbbb\u{a0}? bbbb";
        cx.update(|cx| {
            let mut wrapper = cx
                .text_system()
                .line_wrapper(gpui_kit::font("Sans"), px(16.));
            let fits = narrowest_fit(&mut wrapper, FIRST_LINE);
            // `? bbbb` fits the second line, `bbbb ? bbbb` does not.
            let (truncated, _) = wrapper.truncate_wrapped_line(
                TEXT.into(),
                px(fits - 0.5),
                2,
                "\u{2026}",
                &[],
                gpui_kit::TruncateFrom::End,
            );
            assert!(truncated.ends_with('\u{2026}'), "{truncated:?}");
            assert!(truncated.starts_with("aa bbbb"), "{truncated:?}");
            assert!(!truncated.contains("? bbbb"), "{truncated:?}");
        });
    }

    /// Without glue before it, a slash is still a place to break, so paths and URLs keep
    /// wrapping.
    #[gpui_kit::test]
    fn a_slash_without_glue_before_it_still_breaks(cx: &mut TestAppContext) {
        assert_eq!(breaks_when_a_hair_too_narrow(cx, "aa bbbb/c"), [7]);
    }

    /// A question mark never starts a line (UAX #14 LB13), also right after a word.
    #[gpui_kit::test]
    fn a_question_mark_wraps_with_its_word(cx: &mut TestAppContext) {
        assert_eq!(breaks_when_a_hair_too_narrow(cx, "aa bbbb?"), [3]);
        assert_eq!(breaks_when_a_hair_too_narrow(cx, "aa bbbb?c"), [3]);
    }

    /// The same rule in the layout path that shapes wrapped text on screen.
    #[gpui_kit::test]
    fn shaped_text_keeps_a_mark_after_a_no_break_space_with_its_word(cx: &mut TestAppContext) {
        use gpui_kit::{TextRun, font};
        const TEXT: &str = "aa bbbb\u{a0}?";
        let window = cx.add_empty_window();
        let breaks = window.update(|window, _| {
            let run = TextRun {
                len: TEXT.len(),
                font: font("Sans"),
                color: gpui_kit::black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shape = |width: f32| {
                window
                    .text_system()
                    .shape_text(TEXT.into(), px(16.), &[run.clone()], Some(px(width)), None)
                    .expect("shaped")
                    .remove(0)
            };
            let fits = (1..2000)
                .map(|step| step as f32 * 0.5)
                .find(|width| shape(*width).wrap_boundaries.is_empty())
                .expect("the text fits somewhere");
            let line = shape(fits - 0.5);
            line.wrap_boundaries
                .iter()
                .map(|boundary| {
                    line.unwrapped_layout.runs[boundary.run_ix].glyphs[boundary.glyph_ix].index
                })
                .collect::<Vec<_>>()
        });
        assert_eq!(breaks, [3], "the line breaks before `bbbb`, not before `?`");
    }

    #[gpui_kit::test]
    fn dragging_across_sized_fragments_selects_the_whole_text(cx: &mut TestAppContext) {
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

    #[gpui_kit::test]
    fn a_link_after_sized_text_opens_and_plain_text_does_not(cx: &mut TestAppContext) {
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

    struct Links {
        text: &'static str,
        links: Vec<(Range<usize>, String)>,
    }

    impl Render for Links {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().w(px(400.)).text_size(px(14.)).child(
                FlowText::new(
                    "links",
                    self.text,
                    vec![segment(0..self.text.len(), 1., 0.)],
                )
                .links(self.links.clone()),
            )
        }
    }

    struct Hover<'a> {
        window_cx: &'a mut VisualTestContext,
    }

    impl Hover<'_> {
        fn open<'a>(
            cx: &'a mut TestAppContext,
            text: &'static str,
            links: &[(Range<usize>, &str)],
        ) -> Hover<'a> {
            cx.update(gpui_kit::init);
            let links = links
                .iter()
                .map(|(range, url)| (range.clone(), (*url).to_owned()))
                .collect();
            let (_, window_cx) = cx.add_window_view(move |_, _| Links { text, links });
            Hover { window_cx }
        }

        /// Moves the mouse to `x` on the first line, optionally holding the left button, and
        /// waits out the tooltip delay. The tooltip's bounds, if one shows.
        fn at(&mut self, x: f32, button: Option<MouseButton>) -> Option<Bounds<Pixels>> {
            let position = point(px(x), px(8.));
            self.window_cx
                .simulate_mouse_move(position, button, Modifiers::none());
            self.window_cx
                .executor()
                .advance_clock(std::time::Duration::from_millis(600));
            self.window_cx.run_until_parked();
            self.window_cx.debug_bounds("tooltip")
        }

        fn first_tooltip_x(&mut self, from: u32) -> Option<f32> {
            (from..400)
                .map(|x| x as f32)
                .find(|x| self.at(*x, None).is_some())
        }
    }

    #[gpui_kit::test]
    fn hovering_a_link_shows_its_url_in_a_tooltip(cx: &mut TestAppContext) {
        let mut hover = Hover::open(cx, TEXT, &[(8..12, "https://example.com")]);
        assert!(hover.at(2., None).is_none());
        assert!(hover.first_tooltip_x(40).is_some());
        assert!(hover.at(2., None).is_none());
    }

    #[gpui_kit::test]
    fn a_long_url_tooltip_wraps_inside_its_maximum_width(cx: &mut TestAppContext) {
        let url = Box::leak(format!("https://example.com/{}", "a".repeat(600)).into_boxed_str());
        let mut hover = Hover::open(cx, "link", &[(0..4, url)]);
        let x = hover.first_tooltip_x(0).expect("tooltip over the link");
        let bounds = hover.at(x, None).expect("tooltip stays");
        assert!(bounds.size.width < px(560.), "{bounds:?}");
        assert!(bounds.size.height > px(40.), "{bounds:?}");
    }

    #[gpui_kit::test]
    fn moving_onto_the_next_link_shows_that_links_tooltip(cx: &mut TestAppContext) {
        let mut hover = Hover::open(
            cx,
            "aaaaaaaaaabbbbbbbbbb",
            &[(0..10, "https://a.example"), (10..20, "https://b.example")],
        );
        let first = hover.at(4., None).expect("tooltip over the first link");
        let second = (40..200).map(|x| x as f32).find_map(|x| {
            hover
                .at(x, None)
                .filter(|bounds| bounds.origin.x > first.origin.x + px(20.))
        });
        assert!(second.is_some());
    }

    #[gpui_kit::test]
    fn no_tooltip_while_dragging_a_selection_over_a_link(cx: &mut TestAppContext) {
        let mut hover = Hover::open(cx, TEXT, &[(8..12, "https://example.com")]);
        let link_x = hover.first_tooltip_x(40).expect("tooltip over the link");
        hover.at(2., None);
        hover.window_cx.simulate_mouse_down(
            point(px(2.), px(8.)),
            MouseButton::Left,
            Modifiers::none(),
        );
        assert!(hover.at(link_x, Some(MouseButton::Left)).is_none());
        hover.window_cx.simulate_mouse_up(
            point(px(link_x), px(8.)),
            MouseButton::Left,
            Modifiers::none(),
        );
        hover.at(link_x + 1., None);
        assert!(hover.at(link_x, None).is_some());
    }

    #[gpui_kit::test]
    fn a_mention_profile_link_has_no_tooltip(cx: &mut TestAppContext) {
        let mut hover = Hover::open(cx, "@Ada Lovelace", &[(0..13, "teams-profile:8:orgid:x")]);
        assert_eq!(hover.first_tooltip_x(0), None);
    }

    #[test]
    fn layout_key_distinguishes_font_and_highlight_changes() {
        let base_typography = super::Typography {
            style: gpui_kit::TextStyle::default(),
            font_size: px(14.),
            line_height: px(20.),
            rem_size: px(16.),
        };
        let mut other_font = base_typography.clone();
        other_font.style.font_family = "Monospace".into();

        let plain = [segment(0..4, 1., 0.)];
        let bold = [FlowSegment {
            highlight: HighlightStyle {
                font_weight: Some(gpui_kit::FontWeight::BOLD),
                ..Default::default()
            },
            ..segment(0..4, 1., 0.)
        }];

        let k_plain = super::layout_key("test", &plain, &base_typography, Some(px(200.)));
        let k_bold = super::layout_key("test", &bold, &base_typography, Some(px(200.)));
        let k_font = super::layout_key("test", &plain, &other_font, Some(px(200.)));
        assert_ne!(k_plain, k_bold);
        assert_ne!(k_plain, k_font);
        assert_eq!(
            k_plain,
            super::layout_key("test", &plain, &base_typography, Some(px(200.)))
        );
    }
}
