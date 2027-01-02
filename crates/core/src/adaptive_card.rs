use std::collections::HashMap;

use serde_json::{Map, Value, json};

use crate::card_chart::{CardChart, is_chart_type, parse_chart};
use crate::card_date::format_card_dates;
use crate::card_inputs::{CardInput, RatingDisplay, merge_input_data, parse_input, parse_rating};
use crate::card_layout::{
    ContainerLayout, HorizontalAlignment, parse_color_hex, parse_horizontal_alignment,
};
use crate::card_people::{CardPeople, parse_people};
use crate::card_table::{CardTable, parse_table};
use crate::card_widgets::{
    CardBadge, CardCarousel, CardCodeBlock, CardCompoundButton, CardProgressBar, CardProgressRing,
    parse_badge, parse_carousel, parse_code_block, parse_compound_button, parse_progress_bar,
    parse_progress_ring,
};
use crate::card_width::TargetWidth;
use crate::markdown::{card_markdown_to_html, split_mentions};
use crate::spans::{FontSize, Span, html_to_spans};
use crate::stored::push_plain;

const SUPPORTED_URL_SCHEMES: [&str; 2] = ["https://", "http://"];
const SUPPORTED_CARD_VERSION: (u32, u32) = (1, 6);
const ADAPTIVE_CARDS_FEATURE: &str = "adaptiveCards";
const FALLBACK_DROP: &str = "drop";
const MAX_PRIMARY_ACTIONS: usize = 6;
const ACCENT_RUN_COLOR: u32 = 0xe08a5c;
const GOOD_RUN_COLOR: u32 = 0x22c55e;
const WARNING_RUN_COLOR: u32 = 0xfbbf24;
const ATTENTION_RUN_COLOR: u32 = 0xf87171;
const SUBTLE_RUN_COLOR: u32 = 0xa1a1a6;
const HIGHLIGHT_BACKGROUND: u32 = 0xfacc15;
const HIGHLIGHT_FOREGROUND: u32 = 0x18181b;
const ACTION_TYPE_PREFIX: &str = "Action.";
const INPUT_TYPE_PREFIX: &str = "Input.";
const OPEN_URL_ACTION: &str = "Action.OpenUrl";
const SUBMIT_ACTION: &str = "Action.Submit";
const EXECUTE_ACTION: &str = "Action.Execute";
const SHOW_CARD_ACTION: &str = "Action.ShowCard";
const TOGGLE_VISIBILITY_ACTION: &str = "Action.ToggleVisibility";
const RESET_INPUTS_ACTION: &str = "Action.ResetInputs";
const POPOVER_ACTION: &str = "Action.Popover";
const RUN_COMMANDS_ACTION: &str = "Action.RunCommands";
const ACTION_TYPES: [&str; 8] = [
    OPEN_URL_ACTION,
    SUBMIT_ACTION,
    EXECUTE_ACTION,
    SHOW_CARD_ACTION,
    TOGGLE_VISIBILITY_ACTION,
    RESET_INPUTS_ACTION,
    POPOVER_ACTION,
    RUN_COMMANDS_ACTION,
];
const TEAMS_SETTINGS_KEY: &str = "msteams";
pub const CARD_THEME: &str = "dark";
const MESSAGE_BACK_NAME: &str = "messageback";
const FORMS_POLL_TYPE_PREFIX: &str = "QuickPoll.";
const TASK_FETCH_NAME: &str = "task/fetch";
const EXECUTE_NAME: &str = "adaptiveCard/action";
const INVOKE_TYPE: &str = "invoke";
const SIGN_IN_TYPE: &str = "signin";
const TAB_INFO_TYPE: &str = "tab/tabInfoAction";
const ADD_APP_TYPES: [&str; 2] = ["appInstallToConversation", "addAppToConversation"];
const ADD_APP_UNAVAILABLE: &str = "Adding apps is not supported";
const AUTO_REFRESH_MEMBER_LIMIT: usize = 60;
const ICON_URL_PREFIX: &str = "icon:";
const PIXEL_SUFFIX: &str = "px";

#[derive(Debug, Clone, PartialEq)]
pub struct AdaptiveCard {
    pub teams_app_id: Option<String>,
    pub full_width: bool,
    pub items: Vec<CardItem>,
    pub actions: Vec<CardAction>,
    pub select_action: Option<CardAction>,
    pub refresh: Option<CardRefresh>,
    pub layout: ContainerLayout,
    pub source: Option<Value>,
    pub data: Value,
    pub has_own_data: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CardRefresh {
    pub action: ExecuteAction,
    pub user_ids: Option<Vec<String>>,
}

impl CardRefresh {
    pub fn runs_automatically(
        &self,
        member_count: Option<usize>,
        my_user_id: Option<&str>,
    ) -> bool {
        match &self.user_ids {
            Some(user_ids) => my_user_id.is_some_and(|me| {
                user_ids
                    .iter()
                    .any(|user_id| user_guid(user_id).eq_ignore_ascii_case(user_guid(me)))
            }),
            None => member_count.is_some_and(|count| count <= AUTO_REFRESH_MEMBER_LIMIT),
        }
    }
}

fn user_guid(user_id: &str) -> &str {
    user_id.rsplit(':').next().unwrap_or(user_id)
}

#[derive(Debug, Clone, PartialEq)]
pub struct CardItem {
    pub id: Option<String>,
    pub visible: bool,
    pub separator: bool,
    pub spacing: CardSpacing,
    pub stretch: bool,
    pub target_width: Option<TargetWidth>,
    pub grid_area: Option<String>,
    pub element: CardElement,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CardElement {
    Text(CardText),
    Image(CardImage),
    ImageSet(Vec<CardImage>),
    Columns {
        columns: Vec<CardColumn>,
        layout: ContainerLayout,
    },
    Container {
        layout: ContainerLayout,
        items: Vec<CardItem>,
        select_action: Option<CardAction>,
    },
    Facts(Vec<CardFact>),
    Media(CardMedia),
    Icon(CardIcon),
    Table(CardTable),
    CodeBlock(CardCodeBlock),
    Badge(CardBadge),
    ProgressBar(CardProgressBar),
    ProgressRing(CardProgressRing),
    CompoundButton(CardCompoundButton),
    Carousel(CardCarousel),
    Actions(Vec<CardAction>),
    Input(CardInput),
    Rating(RatingDisplay),
    Chart(CardChart),
    People(CardPeople),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardSpacing {
    None,
    Small,
    Default,
    Medium,
    Large,
    ExtraLarge,
    Padding,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextSize {
    Small,
    Default,
    Medium,
    Large,
    ExtraLarge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextColor {
    Default,
    Dark,
    Light,
    Accent,
    Good,
    Warning,
    Attention,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageSize {
    Auto,
    Stretch,
    Small,
    Medium,
    Large,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconSize {
    ExtraExtraSmall,
    ExtraSmall,
    Small,
    Standard,
    Medium,
    Large,
    ExtraLarge,
    ExtraExtraLarge,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ContainerStyle {
    #[default]
    Default,
    Emphasis,
    Accent,
    Good,
    Warning,
    Attention,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VerticalAlignment {
    #[default]
    Top,
    Center,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ColumnWidth {
    Auto,
    Stretch,
    Weighted(f32),
    Pixels(f32),
}

#[derive(Debug, Clone, PartialEq)]
pub struct CardText {
    pub spans: Vec<Span>,
    pub size: TextSize,
    pub bold: bool,
    pub color: TextColor,
    pub subtle: bool,
    pub wrap: bool,
    pub max_lines: Option<usize>,
    pub alignment: Option<HorizontalAlignment>,
    pub monospace: bool,
}

impl CardText {
    /// Code keeps its lines: `wrap` and `maxLines` only cut running text.
    pub fn has_code(&self) -> bool {
        self.spans
            .iter()
            .any(|span| matches!(span, Span::CodeBlock { .. }))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CardImage {
    pub url: String,
    pub size: ImageSize,
    pub width: Option<f32>,
    pub height: Option<f32>,
    pub person: bool,
    pub alt_text: Option<String>,
    pub alignment: HorizontalAlignment,
    pub background_color: Option<u32>,
    pub select_action: Option<CardAction>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CardMedia {
    pub poster_url: Option<String>,
    pub source_url: String,
    pub alt_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CardIcon {
    pub name: String,
    pub size: IconSize,
    pub color: TextColor,
    pub filled: bool,
    pub select_action: Option<CardAction>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CardColumn {
    /// A column with an id can be shown or hidden by `Action.ToggleVisibility`.
    pub id: Option<String>,
    pub visible: bool,
    /// A line between this column and the one before it.
    pub separator: bool,
    /// The gap to the column before it.
    pub spacing: CardSpacing,
    pub width: ColumnWidth,
    pub layout: ContainerLayout,
    pub target_width: Option<TargetWidth>,
    pub items: Vec<CardItem>,
    pub select_action: Option<CardAction>,
}

impl CardColumn {
    /// Whether the column is more than room between others.
    pub fn takes_room(&self) -> bool {
        !self.items.is_empty() || self.layout.takes_room() || self.layout.background_image.is_some()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CardFact {
    pub title: String,
    pub value: Vec<Span>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CardAction {
    pub id: Option<String>,
    pub title: String,
    pub kind: CardActionKind,
    pub enabled: bool,
    pub visible: bool,
    pub collects_inputs: bool,
    pub icon: Option<CardActionIcon>,
    pub secondary: bool,
    pub tooltip: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardActionIcon {
    Named(String),
    Url(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum CardActionKind {
    OpenUrl(String),
    Submit(SubmitAction),
    Execute(ExecuteAction),
    ShowCard(Box<AdaptiveCard>),
    /// The panel of a button that opens over the card.
    Popover {
        card: Box<AdaptiveCard>,
        max_width: Option<f32>,
    },
    ToggleVisibility(Vec<ToggleTarget>),
    /// The ids of the inputs that go back to what the card sent.
    ResetInputs(Vec<String>),
    /// Adaptive expressions that run sequentially against the card's live data.
    RunCommands(crate::card_expressions::RunCommandsAction),
    Unavailable(&'static str),
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitAction {
    pub data: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecuteAction {
    pub id: Option<String>,
    /// Optional in a card. The bot gets a copy of the action, so a missing one stays out.
    pub verb: Option<String>,
    pub data: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToggleTarget {
    pub element_id: String,
    pub visible: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InvokePayload {
    /// `None` only for a Microsoft Forms poll vote: a Teams web capture shows that invoke without
    /// a `name`, and the bot ignores the vote when one is set. Every other invoke has a name.
    pub name: Option<String>,
    pub value: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecuteTrigger {
    Manual,
    Automatic,
}

impl ExecuteTrigger {
    fn as_str(self) -> &'static str {
        match self {
            ExecuteTrigger::Manual => "manual",
            ExecuteTrigger::Automatic => "automatic",
        }
    }
}

impl SubmitAction {
    pub fn with_inputs(&self, values: &Map<String, Value>) -> SubmitAction {
        let mut data = merge_input_data(&self.data, values);
        if !values.is_empty() && self.is_message_back() {
            let mut sent = data.as_object().cloned().unwrap_or_default();
            sent.remove(TEAMS_SETTINGS_KEY);
            if let Some(settings) = data
                .get_mut(TEAMS_SETTINGS_KEY)
                .and_then(Value::as_object_mut)
            {
                settings.insert("value".to_owned(), Value::Object(sent));
            }
        }
        SubmitAction { data }
    }

    fn is_message_back(&self) -> bool {
        self.teams_settings()
            .and_then(|settings| string_field(settings, "type"))
            .is_some_and(|kind| kind.eq_ignore_ascii_case("messageBack"))
    }

    fn teams_settings(&self) -> Option<&Value> {
        self.data.get(TEAMS_SETTINGS_KEY)
    }

    /// True for the vote button of a Microsoft Forms poll: the card data holds a nested `data`
    /// object whose `Type` starts with `QuickPoll.` (Forms sends `QuickPoll.SubmitVote`).
    fn is_forms_poll_vote(&self) -> bool {
        self.data
            .get("data")
            .and_then(|data| string_field(data, "Type"))
            .is_some_and(|kind| kind.starts_with(FORMS_POLL_TYPE_PREFIX))
    }

    /// The value of a Forms poll vote: the card data without `msteams` (the input values are
    /// already merged in) plus the keys of an object `msteams.value` the data does not have yet.
    /// A `null` or missing `msteams.value` adds nothing.
    fn forms_vote_value(&self) -> Value {
        let mut value = self.data.as_object().cloned().unwrap_or_default();
        value.remove(TEAMS_SETTINGS_KEY);
        let extra = self
            .teams_settings()
            .and_then(|settings| settings.get("value"))
            .and_then(Value::as_object);
        for (key, item) in extra.into_iter().flatten() {
            value.entry(key.clone()).or_insert_with(|| item.clone());
        }
        Value::Object(value)
    }

    fn is_invoke(&self) -> bool {
        self.teams_settings()
            .and_then(|settings| string_field(settings, "type"))
            .is_some_and(|kind| kind.eq_ignore_ascii_case(INVOKE_TYPE))
    }

    fn invoke_value(&self) -> Option<&Value> {
        self.teams_settings()
            .filter(|_| self.is_invoke())
            .and_then(|settings| settings.get("value"))
    }

    pub fn is_task_fetch(&self) -> bool {
        self.teams_settings()
            .and_then(|settings| string_field(settings, "type"))
            .is_some_and(|kind| kind == TASK_FETCH_NAME)
    }

    pub fn payload(&self) -> InvokePayload {
        if self.is_task_fetch() {
            let mut data = self.data.as_object().cloned().unwrap_or_default();
            data.remove(TEAMS_SETTINGS_KEY);
            data.insert("type".to_owned(), json!(TASK_FETCH_NAME));
            return InvokePayload {
                name: Some(TASK_FETCH_NAME.to_owned()),
                value: task_value(Value::Object(data)),
            };
        }
        if let Some((name, value)) = self.invoke_value().and_then(|value| {
            let name = string_field(value, "type").filter(|name| !name.is_empty())?;
            Some((name, value))
        }) {
            return InvokePayload {
                name: Some(name.to_owned()),
                value: value.clone(),
            };
        }
        if self.is_forms_poll_vote() && (self.is_invoke() || self.is_message_back()) {
            return InvokePayload {
                name: None,
                value: self.forms_vote_value(),
            };
        }
        let message_back = self
            .teams_settings()
            .filter(|settings| {
                string_field(settings, "type").is_some_and(|kind| {
                    kind.eq_ignore_ascii_case("messageBack") || kind.eq_ignore_ascii_case("imBack")
                })
            })
            .and_then(|settings| settings.get("value"));
        InvokePayload {
            name: Some(MESSAGE_BACK_NAME.to_owned()),
            value: message_back.unwrap_or(&self.data).clone(),
        }
    }
}

impl ExecuteAction {
    pub fn payload(&self) -> InvokePayload {
        self.payload_for(ExecuteTrigger::Manual)
    }

    pub fn payload_for(&self, trigger: ExecuteTrigger) -> InvokePayload {
        let mut action = Map::new();
        action.insert("type".to_owned(), json!(EXECUTE_ACTION));
        if let Some(id) = &self.id {
            action.insert("id".to_owned(), json!(id));
        }
        if let Some(verb) = &self.verb {
            action.insert("verb".to_owned(), json!(verb));
        }
        action.insert("data".to_owned(), self.data.clone());
        InvokePayload {
            name: Some(EXECUTE_NAME.to_owned()),
            value: json!({"action": action, "trigger": trigger.as_str()}),
        }
    }
}

pub fn task_value(data: Value) -> Value {
    json!({"data": data, "context": {"theme": CARD_THEME}})
}

impl CardAction {
    pub fn with_inputs(&self, values: &Map<String, Value>) -> CardAction {
        let kind = match &self.kind {
            CardActionKind::Submit(submit) => CardActionKind::Submit(submit.with_inputs(values)),
            CardActionKind::Execute(execute) => CardActionKind::Execute(ExecuteAction {
                data: merge_input_data(&execute.data, values),
                ..execute.clone()
            }),
            other => other.clone(),
        };
        CardAction {
            kind,
            ..self.clone()
        }
    }

    /// What the button opens: a card below it or over it.
    pub fn opened_card(&self) -> Option<&AdaptiveCard> {
        match &self.kind {
            CardActionKind::ShowCard(card) | CardActionKind::Popover { card, .. } => Some(card),
            _ => None,
        }
    }

    fn opened_card_mut(&mut self) -> Option<&mut AdaptiveCard> {
        match &mut self.kind {
            CardActionKind::ShowCard(card) | CardActionKind::Popover { card, .. } => Some(card),
            _ => None,
        }
    }

    pub fn invoke_payload(&self) -> Option<InvokePayload> {
        match &self.kind {
            CardActionKind::Submit(submit) => Some(submit.payload()),
            CardActionKind::Execute(execute) => Some(execute.payload()),
            _ => None,
        }
    }

    pub fn is_clickable(&self) -> bool {
        self.enabled
            && !matches!(
                self.kind,
                CardActionKind::Unsupported | CardActionKind::Unavailable(_)
            )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionSplit {
    pub primary: Vec<usize>,
    pub overflow: Vec<usize>,
}

pub fn split_overflow(
    actions: &[CardAction],
    is_visible: impl Fn(&CardAction) -> bool,
) -> ActionSplit {
    let mut split = ActionSplit {
        primary: Vec::new(),
        overflow: Vec::new(),
    };
    for (index, action) in actions
        .iter()
        .enumerate()
        .filter(|(_, action)| is_visible(action))
    {
        if action.secondary || split.primary.len() >= MAX_PRIMARY_ACTIONS {
            split.overflow.push(index);
        } else {
            split.primary.push(index);
        }
    }
    split
}

impl AdaptiveCard {
    pub fn parse(content: &str) -> Option<AdaptiveCard> {
        Self::from_value(&serde_json::from_str(content).ok()?)
    }

    fn from_value(root: &Value) -> Option<AdaptiveCard> {
        if let Some(converted) = crate::legacy_card::as_adaptive_card(root) {
            return Self::from_value(&converted);
        }
        let own_data = root.get("$data").or_else(|| root.get("data"));
        let has_own_data = own_data.is_some();
        let data = own_data
            .or_else(|| root.get("$inheritedData"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        Self::from_source_with_data(root, data, has_own_data)
    }

    fn from_source_with_data(
        source: &Value,
        data: Value,
        has_own_data: bool,
    ) -> Option<AdaptiveCard> {
        let expanded_storage;
        let root = if source.get("$data").is_some()
            || source.get("$inheritedData").is_some()
            || !data.as_object().is_none_or(|m| m.is_empty())
            || source.to_string().contains("${")
        {
            expanded_storage = crate::card_expressions::expand_card_value(source, &data);
            &expanded_storage
        } else {
            source
        };
        let object = root.as_object()?;
        let mut items = parse_items(object.get("body"));
        let actions = parse_actions(object.get("actions"));
        if items.is_empty()
            && let Some(item) = fallback_item(root)
        {
            items.push(item);
        }
        if items.is_empty() && actions.is_empty() {
            return None;
        }
        // Teams documents the setting as `msteams` ("Full width Adaptive Card"); `msTeams` is
        // also seen.
        let full_width = [TEAMS_SETTINGS_KEY, "msTeams"]
            .iter()
            .filter_map(|key| object.get(*key))
            .filter_map(|settings| string_field(settings, "width"))
            .any(|width| width.eq_ignore_ascii_case("full"));
        Some(AdaptiveCard {
            teams_app_id: None,
            full_width,
            items,
            actions,
            select_action: parse_select_action(root),
            refresh: parse_refresh(root),
            layout: ContainerLayout::parse(root),
            source: Some(source.clone()),
            data,
            has_own_data,
        })
    }

    /// Runs `Action.RunCommands` against this card's data and returns an updated card.
    pub fn run_commands(
        &self,
        action: &crate::card_expressions::RunCommandsAction,
    ) -> std::result::Result<AdaptiveCard, String> {
        let mut data = self.data.clone();
        crate::card_expressions::execute_run_commands(action, &mut data)?;
        let source = self
            .source
            .as_ref()
            .ok_or_else(|| "card has no template source".to_owned())?;
        let mut next = Self::from_source_with_data(source, data, self.has_own_data)
            .ok_or_else(|| "card could not be rebuilt".to_owned())?;
        next.teams_app_id = self.teams_app_id.clone();
        preserve_child_card_state(self, &mut next);
        Ok(next)
    }

    /// Runs `action` against the card at `path` (action indices into `all_actions()`),
    /// updating only that card in place.
    pub fn run_commands_at_path(
        &self,
        path: &[usize],
        action: &crate::card_expressions::RunCommandsAction,
    ) -> std::result::Result<AdaptiveCard, String> {
        if path.is_empty() {
            return self.run_commands(action);
        }
        let mut root = self.clone();
        run_commands_along_path(&mut root, path, action)?;
        Ok(root)
    }

    /// Initial visibility of every element and action that has an id, nested cards included.
    pub fn element_visibility(&self) -> HashMap<String, bool> {
        let mut visibility = HashMap::new();
        collect_visibility(&self.items, &self.actions, &mut visibility);
        visibility
    }

    pub fn own_inputs(&self) -> Vec<CardInput> {
        let mut inputs = Vec::new();
        collect_inputs(&self.items, &mut inputs);
        inputs
    }

    pub fn all_inputs(&self) -> Vec<CardInput> {
        let mut inputs = self.own_inputs();
        for action in self.all_actions() {
            if let Some(card) = action.opened_card() {
                inputs.extend(card.all_inputs());
            }
        }
        inputs
    }

    pub fn all_actions(&self) -> Vec<&CardAction> {
        let mut actions: Vec<&CardAction> = self.actions.iter().collect();
        collect_item_actions(&self.items, &mut actions);
        actions
    }

    pub fn plain_text(&self) -> Option<String> {
        let mut lines = Vec::new();
        collect_lines(&self.items, &mut lines);
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    /// The accounts of the people the card shows, for their pictures.
    pub fn person_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        collect_person_ids(&self.items, &mut ids);
        for card in self
            .all_actions()
            .into_iter()
            .filter_map(CardAction::opened_card)
        {
            ids.extend(card.person_ids());
        }
        ids
    }

    /// The URL of every image the card can show, nested containers and cards behind a show-card button included.
    pub fn image_urls(&self) -> Vec<&str> {
        let mut urls = Vec::new();
        urls.extend(self.layout.background_image.as_deref());
        collect_image_urls(&self.items, &self.actions, &mut urls);
        urls
    }
}

fn collect_person_ids(items: &[CardItem], ids: &mut Vec<String>) {
    for item in items {
        if let CardElement::People(shown) = &item.element {
            ids.extend(
                shown
                    .people
                    .iter()
                    .filter_map(|person| person.user_id.clone()),
            );
        }
        for nested in item.element.nested_items() {
            collect_person_ids(nested, ids);
        }
    }
}

fn collect_image_urls<'card>(
    items: &'card [CardItem],
    actions: &'card [CardAction],
    urls: &mut Vec<&'card str>,
) {
    for item in items {
        match &item.element {
            CardElement::Image(image) => urls.push(&image.url),
            CardElement::ImageSet(images) => urls.extend(images.iter().map(|image| &*image.url)),
            CardElement::Actions(set) => collect_image_urls(&[], set, urls),
            CardElement::Carousel(carousel) => {
                for page in &carousel.pages {
                    urls.extend(page.layout.background_image.as_deref());
                }
            }
            CardElement::Container { layout, .. } => {
                urls.extend(layout.background_image.as_deref());
            }
            CardElement::Columns { columns, layout } => {
                urls.extend(layout.background_image.as_deref());
                for column in columns {
                    urls.extend(column.layout.background_image.as_deref());
                }
            }
            CardElement::Input(input) => {
                if let crate::card_inputs::CardInputKind::Text(text) = &input.kind {
                    if let Some(inline) = &text.inline_action {
                        urls.extend(inline.icon_url.as_deref());
                    }
                }
            }
            CardElement::Media(media) => {
                if let Some(poster) = &media.poster_url {
                    urls.push(poster);
                }
            }
            _ => {}
        }
        for nested in item.element.nested_items() {
            collect_image_urls(nested, &[], urls);
        }
    }
    for action in actions {
        if let Some(CardActionIcon::Url(url)) = &action.icon {
            urls.push(url);
        }
        if let Some(card) = action.opened_card() {
            urls.extend(card.image_urls());
        }
    }
}

fn collect_visibility(
    items: &[CardItem],
    actions: &[CardAction],
    visibility: &mut HashMap<String, bool>,
) {
    for item in items {
        if let Some(id) = &item.id {
            visibility.insert(id.clone(), item.visible);
        }
        if let CardElement::Columns { columns, .. } = &item.element {
            for column in columns {
                if let Some(id) = &column.id {
                    visibility.insert(id.clone(), column.visible);
                }
            }
        }
        for nested in item.element.nested_items() {
            collect_visibility(nested, &[], visibility);
        }
        if let CardElement::Actions(actions) = &item.element {
            collect_visibility(&[], actions, visibility);
        }
    }
    for action in actions {
        if let Some(id) = &action.id {
            visibility.insert(id.clone(), action.visible);
        }
        if let Some(card) = action.opened_card() {
            collect_visibility(&card.items, &card.actions, visibility);
        }
    }
}

fn collect_inputs(items: &[CardItem], inputs: &mut Vec<CardInput>) {
    for item in items {
        if let CardElement::Input(input) = &item.element {
            inputs.push(input.clone());
        }
        for nested in item.element.nested_items() {
            collect_inputs(nested, inputs);
        }
    }
}

fn collect_item_actions<'card>(items: &'card [CardItem], actions: &mut Vec<&'card CardAction>) {
    for item in items {
        if let CardElement::Actions(set) = &item.element {
            actions.extend(set);
        }
        for nested in item.element.nested_items() {
            collect_item_actions(nested, actions);
        }
    }
}

impl CardElement {
    /// The text of this element without that of the elements in it.
    pub fn push_own_lines(&self, lines: &mut Vec<String>) {
        match self {
            CardElement::Text(text) => push_line(lines, &text.spans),
            CardElement::Facts(facts) => {
                for fact in facts {
                    let mut line = format!("{}: ", fact.title);
                    push_plain(&mut line, &fact.value);
                    lines.push(line.trim().to_owned());
                }
            }
            CardElement::CodeBlock(block) => lines.push(block.code.clone()),
            CardElement::Badge(badge) if !badge.text.is_empty() => lines.push(badge.text.clone()),
            CardElement::CompoundButton(button) => {
                lines.push(button.title.clone());
                lines.extend(button.description.clone());
            }
            CardElement::ProgressRing(ring) => lines.extend(ring.label.clone()),
            CardElement::People(shown) => {
                let people = shown.people.iter();
                let names: Vec<&str> = people.map(|person| person.name.as_str()).collect();
                lines.push(names.join(", "));
            }
            _ => {}
        }
    }

    fn nested_items(&self) -> Vec<&[CardItem]> {
        match self {
            CardElement::Columns { columns, .. } => columns
                .iter()
                .map(|column| column.items.as_slice())
                .collect(),
            CardElement::Container { items, .. } => vec![items.as_slice()],
            CardElement::Table(table) => table
                .rows
                .iter()
                .flat_map(|row| &row.cells)
                .map(|cell| cell.items.as_slice())
                .collect(),
            CardElement::Carousel(carousel) => carousel
                .pages
                .iter()
                .map(|page| page.items.as_slice())
                .collect(),
            _ => Vec::new(),
        }
    }

    fn nested_items_mut(&mut self) -> Vec<&mut Vec<CardItem>> {
        match self {
            CardElement::Columns { columns, .. } => {
                columns.iter_mut().map(|c| &mut c.items).collect()
            }
            CardElement::Container { items, .. } => vec![items],
            CardElement::Table(table) => table
                .rows
                .iter_mut()
                .flat_map(|row| &mut row.cells)
                .map(|cell| &mut cell.items)
                .collect(),
            CardElement::Carousel(carousel) => {
                carousel.pages.iter_mut().map(|p| &mut p.items).collect()
            }
            _ => Vec::new(),
        }
    }
}

fn run_commands_along_path(
    card: &mut AdaptiveCard,
    path: &[usize],
    action: &crate::card_expressions::RunCommandsAction,
) -> std::result::Result<(), String> {
    let Some((&index, rest)) = path.split_first() else {
        *card = card.run_commands(action)?;
        return Ok(());
    };
    let Some(target) = action_at_mut(card, index).and_then(CardAction::opened_card_mut) else {
        return Err("nested card target not found".into());
    };
    run_commands_along_path(target, rest, action)
}

fn action_at_mut<'a>(card: &'a mut AdaptiveCard, target: usize) -> Option<&'a mut CardAction> {
    let mut current = 0usize;
    for act in &mut card.actions {
        if current == target {
            return Some(act);
        }
        current += 1;
    }
    action_in_items_mut(&mut card.items, target, &mut current)
}

fn action_in_items_mut<'a>(
    items: &'a mut [CardItem],
    target: usize,
    current: &mut usize,
) -> Option<&'a mut CardAction> {
    for item in items {
        match &mut item.element {
            CardElement::Actions(set) => {
                for act in set {
                    if *current == target {
                        return Some(act);
                    }
                    *current += 1;
                }
            }
            other => {
                for nested in other.nested_items_mut() {
                    if let Some(found) = action_in_items_mut(nested, target, current) {
                        return Some(found);
                    }
                }
            }
        }
    }
    None
}

fn preserve_child_card_state(prev: &AdaptiveCard, next: &mut AdaptiveCard) {
    let prev_actions = prev.all_actions();
    let mut next_idx = 0usize;
    while let Some(next_act) = action_at_mut(next, next_idx) {
        if let Some(old_child) = prev_actions.get(next_idx).and_then(|a| a.opened_card())
            && let Some(new_child) = next_act.opened_card_mut()
        {
            if old_child.has_own_data
                && let Some(source) = new_child.source.as_ref()
                && let Some(mut rebuilt) =
                    AdaptiveCard::from_source_with_data(source, old_child.data.clone(), true)
            {
                rebuilt.teams_app_id = new_child.teams_app_id.clone();
                preserve_child_card_state(old_child, &mut rebuilt);
                *new_child = rebuilt;
            } else {
                preserve_child_card_state(old_child, new_child);
            }
        }
        next_idx += 1;
    }
}

pub fn card_content_text(content: &str) -> Option<String> {
    AdaptiveCard::parse(content)?.plain_text()
}

fn collect_lines(items: &[CardItem], lines: &mut Vec<String>) {
    for item in items.iter().filter(|item| item.visible) {
        item.element.push_own_lines(lines);
        match &item.element {
            CardElement::Columns { columns, .. } => {
                for column in columns.iter().filter(|column| column.visible) {
                    collect_lines(&column.items, lines);
                }
            }
            element => {
                for nested in element.nested_items() {
                    collect_lines(nested, lines);
                }
            }
        }
    }
}

fn push_line(lines: &mut Vec<String>, spans: &[Span]) {
    let mut line = String::new();
    push_plain(&mut line, spans);
    let line = line.trim();
    if !line.is_empty() {
        lines.push(line.to_owned());
    }
}

pub(crate) fn parse_items(value: Option<&Value>) -> Vec<CardItem> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(parse_item)
        .collect()
}

fn parse_item(value: &Value) -> Option<CardItem> {
    let id = string_field(value, "id").map(str::to_owned);
    let visible = is_visible(value);
    if !visible && id.is_none() {
        return None;
    }
    let element = parse_element(value).or_else(|| fallback_element(value))?;
    Some(CardItem {
        id,
        visible,
        separator: value
            .get("separator")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        spacing: parse_spacing(string_field(value, "spacing")),
        stretch: string_field(value, "height")
            .is_some_and(|height| height.eq_ignore_ascii_case("stretch")),
        target_width: parse_target_width(value),
        grid_area: string_field(value, "grid.area").map(str::to_owned),
        element,
    })
}

fn parse_target_width(value: &Value) -> Option<TargetWidth> {
    string_field(value, "targetWidth").and_then(TargetWidth::parse)
}

fn parse_element(value: &Value) -> Option<CardElement> {
    if !requirements_met(value) {
        return None;
    }
    match string_field(value, "type")? {
        "TextBlock" => parse_text_block(value),
        "RichTextBlock" => parse_rich_text_block(value),
        "Image" => parse_image(value).map(CardElement::Image),
        "ImageSet" => parse_image_set(value),
        "ColumnSet" => parse_column_set(value),
        "Container" => parse_container(value),
        "FactSet" => parse_fact_set(value),
        "Media" => parse_media(value).map(CardElement::Media),
        "Icon" => parse_icon(value).map(CardElement::Icon),
        "Table" => parse_table(value),
        "CodeBlock" => parse_code_block(value),
        "Badge" => parse_badge(value),
        "ProgressBar" => parse_progress_bar(value),
        "ProgressRing" => parse_progress_ring(value),
        "CompoundButton" => parse_compound_button(value),
        "Carousel" => parse_carousel(value),
        "ActionSet" => parse_action_set(value),
        "Component" => parse_people(value).map(CardElement::People),
        "Rating" => Some(CardElement::Rating(parse_rating(value))),
        chart_type if is_chart_type(chart_type) => {
            parse_chart(value, chart_type).map(CardElement::Chart)
        }
        input_type if input_type.starts_with(INPUT_TYPE_PREFIX) => {
            parse_input(value, input_type).map(CardElement::Input)
        }
        _ => None,
    }
}

fn requirements_met(value: &Value) -> bool {
    value
        .get("requires")
        .and_then(Value::as_object)
        .is_none_or(|requires| {
            requires.iter().all(|(feature, version)| {
                feature.eq_ignore_ascii_case(ADAPTIVE_CARDS_FEATURE)
                    && version_supported(version.as_str().unwrap_or_default())
            })
        })
}

fn version_supported(version: &str) -> bool {
    let version = version.trim();
    if version == "*" {
        return true;
    }
    let mut parts = version
        .split('.')
        .map(|part| part.trim().parse::<u32>().unwrap_or(0));
    let required = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    required <= SUPPORTED_CARD_VERSION
}

fn fallback_element(value: &Value) -> Option<CardElement> {
    match value.get("fallback") {
        Some(Value::String(mode)) if mode.eq_ignore_ascii_case(FALLBACK_DROP) => return None,
        Some(fallback @ Value::Object(_)) => {
            if let Some(item) = parse_item(fallback) {
                return Some(item.element);
            }
        }
        _ => {}
    }
    fallback_item(value).map(|item| item.element)
}

fn fallback_item(value: &Value) -> Option<CardItem> {
    let text = string_field(value, "fallbackText").filter(|text| !text.trim().is_empty())?;
    Some(CardItem {
        id: None,
        visible: true,
        separator: false,
        spacing: CardSpacing::Default,
        stretch: false,
        target_width: None,
        grid_area: None,
        element: CardElement::Text(plain_text_block(vec![Span::Text(text.to_owned())])),
    })
}

fn plain_text_block(spans: Vec<Span>) -> CardText {
    CardText {
        spans,
        size: TextSize::Default,
        bold: false,
        color: TextColor::Default,
        subtle: false,
        wrap: true,
        max_lines: None,
        alignment: None,
        monospace: false,
    }
}

fn parse_text_block(value: &Value) -> Option<CardElement> {
    let text = string_field(value, "text").filter(|text| !text.trim().is_empty())?;
    let text = format_card_dates(text);
    let heading =
        string_field(value, "style").is_some_and(|style| style.eq_ignore_ascii_case("heading"));
    let size = parse_text_size(string_field(value, "size"));
    Some(CardElement::Text(CardText {
        spans: card_text_spans(value, &text),
        size: match size {
            TextSize::Default if heading => TextSize::Large,
            other => other,
        },
        bold: heading || string_field(value, "weight").is_some_and(is_bold_weight),
        color: parse_text_color(string_field(value, "color")),
        subtle: bool_field(value, "isSubtle"),
        wrap: bool_field(value, "wrap"),
        max_lines: value
            .get("maxLines")
            .and_then(Value::as_u64)
            .filter(|lines| *lines > 0)
            .map(|lines| lines as usize),
        alignment: parse_horizontal_alignment(string_field(value, "horizontalAlignment")),
        monospace: is_monospace(value),
    }))
}

fn is_monospace(value: &Value) -> bool {
    string_field(value, "fontType").is_some_and(|font| font.eq_ignore_ascii_case("monospace"))
}

fn parse_rich_text_block(value: &Value) -> Option<CardElement> {
    let spans: Vec<Span> = value
        .get("inlines")?
        .as_array()?
        .iter()
        .flat_map(parse_text_run)
        .collect();
    (!spans.is_empty()).then(|| {
        CardElement::Text(CardText {
            alignment: parse_horizontal_alignment(string_field(value, "horizontalAlignment")),
            ..plain_text_block(spans)
        })
    })
}

fn parse_text_run(value: &Value) -> Vec<Span> {
    let Some(text) = value
        .as_str()
        .or_else(|| string_field(value, "text"))
        .filter(|text| !text.is_empty())
    else {
        return Vec::new();
    };
    let mut spans = split_mentions(&format_card_dates(text));
    if is_monospace(value) {
        spans = spans
            .into_iter()
            .map(|span| match span {
                Span::Text(text) => Span::Code(text),
                other => other,
            })
            .collect();
    }
    if string_field(value, "weight").is_some_and(is_bold_weight) {
        spans = vec![Span::Bold(spans)];
    }
    if bool_field(value, "italic") {
        spans = vec![Span::Italic(spans)];
    }
    if bool_field(value, "strikethrough") {
        spans = vec![Span::Strike(spans)];
    }
    if bool_field(value, "underline") {
        spans = vec![Span::Underline(spans)];
    }
    if let Some(pixels) = run_font_pixels(string_field(value, "size")) {
        spans = vec![Span::Sized(FontSize::Pixels(pixels), spans)];
    }
    let highlight = bool_field(value, "highlight");
    let color = run_color(string_field(value, "color"), bool_field(value, "isSubtle"))
        .or(highlight.then_some(HIGHLIGHT_FOREGROUND));
    if color.is_some() || highlight {
        spans = vec![Span::Colored {
            color,
            background: highlight.then_some(HIGHLIGHT_BACKGROUND),
            children: spans,
        }];
    }
    let url = value
        .get("selectAction")
        .filter(|action| string_field(action, "type") == Some(OPEN_URL_ACTION))
        .and_then(|action| string_field(action, "url"))
        .filter(|url| is_supported_url(url));
    match url {
        Some(url) => vec![Span::Link {
            url: url.to_owned(),
            children: spans,
        }],
        None => spans,
    }
}

fn run_font_pixels(size: Option<&str>) -> Option<u16> {
    match parse_text_size(size) {
        TextSize::Small => Some(12),
        TextSize::Default if size.is_none() => None,
        TextSize::Default => Some(14),
        TextSize::Medium => Some(15),
        TextSize::Large => Some(18),
        TextSize::ExtraLarge => Some(21),
    }
}

fn run_color(color: Option<&str>, subtle: bool) -> Option<u32> {
    match parse_text_color(color) {
        TextColor::Accent => Some(ACCENT_RUN_COLOR),
        TextColor::Good => Some(GOOD_RUN_COLOR),
        TextColor::Warning => Some(WARNING_RUN_COLOR),
        TextColor::Attention => Some(ATTENTION_RUN_COLOR),
        TextColor::Default | TextColor::Dark | TextColor::Light => {
            subtle.then_some(SUBTLE_RUN_COLOR)
        }
    }
}

fn parse_image(value: &Value) -> Option<CardImage> {
    let url = string_field(value, "url").filter(|url| is_remote_image_url(url))?;
    Some(CardImage {
        url: url.to_owned(),
        size: parse_image_size(string_field(value, "size")),
        width: pixel_field(value, "width").or_else(|| pixel_field(value, "pixelWidth")),
        // "auto" and "stretch" are no pixel height: the image keeps its own aspect ratio.
        height: pixel_field(value, "height").or_else(|| pixel_field(value, "pixelHeight")),
        person: string_field(value, "style")
            .is_some_and(|style| style.eq_ignore_ascii_case("person")),
        alt_text: string_field(value, "altText")
            .filter(|text| !text.trim().is_empty())
            .map(str::to_owned),
        alignment: parse_horizontal_alignment(string_field(value, "horizontalAlignment"))
            .unwrap_or_default(),
        background_color: string_field(value, "backgroundColor").and_then(parse_color_hex),
        select_action: parse_select_action(value),
    })
}

fn parse_image_set(value: &Value) -> Option<CardElement> {
    let size = parse_image_size(string_field(value, "imageSize"));
    let images: Vec<CardImage> = value
        .get("images")?
        .as_array()?
        .iter()
        .filter(|image| is_visible(image))
        .filter_map(parse_image)
        .map(|image| match image.size {
            ImageSize::Auto => CardImage { size, ..image },
            _ => image,
        })
        .collect();
    (!images.is_empty()).then_some(CardElement::ImageSet(images))
}

fn parse_column_set(value: &Value) -> Option<CardElement> {
    let columns: Vec<CardColumn> = value
        .get("columns")?
        .as_array()?
        .iter()
        .filter_map(|column| {
            // A hidden column is kept only when it has an id, so a toggle can show it.
            let id = string_field(column, "id").map(str::to_owned);
            let visible = is_visible(column);
            if !visible && id.is_none() {
                return None;
            }
            // A column without items stays: cards use one to push the others apart. One with
            // items the app does not know goes, so that the card's fallback shows.
            let items = parse_items(column.get("items"));
            if items.is_empty() && !is_empty_column(column) {
                return None;
            }
            Some(CardColumn {
                id,
                visible,
                separator: bool_field(column, "separator"),
                spacing: parse_spacing(string_field(column, "spacing")),
                width: parse_column_width(column.get("width")),
                layout: ContainerLayout::parse(column),
                target_width: parse_target_width(column),
                items,
                select_action: parse_select_action(column),
            })
        })
        .collect();
    let layout = ContainerLayout::parse(value);
    let takes_room =
        columns.iter().any(CardColumn::takes_room) || (!columns.is_empty() && layout.takes_room());
    takes_room.then_some(CardElement::Columns { columns, layout })
}

/// Whether nothing is missing from a column of which no item is shown: it has none, or only
/// hidden ones and blank text.
fn is_empty_column(value: &Value) -> bool {
    let blank = |item: &Value| {
        let text = matches!(
            string_field(item, "type"),
            Some("TextBlock" | "RichTextBlock")
        );
        let dropped = string_field(item, "fallback")
            .is_some_and(|mode| mode.eq_ignore_ascii_case(FALLBACK_DROP));
        dropped || !is_visible(item) || text && requirements_met(item)
    };
    value.is_object()
        && string_field(value, "type").is_none_or(|name| name == "Column")
        && value
            .get("items")
            .and_then(Value::as_array)
            .is_none_or(|items| items.iter().all(blank))
}

fn parse_container(value: &Value) -> Option<CardElement> {
    let items = parse_items(value.get("items"));
    (!items.is_empty()).then(|| CardElement::Container {
        layout: ContainerLayout::parse(value),
        items,
        select_action: parse_select_action(value),
    })
}

fn card_text_spans(value: &Value, text: &str) -> Vec<Span> {
    if value
        .get(crate::legacy_card::HTML_TEXT)
        .and_then(Value::as_bool)
        == Some(true)
    {
        html_to_spans(text)
    } else {
        html_to_spans(&card_markdown_to_html(text))
    }
}

fn parse_fact_set(value: &Value) -> Option<CardElement> {
    let facts: Vec<CardFact> = value
        .get("facts")?
        .as_array()?
        .iter()
        .filter_map(|fact| {
            let title = string_field(fact, "title")?;
            let text = string_field(fact, "value").unwrap_or_default();
            Some(CardFact {
                title: format_card_dates(title),
                value: card_text_spans(fact, &format_card_dates(text)),
            })
        })
        .collect();
    (!facts.is_empty()).then_some(CardElement::Facts(facts))
}

fn parse_media(value: &Value) -> Option<CardMedia> {
    let source_url = value
        .get("sources")?
        .as_array()?
        .iter()
        .filter_map(|source| string_field(source, "url"))
        .find(|url| is_supported_url(url))?;
    Some(CardMedia {
        poster_url: string_field(value, "poster")
            .filter(|url| is_remote_image_url(url))
            .map(str::to_owned)
            .or_else(|| crate::youtube::poster_url(source_url)),
        source_url: source_url.to_owned(),
        alt_text: string_field(value, "altText")
            .filter(|text| !text.trim().is_empty())
            .map(str::to_owned),
    })
}

fn parse_icon(value: &Value) -> Option<CardIcon> {
    let name = string_field(value, "name").filter(|name| !name.trim().is_empty())?;
    Some(CardIcon {
        name: name.trim().to_owned(),
        size: parse_icon_size(string_field(value, "size")),
        color: parse_text_color(string_field(value, "color")),
        filled: string_field(value, "style")
            .is_some_and(|style| style.eq_ignore_ascii_case("filled")),
        select_action: parse_select_action(value),
    })
}

pub(crate) fn parse_select_action(value: &Value) -> Option<CardAction> {
    let action = parse_action_titled(value.get("selectAction")?, false)?;
    matches!(
        action.kind,
        CardActionKind::OpenUrl(_)
            | CardActionKind::Submit(_)
            | CardActionKind::Execute(_)
            | CardActionKind::ToggleVisibility(_)
            | CardActionKind::RunCommands(_)
    )
    .then_some(action)
}

fn parse_refresh(value: &Value) -> Option<CardRefresh> {
    let refresh = value.get("refresh")?;
    let action = parse_action_titled(refresh.get("action")?, false)?;
    let CardActionKind::Execute(execute) = action.kind else {
        return None;
    };
    Some(CardRefresh {
        action: execute,
        user_ids: refresh
            .get("userIds")
            .and_then(Value::as_array)
            .map(|user_ids| {
                user_ids
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            }),
    })
}

fn parse_action_set(value: &Value) -> Option<CardElement> {
    let actions = parse_actions(value.get("actions"));
    (!actions.is_empty()).then_some(CardElement::Actions(actions))
}

fn parse_actions(value: Option<&Value>) -> Vec<CardAction> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(action_or_fallback)
        .filter_map(parse_action)
        .collect()
}

pub(crate) fn parse_action(value: &Value) -> Option<CardAction> {
    parse_action_titled(value, true)
}

fn parse_action_titled(value: &Value, title_required: bool) -> Option<CardAction> {
    let id = string_field(value, "id").map(str::to_owned);
    let visible = is_visible(value);
    if !visible && id.is_none() {
        return None;
    }
    let action_type = string_field(value, "type")?;
    if !action_type.starts_with(ACTION_TYPE_PREFIX) {
        return None;
    }
    let title = string_field(value, "title")
        .map(str::trim)
        .filter(|title| !title.is_empty());
    let has_icon = string_field(value, "iconUrl")
        .and_then(parse_action_icon)
        .is_some();
    let title = match title {
        Some(title) => title,
        None if title_required && !has_icon => return None,
        None => "",
    };
    let data = || value.get("data").cloned().unwrap_or(Value::Null);
    let kind = match action_type {
        OPEN_URL_ACTION => string_field(value, "url")
            .filter(|url| is_supported_url(url))
            .map_or(CardActionKind::Unsupported, |url| {
                CardActionKind::OpenUrl(url.to_owned())
            }),
        SUBMIT_ACTION => submit_kind(data()),
        EXECUTE_ACTION => CardActionKind::Execute(ExecuteAction {
            id: id.clone(),
            verb: string_field(value, "verb").map(str::to_owned),
            data: data(),
        }),
        SHOW_CARD_ACTION => value
            .get("card")
            .and_then(AdaptiveCard::from_value)
            .map_or(CardActionKind::Unsupported, |card| {
                CardActionKind::ShowCard(Box::new(card))
            }),
        TOGGLE_VISIBILITY_ACTION => {
            let targets = parse_toggle_targets(value.get("targetElements"));
            if targets.is_empty() {
                CardActionKind::Unsupported
            } else {
                CardActionKind::ToggleVisibility(targets)
            }
        }
        POPOVER_ACTION => popover_card(value).map_or(CardActionKind::Unsupported, |card| {
            CardActionKind::Popover {
                card: Box::new(card),
                max_width: pixel_field(value, "maxPopoverWidth").filter(|width| *width > 0.),
            }
        }),
        RESET_INPUTS_ACTION => {
            let ids: Vec<String> = value
                .get("targetInputIds")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|id| id.as_str().map(str::to_owned))
                .collect();
            if ids.is_empty() {
                CardActionKind::Unsupported
            } else {
                CardActionKind::ResetInputs(ids)
            }
        }
        RUN_COMMANDS_ACTION => parse_run_commands(value)
            .map_or(CardActionKind::Unsupported, CardActionKind::RunCommands),
        _ => CardActionKind::Unsupported,
    };
    Some(CardAction {
        id,
        title: title.to_owned(),
        kind,
        enabled: value
            .get("isEnabled")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        visible,
        collects_inputs: !string_field(value, "associatedInputs")
            .is_some_and(|mode| mode.eq_ignore_ascii_case("none")),
        icon: string_field(value, "iconUrl").and_then(parse_action_icon),
        secondary: string_field(value, "mode")
            .is_some_and(|mode| mode.eq_ignore_ascii_case("secondary")),
        tooltip: string_field(value, "tooltip")
            .map(str::trim)
            .filter(|tooltip| !tooltip.is_empty())
            .map(str::to_owned),
    })
}

fn parse_run_commands(value: &Value) -> Option<crate::card_expressions::RunCommandsAction> {
    let parse_list = |key: &str| -> Vec<String> {
        match value.get(key) {
            Some(Value::String(s)) => {
                let t = s.trim();
                if t.is_empty() {
                    Vec::new()
                } else {
                    vec![t.to_owned()]
                }
            }
            Some(Value::Array(arr)) => arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        }
    };
    let commands = parse_list("commands");
    if commands.is_empty() {
        return None;
    }
    Some(crate::card_expressions::RunCommandsAction {
        commands,
        on_failure: parse_list("onFailure"),
    })
}

/// What the card brings for a button the app does not know or whose requirements it does not
/// meet. Only the buttons of a card and of an action set have one, as in Microsoft's renderer.
fn action_or_fallback(value: &Value) -> Option<&Value> {
    let known = string_field(value, "type").is_some_and(|name| ACTION_TYPES.contains(&name));
    if known && requirements_met(value) {
        return Some(value);
    }
    match value.get("fallback") {
        Some(Value::String(mode)) if mode.eq_ignore_ascii_case(FALLBACK_DROP) => None,
        Some(fallback @ Value::Object(_)) => action_or_fallback(fallback),
        _ => Some(value),
    }
}

fn popover_card(value: &Value) -> Option<AdaptiveCard> {
    let content = value.get("content")?;
    let title = string_field(value, "popoverTitle")
        .map(|title| json!({"type": "TextBlock", "weight": "bolder", "wrap": true, "text": title}));
    let body: Vec<Value> = title.into_iter().chain([content.clone()]).collect();
    AdaptiveCard::from_value(&json!({"type": "AdaptiveCard", "body": body}))
}

fn parse_action_icon(icon_url: &str) -> Option<CardActionIcon> {
    match icon_url.strip_prefix(ICON_URL_PREFIX) {
        Some(name) => Some(name.split(',').next()?.trim())
            .filter(|name| !name.is_empty())
            .map(|name| CardActionIcon::Named(name.to_owned())),
        None => is_remote_image_url(icon_url).then(|| CardActionIcon::Url(icon_url.to_owned())),
    }
}

fn submit_kind(data: Value) -> CardActionKind {
    let submit = SubmitAction { data };
    let settings_type = submit
        .teams_settings()
        .and_then(|settings| string_field(settings, "type"));
    let invoke_type = submit
        .invoke_value()
        .and_then(|value| string_field(value, "type"));
    let names_add_app = [settings_type, invoke_type]
        .into_iter()
        .flatten()
        .any(|name| {
            ADD_APP_TYPES
                .iter()
                .any(|known| known.eq_ignore_ascii_case(name))
        });
    if names_add_app {
        return CardActionKind::Unavailable(ADD_APP_UNAVAILABLE);
    }
    let open_url = |url: Option<&str>| {
        url.filter(|url| is_supported_url(url))
            .map_or(CardActionKind::Unsupported, |url| {
                CardActionKind::OpenUrl(url.to_owned())
            })
    };
    if settings_type.is_some_and(|name| name.eq_ignore_ascii_case(SIGN_IN_TYPE)) {
        let url = submit
            .teams_settings()
            .and_then(|settings| string_field(settings, "value"));
        return open_url(url);
    }
    if invoke_type == Some(TAB_INFO_TYPE) {
        let tab_info = submit.invoke_value().and_then(|value| value.get("tabInfo"));
        let url = tab_info
            .and_then(|info| string_field(info, "websiteUrl"))
            .filter(|url| is_supported_url(url))
            .or_else(|| tab_info.and_then(|info| string_field(info, "contentUrl")));
        return open_url(url);
    }
    CardActionKind::Submit(submit)
}

fn parse_toggle_targets(value: Option<&Value>) -> Vec<ToggleTarget> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|target| match target.as_str() {
            Some(element_id) => Some(ToggleTarget {
                element_id: element_id.to_owned(),
                visible: None,
            }),
            None => Some(ToggleTarget {
                element_id: string_field(target, "elementId")?.to_owned(),
                visible: target.get("isVisible").and_then(Value::as_bool),
            }),
        })
        .collect()
}

fn is_bold_weight(weight: &str) -> bool {
    weight.eq_ignore_ascii_case("bolder") || weight.eq_ignore_ascii_case("bold")
}

/// Pictures of cards and invites load without a click, so they may not reach plain http, this machine or the local network.
pub fn is_remote_image_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    match parsed.host() {
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.');
            name.contains('.') && name != "localhost" && !name.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(address)) => {
            !(address.is_private()
                || address.is_loopback()
                || address.is_link_local()
                || address.is_unspecified()
                || address.is_broadcast()
                || address.octets()[0] == 100 && (64..128).contains(&address.octets()[1]))
        }
        Some(url::Host::Ipv6(address)) => {
            let first = address.segments()[0];
            !(address.is_loopback()
                || address.is_unspecified()
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80
                || address.to_ipv4_mapped().is_some())
        }
        None => false,
    }
}

pub(crate) fn is_supported_url(url: &str) -> bool {
    SUPPORTED_URL_SCHEMES
        .iter()
        .any(|scheme| url.starts_with(scheme))
}

fn is_visible(value: &Value) -> bool {
    value
        .get("isVisible")
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

pub(crate) fn bool_field(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

pub(crate) fn string_field<'value>(value: &'value Value, key: &str) -> Option<&'value str> {
    value.get(key)?.as_str()
}

pub(crate) fn pixel_field(value: &Value, key: &str) -> Option<f32> {
    let field = value.get(key)?;
    let pixels = match field.as_str() {
        Some(text) => text
            .trim()
            .strip_suffix(PIXEL_SUFFIX)?
            .trim()
            .parse()
            .ok()?,
        None => field.as_f64()? as f32,
    };
    (pixels > 0.).then_some(pixels)
}

pub(crate) fn parse_column_width(value: Option<&Value>) -> ColumnWidth {
    let Some(value) = value else {
        return ColumnWidth::Stretch;
    };
    if let Some(weight) = value.as_f64() {
        return ColumnWidth::Weighted(weight as f32);
    }
    let Some(text) = value.as_str().map(str::trim) else {
        return ColumnWidth::Stretch;
    };
    if text.eq_ignore_ascii_case("auto") {
        return ColumnWidth::Auto;
    }
    if let Some(pixels) = text
        .strip_suffix(PIXEL_SUFFIX)
        .and_then(|number| number.trim().parse().ok())
    {
        return ColumnWidth::Pixels(pixels);
    }
    text.parse()
        .map(ColumnWidth::Weighted)
        .unwrap_or(ColumnWidth::Stretch)
}

pub(crate) fn parse_spacing(value: Option<&str>) -> CardSpacing {
    match value.map(str::to_ascii_lowercase).as_deref() {
        Some("none") => CardSpacing::None,
        Some("small") => CardSpacing::Small,
        Some("medium") => CardSpacing::Medium,
        Some("large") => CardSpacing::Large,
        Some("extralarge") => CardSpacing::ExtraLarge,
        Some("padding") => CardSpacing::Padding,
        _ => CardSpacing::Default,
    }
}

fn parse_text_size(value: Option<&str>) -> TextSize {
    match value.map(str::to_ascii_lowercase).as_deref() {
        Some("small") => TextSize::Small,
        Some("medium") => TextSize::Medium,
        Some("large") => TextSize::Large,
        Some("extralarge") => TextSize::ExtraLarge,
        _ => TextSize::Default,
    }
}

pub(crate) fn parse_text_color(value: Option<&str>) -> TextColor {
    match value.map(str::to_ascii_lowercase).as_deref() {
        Some("dark") => TextColor::Dark,
        Some("light") => TextColor::Light,
        Some("accent") => TextColor::Accent,
        Some("good") => TextColor::Good,
        Some("warning") => TextColor::Warning,
        Some("attention") => TextColor::Attention,
        _ => TextColor::Default,
    }
}

fn parse_image_size(value: Option<&str>) -> ImageSize {
    match value.map(str::to_ascii_lowercase).as_deref() {
        Some("stretch") => ImageSize::Stretch,
        Some("small") => ImageSize::Small,
        Some("medium") => ImageSize::Medium,
        Some("large") => ImageSize::Large,
        _ => ImageSize::Auto,
    }
}

fn parse_icon_size(value: Option<&str>) -> IconSize {
    match value.map(str::to_ascii_lowercase).as_deref() {
        Some("xxsmall") => IconSize::ExtraExtraSmall,
        Some("xsmall") => IconSize::ExtraSmall,
        Some("small") => IconSize::Small,
        Some("medium") => IconSize::Medium,
        Some("large") => IconSize::Large,
        Some("xlarge") => IconSize::ExtraLarge,
        Some("xxlarge") => IconSize::ExtraExtraLarge,
        _ => IconSize::Standard,
    }
}

pub(crate) fn parse_container_style(value: Option<&str>) -> ContainerStyle {
    match value.map(str::to_ascii_lowercase).as_deref() {
        Some("emphasis") => ContainerStyle::Emphasis,
        Some("accent") => ContainerStyle::Accent,
        Some("good") => ContainerStyle::Good,
        Some("warning") => ContainerStyle::Warning,
        Some("attention") => ContainerStyle::Attention,
        _ => ContainerStyle::Default,
    }
}

pub(crate) fn parse_vertical_alignment(value: Option<&str>) -> VerticalAlignment {
    match value.map(str::to_ascii_lowercase).as_deref() {
        Some("center") => VerticalAlignment::Center,
        Some("bottom") => VerticalAlignment::Bottom,
        _ => VerticalAlignment::Top,
    }
}

#[cfg(test)]
mod tests {
    use super::is_remote_image_url;

    #[test]
    fn card_images_only_load_from_public_https_hosts() {
        assert!(is_remote_image_url("https://cdn.contoso.com/a.png"));
        for url in [
            "http://cdn.contoso.com/a.png",
            "https://localhost/a.png",
            "https://printer/a.png",
            "https://127.0.0.1/a.png",
            "https://10.0.0.5/a.png",
            "https://192.168.1.1/a.png",
            "https://169.254.169.254/latest/meta-data",
            "https://100.64.0.1/a.png",
            "https://[::1]/a.png",
            "https://[fd00::1]/a.png",
            "https://[::ffff:10.0.0.1]/a.png",
            "file:///C:/a.png",
            "data:image/png;base64,AAAA",
        ] {
            assert!(!is_remote_image_url(url), "{url}");
        }
    }
}
