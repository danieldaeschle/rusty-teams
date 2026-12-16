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
    pub send_outside_org: bool,
    pub external_audience: ExternalAudience,
    pub external_message: String,
    pub scheduled: bool,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

impl OutOfOfficeSettings {
    pub fn default_at(now: DateTime<Utc>) -> Self {
        let (start, end) = default_schedule(now);
        Self {
            enabled: false,
            internal_message: String::new(),
            send_outside_org: false,
            external_audience: ExternalAudience::ContactsOnly,
            external_message: String::new(),
            scheduled: false,
            start,
            end,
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
    let start = setting
        .scheduled_start
        .as_ref()
        .and_then(|value| mailbox_to_utc(value, fallback_zone))
        .unwrap_or(default_start);
    let end = setting
        .scheduled_end
        .as_ref()
        .and_then(|value| mailbox_to_utc(value, fallback_zone))
        .filter(|end| *end > start)
        .unwrap_or_else(|| {
            if default_end > start {
                default_end
            } else {
                start + Duration::hours(24)
            }
        });
    let send_outside_org = setting.external_audience != ExternalAudience::None;
    let external_audience = match setting.external_audience {
        ExternalAudience::None => ExternalAudience::ContactsOnly,
        audience => audience,
    };
    OutOfOfficeSettings {
        enabled: setting.status != AutomaticRepliesStatus::Disabled,
        internal_message: reply_html_to_plain(&setting.internal_reply_message),
        send_outside_org,
        external_audience,
        external_message: reply_html_to_plain(&setting.external_reply_message),
        scheduled: setting.status == AutomaticRepliesStatus::Scheduled,
        start,
        end,
    }
}

fn normalize_out_of_office(mut settings: OutOfOfficeSettings) -> OutOfOfficeSettings {
    settings.internal_message = settings.internal_message.trim().to_owned();
    let external = settings.external_message.trim();
    settings.external_message = if settings.send_outside_org && external.is_empty() {
        settings.internal_message.clone()
    } else {
        external.to_owned()
    };
    settings
}

pub fn to_mailbox(
    settings: &OutOfOfficeSettings,
    zone_name: Option<&str>,
) -> AutomaticRepliesSetting {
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
    let external_plain = if settings.send_outside_org {
        let trimmed = settings.external_message.trim();
        if trimmed.is_empty() {
            internal_plain
        } else {
            trimmed
        }
    } else {
        settings.external_message.trim()
    };
    let (scheduled_start, scheduled_end) = if status == AutomaticRepliesStatus::Scheduled {
        (
            Some(utc_to_mailbox(settings.start, zone_name)),
            Some(utc_to_mailbox(settings.end, zone_name)),
        )
    } else {
        (None, None)
    };
    AutomaticRepliesSetting {
        status,
        external_audience,
        scheduled_start,
        scheduled_end,
        internal_reply_message: plain_to_reply_html(internal_plain),
        external_reply_message: plain_to_reply_html(external_plain),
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
    match name {
        "nbsp" => Some(" ".to_owned()),
        "lt" => Some("<".to_owned()),
        "gt" => Some(">".to_owned()),
        "quot" => Some("\"".to_owned()),
        "apos" => Some("'".to_owned()),
        "amp" => Some("&".to_owned()),
        _ => {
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
    }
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

fn utc_to_mailbox(moment: DateTime<Utc>, zone_name: Option<&str>) -> MailboxDateTime {
    if let Some(zone) = zone_name
        && let Some(local) = teams_core::local_time(zone, moment)
    {
        return MailboxDateTime {
            date_time: local.naive_local(),
            time_zone: zone.to_owned(),
        };
    }
    MailboxDateTime {
        date_time: moment.naive_utc(),
        time_zone: "UTC".to_owned(),
    }
}

impl AppState {
    pub fn apply_automatic_replies(
        &mut self,
        replies: &AutomaticRepliesSetting,
        cx: &mut Context<Self>,
    ) {
        let now = Utc::now();
        let converted = from_mailbox(replies, self.mailbox_time_zone.as_deref(), now);
        let status_changed = self.apply_own_status_out_of_office(&converted, now);
        if self.out_of_office.as_ref() != Some(&converted) || status_changed {
            self.out_of_office = Some(converted);
            self.changed(cx);
        }
    }

    pub fn refresh_out_of_office(
        &mut self,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<OutOfOfficeSettings, String>> {
        let (tx, rx) = oneshot::channel();
        if self.mode.demo {
            let current = self
                .out_of_office
                .clone()
                .unwrap_or_else(|| OutOfOfficeSettings::default_at(Utc::now()));
            let _ = tx.send(Ok(current));
            return rx;
        }
        let Some(engine) = self
            .engine
            .clone()
            .filter(|_| self.mode.capabilities().work_presence)
        else {
            let current = self
                .out_of_office
                .clone()
                .unwrap_or_else(|| OutOfOfficeSettings::default_at(Utc::now()));
            let _ = tx.send(Ok(current));
            return rx;
        };
        let receiver = runtime::spawn(async move { engine.remote().mailbox_settings().await });
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(mailbox)) => this
                    .update(cx, |state, cx| {
                        if let Some(hours) = &mailbox.working_hours
                            && hours.time_zone.is_some()
                        {
                            state.mailbox_time_zone = hours.time_zone.clone();
                        }
                        if let Some(replies) = &mailbox.automatic_replies {
                            state.apply_automatic_replies(replies, cx);
                        }
                        state
                            .out_of_office
                            .clone()
                            .unwrap_or_else(|| OutOfOfficeSettings::default_at(Utc::now()))
                    })
                    .map_err(|error| error.to_string()),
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
        let (tx, rx) = oneshot::channel();
        if self.mode.read_only {
            let _ = tx.send(Err(tr("state.read_only.status")));
            return rx;
        }
        let settings = normalize_out_of_office(settings);
        if let Err(message) = validate_out_of_office(&settings) {
            let _ = tx.send(Err(message));
            return rx;
        }
        if self.mode.demo {
            self.apply_saved_out_of_office(settings, cx);
            let _ = tx.send(Ok(()));
            return rx;
        }
        let Some(engine) = self
            .engine
            .clone()
            .filter(|_| self.mode.capabilities().work_presence)
        else {
            let _ = tx.send(Err(tr("out_of_office.save_failed")));
            return rx;
        };
        let zone = self
            .mailbox_time_zone
            .clone()
            .or_else(|| self.own_time_zone.clone());
        let body = to_mailbox(&settings, zone.as_deref());
        let receiver =
            runtime::spawn(async move { engine.remote().set_automatic_replies(&body).await });
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(())) => {
                    let _ = this.update(cx, |state, cx| {
                        state.apply_saved_out_of_office(settings, cx);
                    });
                    Ok(())
                }
                Ok(Err(error)) => Err(error.to_string()),
                Err(_) => Err(tr("out_of_office.save_failed")),
            };
            let _ = tx.send(outcome);
        })
        .detach();
        rx
    }

    fn apply_own_status_out_of_office(
        &mut self,
        settings: &OutOfOfficeSettings,
        now: DateTime<Utc>,
    ) -> bool {
        let active = settings.is_active_at(now);
        let note = active.then(|| settings.internal_message.clone());
        let changed =
            self.own_status.out_of_office != active || self.own_status.out_of_office_note != note;
        self.own_status.out_of_office = active;
        self.own_status.out_of_office_note = note;
        changed
    }

    fn apply_saved_out_of_office(&mut self, settings: OutOfOfficeSettings, cx: &mut Context<Self>) {
        self.apply_own_status_out_of_office(&settings, Utc::now());
        let active = self.own_status.out_of_office;
        if let Some(me) = self.directory.me.clone() {
            let current = self.directory.presence_of(&me.user_id).kind();
            if active {
                self.directory
                    .set_presence(&me.user_id, PresenceKind::OutOfOffice);
            } else if current == PresenceKind::OutOfOffice {
                let restored = self
                    .own_status
                    .forced
                    .map(|forced| crate::own_status::presence_kind_for(forced.kind))
                    .unwrap_or(PresenceKind::Available);
                self.directory.set_presence(&me.user_id, restored);
            }
        }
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
            send_outside_org: true,
            external_audience: ExternalAudience::All,
            external_message: "External reply".to_owned(),
            scheduled: true,
            start,
            end,
        };
        let mailbox = to_mailbox(&settings, Some("W. Europe Standard Time"));
        assert_eq!(mailbox.status, AutomaticRepliesStatus::Scheduled);
        assert_eq!(mailbox.external_audience, ExternalAudience::All);
        assert_eq!(
            mailbox.scheduled_start.as_ref().unwrap().date_time,
            Utc.with_ymd_and_hms(2026, 7, 1, 10, 0, 0)
                .unwrap()
                .naive_utc()
        );

        let back = from_mailbox(&mailbox, None, start);
        assert_eq!(back.start, start);
        assert_eq!(back.end, end);
        assert_eq!(back.internal_message, "On leave");
        assert_eq!(back.external_message, "External reply");
        assert!(back.send_outside_org);
        assert!(back.scheduled);
    }

    #[test]
    fn external_message_falls_back_to_internal_when_blank() {
        let settings = OutOfOfficeSettings {
            enabled: true,
            internal_message: "Internal note".to_owned(),
            send_outside_org: true,
            external_audience: ExternalAudience::ContactsOnly,
            external_message: "  ".to_owned(),
            scheduled: false,
            ..OutOfOfficeSettings::default_at(Utc::now())
        };
        let mailbox = to_mailbox(&settings, None);
        assert_eq!(
            mailbox.external_reply_message,
            "<html><body><p>Internal note</p></body></html>"
        );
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
