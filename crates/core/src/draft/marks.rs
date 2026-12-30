use super::*;

use super::edits::changed_span;
use super::lines::overlaps;
use super::shortcuts::autolink_prefix;

use std::collections::HashSet;
use std::ops::Range;

impl Draft {
    pub fn replace_with_custom_emoji(&mut self, range: Range<usize>, key: &str) -> usize {
        let start = range.start;
        let end = start + CUSTOM_EMOJI_MARK.len_utf8();
        self.replace(range, &CUSTOM_EMOJI_MARK.to_string());
        self.add_mark(start..end, MarkKind::CustomEmoji(key.to_owned()));
        end
    }

    pub fn custom_emojis(&self) -> impl Iterator<Item = (Range<usize>, &str)> {
        self.marks.iter().filter_map(|mark| match &mark.kind {
            MarkKind::CustomEmoji(key) => Some((mark.range.clone(), key.as_str())),
            _ => None,
        })
    }

    /// Formats that text typed at `offset` takes on.
    pub fn style_at(&self, offset: usize) -> Vec<MarkKind> {
        self.style_for_insertion(offset, offset)
    }
    pub fn state(&self, range: Range<usize>, kind: &MarkKind) -> FormatState {
        let parts = self.content_parts(range);
        let total: usize = parts.iter().map(|part| part.len()).sum();
        if total == 0 {
            return FormatState::Off;
        }
        let covered: usize = parts
            .iter()
            .map(|part| {
                let mut ranges: Vec<Range<usize>> = self
                    .marks
                    .iter()
                    .filter(|mark| mark.kind.covers(kind))
                    .map(|mark| mark.range.start.max(part.start)..mark.range.end.min(part.end))
                    .filter(|range| !range.is_empty())
                    .collect();
                ranges.sort_by_key(|range| range.start);
                let mut end = part.start;
                let mut sum = 0;
                for range in ranges {
                    let start = range.start.max(end);
                    if range.end > start {
                        sum += range.end - start;
                        end = range.end;
                    }
                }
                sum
            })
            .sum();
        match covered {
            0 => FormatState::Off,
            covered if covered >= total => FormatState::On,
            _ => FormatState::Mixed,
        }
    }
    pub fn link_in(&self, range: Range<usize>) -> Option<String> {
        self.marks.iter().find_map(|mark| match &mark.kind {
            MarkKind::Link(url)
                if mark.range.start < range.end.max(range.start + 1)
                    && range.start < mark.range.end =>
            {
                Some(url.clone())
            }
            _ => None,
        })
    }
    /// The link `selection` lies in, with its whole range. Its ends count, and a cursor between
    /// two links is in the second one.
    pub fn link_around(&self, selection: &Range<usize>) -> Option<(Range<usize>, &str)> {
        self.marks
            .iter()
            .filter(|mark| mark.range.start <= selection.start && selection.end <= mark.range.end)
            .filter_map(|mark| match &mark.kind {
                MarkKind::Link(url) => Some((mark.range.clone(), url.as_str())),
                _ => None,
            })
            .max_by_key(|(range, _)| range.start)
    }
    /// Mixed or off: the whole range gets `kind`. On: it loses it.
    pub fn toggle(&mut self, range: Range<usize>, kind: MarkKind) {
        self.journal = Journal::default();
        if self.state(range.clone(), &kind) == FormatState::On {
            self.remove_marks(range, &kind);
        } else {
            if let Some(opposite) = kind.opposite_script() {
                self.remove_marks(range.clone(), &opposite);
            }
            for part in self.content_parts(range) {
                self.add_mark(part, kind.clone());
            }
        }
    }
    /// `None` is the normal size: any size mark on `range` is removed.
    pub fn set_size(&mut self, range: Range<usize>, size: Option<SizeStep>) {
        self.set_exclusive(
            range,
            &MarkKind::Size(SizeStep::Small),
            size.map(MarkKind::Size),
        );
    }
    /// `None` is Automatic: the font colour on `range` is removed.
    pub fn set_color(&mut self, range: Range<usize>, color: Option<u32>) {
        self.set_exclusive(range, &MarkKind::Color(0), color.map(MarkKind::Color));
    }
    /// `None` is No highlight.
    pub fn set_highlight(&mut self, range: Range<usize>, color: Option<u32>) {
        self.set_exclusive(
            range,
            &MarkKind::Highlight(0),
            color.map(MarkKind::Highlight),
        );
    }
    /// The colour of `marker`'s kind that covers all of `range`.
    pub fn color_in(&self, range: Range<usize>, marker: &MarkKind) -> Option<u32> {
        self.marks
            .iter()
            .filter(|mark| mark.kind.same_format(marker))
            .find(|mark| self.state(range.clone(), &mark.kind) == FormatState::On)
            .and_then(|mark| match mark.kind {
                MarkKind::Color(color) | MarkKind::Highlight(color) => Some(color),
                _ => None,
            })
    }
    /// Teams' Clear all formatting: every inline format but links, and the block indent.
    pub fn clear_formatting(&mut self, range: Range<usize>) {
        self.journal = Journal::default();
        let kinds: Vec<MarkKind> = self
            .marks
            .iter()
            .filter(|mark| {
                !matches!(mark.kind, MarkKind::Link(_) | MarkKind::CustomEmoji(_))
                    && overlaps(&mark.range, &range)
            })
            .map(|mark| mark.kind.clone())
            .collect();
        for kind in kinds {
            self.remove_marks(range.clone(), &kind);
        }
        for index in self.selected_lines(&range) {
            if matches!(self.lines[index], LineKind::Indent(_)) {
                self.lines[index] = LineKind::Text;
            }
        }
    }
    pub(super) fn set_exclusive(
        &mut self,
        range: Range<usize>,
        marker: &MarkKind,
        value: Option<MarkKind>,
    ) {
        self.journal = Journal::default();
        self.remove_marks(range.clone(), marker);
        if let Some(kind) = value {
            for part in self.content_parts(range) {
                self.add_mark(part, kind.clone());
            }
        }
    }
    pub fn size_in(&self, range: Range<usize>) -> Option<SizeStep> {
        [SizeStep::Small, SizeStep::Large]
            .into_iter()
            .find(|step| self.state(range.clone(), &MarkKind::Size(*step)) == FormatState::On)
    }
    /// An empty `url` removes the link; one `link_url` refuses changes nothing.
    pub fn set_link(&mut self, range: Range<usize>, url: &str) {
        self.journal = Journal::default();
        let url = url.trim();
        if !url.is_empty() && link_url(url).is_none() {
            return;
        }
        let link = MarkKind::Link(url.to_owned());
        self.remove_marks(range.clone(), &link);
        if !url.is_empty() {
            for part in self.content_parts(range) {
                self.add_mark(part, link.clone());
            }
        }
    }
    /// Returns the offset after the inserted link text; plain text when `link_url` refuses `url`.
    pub fn insert_link(&mut self, offset: usize, text: &str, url: &str) -> usize {
        self.journal = Journal::default();
        self.splice(offset..offset, text, &[]);
        self.add_mark(offset..offset + text.len(), MarkKind::Link(url.to_owned()));
        offset + text.len()
    }
    /// Replaces the text on `range` and links it to `url`, an empty one leaves it without a link.
    /// Returns the offset after the text.
    pub fn replace_link(&mut self, range: Range<usize>, text: &str, url: &str) -> usize {
        let linked = range.start..range.start + text.len();
        // Only what differs, so the rest keeps its formats.
        let old = &self.text[range.clone()];
        let (start, mut old_end, mut new_end) = changed_span(old, text);
        if old_end == 0
            && let Some(first) = old.chars().next()
        {
            // Text put before the first character takes its formats, not those before the link.
            old_end += first.len_utf8();
            new_end += first.len_utf8();
        }
        self.replace(
            range.start + start..range.start + old_end,
            &text[start..new_end],
        );
        let link = MarkKind::Link(url.to_owned());
        self.remove_marks(linked.clone(), &link);
        if !url.is_empty() {
            self.add_mark(linked.clone(), link);
        }
        linked.end
    }
    pub(super) fn style_for_insertion(&self, start: usize, old_end: usize) -> Vec<MarkKind> {
        let mut kinds: Vec<MarkKind> = self
            .marks
            .iter()
            .filter(|mark| {
                if matches!(mark.kind, MarkKind::CustomEmoji(_)) {
                    return false;
                }
                let range = &mark.range;
                if old_end > start {
                    range.start <= start && start < range.end
                } else {
                    (range.start < start && start < range.end)
                        || (range.start < start
                            && range.end == start
                            && mark.kind.continues_at_end())
                }
            })
            .map(|mark| mark.kind.clone())
            .collect();
        kinds.sort();
        kinds.dedup();
        kinds
    }
    pub(super) fn auto_link_urls(&self, range: &Range<usize>) -> Vec<String> {
        self.marks
            .iter()
            .filter_map(|mark| match &mark.kind {
                MarkKind::Link(url)
                    if mark.range.start <= range.end
                        && range.start <= mark.range.end
                        && autolink_prefix(&self.text[mark.range.clone()]).is_some()
                        && link_url(&self.text[mark.range.clone()]).as_ref() == Some(url) =>
                {
                    Some(url.clone())
                }
                _ => None,
            })
            .collect()
    }
    pub(super) fn retarget_links(&mut self, auto_urls: &[String], edited: &Range<usize>) {
        if auto_urls.is_empty() {
            return;
        }
        let mut kept = Vec::with_capacity(self.marks.len());
        for mark in std::mem::take(&mut self.marks) {
            let touched = mark.range.start <= edited.end && edited.start <= mark.range.end;
            match &mark.kind {
                MarkKind::Link(url) if touched && auto_urls.contains(url) => {
                    if let Some(new_url) = link_url(&self.text[mark.range.clone()]) {
                        kept.push(Mark {
                            range: mark.range,
                            kind: MarkKind::Link(new_url),
                        });
                    }
                }
                _ => kept.push(mark),
            }
        }
        self.marks = kept;
        self.normalize_marks();
    }
    pub(super) fn content_parts(&self, range: Range<usize>) -> Vec<Range<usize>> {
        (self.line_at(range.start)..=self.line_at(range.end))
            .map(|index| {
                let content = self.content_range(index);
                content.start.max(range.start)..content.end.min(range.end)
            })
            .filter(|part| !part.is_empty())
            .collect()
    }
    /// Links with a scheme other than http, https or mailto stay plain text.
    pub(super) fn add_mark(&mut self, range: Range<usize>, kind: MarkKind) {
        self.add_marks([Mark { range, kind }]);
    }
    /// `add_mark` for many marks with one normalization, so a paste with many formats stays
    /// linear.
    pub(super) fn add_marks(&mut self, marks: impl IntoIterator<Item = Mark>) {
        let before = self.marks.len();
        for Mark { range, kind } in marks {
            let kind = match kind {
                MarkKind::Link(url) => match link_url(&url) {
                    Some(url) => MarkKind::Link(url),
                    None => continue,
                },
                other => other,
            };
            if !range.is_empty() {
                self.marks.push(Mark { range, kind });
            }
        }
        if self.marks.len() > before {
            self.normalize_marks();
        }
    }
    pub(super) fn remove_marks(&mut self, range: Range<usize>, kind: &MarkKind) {
        let mut kept = Vec::with_capacity(self.marks.len());
        for mark in std::mem::take(&mut self.marks) {
            if !mark.kind.same_format(kind) || !overlaps(&mark.range, &range) {
                kept.push(mark);
                continue;
            }
            if mark.range.start < range.start {
                kept.push(Mark {
                    range: mark.range.start..range.start,
                    kind: mark.kind.clone(),
                });
            }
            if mark.range.end > range.end {
                kept.push(Mark {
                    range: range.end..mark.range.end,
                    kind: mark.kind,
                });
            }
        }
        self.marks = kept;
        self.normalize_marks();
    }
    pub(super) fn normalize_marks(&mut self) {
        let length = self.text.len();
        let mut emoji_starts = HashSet::new();
        let placeholder = CUSTOM_EMOJI_MARK.to_string();
        let text = &self.text;
        let mut marks: Vec<Mark> = std::mem::take(&mut self.marks)
            .into_iter()
            .map(|mark| Mark {
                range: mark.range.start.min(length)..mark.range.end.min(length),
                kind: mark.kind,
            })
            .filter(|mark| !mark.range.is_empty())
            // A custom emoji covers exactly one placeholder, once: pasted metadata can say
            // otherwise, and its plain text replaces each emoji's range in turn.
            .filter(|mark| {
                !matches!(mark.kind, MarkKind::CustomEmoji(_))
                    || (text.get(mark.range.clone()) == Some(placeholder.as_str())
                        && emoji_starts.insert(mark.range.start))
            })
            .collect();
        marks.sort_by(|left, right| {
            left.kind
                .cmp(&right.kind)
                .then(left.range.start.cmp(&right.range.start))
        });
        let mut merged: Vec<Mark> = Vec::with_capacity(marks.len());
        for mark in marks {
            match merged.last_mut() {
                Some(last)
                    if last.kind == mark.kind
                        && mark.range.start <= last.range.end
                        && !matches!(mark.kind, MarkKind::CustomEmoji(_)) =>
                {
                    last.range.end = last.range.end.max(mark.range.end);
                }
                _ => merged.push(mark),
            }
        }
        self.marks = merged;
    }
}

/// A mark range from outside the draft (clipboard metadata, a stored message) fitted to the
/// text it belongs to: inside it and on whole characters, or `None` when nothing is left.
pub(crate) fn range_within(text: &str, range: &Range<usize>) -> Option<Range<usize>> {
    if range.is_empty() {
        return None;
    }
    let mut start = range.start.min(text.len());
    while !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = range.end.min(text.len());
    while !text.is_char_boundary(end) {
        end += 1;
    }
    (start < end).then_some(start..end)
}
