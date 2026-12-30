use std::cell::Cell;

use chrono::{
    DateTime, Datelike, FixedOffset, Local, NaiveDate, NaiveTime, Timelike, Utc, Weekday,
};

/// `Local` follows the daylight saving rules at the given instant, a fixed offset is the same all year.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    Local,
    Fixed(FixedOffset),
}

impl Zone {
    pub fn at(self, time: DateTime<Utc>) -> DateTime<FixedOffset> {
        match self {
            Zone::Local => time.with_timezone(&Local).fixed_offset(),
            Zone::Fixed(offset) => time.with_timezone(&offset),
        }
    }
}

impl From<FixedOffset> for Zone {
    fn from(offset: FixedOffset) -> Self {
        Zone::Fixed(offset)
    }
}

const BADGE_CAP: u32 = 99;
const WEEKDAY_WINDOW_DAYS: i64 = 6;
const TWELVE_HOUR_LOCALES: [&str; 6] = ["en-us", "en-ca", "en-ph", "en-au", "en-nz", "en-in"];
const DOTTED_LOCALES: [&str; 7] = ["de", "da", "nb", "no", "fi", "cs", "sk"];
const PADDED_DOT_LOCALES: [&str; 4] = ["ru", "pl", "tr", "uk"];
/// Regions whose week starts on Sunday (CLDR 49 `weekData`).
const SUNDAY_FIRST_REGIONS: [&str; 56] = [
    "ag", "as", "bd", "br", "bs", "bt", "bw", "bz", "ca", "co", "dm", "do", "et", "gt", "gu", "hk",
    "hn", "id", "il", "in", "is", "jm", "jp", "ke", "kh", "kr", "la", "mh", "mm", "mo", "mt", "mx",
    "mz", "ni", "np", "pa", "pe", "ph", "pk", "pr", "pt", "py", "sa", "sg", "sv", "th", "tt", "tw",
    "um", "us", "ve", "vi", "ws", "ye", "za", "zw",
];
/// Regions whose week starts on Saturday (CLDR 49 `weekData`).
const SATURDAY_FIRST_REGIONS: [&str; 14] = [
    "af", "bh", "dj", "dz", "eg", "iq", "ir", "jo", "kw", "ly", "om", "qa", "sd", "sy",
];
/// The region of a language tag without one (CLDR likely subtags). Any other language alone
/// starts on Monday, like an unknown locale.
const LANGUAGE_REGIONS: [(&str, &str); 5] = [
    ("ja", "jp"),
    ("ko", "kr"),
    ("he", "il"),
    ("ar", "eg"),
    ("fa", "ir"),
];
/// Languages that write a decimal comma (CLDR), except the locales below.
const DECIMAL_COMMA_LANGUAGES: [&str; 18] = [
    "de", "fr", "it", "es", "pt", "nl", "sv", "da", "nb", "no", "fi", "pl", "cs", "sk", "ru", "tr",
    "uk", "el",
];
const DECIMAL_POINT_LOCALES: [&str; 4] = ["de-ch", "de-li", "it-ch", "es-mx"];
const TWELVE_HOUR_CLOCK: &str = "%-I:%M %p";
const TWENTY_FOUR_HOUR_CLOCK: &str = "%H:%M";

/// Dates written from the year down with a unit after each number, and the time with the
/// meridiem first, as `Intl.DateTimeFormat` writes `ko-KR` and `zh-TW`:
/// "2026년 12월 18일", "오후 2:30", "2026年12月18日", "下午2:30".
#[derive(Debug, PartialEq, Eq)]
struct UnitDates {
    year_month: &'static str,
    date: &'static str,
    month_day: &'static str,
    day: &'static str,
    /// 12-hour clock; `%p` stands for a word of `meridiem`.
    clock: &'static str,
    /// A whole hour of the 12-hour clock, as the calendar grid labels its rows.
    hour: &'static str,
    /// Before noon, after noon.
    meridiem: [&'static str; 2],
    /// How a date range joins its ends, as `Intl.DateTimeFormat#formatRange`
    /// writes it: Korean elides the shared year and month after "~"
    /// ("2026년 12월 14일~18일"), Taiwan repeats both numeric dates around
    /// "至" ("2026/12/14至2026/12/18").
    range_elides: bool,
    range_joiner: &'static str,
    /// Between the date and the weekday after it.
    weekday_joiner: &'static str,
}

static KOREAN_DATES: UnitDates = UnitDates {
    year_month: "%Y년 %-m월",
    date: "%Y년 %-m월 %-d일",
    month_day: "%-m월 %-d일",
    day: "%-d일",
    clock: "%p %-I:%M",
    hour: "%p %-I시",
    meridiem: ["오전", "오후"],
    range_elides: true,
    range_joiner: "~",
    weekday_joiner: " ",
};

static TAIWAN_DATES: UnitDates = UnitDates {
    year_month: "%Y年%-m月",
    date: "%Y年%-m月%-d日",
    month_day: "%-m月%-d日",
    day: "%-d日",
    clock: "%p%-I:%M",
    hour: "%p%-I時",
    meridiem: ["上午", "下午"],
    range_elides: false,
    range_joiner: "至",
    weekday_joiner: " ",
};

static CHINA_DATES: UnitDates = UnitDates {
    clock: "%p%-I:%M",
    hour: "%p%-I时",
    range_elides: true,
    weekday_joiner: "",
    ..TAIWAN_DATES
};

static JAPANESE_DATES: UnitDates = UnitDates {
    clock: "%p%-I:%M",
    hour: "%p%-I時",
    meridiem: ["午前", "午後"],
    range_elides: true,
    range_joiner: "～",
    weekday_joiner: "",
    ..TAIWAN_DATES
};

impl UnitDates {
    /// The pattern with `%p` written out for `hour`: chrono only writes AM and PM.
    fn spell_meridiem(&self, pattern: &str, hour: u32) -> String {
        pattern.replace("%p", self.meridiem[usize::from(hour >= 12)])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateStyle {
    day_month: &'static str,
    day_month_year: &'static str,
    clock: &'static str,
    first_day: Weekday,
    decimal: char,
    /// Set for a format that writes a unit after each number of a date (Korean, Taiwan).
    units: Option<&'static UnitDates>,
}

thread_local! {
    static DATE_STYLE: Cell<Option<DateStyle>> = const { Cell::new(None) };
}

/// The regional format every label below uses; [`crate::regional::resolve`] builds it.
pub fn set_date_style(style: Option<DateStyle>) {
    DATE_STYLE.with(|current| current.set(style));
}

pub fn set_date_locale(locale: Option<&str>) {
    set_date_style(locale.map(date_style));
}

/// The style set on this thread; work moved to another thread sets it there with [`set_date_style`].
pub fn current_date_style() -> Option<DateStyle> {
    DATE_STYLE.with(Cell::get)
}

/// First day of the week of the regional format; Monday when it is unknown.
pub fn regional_first_day() -> Weekday {
    current_date_style().map_or(Weekday::Mon, |style| style.first_day)
}

/// First day of the week for a locale tag such as `en-CH` (CLDR region data).
pub fn first_day_for_locale(locale: &str) -> Weekday {
    let locale = locale.to_ascii_lowercase();
    let mut parts = locale.split(['-', '_']);
    let language = parts.next().unwrap_or_default();
    // A script such as `Hant` in `zh-Hant-TW` has four letters; `-u-` starts the extensions.
    let region = parts
        .take_while(|part| part.len() > 1)
        .find(|part| part.len() == 2)
        .or_else(|| {
            LANGUAGE_REGIONS
                .iter()
                .find(|(of, _)| *of == language)
                .map(|(_, region)| *region)
        });
    match region {
        Some(region) if SUNDAY_FIRST_REGIONS.contains(&region) => Weekday::Sun,
        Some(region) if SATURDAY_FIRST_REGIONS.contains(&region) => Weekday::Sat,
        _ => Weekday::Mon,
    }
}

/// chrono pattern of the regional clock. The Korean pattern's `%p` stands for 오전/오후, which
/// chrono would print as AM/PM, so print a time with [`clock_label`].
pub fn clock_format() -> &'static str {
    current_date_style().map_or(TWENTY_FOUR_HOUR_CLOCK, |style| style.clock)
}

/// The regional clock writes am/pm: "2:30 PM", "오후 2:30".
pub fn twelve_hour_clock() -> bool {
    current_date_style().is_some_and(|style| style.twelve_hour())
}

/// "14:30" / "2:30 PM" / "오후 2:30": a time of day on the regional clock.
pub fn clock_label(time: &impl Timelike) -> String {
    clock_label_in(current_date_style(), time)
}

pub fn clock_label_in(style: Option<DateStyle>, time: &impl Timelike) -> String {
    let time = NaiveTime::from_hms_opt(time.hour(), time.minute(), 0).unwrap_or_default();
    let clock = style.map_or(TWENTY_FOUR_HOUR_CLOCK, |style| style.clock);
    let pattern = match style.and_then(|style| style.units) {
        Some(units) => units.spell_meridiem(clock, time.hour()),
        None => clock.to_owned(),
    };
    time.format(&pattern).to_string()
}

/// "오후 1시": a whole hour of the 12-hour clock, when the regional format writes units.
pub fn unit_hour_label(hour: u32) -> Option<String> {
    let style = current_date_style().filter(DateStyle::twelve_hour)?;
    let units = style.units?;
    let time = NaiveTime::from_hms_opt(hour, 0, 0)?;
    let pattern = units.spell_meridiem(units.hour, hour);
    Some(time.format(&pattern).to_string())
}

impl DateStyle {
    /// The same patterns with a forced clock; a 12-hour region keeps its own am/pm spelling.
    pub fn with_twelve_hour(self, twelve_hour: bool) -> DateStyle {
        let clock = match (twelve_hour, self.twelve_hour()) {
            (true, true) | (false, false) => self.clock,
            (true, false) => self.units.map_or(TWELVE_HOUR_CLOCK, |units| units.clock),
            (false, true) => TWENTY_FOUR_HOUR_CLOCK,
        };
        DateStyle { clock, ..self }
    }

    pub fn with_first_day(self, first_day: Weekday) -> DateStyle {
        DateStyle { first_day, ..self }
    }

    pub fn twelve_hour(&self) -> bool {
        self.clock.contains("%p") || self.clock.contains("%P")
    }

    pub fn first_day(&self) -> Weekday {
        self.first_day
    }

    /// chrono pattern of the clock, such as `%H:%M`. Print a time with [`clock_label_in`]: the
    /// Korean pattern's `%p` stands for 오전/오후.
    pub fn clock(&self) -> &'static str {
        self.clock
    }

    fn month_first(&self) -> bool {
        self.day_month.starts_with("%-m")
    }

    fn day_number(&self) -> &'static str {
        if self.day_month.starts_with("%d") {
            "%d"
        } else {
            "%-d"
        }
    }
}

pub fn calendar_day_number(date: NaiveDate) -> String {
    date.format(current_date_style().map_or("%-d", |style| style.day_number()))
        .to_string()
}

/// Month name in the app language (`calendar.month.mNN`), not chrono's English `%B`.
pub fn month_name(date: NaiveDate) -> String {
    crate::ui_locale::tr(&format!("calendar.month.m{:02}", date.month()))
}

/// Greek has another ending beside a day, and the catalog has only the one that stands alone.
const GREEK_MONTHS_OF_A_DAY: [&str; 12] = [
    "Ιανουαρίου",
    "Φεβρουαρίου",
    "Μαρτίου",
    "Απριλίου",
    "Μαΐου",
    "Ιουνίου",
    "Ιουλίου",
    "Αυγούστου",
    "Σεπτεμβρίου",
    "Οκτωβρίου",
    "Νοεμβρίου",
    "Δεκεμβρίου",
];

const POLISH_MONTHS_OF_A_DAY: [&str; 12] = [
    "stycznia",
    "lutego",
    "marca",
    "kwietnia",
    "maja",
    "czerwca",
    "lipca",
    "sierpnia",
    "września",
    "października",
    "listopada",
    "grudnia",
];
const RUSSIAN_MONTHS_OF_A_DAY: [&str; 12] = [
    "января",
    "февраля",
    "марта",
    "апреля",
    "мая",
    "июня",
    "июля",
    "августа",
    "сентября",
    "октября",
    "ноября",
    "декабря",
];
const UKRAINIAN_MONTHS_OF_A_DAY: [&str; 12] = [
    "січня",
    "лютого",
    "березня",
    "квітня",
    "травня",
    "червня",
    "липня",
    "серпня",
    "вересня",
    "жовтня",
    "листопада",
    "грудня",
];
const SLOVAK_MONTHS_OF_A_DAY: [&str; 12] = [
    "januára",
    "februára",
    "marca",
    "apríla",
    "mája",
    "júna",
    "júla",
    "augusta",
    "septembra",
    "októbra",
    "novembra",
    "decembra",
];

/// Month name beside a day: "December", but "Δεκεμβρίου" and not "Δεκέμβριος".
pub fn month_name_of_a_day(date: NaiveDate) -> String {
    let months = match crate::ui_locale::active_language().as_str() {
        "el" => GREEK_MONTHS_OF_A_DAY,
        "pl" => POLISH_MONTHS_OF_A_DAY,
        "ru" => RUSSIAN_MONTHS_OF_A_DAY,
        "sk" => SLOVAK_MONTHS_OF_A_DAY,
        "uk" => UKRAINIAN_MONTHS_OF_A_DAY,
        "es" | "fr" | "it" | "nl" | "pt-BR" => return month_name(date).to_lowercase(),
        _ => return month_name(date),
    };
    months[date.month0() as usize].to_owned()
}

/// The word between day and month, the one before the year, and what follows it, as
/// `Intl.DateTimeFormat` writes a long date in the language of the app.
fn date_words() -> [&'static str; 3] {
    match crate::ui_locale::active_language().as_str() {
        "es" | "pt-BR" => [" de ", " de ", ""],
        "ru" => [" ", " ", " г."],
        "uk" => [" ", " ", " р."],
        "vi" => [" ", ", ", ""],
        _ => [" ", " ", ""],
    }
}

/// "November 2026" / "2026년 11월" — month title of the month grid.
pub fn month_year_label(date: NaiveDate) -> String {
    match current_date_style().and_then(|style| style.units) {
        Some(units) => date.format(units.year_month).to_string(),
        None => format!("{} {}", month_name(date), date.year()),
    }
}

const WEEKDAY_KEYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeekdayWidth {
    /// "Monday" / "Montag"
    Full,
    /// "Mon" / "Mo"
    Short,
    /// "M" / "M"
    Letter,
}

/// Weekday name in the app language; chrono's `%A`/`%a` are always English.
pub fn weekday_name(day: Weekday, width: WeekdayWidth) -> String {
    let key = WEEKDAY_KEYS[day.num_days_from_monday() as usize];
    match width {
        WeekdayWidth::Full => crate::ui_locale::tr(&format!("calendar.weekday.{key}")),
        WeekdayWidth::Short => crate::ui_locale::tr(&format!("calendar.weekday_short.{key}")),
        WeekdayWidth::Letter => crate::ui_locale::tr(&format!("calendar.weekday_short.{key}"))
            // Chinese short names share a prefix, as in 周五 and 週五 for Friday.
            .trim_start_matches(['周', '週'])
            .chars()
            .next()
            .map(String::from)
            .unwrap_or_default(),
    }
}

pub fn calendar_range_label(start: NaiveDate, end: NaiveDate) -> String {
    let style = current_date_style();
    if let Some(style) = style
        && let Some(units) = style.units
    {
        let from = start.format(units.date);
        if start == end {
            return from.to_string();
        }
        if !units.range_elides {
            return format!(
                "{}{}{}",
                start.format(style.day_month_year),
                units.range_joiner,
                end.format(style.day_month_year)
            );
        }
        let to = if start.year() != end.year() {
            units.date
        } else if start.month() != end.month() {
            units.month_day
        } else {
            units.day
        };
        return format!("{from}{}{}", units.range_joiner, end.format(to));
    }
    let day = |date: NaiveDate| {
        date.format(style.map_or("%-d", |style| style.day_number()))
            .to_string()
    };
    let (start_month, end_month) = (month_name_of_a_day(start), month_name_of_a_day(end));
    if style.is_none_or(|style| style.month_first()) {
        let to = format!("{end_month} {}, {}", day(end), end.year());
        return if start == end {
            to
        } else if start.year() != end.year() {
            format!("{start_month} {}, {} - {to}", day(start), start.year())
        } else if start.month() != end.month() {
            format!("{start_month} {} - {to}", day(start))
        } else {
            format!("{start_month} {}-{}, {}", day(start), day(end), end.year())
        };
    }
    if style.is_some_and(|style| style.day_month.ends_with('.')) {
        // German and other dotted styles: "16.–20. November 2026".
        let to = format!("{}. {end_month} {}", day(end), end.year());
        return if start == end {
            to
        } else if start.year() != end.year() {
            format!("{}. {start_month} {} – {to}", day(start), start.year())
        } else if start.month() != end.month() {
            format!("{}. {start_month} – {to}", day(start))
        } else {
            format!("{}.–{to}", day(start))
        };
    }
    if crate::ui_locale::active_language() != "en" {
        let [before_month, before_year, after_year] = date_words();
        let year = |date: NaiveDate| format!("{before_year}{}{after_year}", date.year());
        let day = |date: NaiveDate| date.day();
        let to = format!("{}{before_month}{end_month}{}", day(end), year(end));
        return if start == end {
            to
        } else if start.year() != end.year() {
            let from = format!("{}{before_month}{start_month}", day(start));
            format!("{from}{} - {to}", year(start))
        } else if start.month() != end.month() {
            format!("{}{before_month}{start_month} - {to}", day(start))
        } else {
            format!("{}-{to}", day(start))
        };
    }
    let to = format!("{} {end_month}, {}", day(end), end.year());
    if start == end {
        to
    } else if start.year() != end.year() {
        format!("{} {start_month}, {} - {to}", day(start), start.year())
    } else if start.month() != end.month() {
        format!("{} {start_month} - {to}", day(start))
    } else {
        format!("{}-{to}", day(start))
    }
}

/// Numeric day and month in the order of the account's display language, as `Intl.DateTimeFormat` does in Teams.
pub fn date_style(locale: &str) -> DateStyle {
    let locale = locale.to_ascii_lowercase();
    let language = locale.split(['-', '_']).next().unwrap_or_default();
    let units = match locale.as_str() {
        "zh-tw" => Some(&TAIWAN_DATES),
        _ if language == "ko" => Some(&KOREAN_DATES),
        _ if language == "zh" => Some(&CHINA_DATES),
        _ if language == "ja" => Some(&JAPANESE_DATES),
        _ => None,
    };
    let twelve_hour = TWELVE_HOUR_LOCALES.contains(&locale.as_str());
    let clock = match units {
        // CLDR `ko` and `zh-TW` keep the 12-hour clock: "오후 2:30", "下午2:30".
        Some(units) if units.weekday_joiner == " " => units.clock,
        _ if !twelve_hour => "%H:%M",
        _ if locale == "en-au" || locale == "en-nz" || locale == "en-in" => "%-I:%M %P",
        _ => "%-I:%M %p",
    };
    let (day_month, day_month_year) = match language {
        _ if locale == "en-us" || locale == "en-ph" || locale == "en-ca" => {
            ("%-m/%-d", "%-m/%-d/%Y")
        }
        "ja" | "zh" => ("%-m/%-d", "%Y/%-m/%-d"),
        "ko" => ("%-m. %-d.", "%Y. %-m. %-d."),
        "nl" => ("%-d-%-m", "%-d-%-m-%Y"),
        "sv" => ("%-d/%-m", "%Y-%m-%d"),
        language if DOTTED_LOCALES.contains(&language) => ("%-d.%-m.", "%-d.%-m.%Y"),
        language if PADDED_DOT_LOCALES.contains(&language) => ("%d.%m", "%d.%m.%Y"),
        _ => ("%d/%m", "%d/%m/%Y"),
    };
    let decimal_comma = DECIMAL_COMMA_LANGUAGES.contains(&language)
        && !DECIMAL_POINT_LOCALES.contains(&locale.as_str());
    DateStyle {
        day_month,
        day_month_year,
        clock,
        first_day: first_day_for_locale(&locale),
        decimal: if decimal_comma { ',' } else { '.' },
        units,
    }
}

/// "18/12/2026 14:19" / "12/18/2026 2:19 PM": date and clock of the regional format, for quoted-message headers.
pub fn quote_time_label(time: DateTime<Utc>) -> String {
    quote_time_label_in(current_date_style(), time, Zone::Local)
}

pub fn quote_time_label_in(
    style: Option<DateStyle>,
    time: DateTime<Utc>,
    offset: impl Into<Zone>,
) -> String {
    let local = offset.into().at(time);
    let Some(style) = style else {
        return local.format("%d/%m/%Y %H:%M").to_string();
    };
    format!(
        "{} {}",
        local.format(style.day_month_year),
        clock_label_in(Some(style), &local)
    )
}

/// "16.11." / "11/16": numeric day and month of the regional format.
pub fn day_month_label(date: NaiveDate) -> String {
    date.format(current_date_style().map_or("%b %-d", |style| style.day_month))
        .to_string()
}

/// "16.11.2026" / "11/16/2026": numeric date of the regional format.
pub fn date_label(date: NaiveDate) -> String {
    date.format(current_date_style().map_or("%b %-d, %Y", |style| style.day_month_year))
        .to_string()
}

/// "Mon, 16.11." / "Mon, 11/16" / "12. 18. (목)": short weekday in the app language, date in
/// the regional format.
pub fn weekday_date_label(date: NaiveDate) -> String {
    let weekday = weekday_name(date.weekday(), WeekdayWidth::Short);
    if writes_units() {
        return format!("{} ({weekday})", day_month_label(date));
    }
    format!("{weekday}, {}", day_month_label(date))
}

/// "Thu 16.11.2026" / "2026. 11. 16. (목)": short weekday and the numeric date with the year.
pub fn weekday_date_year_label(date: NaiveDate) -> String {
    let weekday = weekday_name(date.weekday(), WeekdayWidth::Short);
    if writes_units() {
        return format!("{} ({weekday})", date_label(date));
    }
    format!("{weekday} {}", date_label(date))
}

/// "Thursday, 16. November 2026" / "2026년 11월 16일 목요일": full weekday and the long date.
pub fn weekday_long_date_label(date: NaiveDate) -> String {
    let weekday = weekday_name(date.weekday(), WeekdayWidth::Full);
    if let Some(units) = current_date_style().and_then(|style| style.units) {
        return format!("{}{}{weekday}", long_date_label(date), units.weekday_joiner);
    }
    format!("{weekday}, {}", long_date_label(date))
}

/// The regional format writes units after the numbers, and the weekday after the date.
pub fn writes_units() -> bool {
    current_date_style().is_some_and(|style| style.units.is_some())
}

/// "16. November 2026" / "November 16, 2026" / "16 November 2026" / "2026년 11월 16일".
pub fn long_date_label(date: NaiveDate) -> String {
    let style = current_date_style();
    if let Some(units) = style.and_then(|style| style.units) {
        return date.format(units.date).to_string();
    }
    let month = month_name_of_a_day(date);
    let day = date.day();
    if style.is_none_or(|style| style.month_first()) {
        format!("{month} {day}, {}", date.year())
    } else if style.is_some_and(|style| style.day_month.ends_with('.')) {
        format!("{day}. {month} {}", date.year())
    } else {
        let [before_month, before_year, after_year] = date_words();
        let year = date.year();
        format!("{day}{before_month}{month}{before_year}{year}{after_year}")
    }
}

/// A number with `decimals` places and the regional decimal separator: "1,5" in Austria.
pub fn decimal_label(value: f64, decimals: usize) -> String {
    let text = format!("{value:.decimals$}");
    match current_date_style().map_or('.', |style| style.decimal) {
        '.' => text,
        separator => text.replace('.', &separator.to_string()),
    }
}

fn is_cjk_ideograph(character: char) -> bool {
    matches!(
        character,
        '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{20000}'..='\u{2FA1F}'
            | '\u{30000}'..='\u{3134F}'
            | '\u{31350}'..='\u{323AF}'
    )
}

/// As in Teams: brackets and punctuation do not count, and one word gives one letter.
pub fn initials(name: &str) -> String {
    let plain = without_brackets(name);
    let plain = if plain.contains(char::is_alphanumeric) {
        plain.as_str()
    } else {
        name
    };
    let words: Vec<&str> = plain
        .split_whitespace()
        .map(|word| word.trim_start_matches(|character: char| !character.is_alphanumeric()))
        .filter(|word| !word.is_empty())
        .collect();
    if let Some(first) = words
        .first()
        .and_then(|word| word.chars().next())
        .filter(|character| is_cjk_ideograph(*character))
    {
        return first.to_string();
    }
    let letters: Vec<char> = match words.as_slice() {
        [] => return "?".to_owned(),
        [single] => single.chars().take(1).collect(),
        [first, .., last] => first.chars().take(1).chain(last.chars().take(1)).collect(),
    };
    letters.into_iter().flat_map(char::to_uppercase).collect()
}

/// Teams letters a team tile from the first and last word, split at spaces and underscores, in their own case.
pub fn team_initials(name: &str) -> String {
    let words: Vec<&str> = name
        .split([' ', '_'])
        .filter(|word| word.chars().next().is_some_and(char::is_alphanumeric))
        .collect();
    match words.as_slice() {
        [] => "?".to_owned(),
        [single] => single.chars().take(1).collect(),
        [first, .., last] => first.chars().take(1).chain(last.chars().take(1)).collect(),
    }
}

/// "Mara" of "Mara Lindqvist" and of "Lindqvist, Mara".
pub fn first_name(name: &str) -> &str {
    if let Some((family, rest)) = name.split_once(',') {
        let is_title = |word: &str| word.chars().filter(|letter| letter.is_uppercase()).count() > 1;
        if let Some(given) = first_word_of(rest).filter(|word| !is_title(word)) {
            return given;
        }
        return first_word_of(family).unwrap_or(name);
    }
    first_word_of(name).unwrap_or(name)
}

fn first_word_of(text: &str) -> Option<&str> {
    text.split_whitespace()
        .map(|word| word.trim_matches(','))
        .find(|word| !word.is_empty())
}

fn without_brackets(name: &str) -> String {
    let mut depth = 0usize;
    name.chars()
        .filter(|character| match character {
            '(' | '[' | '{' | '<' => {
                depth += 1;
                false
            }
            ')' | ']' | '}' | '>' => {
                depth = depth.saturating_sub(1);
                false
            }
            _ => depth == 0,
        })
        .collect()
}

pub fn badge_text(count: u32) -> String {
    if count > BADGE_CAP {
        format!("{BADGE_CAP}+")
    } else {
        count.to_string()
    }
}

pub fn file_size_label(bytes: u64) -> String {
    const KIB: f64 = 1024.;
    let value = bytes as f64;
    if value < KIB {
        format!("{bytes} B")
    } else if value < KIB * KIB {
        format!("{:.0} KB", value / KIB)
    } else {
        format!("{} MB", decimal_label(value / (KIB * KIB), 1))
    }
}

/// `release` is the tag the build counts as, `v0.11.0` or `v0.12.0-nightly.202612210911`.
pub fn short_version(build_id: &str, release: &str) -> String {
    let commit = build_id.split('-').next().unwrap_or(build_id);
    format!("{release} ({commit})")
}

pub fn list_time_label(time: DateTime<Utc>, today: NaiveDate, offset: impl Into<Zone>) -> String {
    list_time_label_in(current_date_style(), time, today, offset)
}

pub fn list_time_label_in(
    style: Option<DateStyle>,
    time: DateTime<Utc>,
    today: NaiveDate,
    offset: impl Into<Zone>,
) -> String {
    let local = offset.into().at(time);
    let day = local.date_naive();
    let days_ago = (today - day).num_days();
    if days_ago <= 0 {
        clock_label_in(style, &local)
    } else if days_ago <= WEEKDAY_WINDOW_DAYS {
        weekday_name(local.weekday(), WeekdayWidth::Short)
    } else {
        local
            .format(style.map_or("%b %-d", |style| style.day_month))
            .to_string()
    }
}

/// The last activity next to a channel name: the time today, else day and month, with the year once older.
pub fn channel_time_label(
    time: DateTime<Utc>,
    today: NaiveDate,
    offset: impl Into<Zone>,
) -> String {
    channel_time_label_in(current_date_style(), time, today, offset)
}

pub fn channel_time_label_in(
    style: Option<DateStyle>,
    time: DateTime<Utc>,
    today: NaiveDate,
    offset: impl Into<Zone>,
) -> String {
    let local = offset.into().at(time);
    if local.date_naive() >= today {
        return clock_label_in(style, &local);
    }
    let pattern = if local.year() == today.year() {
        style.map_or("%b %-d", |style| style.day_month)
    } else {
        style.map_or("%b %-d, %Y", |style| style.day_month_year)
    };
    local.format(pattern).to_string()
}

pub fn post_time_label(time: DateTime<Utc>, today: NaiveDate, offset: impl Into<Zone>) -> String {
    post_time_label_in(current_date_style(), time, today, offset)
}

pub fn post_time_label_in(
    style: Option<DateStyle>,
    time: DateTime<Utc>,
    today: NaiveDate,
    offset: impl Into<Zone>,
) -> String {
    let local = offset.into().at(time);
    let clock = clock_label_in(style, &local);
    match past_day_label_in(style, local.date_naive(), today) {
        Some(day) => format!("{day} {clock}"),
        None => clock,
    }
}

/// The day beside the time of a past message: "Yesterday", "Tue", "12/21".
/// Nothing for today.
pub fn group_day_label(day: NaiveDate, today: NaiveDate) -> Option<String> {
    past_day_label_in(current_date_style(), day, today)
}

fn past_day_label_in(style: Option<DateStyle>, day: NaiveDate, today: NaiveDate) -> Option<String> {
    let days_ago = (today - day).num_days();
    if days_ago <= 0 {
        return None;
    }
    if days_ago == 1 {
        return Some(crate::ui_locale::tr("regional.yesterday"));
    }
    if days_ago <= WEEKDAY_WINDOW_DAYS {
        return Some(weekday_name(day.weekday(), WeekdayWidth::Short));
    }
    let pattern = if day.year() == today.year() {
        style.map_or("%b %-d", |style| style.day_month)
    } else {
        style.map_or("%b %-d, %Y", |style| style.day_month_year)
    };
    Some(day.format(pattern).to_string())
}

pub fn day_label(day: NaiveDate, today: NaiveDate) -> String {
    if day == today {
        crate::ui_locale::tr("regional.today")
    } else if today.pred_opt() == Some(day) {
        crate::ui_locale::tr("regional.yesterday")
    } else if writes_units() {
        format!(
            "{} ({})",
            long_date_label(day),
            weekday_name(day.weekday(), WeekdayWidth::Short)
        )
    } else {
        format!(
            "{}, {}",
            weekday_name(day.weekday(), WeekdayWidth::Short),
            long_date_label(day)
        )
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn the_first_day_of_week_follows_the_region() {
        let first = |locale| {
            set_date_locale(Some(locale));
            regional_first_day()
        };
        assert_eq!(first("en-US"), Weekday::Sun);
        assert_eq!(first("de-CH"), Weekday::Mon);
        assert_eq!(first("en-GB"), Weekday::Mon);
        assert_eq!(first("ar-EG"), Weekday::Sat);
        assert_eq!(first("ar-SA"), Weekday::Sun);
        assert_eq!(first("ar-MA"), Weekday::Mon);
        assert_eq!(first("en-AU"), Weekday::Mon);
        assert_eq!(first("en-NZ"), Weekday::Mon);
        assert_eq!(first("fr-CA"), Weekday::Sun);
        assert_eq!(first("es-MX"), Weekday::Sun);
        assert_eq!(first("es-ES"), Weekday::Mon);
        assert_eq!(first("ja-JP"), Weekday::Sun);
        assert_eq!(first_day_for_locale("en-CH"), Weekday::Mon);
        assert_eq!(first_day_for_locale("en_US"), Weekday::Sun);
        assert_eq!(first_day_for_locale("en_AU"), Weekday::Mon);
        assert_eq!(first_day_for_locale("zh-Hant-TW"), Weekday::Sun);
        assert_eq!(first_day_for_locale("zh-CN"), Weekday::Mon);
        // Without a region, the language's own one decides.
        assert_eq!(first_day_for_locale("ja"), Weekday::Sun);
        assert_eq!(first_day_for_locale("ar"), Weekday::Sat);
        assert_eq!(first_day_for_locale("de"), Weekday::Mon);
        assert_eq!(first_day_for_locale("de-u-co-phonebk"), Weekday::Mon);
        assert_eq!(first_day_for_locale("en-US-u-hc-h23"), Weekday::Sun);
        set_date_locale(None);
        assert_eq!(regional_first_day(), Weekday::Mon);
    }

    #[test]
    fn long_dates_are_written_like_in_the_browser() {
        let _guard = crate::ui_locale::locale_test_lock();
        let day = |month, day| NaiveDate::from_ymd_opt(2026, month, day).unwrap();
        for (language, region, date, range) in [
            ("fr", "fr-FR", "28 décembre 2026", "7-11 décembre 2026"),
            ("pl", "pl-PL", "28 grudnia 2026", "7-11 grudnia 2026"),
            ("ru", "ru-RU", "28 декабря 2026 г.", "7-11 декабря 2026 г."),
            (
                "es",
                "es-ES",
                "28 de diciembre de 2026",
                "7-11 de diciembre de 2026",
            ),
            ("sk", "sk-SK", "28. decembra 2026", "7.–11. decembra 2026"),
            ("ja", "ja-JP", "2026年12月28日", "2026年12月7日～11日"),
            ("zh-CN", "zh-CN", "2026年12月28日", "2026年12月7日至11日"),
        ] {
            crate::ui_locale::apply_locale(language);
            set_date_locale(Some(region));
            assert_eq!(long_date_label(day(12, 28)), date);
            assert_eq!(calendar_range_label(day(12, 7), day(12, 11)), range);
        }
        assert_eq!(weekday_long_date_label(day(12, 28)), "2026年12月28日星期一");
        assert_eq!(
            clock_label(&day(12, 28).and_hms_opt(14, 30, 0).unwrap()),
            "14:30"
        );
        assert_eq!(unit_hour_label(13), None);
        crate::ui_locale::apply_locale("en");
        set_date_locale(None);
    }

    #[test]
    fn a_greek_month_has_another_ending_beside_a_day() {
        let _guard = crate::ui_locale::locale_test_lock();
        let date = |month, day| NaiveDate::from_ymd_opt(2026, month, day).unwrap();
        crate::ui_locale::apply_locale("el");
        set_date_locale(Some("el-GR"));
        assert_eq!(month_year_label(date(12, 28)), "Δεκέμβριος 2026");
        assert_eq!(long_date_label(date(12, 28)), "28 Δεκεμβρίου 2026");
        assert_eq!(long_date_label(date(5, 1)), "1 Μαΐου 2026");
        assert_eq!(
            calendar_range_label(date(10, 30), date(11, 12)),
            "30 Οκτωβρίου - 12 Νοεμβρίου 2026"
        );
        set_date_locale(None);
        crate::ui_locale::apply_locale("en");
    }

    #[test]
    fn calendar_names_follow_the_app_language() {
        use chrono::Weekday::{Fri, Mon, Sat, Sun, Thu, Tue, Wed};

        let _guard = crate::ui_locale::locale_test_lock();
        let date = NaiveDate::from_ymd_opt(2026, 11, 16).unwrap();
        crate::ui_locale::apply_locale("de");
        assert_eq!(weekday_name(Weekday::Mon, WeekdayWidth::Full), "Montag");
        assert_eq!(weekday_name(Weekday::Thu, WeekdayWidth::Short), "Do");
        assert_eq!(weekday_name(Weekday::Sun, WeekdayWidth::Letter), "S");
        assert_eq!(month_year_label(date), "November 2026");
        assert_eq!(
            month_name(NaiveDate::from_ymd_opt(2026, 3, 1).unwrap()),
            "März"
        );
        for (locale, friday) in [("zh-CN", "周五"), ("zh-TW", "週五")] {
            crate::ui_locale::apply_locale(locale);
            assert_eq!(weekday_name(Fri, WeekdayWidth::Full), "星期五");
            assert_eq!(weekday_name(Fri, WeekdayWidth::Short), friday);
            assert_eq!(
                [Mon, Tue, Wed, Thu, Fri, Sat, Sun]
                    .map(|day| weekday_name(day, WeekdayWidth::Letter)),
                ["一", "二", "三", "四", "五", "六", "日"]
            );
        }
        crate::ui_locale::apply_locale("en");
        assert_eq!(weekday_name(Weekday::Mon, WeekdayWidth::Full), "Monday");
        assert_eq!(weekday_name(Weekday::Thu, WeekdayWidth::Letter), "T");
    }

    #[test]
    fn calendar_range_reads_german_with_dots() {
        let _guard = crate::ui_locale::locale_test_lock();
        let date = |month, day| NaiveDate::from_ymd_opt(2026, month, day).unwrap();
        crate::ui_locale::apply_locale("de");
        set_date_locale(Some("de-CH"));
        assert_eq!(
            calendar_range_label(date(11, 16), date(11, 20)),
            "16.–20. November 2026"
        );
        assert_eq!(
            calendar_range_label(date(11, 30), date(12, 4)),
            "30. November – 4. Dezember 2026"
        );
        assert_eq!(
            calendar_range_label(date(11, 16), date(11, 16)),
            "16. November 2026"
        );
        crate::ui_locale::apply_locale("en");
        set_date_locale(None);
    }

    #[test]
    fn calendar_range_follows_the_account_locale() {
        let _guard = crate::ui_locale::locale_test_lock();
        crate::ui_locale::apply_locale("en");
        let date = |month, day| NaiveDate::from_ymd_opt(2026, month, day).unwrap();
        set_date_locale(Some("en-GB"));
        assert_eq!(
            calendar_range_label(date(11, 9), date(11, 15)),
            "09-15 November, 2026"
        );
        assert_eq!(
            calendar_range_label(date(11, 30), date(12, 4)),
            "30 November - 04 December, 2026"
        );
        assert_eq!(calendar_day_number(date(11, 9)), "09");
        set_date_locale(Some("en-US"));
        assert_eq!(
            calendar_range_label(date(11, 9), date(11, 13)),
            "November 9-13, 2026"
        );
        assert_eq!(calendar_day_number(date(11, 9)), "9");
        // Intl.DateTimeFormat in de-DE writes the day with a dot and no comma.
        set_date_locale(Some("de-DE"));
        assert_eq!(
            calendar_range_label(date(11, 9), date(11, 9)),
            "9. November 2026"
        );
        set_date_locale(None);
    }

    #[test]
    fn team_tiles_letter_first_and_last_word_like_teams() {
        assert_eq!(team_initials("e_IT-Support"), "eI");
        assert_eq!(team_initials("e_ComponentLibrary"), "eC");
        assert_eq!(team_initials("e_Human Resources"), "eR");
        assert_eq!(team_initials("e_NLP / AI"), "eA");
        assert_eq!(team_initials("Platform"), "P");
        assert_eq!(team_initials(""), "?");
    }

    #[test]
    fn quote_times_use_the_regional_date_and_clock() {
        let time = Utc.with_ymd_and_hms(2026, 12, 18, 14, 19, 0).unwrap();
        set_date_locale(Some("en-US"));
        assert_eq!(
            quote_time_label_in(current_date_style(), time, zero()),
            "12/18/2026 2:19 PM"
        );
        set_date_locale(Some("de-DE"));
        assert_eq!(
            quote_time_label_in(current_date_style(), time, zero()),
            "18.12.2026 14:19"
        );
        set_date_locale(Some("ko-KR"));
        assert_eq!(
            quote_time_label_in(current_date_style(), time, zero()),
            "2026. 12. 18. 오후 2:19"
        );
        set_date_locale(None);
        assert_eq!(quote_time_label_in(None, time, zero()), "18/12/2026 14:19");
    }

    #[test]
    fn the_clock_follows_the_display_language() {
        set_date_locale(Some("en-US"));
        assert_eq!(clock_format(), "%-I:%M %p");
        set_date_locale(Some("de-DE"));
        assert_eq!(clock_format(), "%H:%M");
        set_date_locale(Some("ko-KR"));
        assert_eq!(clock_format(), "%p %-I:%M");
        set_date_locale(None);
        assert_eq!(clock_format(), "%H:%M");
    }

    #[test]
    fn the_korean_clock_writes_the_meridiem_first_like_intl() {
        let korean = Some(date_style("ko-KR"));
        let at = |hour, minute| NaiveTime::from_hms_opt(hour, minute, 0).unwrap();
        assert_eq!(clock_label_in(korean, &at(14, 30)), "오후 2:30");
        assert_eq!(clock_label_in(korean, &at(0, 5)), "오전 12:05");
        assert_eq!(clock_label_in(korean, &at(12, 0)), "오후 12:00");
        let hours_24 = korean.map(|style| style.with_twelve_hour(false));
        assert_eq!(clock_label_in(hours_24, &at(14, 30)), "14:30");
        let hours_12 = hours_24.map(|style| style.with_twelve_hour(true));
        assert_eq!(clock_label_in(hours_12, &at(9, 5)), "오전 9:05");
        let us = Some(date_style("en-US"));
        assert_eq!(clock_label_in(us, &at(14, 30)), "2:30 PM");
        assert_eq!(clock_label_in(None, &at(14, 30)), "14:30");
        set_date_locale(Some("ko-KR"));
        assert_eq!(unit_hour_label(13).as_deref(), Some("오후 1시"));
        assert_eq!(unit_hour_label(0).as_deref(), Some("오전 12시"));
        set_date_locale(Some("en-US"));
        assert_eq!(unit_hour_label(13), None);
        set_date_locale(None);
    }

    #[test]
    fn korean_dates_run_from_the_year_down_like_intl() {
        let _guard = crate::ui_locale::locale_test_lock();
        let date = |year, month, day| NaiveDate::from_ymd_opt(year, month, day).unwrap();
        set_date_locale(Some("ko-KR"));
        assert_eq!(month_year_label(date(2026, 12, 1)), "2026년 12월");
        assert_eq!(long_date_label(date(2026, 12, 18)), "2026년 12월 18일");
        assert_eq!(day_month_label(date(2026, 12, 18)), "12. 18.");
        assert_eq!(date_label(date(2026, 12, 18)), "2026. 12. 18.");
        assert_eq!(calendar_day_number(date(2026, 12, 8)), "8");
        assert_eq!(
            calendar_range_label(date(2026, 12, 14), date(2026, 12, 18)),
            "2026년 12월 14일~18일"
        );
        assert_eq!(
            calendar_range_label(date(2026, 11, 30), date(2026, 12, 4)),
            "2026년 11월 30일~12월 4일"
        );
        assert_eq!(
            calendar_range_label(date(2026, 12, 28), date(2027, 1, 1)),
            "2026년 12월 28일~2027년 1월 1일"
        );
        assert_eq!(
            calendar_range_label(date(2026, 12, 18), date(2026, 12, 18)),
            "2026년 12월 18일"
        );
        // The weekday stays in the app language, after the date.
        let thursday = date(2026, 12, 17);
        assert_eq!(weekday_date_label(thursday), "12. 17. (Thu)");
        assert_eq!(day_label(thursday, today()), "2026년 12월 17일 (Thu)");
        set_date_locale(None);
    }

    #[test]
    fn the_taiwan_clock_writes_the_meridiem_first_like_intl() {
        let taiwan = Some(date_style("zh-TW"));
        let at = |hour, minute| NaiveTime::from_hms_opt(hour, minute, 0).unwrap();
        assert_eq!(clock_label_in(taiwan, &at(14, 30)), "下午2:30");
        assert_eq!(clock_label_in(taiwan, &at(0, 5)), "上午12:05");
        assert_eq!(clock_label_in(taiwan, &at(12, 0)), "下午12:00");
        let hours_24 = taiwan.map(|style| style.with_twelve_hour(false));
        assert_eq!(clock_label_in(hours_24, &at(14, 30)), "14:30");
        let hours_12 = hours_24.map(|style| style.with_twelve_hour(true));
        assert_eq!(clock_label_in(hours_12, &at(9, 5)), "上午9:05");
        // Simplified Chinese keeps the 24-hour clock.
        assert_eq!(
            clock_label_in(Some(date_style("zh-CN")), &at(14, 30)),
            "14:30"
        );
        set_date_locale(Some("zh-TW"));
        assert_eq!(unit_hour_label(13).as_deref(), Some("下午1時"));
        assert_eq!(unit_hour_label(0).as_deref(), Some("上午12時"));
        set_date_locale(None);
    }

    #[test]
    fn taiwan_dates_run_from_the_year_down_like_intl() {
        let _guard = crate::ui_locale::locale_test_lock();
        let date = |year, month, day| NaiveDate::from_ymd_opt(year, month, day).unwrap();
        set_date_locale(Some("zh-TW"));
        assert_eq!(month_year_label(date(2026, 12, 1)), "2026年12月");
        assert_eq!(long_date_label(date(2026, 12, 18)), "2026年12月18日");
        assert_eq!(day_month_label(date(2026, 12, 18)), "12/18");
        assert_eq!(date_label(date(2026, 12, 18)), "2026/12/18");
        // A range repeats both numeric dates around 至, as
        // Intl.DateTimeFormat#formatRange writes zh-TW; it does not elide
        // the shared year and month the way Korean does.
        assert_eq!(
            calendar_range_label(date(2026, 12, 14), date(2026, 12, 18)),
            "2026/12/14至2026/12/18"
        );
        assert_eq!(
            calendar_range_label(date(2026, 11, 30), date(2026, 12, 4)),
            "2026/11/30至2026/12/4"
        );
        assert_eq!(
            calendar_range_label(date(2026, 12, 28), date(2027, 1, 1)),
            "2026/12/28至2027/1/1"
        );
        assert_eq!(
            calendar_range_label(date(2026, 12, 18), date(2026, 12, 18)),
            "2026年12月18日"
        );
        // The weekday stays in the app language, after the date.
        let thursday = date(2026, 12, 17);
        assert_eq!(weekday_date_label(thursday), "12/17 (Thu)");
        assert_eq!(day_label(thursday, today()), "2026年12月17日 (Thu)");
        set_date_locale(None);
    }

    #[test]
    fn the_weekday_goes_before_the_date_unless_the_format_writes_units() {
        let _guard = crate::ui_locale::locale_test_lock();
        let thursday = NaiveDate::from_ymd_opt(2026, 12, 17).unwrap();
        set_date_locale(Some("de-DE"));
        assert_eq!(weekday_date_year_label(thursday), "Thu 17.12.2026");
        assert_eq!(
            weekday_long_date_label(thursday),
            "Thursday, 17. December 2026"
        );
        set_date_locale(Some("ko-KR"));
        assert_eq!(weekday_date_year_label(thursday), "2026. 12. 17. (Thu)");
        let long = weekday_long_date_label(thursday);
        assert_eq!(long, "2026년 12월 17일 Thursday");
        set_date_locale(None);
    }

    fn utc(day: u32, hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, day, hour, 5, 0).unwrap()
    }

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 10, 7).unwrap()
    }

    fn zero() -> FixedOffset {
        FixedOffset::east_opt(0).unwrap()
    }

    #[test]
    fn channel_times_show_the_clock_today_then_day_and_month_then_the_year() {
        let style = Some(date_style("en-gb"));
        let label = |time| channel_time_label_in(style, time, today(), zero());
        assert_eq!(label(utc(7, 8)), "08:05");
        assert_eq!(label(utc(1, 8)), "01/10");
        assert_eq!(
            label(Utc.with_ymd_and_hms(2025, 10, 23, 8, 0, 0).unwrap()),
            "23/10/2025"
        );
    }

    #[test]
    fn initials_use_first_and_last_word() {
        assert_eq!(initials("Mara Lindqvist"), "ML");
        assert_eq!(initials("Ada"), "A");
        assert_eq!(initials("Anna Berg (Contoso)"), "AB");
        assert_eq!(initials("Lindqvist, Mara"), "LM");
        assert_eq!(first_name("Lindqvist, Mara"), "Mara");
        assert_eq!(first_name("Mara Lindqvist, PhD"), "Mara");
        assert_eq!(first_name("Mara Lindqvist"), "Mara");
        assert_eq!(initials("anna maria von Berg"), "AB");
        assert_eq!(initials("  "), "?");
        assert_eq!(initials("Release planning"), "RP");
    }

    #[test]
    fn initials_use_first_character_for_cjk_names() {
        assert_eq!(initials("王小明"), "王");
        assert_eq!(initials("王 小明"), "王");
        assert_eq!(initials("  王小明  "), "王");
        assert_eq!(initials("(王小明)"), "王");
        assert_eq!(initials("「王小明」"), "王");
        assert_eq!(initials("歐陽小明"), "歐");
        assert_eq!(initials("田中太郎"), "田");
        assert_eq!(initials("田中 太郎"), "田");
        assert_eq!(initials("王小明 (David)"), "王");
        assert_eq!(initials("王"), "王");
        assert_eq!(initials("\u{3400}明"), "\u{3400}");
        assert_eq!(initials("\u{2000B}明"), "\u{2000B}");
        assert_eq!(initials("David 王"), "D王");
    }

    #[test]
    fn first_name_takes_the_first_word() {
        assert_eq!(first_name("Priya Nair"), "Priya");
        assert_eq!(first_name("Priya"), "Priya");
    }

    #[test]
    fn file_sizes_use_binary_units() {
        assert_eq!(file_size_label(900), "900 B");
        assert_eq!(file_size_label(48_213), "47 KB");
        assert_eq!(file_size_label(5 * 1024 * 1024 + 300_000), "5.3 MB");
    }

    #[test]
    fn badge_caps_at_99_plus() {
        assert_eq!(badge_text(1), "1");
        assert_eq!(badge_text(99), "99");
        assert_eq!(badge_text(100), "99+");
        assert_eq!(badge_text(4000), "99+");
    }

    #[test]
    fn list_time_is_clock_today_weekday_this_week_date_before() {
        let _guard = crate::ui_locale::locale_test_lock();
        assert_eq!(list_time_label(utc(7, 13), today(), zero()), "13:05");
        assert_eq!(list_time_label(utc(5, 13), today(), zero()), "Mon");
        assert_eq!(list_time_label(utc(6, 9), today(), zero()), "Tue");
        assert_eq!(list_time_label(utc(1, 13), today(), zero()), "Thu");
        let september = Utc.with_ymd_and_hms(2026, 9, 30, 13, 0, 0).unwrap();
        assert_eq!(list_time_label(september, today(), zero()), "Sep 30");
    }

    #[test]
    fn list_time_respects_the_offset_for_the_day_boundary() {
        let plus_two = FixedOffset::east_opt(2 * 3600).unwrap();
        assert_eq!(list_time_label(utc(6, 23), today(), plus_two), "01:05");
    }

    #[test]
    fn short_version_keeps_the_commit_only() {
        assert_eq!(
            short_version("687e2dc-20261007T124355Z", "v0.1.0"),
            "v0.1.0 (687e2dc)"
        );
        assert_eq!(short_version("dev", "v0.1.0"), "v0.1.0 (dev)");
        assert_eq!(
            short_version("ed62562-20261221T071411Z", "v0.12.0-nightly.202612210911"),
            "v0.12.0-nightly.202612210911 (ed62562)"
        );
    }

    #[test]
    fn post_time_adds_the_day_when_not_today() {
        let _guard = crate::ui_locale::locale_test_lock();
        assert_eq!(post_time_label(utc(7, 13), today(), zero()), "13:05");
        assert_eq!(
            post_time_label(utc(6, 9), today(), zero()),
            "Yesterday 09:05"
        );
        assert_eq!(post_time_label(utc(5, 13), today(), zero()), "Mon 13:05");
        let september = Utc.with_ymd_and_hms(2026, 9, 30, 8, 42, 0).unwrap();
        assert_eq!(post_time_label(september, today(), zero()), "Sep 30 08:42");
        let last_year = Utc.with_ymd_and_hms(2020, 5, 22, 8, 42, 0).unwrap();
        assert_eq!(
            post_time_label(last_year, today(), zero()),
            "May 22, 2020 08:42"
        );
    }

    #[test]
    fn post_time_follows_the_display_language_like_teams() {
        let september = Utc.with_ymd_and_hms(2026, 9, 24, 20, 54, 0).unwrap();
        let label =
            |locale: &str| post_time_label_in(Some(date_style(locale)), september, today(), zero());
        assert_eq!(label("en-GB"), "24/09 20:54");
        assert_eq!(label("de-DE"), "24.9. 20:54");
        assert_eq!(label("en-US"), "9/24 8:54 PM");
        assert_eq!(label("ko-KR"), "9. 24. 오후 8:54");
        let last_year = Utc.with_ymd_and_hms(2020, 5, 2, 8, 42, 0).unwrap();
        assert_eq!(
            post_time_label_in(Some(date_style("en-GB")), last_year, today(), zero()),
            "02/05/2020 08:42"
        );
    }

    #[test]
    fn a_group_names_its_day_unless_it_is_today() {
        let label = |days_ago| {
            let day = today() - chrono::Duration::days(days_ago);
            past_day_label_in(Some(date_style("de-DE")), day, today())
        };
        assert_eq!(label(0), None);
        assert_eq!(label(1).as_deref(), Some("Yesterday"));
        let weekday = weekday_name(
            (today() - chrono::Duration::days(3)).weekday(),
            WeekdayWidth::Short,
        );
        assert_eq!(label(3), Some(weekday));
        let older = today() - chrono::Duration::days(20);
        let expected = older.format("%-d.%-m.").to_string();
        assert!(label(20).is_some_and(|text| text.starts_with(&expected)));
    }

    #[test]
    fn list_time_follows_the_display_language_like_teams() {
        let september = Utc.with_ymd_and_hms(2026, 9, 24, 20, 54, 0).unwrap();
        let style = Some(date_style("en-GB"));
        assert_eq!(
            list_time_label_in(style, september, today(), zero()),
            "24/09"
        );
        assert_eq!(
            list_time_label_in(style, utc(7, 13), today(), zero()),
            "13:05"
        );
    }

    #[test]
    fn day_labels() {
        let _guard = crate::ui_locale::locale_test_lock();
        assert_eq!(day_label(today(), today()), "Today");
        assert_eq!(day_label(today().pred_opt().unwrap(), today()), "Yesterday");
        assert_eq!(
            day_label(NaiveDate::from_ymd_opt(2026, 10, 1).unwrap(), today()),
            "Thu, October 1, 2026"
        );
    }
}
