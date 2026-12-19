use std::borrow::Cow;

use app_base::ui_locale::{tr, tr_with};
use chrono::{DateTime, Duration, Local, NaiveDate, NaiveTime, TimeZone, Utc};
use gpui_kit::Context;
use graph::{AutomaticRepliesSetting, AutomaticRepliesStatus, ExternalAudience, MailboxDateTime};
use tokio::sync::oneshot;

use crate::app_state::{AppEvent, AppState};
use crate::data::PresenceKind;
use crate::runtime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutOfOfficeSettings {
    pub enabled: bool,
    pub internal_message: String,
    pub raw_internal_html: Option<String>,
    pub send_outside_org: bool,
    pub external_audience: ExternalAudience,
    pub external_message: String,
    pub raw_external_html: Option<String>,
    pub scheduled: bool,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub raw_start: Option<MailboxDateTime>,
    pub raw_end: Option<MailboxDateTime>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedOutOfOffice {
    pub settings: OutOfOfficeSettings,
    pub snapshot: Option<AutomaticRepliesSetting>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOutOfOfficeError {
    Conflict(Box<LoadedOutOfOffice>),
    Failed(String),
}

impl SaveOutOfOfficeError {
    pub fn message(&self) -> String {
        match self {
            Self::Conflict(_) => tr("out_of_office.conflict"),
            Self::Failed(message) => message.clone(),
        }
    }
}

impl OutOfOfficeSettings {
    pub fn default_at(now: DateTime<Utc>) -> Self {
        let (start, end) = default_schedule(now);
        Self {
            enabled: false,
            internal_message: String::new(),
            raw_internal_html: None,
            send_outside_org: false,
            external_audience: ExternalAudience::ContactsOnly,
            external_message: String::new(),
            raw_external_html: None,
            scheduled: false,
            start,
            end,
            raw_start: None,
            raw_end: None,
        }
    }

    pub fn is_active_at(&self, now: DateTime<Utc>) -> bool {
        self.enabled && (!self.scheduled || (self.start <= now && now < self.end))
    }
}

pub fn default_schedule(now: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
    let (local_start, _) = crate::call::schedule::default_window(now, &Local);
    let start = Local
        .from_local_datetime(&local_start)
        .earliest()
        .map_or(now, |moment| moment.with_timezone(&Utc));
    (start, start + Duration::hours(24))
}

pub fn from_mailbox(
    setting: &AutomaticRepliesSetting,
    fallback_zone: Option<&str>,
    now: DateTime<Utc>,
) -> OutOfOfficeSettings {
    let (default_start, default_end) = default_schedule(now);
    let parsed_start = setting
        .scheduled_start
        .as_ref()
        .and_then(|value| mailbox_to_utc(value, fallback_zone));
    let start = parsed_start.unwrap_or(default_start);
    let parsed_end = setting
        .scheduled_end
        .as_ref()
        .and_then(|value| mailbox_to_utc(value, fallback_zone))
        .filter(|end| *end > start);
    let end = parsed_end.unwrap_or_else(|| {
        if default_end > start {
            default_end
        } else {
            start + Duration::hours(24)
        }
    });
    let raw_start = setting
        .scheduled_start
        .clone()
        .filter(|_| parsed_start.is_some());
    let raw_end = setting
        .scheduled_end
        .clone()
        .filter(|_| parsed_end.is_some());
    let send_outside_org = setting.external_audience != ExternalAudience::None;
    let external_audience = match setting.external_audience {
        ExternalAudience::None => ExternalAudience::ContactsOnly,
        audience => audience,
    };
    OutOfOfficeSettings {
        enabled: setting.status != AutomaticRepliesStatus::Disabled,
        internal_message: reply_html_to_plain(&setting.internal_reply_message),
        raw_internal_html: Some(setting.internal_reply_message.clone()),
        send_outside_org,
        external_audience,
        external_message: reply_html_to_plain(&setting.external_reply_message),
        raw_external_html: Some(setting.external_reply_message.clone()),
        scheduled: setting.status == AutomaticRepliesStatus::Scheduled,
        start,
        end,
        raw_start,
        raw_end,
    }
}

fn keep_raw_html_if_unchanged(raw_html: Option<String>, plain: &str) -> Option<String> {
    raw_html.filter(|raw| reply_html_to_plain(raw).trim() == plain.trim())
}

fn normalize_out_of_office(mut settings: OutOfOfficeSettings) -> OutOfOfficeSettings {
    settings.internal_message = settings.internal_message.trim().to_owned();
    settings.raw_internal_html =
        keep_raw_html_if_unchanged(settings.raw_internal_html, &settings.internal_message);
    settings.external_message = settings.external_message.trim().to_owned();
    settings.raw_external_html =
        keep_raw_html_if_unchanged(settings.raw_external_html, &settings.external_message);
    if !(settings.enabled && settings.scheduled) {
        settings.raw_start = None;
        settings.raw_end = None;
    }
    settings
}

pub fn to_mailbox(settings: &OutOfOfficeSettings) -> AutomaticRepliesSetting {
    let status = if !settings.enabled {
        AutomaticRepliesStatus::Disabled
    } else if settings.scheduled {
        AutomaticRepliesStatus::Scheduled
    } else {
        AutomaticRepliesStatus::AlwaysEnabled
    };
    let external_audience = if settings.send_outside_org {
        settings.external_audience
    } else {
        ExternalAudience::None
    };
    let internal_plain = settings.internal_message.trim();
    let external_plain = settings.external_message.trim();
    let internal_reply_message =
        keep_raw_html_if_unchanged(settings.raw_internal_html.clone(), internal_plain)
            .unwrap_or_else(|| plain_to_reply_html(internal_plain));
    let external_reply_message =
        keep_raw_html_if_unchanged(settings.raw_external_html.clone(), external_plain)
            .unwrap_or_else(|| plain_to_reply_html(external_plain));
    let (scheduled_start, scheduled_end) = if status == AutomaticRepliesStatus::Scheduled {
        (
            Some(
                settings
                    .raw_start
                    .clone()
                    .unwrap_or_else(|| utc_to_mailbox(settings.start)),
            ),
            Some(
                settings
                    .raw_end
                    .clone()
                    .unwrap_or_else(|| utc_to_mailbox(settings.end)),
            ),
        )
    } else {
        (None, None)
    };
    AutomaticRepliesSetting {
        status,
        external_audience,
        scheduled_start,
        scheduled_end,
        internal_reply_message,
        external_reply_message,
    }
}

pub fn validate_out_of_office(settings: &OutOfOfficeSettings) -> Result<(), String> {
    if !settings.enabled {
        return Ok(());
    }
    if settings.internal_message.trim().is_empty() {
        return Err(tr("out_of_office.err_empty_message"));
    }
    if settings.scheduled && settings.end <= settings.start {
        return Err(tr("out_of_office.err_order"));
    }
    Ok(())
}

pub fn build_schedule_window(
    start_date: Option<NaiveDate>,
    start_time: NaiveTime,
    end_date: Option<NaiveDate>,
    end_time: NaiveTime,
    zone: &impl TimeZone,
) -> Result<(DateTime<Utc>, DateTime<Utc>), String> {
    let start_date = start_date.ok_or_else(|| tr("out_of_office.err_date"))?;
    let end_date = end_date.ok_or_else(|| tr("out_of_office.err_date"))?;
    let start = zone
        .from_local_datetime(&start_date.and_time(start_time))
        .earliest()
        .map(|moment| moment.with_timezone(&Utc))
        .ok_or_else(|| tr("out_of_office.err_time"))?;
    let end = zone
        .from_local_datetime(&end_date.and_time(end_time))
        .earliest()
        .map(|moment| moment.with_timezone(&Utc))
        .ok_or_else(|| tr("out_of_office.err_time"))?;
    if end <= start {
        return Err(tr("out_of_office.err_order"));
    }
    Ok((start, end))
}

pub fn summary_label(settings: Option<&OutOfOfficeSettings>) -> String {
    let Some(settings) = settings.filter(|settings| settings.enabled) else {
        return tr("settings.general.out_of_office_detail");
    };
    if !settings.scheduled {
        return tr("settings.general.out_of_office_on");
    }
    let format_moment = |moment: DateTime<Utc>| {
        let local = moment.with_timezone(&Local);
        format!(
            "{} {}",
            local.format("%b %-d"),
            local.format(app_base::format::clock_format())
        )
    };
    tr_with(
        "settings.general.out_of_office_scheduled",
        &[
            ("start", &format_moment(settings.start)),
            ("end", &format_moment(settings.end)),
        ],
    )
}

pub fn reply_html_to_plain(html: &str) -> String {
    let normalized = html.replace("\r\n", "\n").replace('\r', "\n");
    let stripped = strip_tag_block(
        &strip_tag_block(
            &strip_tag_block(&strip_comments(&normalized), "head"),
            "style",
        ),
        "script",
    );
    let mut output = String::with_capacity(stripped.len());
    let bytes = stripped.as_bytes();
    let mut index = 0;
    let mut skip_inter_tag_newline = false;
    while index < bytes.len() {
        if bytes[index] == b'<'
            && let Some(end_offset) = stripped[index..].find('>')
        {
            let tag = stripped[index + 1..index + end_offset].trim();
            let name = tag
                .trim_start_matches('/')
                .split(|ch: char| ch.is_whitespace() || ch == '/')
                .next()
                .unwrap_or("");
            let closing = tag.starts_with('/');
            if name.eq_ignore_ascii_case("br") {
                output.push('\n');
                skip_inter_tag_newline = true;
            } else if closing
                && (name.eq_ignore_ascii_case("p")
                    || name.eq_ignore_ascii_case("div")
                    || name.eq_ignore_ascii_case("li"))
            {
                if !output.ends_with('\n') {
                    output.push('\n');
                }
                skip_inter_tag_newline = true;
            }
            index += end_offset + 1;
            continue;
        }
        let ch = stripped[index..].chars().next().expect("valid utf-8");
        if ch == '\n' && skip_inter_tag_newline {
            index += 1;
            continue;
        }
        if !ch.is_ascii_whitespace() {
            skip_inter_tag_newline = false;
        }
        output.push(ch);
        index += ch.len_utf8();
    }
    let decoded = decode_entities(&output);
    let lines: Vec<Cow<'_, str>> = decoded
        .lines()
        .map(|line| Cow::Borrowed(line.trim_end()))
        .collect();
    let joined = lines.join("\n");
    let mut collapsed = String::with_capacity(joined.len());
    let mut empty_run = 0usize;
    for ch in joined.trim().chars() {
        if ch == '\n' {
            empty_run += 1;
            if empty_run <= 2 {
                collapsed.push('\n');
            }
        } else {
            empty_run = 0;
            collapsed.push(ch);
        }
    }
    collapsed
}

pub fn plain_to_reply_html(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let body = teams_core::plain_text_to_html(&trimmed.replace("\r\n", "\n").replace('\r', "\n"));
    format!("<html><body><p>{body}</p></body></html>")
}

fn strip_comments(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel_start) = input[cursor..].find("<!--") {
        let start = cursor + rel_start;
        result.push_str(&input[cursor..start]);
        if let Some(rel_end) = input[start + 4..].find("-->") {
            cursor = start + 4 + rel_end + 3;
        } else {
            cursor = input.len();
            break;
        }
    }
    result.push_str(&input[cursor..]);
    result
}

fn strip_tag_block(input: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let lower = input.to_ascii_lowercase();
    let mut result = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel_start) = lower[cursor..].find(&open) {
        let start = cursor + rel_start;
        let after_name = start + open.len();
        let next = input[after_name..].chars().next();
        if !matches!(next, Some('>' | ' ' | '\t' | '\n' | '/')) {
            result.push_str(&input[cursor..after_name]);
            cursor = after_name;
            continue;
        }
        result.push_str(&input[cursor..start]);
        if let Some(rel_end) = lower[after_name..].find(&close) {
            cursor = after_name + rel_end + close.len();
        } else {
            cursor = input.len();
            break;
        }
    }
    result.push_str(&input[cursor..]);
    result
}

fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(rel_amp) = text[cursor..].find('&') {
        let amp = cursor + rel_amp;
        out.push_str(&text[cursor..amp]);
        if let Some(rel_semi) = text[amp..].find(';')
            && rel_semi <= 10
            && let Some(decoded) = decode_entity(&text[amp + 1..amp + rel_semi])
        {
            out.push_str(&decoded);
            cursor = amp + rel_semi + 1;
            continue;
        }
        out.push('&');
        cursor = amp + 1;
    }
    out.push_str(&text[cursor..]);
    out
}

fn decode_entity(name: &str) -> Option<String> {
    let named = match name {
        "nbsp" => " ",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "amp" => "&",
        "ndash" => "–",
        "mdash" => "—",
        "lsquo" => "‘",
        "rsquo" => "’",
        "ldquo" => "“",
        "rdquo" => "”",
        "hellip" => "…",
        "bull" => "•",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "euro" => "€",
        "pound" => "£",
        "laquo" => "«",
        "raquo" => "»",
        "Auml" => "Ä",
        "Ouml" => "Ö",
        "Uuml" => "Ü",
        "auml" => "ä",
        "ouml" => "ö",
        "uuml" => "ü",
        "szlig" => "ß",
        "Agrave" => "À",
        "Aacute" => "Á",
        "Egrave" => "È",
        "Eacute" => "É",
        "Ecirc" => "Ê",
        "agrave" => "à",
        "aacute" => "á",
        "acirc" => "â",
        "ccedil" => "ç",
        "egrave" => "è",
        "eacute" => "é",
        "ecirc" => "ê",
        "euml" => "ë",
        "icirc" => "î",
        "iuml" => "ï",
        "ntilde" => "ñ",
        "ocirc" => "ô",
        "ugrave" => "ù",
        "ucirc" => "û",
        _ => "",
    };
    if !named.is_empty() {
        return Some(named.to_owned());
    }
    let digits = name.strip_prefix('#')?;
    let code = if let Some(hex) = digits
        .strip_prefix('x')
        .or_else(|| digits.strip_prefix('X'))
    {
        u32::from_str_radix(hex, 16).ok()?
    } else {
        digits.parse::<u32>().ok()?
    };
    char::from_u32(code).map(|ch| ch.to_string())
}

fn mailbox_to_utc(value: &MailboxDateTime, fallback_zone: Option<&str>) -> Option<DateTime<Utc>> {
    let zone = if value.time_zone.is_empty() {
        fallback_zone.unwrap_or("UTC")
    } else {
        value.time_zone.as_str()
    };
    teams_core::utc_from_zone(zone, value.date_time)
        .or_else(|| {
            fallback_zone.and_then(|fallback| teams_core::utc_from_zone(fallback, value.date_time))
        })
        .or_else(|| Some(Utc.from_utc_datetime(&value.date_time)))
}

fn utc_to_mailbox(moment: DateTime<Utc>) -> MailboxDateTime {
    MailboxDateTime {
        date_time: moment.naive_utc(),
        time_zone: "UTC".to_owned(),
    }
}

pub(crate) fn apply_effective_out_of_office(
    status: &mut teams_core::PresenceStatus,
    mailbox: Option<&OutOfOfficeSettings>,
    server: &(bool, Option<String>),
    now: DateTime<Utc>,
) -> bool {
    let (active, note) = match mailbox.filter(|settings| settings.is_active_at(now)) {
        Some(settings) => (true, Some(settings.internal_message.clone())),
        None => (server.0, server.1.clone()),
    };
    let changed = status.out_of_office != active || status.out_of_office_note != note;
    status.out_of_office = active;
    status.out_of_office_note = note;
    changed
}

pub fn require_verified_snapshot(
    is_demo: bool,
    expected: Option<AutomaticRepliesSetting>,
) -> Result<Option<AutomaticRepliesSetting>, String> {
    if is_demo {
        Ok(None)
    } else {
        expected
            .map(Some)
            .ok_or_else(|| tr("out_of_office.load_failed"))
    }
}

pub fn check_mailbox_conflict(
    expected: &AutomaticRepliesSetting,
    current: Option<&AutomaticRepliesSetting>,
) -> Result<(), String> {
    let Some(current) = current else {
        return Err(tr("out_of_office.load_failed"));
    };
    if expected != current {
        return Err(tr("out_of_office.conflict"));
    }
    Ok(())
}

impl AppState {
    pub fn apply_automatic_replies_if_current(
        &mut self,
        replies: &AutomaticRepliesSetting,
        generation: u64,
        read_seq: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.out_of_office_generation != generation || read_seq <= self.out_of_office_applied_seq
        {
            return false;
        }
        self.out_of_office_applied_seq = read_seq;
        self.apply_automatic_replies(replies, cx);
        true
    }

    pub fn apply_automatic_replies(
        &mut self,
        replies: &AutomaticRepliesSetting,
        cx: &mut Context<Self>,
    ) {
        let now = Utc::now();
        self.out_of_office_snapshot = Some(replies.clone());
        let converted = from_mailbox(replies, self.mailbox_time_zone.as_deref(), now);
        let status_changed = self.apply_own_status_out_of_office(&converted, now);
        let presence_changed = self.sync_own_presence_after_out_of_office();
        if self.out_of_office.as_ref() != Some(&converted) || status_changed || presence_changed {
            self.out_of_office = Some(converted.clone());
            if status_changed || presence_changed {
                cx.emit(AppEvent::Directory);
            }
            self.changed(cx);
        }
        self.schedule_out_of_office_boundary(&converted, now, cx);
    }

    pub fn refresh_out_of_office(
        &mut self,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<LoadedOutOfOffice, String>> {
        let (tx, rx) = oneshot::channel();
        if self.mode.demo {
            let current = self
                .out_of_office
                .clone()
                .unwrap_or_else(|| OutOfOfficeSettings::default_at(Utc::now()));
            let _ = tx.send(Ok(LoadedOutOfOffice {
                settings: current,
                snapshot: None,
            }));
            return rx;
        }
        let Some(engine) = self
            .engine
            .clone()
            .filter(|_| self.mode.capabilities().work_presence)
        else {
            let _ = tx.send(Err(tr("out_of_office.load_failed")));
            return rx;
        };
        let generation = self.out_of_office_generation;
        self.out_of_office_read_seq += 1;
        let read_seq = self.out_of_office_read_seq;
        let receiver = runtime::spawn(async move { engine.remote().mailbox_settings().await });
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(mailbox)) => match this.update(cx, |state, cx| {
                    if let Some(hours) = &mailbox.working_hours
                        && hours.time_zone.is_some()
                    {
                        state.mailbox_time_zone = hours.time_zone.clone();
                    }
                    if state.out_of_office_generation == generation
                        && read_seq > state.out_of_office_applied_seq
                    {
                        let Some(replies) = &mailbox.automatic_replies else {
                            return Err(tr("out_of_office.load_failed"));
                        };
                        state.apply_automatic_replies_if_current(replies, generation, read_seq, cx);
                        Ok(LoadedOutOfOffice {
                            settings: state.out_of_office.clone().unwrap_or_else(|| {
                                from_mailbox(
                                    replies,
                                    state.mailbox_time_zone.as_deref(),
                                    Utc::now(),
                                )
                            }),
                            snapshot: Some(replies.clone()),
                        })
                    } else if let (Some(settings), Some(snapshot)) = (
                        state.out_of_office.clone(),
                        state.out_of_office_snapshot.clone(),
                    ) {
                        Ok(LoadedOutOfOffice {
                            settings,
                            snapshot: Some(snapshot),
                        })
                    } else {
                        Err(tr("out_of_office.load_failed"))
                    }
                }) {
                    Ok(outcome) => outcome,
                    Err(error) => Err(error.to_string()),
                },
                Ok(Err(error)) => Err(error.to_string()),
                Err(_) => Err(tr("out_of_office.load_failed")),
            };
            let _ = tx.send(outcome);
        })
        .detach();
        rx
    }

    pub fn save_out_of_office(
        &mut self,
        settings: OutOfOfficeSettings,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<(), String>> {
        let expected = self.out_of_office_snapshot.clone();
        let checked = self.save_out_of_office_checked(settings, expected, cx);
        let (tx, rx) = oneshot::channel();
        cx.spawn(async move |_, _| {
            let outcome = match checked.await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(error.message()),
                Err(_) => Err(tr("out_of_office.save_failed")),
            };
            let _ = tx.send(outcome);
        })
        .detach();
        rx
    }

    pub fn save_out_of_office_checked(
        &mut self,
        settings: OutOfOfficeSettings,
        expected: Option<AutomaticRepliesSetting>,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<(), SaveOutOfOfficeError>> {
        let (tx, rx) = oneshot::channel();
        if self.mode.read_only {
            let _ = tx.send(Err(SaveOutOfOfficeError::Failed(tr(
                "state.read_only.status",
            ))));
            return rx;
        }
        if self.out_of_office_saving {
            let _ = tx.send(Err(SaveOutOfOfficeError::Failed(tr(
                "out_of_office.saving",
            ))));
            return rx;
        }
        let settings = normalize_out_of_office(settings);
        if let Err(message) = validate_out_of_office(&settings) {
            let _ = tx.send(Err(SaveOutOfOfficeError::Failed(message)));
            return rx;
        }
        let expected = match require_verified_snapshot(self.mode.demo, expected) {
            Ok(expected) => expected,
            Err(message) => {
                let _ = tx.send(Err(SaveOutOfOfficeError::Failed(message)));
                return rx;
            }
        };
        if self.mode.demo {
            self.out_of_office_generation += 1;
            self.out_of_office_read_seq += 1;
            self.apply_saved_out_of_office(settings, cx);
            let _ = tx.send(Ok(()));
            return rx;
        }
        let (Some(expected), Some(engine)) = (
            expected,
            self.engine
                .clone()
                .filter(|_| self.mode.capabilities().work_presence),
        ) else {
            let _ = tx.send(Err(SaveOutOfOfficeError::Failed(tr(
                "out_of_office.save_failed",
            ))));
            return rx;
        };
        self.out_of_office_generation += 1;
        self.out_of_office_read_seq += 1;
        self.out_of_office_saving = true;
        self.changed(cx);
        let body = to_mailbox(&settings);
        let request_body = body.clone();
        enum SaveOutcome {
            Saved,
            Conflict(graph::MailboxSettings),
            Error(String),
        }
        let receiver = runtime::spawn(async move {
            match engine.remote().mailbox_settings().await {
                Ok(mailbox) => {
                    if let Err(message) =
                        check_mailbox_conflict(&expected, mailbox.automatic_replies.as_ref())
                    {
                        return if mailbox.automatic_replies.is_some() {
                            SaveOutcome::Conflict(mailbox)
                        } else {
                            SaveOutcome::Error(message)
                        };
                    }
                }
                Err(error) => return SaveOutcome::Error(error.to_string()),
            }
            match engine.remote().set_automatic_replies(&request_body).await {
                Ok(()) => SaveOutcome::Saved,
                Err(error) => SaveOutcome::Error(error.to_string()),
            }
        });
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let outcome = match result {
                Ok(SaveOutcome::Saved) => {
                    let _ = this.update(cx, |state, cx| {
                        state.out_of_office_saving = false;
                        state.out_of_office_generation += 1;
                        state.out_of_office_read_seq += 1;
                        state.out_of_office_applied_seq = state.out_of_office_read_seq;
                        state.out_of_office_snapshot = Some(body);
                        state.apply_saved_out_of_office(settings, cx);
                    });
                    Ok(())
                }
                Ok(SaveOutcome::Conflict(mailbox)) => {
                    let latest = this.update(cx, |state, cx| {
                        state.out_of_office_saving = false;
                        state.out_of_office_generation += 1;
                        state.out_of_office_read_seq += 1;
                        state.out_of_office_applied_seq = state.out_of_office_read_seq;
                        if let Some(hours) = &mailbox.working_hours
                            && hours.time_zone.is_some()
                        {
                            state.mailbox_time_zone = hours.time_zone.clone();
                        }
                        mailbox.automatic_replies.as_ref().map(|replies| {
                            state.apply_automatic_replies(replies, cx);
                            LoadedOutOfOffice {
                                settings: state.out_of_office.clone().unwrap_or_else(|| {
                                    from_mailbox(
                                        replies,
                                        state.mailbox_time_zone.as_deref(),
                                        Utc::now(),
                                    )
                                }),
                                snapshot: Some(replies.clone()),
                            }
                        })
                    });
                    match latest {
                        Ok(Some(loaded)) => Err(SaveOutOfOfficeError::Conflict(Box::new(loaded))),
                        _ => Err(SaveOutOfOfficeError::Failed(tr(
                            "out_of_office.load_failed",
                        ))),
                    }
                }
                Ok(SaveOutcome::Error(message)) => {
                    let _ = this.update(cx, |state, cx| state.finish_failed_save(cx));
                    Err(SaveOutOfOfficeError::Failed(message))
                }
                Err(_) => {
                    let _ = this.update(cx, |state, cx| state.finish_failed_save(cx));
                    Err(SaveOutOfOfficeError::Failed(tr(
                        "out_of_office.save_failed",
                    )))
                }
            };
            let _ = tx.send(outcome);
        })
        .detach();
        rx
    }

    fn finish_failed_save(&mut self, cx: &mut Context<Self>) {
        self.out_of_office_saving = false;
        if let Some(current) = self.out_of_office.clone() {
            self.schedule_out_of_office_boundary(&current, Utc::now(), cx);
        }
        drop(self.refresh_out_of_office(cx));
        self.changed(cx);
    }

    fn apply_own_status_out_of_office(
        &mut self,
        settings: &OutOfOfficeSettings,
        now: DateTime<Utc>,
    ) -> bool {
        apply_effective_out_of_office(
            &mut self.own_status,
            Some(settings),
            &self.server_out_of_office,
            now,
        )
    }

    fn sync_own_presence_after_out_of_office(&mut self) -> bool {
        let Some(me) = self.directory.me.clone() else {
            return false;
        };
        let current = self.directory.presence_of(&me.user_id).kind();
        let active = self.own_status.out_of_office;
        if active && current != PresenceKind::OutOfOffice {
            self.directory
                .set_presence(&me.user_id, PresenceKind::OutOfOffice);
            return true;
        }
        if !active && current == PresenceKind::OutOfOffice {
            let restored = match self.own_status.forced {
                Some(forced) => crate::own_status::presence_kind_for(forced.kind),
                None => match teams_core::Availability::from_service(&self.own_status.availability)
                {
                    teams_core::Availability::Unknown => PresenceKind::Available,
                    availability => crate::data::presence_kind_of(availability),
                },
            };
            self.directory.set_presence(&me.user_id, restored);
            return true;
        }
        false
    }

    fn schedule_out_of_office_boundary(
        &self,
        settings: &OutOfOfficeSettings,
        now: DateTime<Utc>,
        cx: &mut Context<Self>,
    ) {
        if !settings.enabled || !settings.scheduled {
            return;
        }
        let target = if now < settings.start {
            settings.start
        } else if now < settings.end {
            settings.end
        } else {
            return;
        };
        let Ok(delay) = (target - now).to_std() else {
            return;
        };
        let generation = self.out_of_office_generation;
        cx.spawn(async move |this, cx| {
            crate::runtime::spawn(async move {
                tokio::time::sleep(delay).await;
            })
            .await
            .ok();
            this.update(cx, |state, cx| {
                if state.out_of_office_generation != generation {
                    return;
                }
                if let Some(current) = state.out_of_office.clone() {
                    let now = Utc::now();
                    let status_changed = state.apply_own_status_out_of_office(&current, now);
                    let presence_changed = state.sync_own_presence_after_out_of_office();
                    if status_changed || presence_changed {
                        cx.emit(AppEvent::Directory);
                        state.changed(cx);
                    }
                    state.schedule_out_of_office_boundary(&current, now, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn apply_saved_out_of_office(&mut self, settings: OutOfOfficeSettings, cx: &mut Context<Self>) {
        let now = Utc::now();
        self.apply_own_status_out_of_office(&settings, now);
        self.sync_own_presence_after_out_of_office();
        self.schedule_out_of_office_boundary(&settings, now, cx);
        self.out_of_office = Some(settings);
        cx.emit(AppEvent::Directory);
        self.changed(cx);
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn outlook_html_round_trips_through_plain_text() {
        let html = "<html><head><style type=\"text/css\">P {margin-top:0;}</style></head><body><p>I am away &amp; back Monday.</p><p>Line 2<br/>Line 3</p></body></html>";
        assert_eq!(
            reply_html_to_plain(html),
            "I am away & back Monday.\nLine 2\nLine 3"
        );
        assert_eq!(
            plain_to_reply_html("Line 1 <ok>\nLine 2"),
            "<html><body><p>Line 1 &lt;ok&gt;<br>Line 2</p></body></html>"
        );
        assert_eq!(plain_to_reply_html("   "), "");

        let apostrophe = "I'm away & out; see <notes> &amp;#x27;";
        let encoded = plain_to_reply_html(apostrophe);
        assert_eq!(reply_html_to_plain(&encoded), apostrophe);

        let noisy = "<html><!-- ignore <xml> --><head><script>alert(1)</script></head><body><p>One</p>\n<p>Two</p></body></html>";
        assert_eq!(reply_html_to_plain(noisy), "One\nTwo");
    }

    #[test]
    fn mailbox_round_trip_uses_zone_and_omits_disabled_dates() {
        let start = Utc.with_ymd_and_hms(2026, 7, 1, 8, 0, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 7, 3, 15, 30, 0).unwrap();
        let settings = OutOfOfficeSettings {
            enabled: true,
            internal_message: "On leave".to_owned(),
            raw_internal_html: None,
            send_outside_org: true,
            external_audience: ExternalAudience::All,
            external_message: "External reply".to_owned(),
            raw_external_html: None,
            scheduled: true,
            start,
            end,
            raw_start: None,
            raw_end: None,
        };
        let mailbox = to_mailbox(&settings);
        assert_eq!(mailbox.status, AutomaticRepliesStatus::Scheduled);
        assert_eq!(mailbox.external_audience, ExternalAudience::All);
        assert_eq!(mailbox.scheduled_start.as_ref().unwrap().time_zone, "UTC");
        assert_eq!(
            mailbox.scheduled_start.as_ref().unwrap().date_time,
            start.naive_utc()
        );

        let back = from_mailbox(&mailbox, None, start);
        assert_eq!(back.start, start);
        assert_eq!(back.end, end);
        assert_eq!(back.internal_message, "On leave");
        assert_eq!(back.external_message, "External reply");
        assert!(back.send_outside_org);
        assert!(back.scheduled);

        let overlap_second_hour = Utc.with_ymd_and_hms(2026, 10, 25, 1, 30, 0).unwrap();
        let overlap = to_mailbox(&OutOfOfficeSettings {
            start: overlap_second_hour,
            end: overlap_second_hour + Duration::hours(2),
            ..settings
        });
        assert_eq!(
            from_mailbox(&overlap, None, overlap_second_hour).start,
            overlap_second_hour
        );

        let named = reply_html_to_plain("<p>Cong&eacute; &ndash; &ldquo;hi&rdquo;</p>");
        assert_eq!(named, "Congé – “hi”");

        let iana_mailbox = AutomaticRepliesSetting {
            status: AutomaticRepliesStatus::Scheduled,
            external_audience: ExternalAudience::None,
            scheduled_start: Some(MailboxDateTime {
                date_time: Utc
                    .with_ymd_and_hms(2026, 7, 1, 10, 0, 0)
                    .unwrap()
                    .naive_utc(),
                time_zone: "Europe/Berlin".to_owned(),
            }),
            scheduled_end: Some(MailboxDateTime {
                date_time: Utc
                    .with_ymd_and_hms(2026, 7, 3, 17, 30, 0)
                    .unwrap()
                    .naive_utc(),
                time_zone: "Europe/Berlin".to_owned(),
            }),
            internal_reply_message: String::new(),
            external_reply_message: String::new(),
        };
        assert_eq!(from_mailbox(&iana_mailbox, None, start).start, start);
    }

    #[test]
    fn external_message_preserves_blank_text_instead_of_copying_internal() {
        let settings = OutOfOfficeSettings {
            enabled: true,
            internal_message: "Internal note".to_owned(),
            send_outside_org: true,
            external_audience: ExternalAudience::ContactsOnly,
            external_message: "  ".to_owned(),
            scheduled: false,
            ..OutOfOfficeSettings::default_at(Utc::now())
        };
        let mailbox = to_mailbox(&settings);
        assert_eq!(mailbox.external_reply_message, "");
    }

    #[test]
    fn effective_out_of_office_keeps_calendar_flag_when_mailbox_inactive() {
        let now = Utc.with_ymd_and_hms(2026, 7, 1, 8, 0, 0).unwrap();
        let mut status = teams_core::PresenceStatus::default();
        let disabled = OutOfOfficeSettings::default_at(now);
        let server = (true, Some("From calendar".to_owned()));
        assert!(apply_effective_out_of_office(
            &mut status,
            Some(&disabled),
            &server,
            now
        ));
        assert!(status.out_of_office);
        assert_eq!(status.out_of_office_note.as_deref(), Some("From calendar"));
    }

    #[test]
    fn untouched_outlook_markup_survives_schedule_only_save() {
        let start = Utc.with_ymd_and_hms(2026, 7, 1, 8, 0, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 7, 3, 15, 30, 0).unwrap();
        let raw_internal = "<html><body><p>See <a href=\"https://escalate.example\">escalation</a>.</p></body></html>";
        let raw_external = "<html><body><p>Visit <a href=\"https://status.example\">status page</a>.</p></body></html>";
        let incoming = AutomaticRepliesSetting {
            status: AutomaticRepliesStatus::AlwaysEnabled,
            external_audience: ExternalAudience::ContactsOnly,
            scheduled_start: None,
            scheduled_end: None,
            internal_reply_message: raw_internal.to_owned(),
            external_reply_message: raw_external.to_owned(),
        };
        let mut settings = from_mailbox(&incoming, None, start);
        assert_eq!(settings.internal_message, "See escalation.");
        settings.scheduled = true;
        settings.start = start;
        settings.end = end;
        let saved = to_mailbox(&normalize_out_of_office(settings.clone()));
        assert_eq!(saved.internal_reply_message, raw_internal);
        assert_eq!(saved.external_reply_message, raw_external);

        settings.internal_message = "Edited text".to_owned();
        let edited = to_mailbox(&normalize_out_of_office(settings));
        assert_eq!(
            edited.internal_reply_message,
            "<html><body><p>Edited text</p></body></html>"
        );
        assert_eq!(edited.external_reply_message, raw_external);
    }

    #[test]
    fn conflict_check_requires_snapshot_on_live_accounts() {
        let base = AutomaticRepliesSetting::default();
        assert!(require_verified_snapshot(false, None).is_err());
        assert_eq!(require_verified_snapshot(true, None), Ok(None));
        assert_eq!(
            require_verified_snapshot(false, Some(base.clone())),
            Ok(Some(base.clone()))
        );
        assert!(check_mailbox_conflict(&base, Some(&base)).is_ok());
        let remote_edited = AutomaticRepliesSetting {
            status: AutomaticRepliesStatus::AlwaysEnabled,
            ..base.clone()
        };
        assert_eq!(
            check_mailbox_conflict(&base, Some(&remote_edited)),
            Err(tr("out_of_office.conflict"))
        );
        assert_eq!(
            check_mailbox_conflict(&base, None),
            Err(tr("out_of_office.load_failed"))
        );
    }

    #[test]
    fn untouched_unknown_timezone_schedule_preserves_raw_endpoints() {
        let now = Utc.with_ymd_and_hms(2026, 7, 1, 8, 0, 0).unwrap();
        let raw_start = MailboxDateTime {
            date_time: Utc
                .with_ymd_and_hms(2026, 7, 1, 10, 0, 0)
                .unwrap()
                .naive_utc(),
            time_zone: "Exotic Zone".to_owned(),
        };
        let raw_end = MailboxDateTime {
            date_time: Utc
                .with_ymd_and_hms(2026, 7, 3, 17, 30, 0)
                .unwrap()
                .naive_utc(),
            time_zone: "Exotic Zone".to_owned(),
        };
        let incoming = AutomaticRepliesSetting {
            status: AutomaticRepliesStatus::Scheduled,
            external_audience: ExternalAudience::ContactsOnly,
            scheduled_start: Some(raw_start.clone()),
            scheduled_end: Some(raw_end.clone()),
            internal_reply_message: "Old note".to_owned(),
            external_reply_message: String::new(),
        };
        let mut settings = from_mailbox(&incoming, None, now);
        settings.internal_message = "Updated note".to_owned();
        let saved = to_mailbox(&normalize_out_of_office(settings.clone()));
        assert_eq!(saved.scheduled_start, Some(raw_start));
        assert_eq!(saved.scheduled_end, Some(raw_end.clone()));

        settings.raw_start = None;
        let edited_start = to_mailbox(&normalize_out_of_office(settings));
        assert_eq!(
            edited_start.scheduled_start.as_ref().unwrap().time_zone,
            "UTC"
        );
        assert_eq!(edited_start.scheduled_end, Some(raw_end));
    }

    #[test]
    fn validation_requires_message_and_ordered_window() {
        let now = Utc.with_ymd_and_hms(2026, 7, 1, 8, 0, 0).unwrap();
        let mut settings = OutOfOfficeSettings::default_at(now);
        assert!(validate_out_of_office(&settings).is_ok());

        settings.enabled = true;
        assert!(validate_out_of_office(&settings).is_err());

        settings.internal_message = "Away".to_owned();
        assert!(validate_out_of_office(&settings).is_ok());

        settings.scheduled = true;
        settings.end = settings.start;
        assert!(validate_out_of_office(&settings).is_err());
    }
}
