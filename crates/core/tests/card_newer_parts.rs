use teams_core::{AdaptiveCard, CardActionKind, CardElement, CardSpacing};

#[test]
fn a_person_in_a_card_is_shown_and_read_as_text() {
    let card = r#"{"type": "AdaptiveCard", "body": [
        {"type": "TextBlock", "text": "Approver"},
        {"type": "Container", "items": [{"type": "Component", "name": "graph.microsoft.com/user",
            "properties": {"id": "8:orgid:mara", "displayName": "Mara Lindqvist"}}]}
    ]}"#;
    let card = AdaptiveCard::parse(card).unwrap();
    assert_eq!(card.person_ids(), ["8:orgid:mara"]);
    assert_eq!(card.plain_text().unwrap(), "Approver\nMara Lindqvist");
}

#[test]
fn a_popover_button_opens_its_content_with_the_inputs_inside() {
    let card = r#"{"type": "AdaptiveCard", "body": [{"type": "Input.Text", "id": "reason"}], "actions": [
        {"type": "Action.Popover", "title": "Details", "popoverTitle": "More", "maxPopoverWidth": "300px",
         "content": {"type": "Container", "items": [
            {"type": "Input.Text", "id": "note"},
            {"type": "Component", "name": "graph.microsoft.com/user", "properties": {"id": "8:orgid:dana", "displayName": "Dana Demo"}}
         ]}},
        {"type": "Action.Popover", "title": "Nothing"},
        {"type": "Action.ResetInputs", "title": "Reset", "targetInputIds": ["reason"]},
        {"type": "Action.ResetInputs", "title": "Reset nothing"}
    ]}"#;
    let card = AdaptiveCard::parse(card).unwrap();
    let CardActionKind::Popover {
        card: content,
        max_width,
    } = &card.actions[0].kind
    else {
        panic!("a popover");
    };
    assert_eq!(*max_width, Some(300.));
    assert_eq!(content.items.len(), 2);
    assert_eq!(card.all_inputs().len(), 2);
    assert_eq!(card.person_ids(), ["8:orgid:dana"]);
    assert_eq!(
        card.actions[2].kind,
        CardActionKind::ResetInputs(vec!["reason".into()])
    );
    let clickable: Vec<bool> = card.actions.iter().map(|one| one.is_clickable()).collect();
    assert_eq!(clickable, [true, false, true, false]);
}

#[test]
fn columns_keep_their_gap_their_line_and_their_empty_neighbours() {
    let card = r#"{"type": "AdaptiveCard", "body": [
        {"type": "ColumnSet", "columns": [
            {"type": "Column", "width": "stretch"},
            {"type": "Column", "separator": true, "spacing": "large", "items": [{"type": "TextBlock", "text": "total"}]},
            {"type": "Column", "items": []},
            {"type": "Column", "style": "accent", "items": [{"type": "Hologram"}], "fallback": "drop"},
            {"type": "Hologram"},
            null
        ]},
        {"type": "ColumnSet", "columns": [
            {"type": "Column", "items": [{"type": "TextBlock", "text": ""}]},
            {"type": "Column", "items": [{"type": "TextBlock", "text": "x", "isVisible": false}]},
            {"type": "Column", "items": [{"type": "Hologram", "fallback": "drop"}]},
            {"type": "Column", "items": [{"type": "TextBlock", "text": "right"}]}
        ]},
        {"type": "ColumnSet", "columns": [{"type": "Column", "style": "accent"}]},
        {"type": "ColumnSet", "minHeight": "6px", "columns": [{"type": "Column"}]},
        {"type": "ColumnSet", "columns": [{"type": "Column"}, {"type": "Column", "items": []}]}
    ]}"#;
    let card = AdaptiveCard::parse(card).unwrap();
    assert_eq!(
        card.items.len(),
        4,
        "a set of only empty columns is left out"
    );
    let CardElement::Columns { columns, .. } = &card.items[0].element else {
        panic!("a column set");
    };
    let gaps: Vec<_> = columns
        .iter()
        .map(|column| (column.items.len(), column.separator, column.spacing))
        .collect();
    assert_eq!(
        gaps,
        [
            (0, false, CardSpacing::Default),
            (1, true, CardSpacing::Large),
            (0, false, CardSpacing::Default)
        ]
    );
    let CardElement::Columns { columns, .. } = &card.items[1].element else {
        panic!("a column set");
    };
    assert_eq!(
        columns.len(),
        4,
        "blank, hidden and dropped items leave their column"
    );
}

#[test]
fn a_column_with_only_unknown_items_gives_way_to_the_fallback() {
    let columns = r#"[{"type": "Column", "style": "accent", "items": [{"type": "Hologram"}]}]"#;
    let card = format!(
        r#"{{"type": "AdaptiveCard", "fallbackText": "Open it elsewhere", "body": [
            {{"type": "ColumnSet", "columns": {columns}}}]}}"#
    );
    let card = AdaptiveCard::parse(&card).unwrap();
    assert_eq!(card.plain_text().unwrap(), "Open it elsewhere");
}

#[test]
fn borders_and_round_corners_are_read_from_a_container() {
    let card = r#"{"type": "AdaptiveCard", "body": [{"type": "Container", "showBorder": true,
        "roundedCorners": true, "items": [{"type": "TextBlock", "text": "x", "grid.area": "left"}]}]}"#;
    let card = AdaptiveCard::parse(card).unwrap();
    let CardElement::Container { layout, items, .. } = &card.items[0].element else {
        panic!("a container");
    };
    assert!(layout.border && layout.rounded);
    assert_eq!(items[0].grid_area.as_deref(), Some("left"));
}
