use super::{ElementRef, Html, Node, raw_text, style_value};

struct WordItem {
    list: String,
    level: u8,
    start: Option<u32>,
}

fn mso_list(element: ElementRef<'_>) -> Option<&str> {
    style_value(element.value().attr("style")?, "mso-list")
}

fn word_item(paragraph: ElementRef<'_>) -> Option<(WordItem, Option<ElementRef<'_>>)> {
    let value = paragraph.value();
    if value.name() != "p" {
        return None;
    }
    let style = mso_list(paragraph).unwrap_or_default().to_ascii_lowercase();
    let mut tokens = style.split_ascii_whitespace();
    let (list, level) = match (tokens.next(), tokens.next()) {
        (Some(id), Some(level)) => {
            let id = id.strip_prefix('l')?.parse::<u32>().ok()?;
            let level = level.strip_prefix("level")?.parse::<u8>().ok()?;
            (format!("{id}:{}", tokens.next().unwrap_or_default()), level)
        }
        (None, None)
            if value
                .classes()
                .any(|class| class.starts_with("MsoListParagraph")) =>
        {
            (String::new(), 1)
        }
        _ => return None,
    };
    if paragraph
        .ancestors()
        .filter_map(ElementRef::wrap)
        .any(|ancestor| matches!(ancestor.value().name(), "td" | "th"))
    {
        return None;
    }
    let marker = paragraph
        .descendants()
        .filter_map(ElementRef::wrap)
        .find(|element| {
            element.value().name() == "span"
                && mso_list(*element).is_some_and(|style| style.eq_ignore_ascii_case("ignore"))
        });
    if marker.is_none() && list.is_empty() {
        return None;
    }
    let label = marker.map(raw_text).unwrap_or_default();
    let label = label.trim();
    let start = if label.is_empty()
        || label.ends_with(['.', ')'])
        || label.starts_with(|c: char| c.is_ascii_digit())
    {
        Some(label.trim_matches(['(', ')', '.']).parse().unwrap_or(1))
    } else {
        None
    };
    Some((WordItem { list, level, start }, marker))
}

fn tag(html: &str) -> Node {
    Html::parse_fragment(html)
        .root_element()
        .first_child()
        .unwrap()
        .value()
        .clone()
}

// Word stores list items as sibling paragraphs. Rebuild the list before paragraph
// spacing runs so Word's margins don't split a list or add a second indent.
pub(super) fn normalize(fragment: &mut Html) {
    let mut items = Vec::new();
    let mut markers = Vec::new();
    for paragraph in fragment
        .root_element()
        .descendants()
        .filter_map(ElementRef::wrap)
    {
        let Some((item, marker)) = word_item(paragraph) else {
            continue;
        };
        if let Some(marker) = marker {
            markers.push(marker.id());
        }
        if paragraph
            .ancestors()
            .filter_map(ElementRef::wrap)
            .any(|ancestor| ancestor.value().name() == "li")
        {
            continue;
        }
        let previous = paragraph.prev_siblings().find(|node| match node.value() {
            Node::Text(text) => !text.trim().is_empty(),
            Node::Element(_) => true,
            _ => false,
        });
        items.push((paragraph.id(), previous.map(|node| node.id()), item));
    }
    for marker in markers {
        fragment.tree.get_mut(marker).unwrap().detach();
    }
    if items.is_empty() {
        return;
    }
    let li = tag("<li>");
    let mut open: Vec<(WordItem, _)> = Vec::new();
    let mut last = None;
    for (id, previous, item) in items {
        if previous != last {
            open.clear();
        }
        last = Some(id);
        while open.last().is_some_and(|(parent, _)| {
            parent.level > item.level
                || (parent.level == item.level
                    && (parent.list != item.list || parent.start.is_some() != item.start.is_some()))
        }) {
            open.pop();
        }
        if open
            .last()
            .is_none_or(|(parent, _)| parent.level < item.level)
        {
            let node = match item.start {
                Some(start) => tag(&format!("<ol start='{start}'>")),
                None => tag("<ul>"),
            };
            let list = match open.last() {
                Some((_, parent)) => fragment
                    .tree
                    .get_mut(*parent)
                    .unwrap()
                    .last_child()
                    .unwrap()
                    .append(node)
                    .id(),
                None => fragment.tree.get_mut(id).unwrap().insert_before(node).id(),
            };
            open.push((item, list));
        }
        let list = open.last().unwrap().1;
        let mut list = fragment.tree.get_mut(list).unwrap();
        let mut row = list.append(li.clone());
        if let Node::Element(element) = row.append_id(id).value() {
            element.name.local = "span".into();
        }
    }
}
