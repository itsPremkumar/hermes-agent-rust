//! Deterministic cron **job model** and scheduling calculations (no runtime scheduler).
//!
//! This is the pure, side-effect-free subset of `cron/jobs.py`, `cron/jobs_time.py` and
//! `cron/missed_runs.py`: job validation, 5-field cron expression parsing and next-run
//! calculation, IANA-ish timezone offsets (including DST), catch-up/misfire classification and
//! due-job selection. There are no timers, locks, file reads, env reads or clock calls — every
//! fact (notably the current instant and the timezone) is injected by the caller.
//!
//! # Supported subset
//!
//! * **Cron:** exactly five fields — minute (0-59), hour (0-23), day-of-month (1-31), month
//!   (1-12 or `JAN`..`DEC`), weekday (0-7 or `SUN`..`SAT`, 0 and 7 are Sunday). Each field
//!   accepts `*`, single values, comma lists, `a-b` ranges and `/step` (on `*`, a value or a
//!   range). When both day-of-month and weekday are restricted they are OR-ed, as croniter does.
//! * **Timezones:** `UTC`/`Z`/`Etc/UTC`, explicit fixed offsets (`+05:30`, `-04:00`, …), a set of
//!   permanently fixed-offset IANA zones, and a documented set of US/EU DST zones using the
//!   modern (US 2007+, EU 1996+) transition rules. Other IANA zones are rejected as unsupported
//!   rather than guessed. DST folds follow PEP 495: fold 0 is the earlier occurrence.
//!
//! Unsupported croniter constructs (`?`, `L`, `W`, `#`, macros, 6/7-field expressions) return
//! [`CronError::Unsupported`]. The Python source of truth uses `croniter`; this module implements
//! only the deterministic subset above, never a fake approximation of the rest.

use std::fmt;

/// Minimum catch-up window (two tick intervals). Mirrors `jobs._MIN_GRACE_SECONDS`.
const MIN_GRACE_MS: i64 = 120_000;
/// Maximum catch-up window (two hours). Mirrors `jobs._MAX_GRACE_SECONDS`.
const MAX_GRACE_MS: i64 = 7_200_000;
/// A dispatch within this much of the slot still counts as "on time" (`jobs._LATE_DISPATCH_TOLERANCE_SECONDS`).
const LATE_TOLERANCE_MS: i64 = 300_000;

/// Errors for the cron model. Unsupported constructs are reported explicitly, never silently
/// approximated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CronError {
    /// The expression is well-formed in shape but has an invalid field value.
    InvalidExpression(String),
    /// A construct that this documented subset deliberately does not implement.
    Unsupported(String),
    /// The timezone name is neither fixed-offset nor in the supported IANA subset.
    UnknownTimezone(String),
    /// Another job field (id, grace, …) failed validation.
    InvalidField(String),
}

impl fmt::Display for CronError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidExpression(msg)
            | Self::Unsupported(msg)
            | Self::UnknownTimezone(msg)
            | Self::InvalidField(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for CronError {}

/// The parsed `schedule["kind"]` of a Python cron job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleKind {
    Once,
    Interval,
    Cron,
}

/// How late a dispatch is, mirroring `jobs._classify_dispatch_lateness`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lateness {
    /// Within the ticker's slack — a normal fire.
    OnTime,
    /// Past the slack but inside the catch-up grace window.
    Late,
    /// Beyond the grace window — a misfire / catch-up candidate.
    Misfire,
}

/// A frozen job record: the pure fields the scheduler reads when deciding what is due.
///
/// Mirrors `cron/jobs.py` job fields (`id`, `name`, `schedule`, `enabled`, `timezone`,
/// `last_run_at`, `next_run_at`, delivery targets, `state`/`paused_at`, `catch_up`,
/// `grace_minutes`) plus the profile scope key. There are no setters; construct a value with
/// [`CronJob::new`] and struct-update syntax, and clone rather than mutate it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronJob {
    pub id: String,
    pub name: String,
    pub schedule: String,
    pub schedule_kind: ScheduleKind,
    pub enabled: bool,
    pub timezone: Option<String>,
    pub last_run_ms: Option<i64>,
    pub next_run_ms: Option<i64>,
    /// Delivery platforms/targets. Pure data: this module never delivers anything.
    pub delivery: Vec<String>,
    /// Profile scope key. Callers must pass a single scope to [`classify_due`].
    pub profile: String,
    pub state: String,
    pub paused_at: Option<i64>,
    pub catch_up: Option<bool>,
    pub grace_minutes: Option<i32>,
}

impl CronJob {
    /// A minimally-valid enabled job; every other field takes a neutral default.
    pub fn new(id: impl Into<String>, schedule: impl Into<String>, kind: ScheduleKind) -> Self {
        let id = id.into();
        Self {
            name: id.clone(),
            schedule: schedule.into(),
            schedule_kind: kind,
            enabled: true,
            timezone: None,
            last_run_ms: None,
            next_run_ms: None,
            delivery: Vec::new(),
            profile: String::new(),
            state: "scheduled".to_string(),
            paused_at: None,
            catch_up: None,
            grace_minutes: None,
            id,
        }
    }
}

/// A job selected by [`classify_due`], annotated with its lateness classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueJob {
    pub id: String,
    pub profile: String,
    pub scheduled_ms: i64,
    pub lateness_ms: i64,
    pub lateness: Lateness,
}

/// Validate the pure fields of a job — the Rust counterpart of the create-time checks in
/// `cron.jobs.create_job` and the tolerant readers in `cron.jobs_time`.
pub fn validate_job(job: &CronJob) -> Result<(), CronError> {
    if job.id.trim().is_empty() {
        return Err(CronError::InvalidField("id must not be blank".into()));
    }
    let schedule = job.schedule.trim();
    if schedule.is_empty() {
        return Err(CronError::InvalidField("schedule must not be blank".into()));
    }
    // Cron-shaped schedules are fully validated. Interval/ISO schedules are opaque here: the
    // next-run math in this module is deliberately limited to the cron subset.
    if schedule.split_whitespace().count() == 5 {
        parse_expression(schedule)?;
    }
    if let Some(name) = job.timezone.as_deref().filter(|s| !s.trim().is_empty()) {
        resolve_zone(name)?;
    }
    if let Some(grace) = job.grace_minutes {
        if !(0..=1440).contains(&grace) {
            return Err(CronError::InvalidField(
                "grace_minutes must be between 0 and 1440".into(),
            ));
        }
        // `cron.jobs_invariants.validate_schedule_knobs`: only a cron wall clock can be missed.
        if job.schedule_kind != ScheduleKind::Cron {
            return Err(CronError::InvalidField(
                "grace_minutes only applies to cron schedules".into(),
            ));
        }
    }
    Ok(())
}

/// A parsed 5-field cron expression. `*_any` records whether a field was `*`, which selects the
/// standard cron day-matching rule (DOM and DOW restricted => OR, otherwise the restricted field
/// wins).
#[derive(Debug, Clone)]
struct Fields {
    minute: Vec<u32>,
    hour: Vec<u32>,
    dom: Vec<u32>,
    month: Vec<u32>,
    dow: Vec<u32>,
    dom_any: bool,
    dow_any: bool,
}

const MONTH_NAMES: [(&str, u32); 12] = [
    ("JAN", 1),
    ("FEB", 2),
    ("MAR", 3),
    ("APR", 4),
    ("MAY", 5),
    ("JUN", 6),
    ("JUL", 7),
    ("AUG", 8),
    ("SEP", 9),
    ("OCT", 10),
    ("NOV", 11),
    ("DEC", 12),
];

const WEEKDAY_NAMES: [(&str, u32); 7] = [
    ("SUN", 0),
    ("MON", 1),
    ("TUE", 2),
    ("WED", 3),
    ("THU", 4),
    ("FRI", 5),
    ("SAT", 6),
];

fn named_value(token: &str, names: &[(&str, u32)]) -> Option<u32> {
    let upper = token.to_ascii_uppercase();
    names
        .iter()
        .find_map(|(name, value)| (*name == upper).then_some(*value))
}

/// Resolve one cron atom (a number or a month/weekday name) to its numeric value.
fn resolve_atom(token: &str, names: &[(&str, u32)], label: &str) -> Result<u32, CronError> {
    if let Some(value) = named_value(token, names) {
        return Ok(value);
    }
    match token.parse::<u32>() {
        Ok(value) => Ok(value),
        Err(_) => Err(CronError::Unsupported(format!(
            "unsupported {label} token {token:?}; only *, numbers, ranges, lists, steps and \
             JAN..DEC / SUN..SAT names are supported"
        ))),
    }
}

/// Parse one cron field into a sorted, de-duplicated set of values.
fn parse_field(
    raw: &str,
    lo: u32,
    hi: u32,
    names: &[(&str, u32)],
    label: &str,
) -> Result<(Vec<u32>, bool), CronError> {
    let any = raw == "*";
    let mut values = Vec::new();
    for item in raw.split(',') {
        let (base, step) = match item.split_once('/') {
            Some((base, step_text)) => {
                let step = step_text.parse::<u32>().map_err(|_| {
                    CronError::InvalidExpression(format!("invalid step {step_text:?} in {label}"))
                })?;
                if step == 0 {
                    return Err(CronError::InvalidExpression(format!(
                        "step must be positive in {label}"
                    )));
                }
                (base, step)
            }
            None => (item, 1),
        };
        let (start, end) = if base == "*" {
            (lo, hi)
        } else if let Some((left, right)) = base.split_once('-') {
            (
                resolve_atom(left, names, label)?,
                resolve_atom(right, names, label)?,
            )
        } else {
            let value = resolve_atom(base, names, label)?;
            (value, if item.contains('/') { hi } else { value })
        };
        if start < lo || end > hi || start > end {
            return Err(CronError::InvalidExpression(format!(
                "{label} value/range {base:?} is outside {lo}..{hi}"
            )));
        }
        values.extend((start..=end).step_by(step as usize));
    }
    values.sort_unstable();
    values.dedup();
    Ok((values, any))
}

fn parse_expression(expr: &str) -> Result<Fields, CronError> {
    let parts: Vec<&str> = expr.split_whitespace().collect();
    if parts.len() != 5 {
        return Err(CronError::Unsupported(
            "only 5-field cron expressions (minute hour day-of-month month weekday) are \
             supported; 6/7-field expressions, macros and seconds fields are not"
                .into(),
        ));
    }
    let (minute, _) = parse_field(parts[0], 0, 59, &[], "minute")?;
    let (hour, _) = parse_field(parts[1], 0, 23, &[], "hour")?;
    let (dom, dom_any) = parse_field(parts[2], 1, 31, &[], "day-of-month")?;
    let (month, _) = parse_field(parts[3], 1, 12, &MONTH_NAMES, "month")?;
    let (mut dow, dow_any) = parse_field(parts[4], 0, 7, &WEEKDAY_NAMES, "weekday")?;
    // croniter treats 7 as Sunday, the same as 0.
    for value in &mut dow {
        if *value == 7 {
            *value = 0;
        }
    }
    dow.sort_unstable();
    dow.dedup();
    Ok(Fields {
        minute,
        hour,
        dom,
        month,
        dow,
        dom_any,
        dow_any,
    })
}

// --- Pure Gregorian calendar arithmetic (civil date <-> days since 1970-01-01) -------------

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = i64::from(month) + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    (y + i64::from(month <= 2), month as u32, day as u32)
}

fn is_leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Weekday with Sunday = 0 (croniter's numbering; 1970-01-01 was a Thursday = 4).
fn weekday_sunday0(days: i64) -> u32 {
    (days + 4).rem_euclid(7) as u32
}

fn nth_sunday(year: i64, month: u32, n: u32) -> i64 {
    let first = days_from_civil(year, month, 1);
    let offset = (7 - weekday_sunday0(first)) % 7;
    first + i64::from(offset) + i64::from(n - 1) * 7
}

fn last_sunday(year: i64, month: u32) -> i64 {
    let last = days_from_civil(year, month, days_in_month(year, month));
    last - i64::from(weekday_sunday0(last))
}

/// A wall-clock tuple `(year, month, day, hour, minute)` -> seconds treating the wall clock as
/// UTC. Callers attach a zone offset separately.
fn wall_as_utc(year: i64, month: u32, day: u32, hour: u32, minute: u32) -> i64 {
    days_from_civil(year, month, day) * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60
}

fn wall_from_utc(secs: i64) -> (i64, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let within = secs.rem_euclid(86_400);
    (
        year,
        month,
        day,
        (within / 3600) as u32,
        ((within % 3600) / 60) as u32,
    )
}

/// Return the first wall-clock minute matching `fields` strictly after `base`. This is the Rust
/// equivalent of one `croniter.get_next(datetime)` call on a naive base.
fn next_wall(
    fields: &Fields,
    base: (i64, u32, u32, u32, u32),
) -> Result<(i64, u32, u32, u32, u32), CronError> {
    let base_day = days_from_civil(base.0, base.1, base.2);
    // Eight years covers the full Gregorian cycle, including 29 February patterns.
    for offset in 0..(8 * 366 + 1) {
        let day = base_day + offset;
        let (year, month, dom) = civil_from_days(day);
        if !fields.month.contains(&month) {
            continue;
        }
        let weekday = weekday_sunday0(day);
        let dom_ok = fields.dom.contains(&dom);
        let dow_ok = fields.dow.contains(&weekday);
        let day_ok = match (fields.dom_any, fields.dow_any) {
            (false, false) => dom_ok || dow_ok,
            (false, true) => dom_ok,
            (true, false) => dow_ok,
            (true, true) => true,
        };
        if !day_ok {
            continue;
        }
        for &hour in &fields.hour {
            for &minute in &fields.minute {
                if offset == 0 && (hour < base.3 || (hour == base.3 && minute <= base.4)) {
                    continue;
                }
                return Ok((year, month, dom, hour, minute));
            }
        }
    }
    Err(CronError::InvalidExpression(
        "no matching occurrence within 8 years".into(),
    ))
}

// --- Timezone subset -----------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum ZoneKind {
    Fixed,
    Us,
    Eu,
}

#[derive(Debug, Clone, Copy)]
struct Zone {
    kind: ZoneKind,
    /// Standard-time offset from UTC, in seconds.
    std: i32,
}

fn fixed_offset(name: &str) -> Option<i32> {
    let hours = |h: i32, m: i32| h * 3600 + m * 60;
    Some(match name {
        "ASIA/KOLKATA" | "ASIA/CALCUTTA" => hours(5, 30),
        "ASIA/TOKYO" => hours(9, 0),
        "ASIA/SHANGHAI" | "ASIA/HONG_KONG" | "ASIA/HONGKONG" | "ASIA/SINGAPORE" => hours(8, 0),
        "ASIA/DUBAI" => hours(4, 0),
        "ASIA/KARACHI" => hours(5, 0),
        "ASIA/JAKARTA" => hours(7, 0),
        "AUSTRALIA/PERTH" => hours(8, 0),
        "PACIFIC/HONOLULU" => -hours(10, 0),
        "AMERICA/PHOENIX" => -hours(7, 0),
        _ => return None,
    })
}

fn us_zone(name: &str) -> Option<i32> {
    let h = |n: i32| -n * 3600;
    Some(match name {
        "AMERICA/NEW_YORK" | "AMERICA/DETROIT" | "AMERICA/TORONTO" | "AMERICA/MONTREAL" => h(5),
        "AMERICA/CHICAGO" | "AMERICA/WINNIPEG" => h(6),
        "AMERICA/DENVER" | "AMERICA/EDMONTON" => h(7),
        "AMERICA/LOS_ANGELES" | "AMERICA/VANCOUVER" => h(8),
        "AMERICA/ANCHORAGE" => h(9),
        _ => return None,
    })
}

fn eu_zone(name: &str) -> Option<i32> {
    Some(match name {
        "EUROPE/LONDON" | "EUROPE/DUBLIN" | "EUROPE/LISBON" => 0,
        "EUROPE/BERLIN" | "EUROPE/BRUSSELS" | "EUROPE/PARIS" | "EUROPE/ROME" | "EUROPE/MADRID"
        | "EUROPE/AMSTERDAM" | "EUROPE/ZURICH" | "EUROPE/STOCKHOLM" | "EUROPE/WARSAW"
        | "EUROPE/VIENNA" | "EUROPE/PRAGUE" | "EUROPE/COPENHAGEN" | "EUROPE/OSLO"
        | "EUROPE/HELSINKI" | "EUROPE/ATHENS" => 3600,
        _ => return None,
    })
}

/// Parse an explicit `+HH:MM` / `-HH` offset (not an IANA name).
fn explicit_offset(name: &str) -> Option<i32> {
    let (sign, rest) = match name.as_bytes().first()? {
        b'+' => (1, &name[1..]),
        b'-' => (-1, &name[1..]),
        _ => return None,
    };
    let (h, m) = match rest.split_once(':') {
        Some((h, m)) => (h.parse::<i32>().ok()?, m.parse::<i32>().ok()?),
        None => (rest.parse::<i32>().ok()?, 0),
    };
    if !(0..=23).contains(&h) || !(0..=59).contains(&m) || (h == 0 && m == 0 && sign < 0) {
        return None;
    }
    Some(sign * (h * 3600 + m * 60))
}

fn resolve_zone(name: &str) -> Result<Zone, CronError> {
    let trimmed = name.trim();
    let upper = trimmed.to_ascii_uppercase();
    match upper.as_str() {
        "UTC" | "Z" | "GMT" | "ETC/UTC" | "ETC/GMT" | "GMT0" | "GREENWICH" => {
            return Ok(Zone {
                kind: ZoneKind::Fixed,
                std: 0,
            });
        }
        _ => {}
    }
    if let Some(rest) = upper.strip_prefix("ETC/GMT+") {
        // POSIX sign inversion: Etc/GMT+5 is UTC-05:00.
        if let Ok(h) = rest.parse::<i32>() {
            if (0..=14).contains(&h) {
                return Ok(Zone {
                    kind: ZoneKind::Fixed,
                    std: -h * 3600,
                });
            }
        }
    }
    if let Some(rest) = upper.strip_prefix("ETC/GMT-") {
        if let Ok(h) = rest.parse::<i32>() {
            if (0..=14).contains(&h) {
                return Ok(Zone {
                    kind: ZoneKind::Fixed,
                    std: h * 3600,
                });
            }
        }
    }
    if let Some(offset) = explicit_offset(trimmed) {
        return Ok(Zone {
            kind: ZoneKind::Fixed,
            std: offset,
        });
    }
    if let Some(offset) = fixed_offset(&upper) {
        return Ok(Zone {
            kind: ZoneKind::Fixed,
            std: offset,
        });
    }
    if let Some(offset) = us_zone(&upper) {
        return Ok(Zone {
            kind: ZoneKind::Us,
            std: offset,
        });
    }
    if let Some(offset) = eu_zone(&upper) {
        return Ok(Zone {
            kind: ZoneKind::Eu,
            std: offset,
        });
    }
    Err(CronError::UnknownTimezone(name.to_string()))
}

/// The UTC offset in seconds at a UTC instant. Modern US/EU transition rules only.
fn offset_at_utc(secs: i64, zone: &Zone) -> i32 {
    match zone.kind {
        ZoneKind::Fixed => zone.std,
        ZoneKind::Us => {
            let (year, _, _) = civil_from_days(secs.div_euclid(86_400));
            let spring = nth_sunday(year, 3, 2) * 86_400 + 2 * 3600 - i64::from(zone.std);
            let fall = nth_sunday(year, 11, 1) * 86_400 + 2 * 3600 - i64::from(zone.std + 3600);
            if secs >= spring && secs < fall {
                zone.std + 3600
            } else {
                zone.std
            }
        }
        ZoneKind::Eu => {
            let (year, _, _) = civil_from_days(secs.div_euclid(86_400));
            let spring = last_sunday(year, 3) * 86_400 + 3600;
            let fall = last_sunday(year, 10) * 86_400 + 3600;
            if secs >= spring && secs < fall {
                zone.std + 3600
            } else {
                zone.std
            }
        }
    }
}

/// Resolve a wall-clock value (`wall` as-if-UTC seconds) to a UTC instant using PEP 495 fold
/// semantics: fold 0 is the earlier of two ambiguous instants and the pre-transition offset for a
/// nonexistent (spring-forward) wall time.
fn wall_to_epoch(wall: i64, fold: u32, zone: &Zone) -> i64 {
    let std = zone.std;
    let dst = if matches!(zone.kind, ZoneKind::Fixed) {
        std
    } else {
        std + 3600
    };
    let mut valid = Vec::with_capacity(2);
    for &offset in &[std, dst] {
        let candidate = wall - i64::from(offset);
        if offset_at_utc(candidate, zone) == offset && !valid.contains(&offset) {
            valid.push(offset);
        }
    }
    match valid.len() {
        1 => wall - i64::from(valid[0]),
        2 => {
            // Ambiguous fall-back: fold 0 has the larger (DST) offset.
            let earlier = valid.iter().copied().max().unwrap_or(std);
            let later = valid.iter().copied().min().unwrap_or(std);
            wall - i64::from(if fold == 0 { earlier } else { later })
        }
        _ => {
            // Nonexistent spring-forward wall time: fold 0 uses the pre-transition offset.
            wall - i64::from(if fold == 0 { std } else { dst })
        }
    }
}

/// Resolve a timezone name to its UTC offset in seconds at `epoch_ms`. Pure: no tz database or
/// environment read.
pub fn utc_offset_seconds(epoch_ms: i64, timezone: &str) -> Result<i32, CronError> {
    let zone = resolve_zone(timezone)?;
    Ok(offset_at_utc(epoch_ms.div_euclid(1000), &zone))
}

/// Compute the next fire of a 5-field cron expression, strictly after `after_epoch_ms`.
///
/// The expression is interpreted in `timezone`'s wall clock; the returned value is an absolute
/// epoch-millisecond instant. DST folds follow the same "earliest instant strictly after the
/// base" rule as `cron.jobs.compute_next_run`.
pub fn next_run(expression: &str, after_epoch_ms: i64, timezone: &str) -> Result<i64, CronError> {
    let fields = parse_expression(expression)?;
    let zone = resolve_zone(timezone)?;
    let after_secs = after_epoch_ms.div_euclid(1000);
    let local_total = after_secs + i64::from(offset_at_utc(after_secs, &zone));
    let (year, month, day, hour, minute) = wall_from_utc(local_total);
    let first = next_wall(&fields, (year, month, day, hour, minute))?;
    let mut wall = wall_as_utc(first.0, first.1, first.2, first.3, first.4);
    for _ in 0..2 {
        for fold in 0..2 {
            let candidate_ms = wall_to_epoch(wall, fold, &zone) * 1000;
            if candidate_ms > after_epoch_ms {
                return Ok(candidate_ms);
            }
        }
        let next = next_wall(&fields, wall_from_utc(wall))?;
        wall = wall_as_utc(next.0, next.1, next.2, next.3, next.4);
    }
    Ok(wall_to_epoch(wall, 0, &zone) * 1000)
}

/// Compute the catch-up grace window in milliseconds. Mirrors `jobs._compute_grace_seconds`:
/// half the period clamped to [120s, 2h], with an explicit `grace_minutes` override floored at
/// 120s (0 is a real "never catch up" value; the floor is the tick tolerance).
pub fn compute_grace_seconds(period_secs: Option<f64>, grace_minutes: Option<i32>) -> i64 {
    if let Some(minutes) = grace_minutes {
        return i64::from(minutes).saturating_mul(60_000).max(MIN_GRACE_MS);
    }
    match period_secs {
        Some(period) if period > 0.0 => {
            let half = (period as i64 / 2).saturating_mul(1000);
            half.clamp(MIN_GRACE_MS, MAX_GRACE_MS)
        }
        _ => MIN_GRACE_MS,
    }
}

/// Classify lateness against a grace window. Mirrors `jobs._classify_dispatch_lateness`.
pub fn classify_lateness(lateness_ms: i64, grace_ms: i64) -> Lateness {
    if lateness_ms > grace_ms {
        Lateness::Misfire
    } else if lateness_ms > LATE_TOLERANCE_MS {
        Lateness::Late
    } else {
        Lateness::OnTime
    }
}

/// True when a scheduled instant is beyond the catch-up grace window. Mirrors the `catch_up`
/// verdict of `jobs._classify_dispatch_lateness` with the window resolved by
/// [`compute_grace_seconds`].
pub fn is_misfired(scheduled_ms: i64, now_ms: i64, grace_ms: i64) -> bool {
    classify_lateness(now_ms.saturating_sub(scheduled_ms), grace_ms) == Lateness::Misfire
}

/// Mirror of `cron.missed_runs.job_catches_up` using only injected fields (no config read).
fn job_catches_up(job: &CronJob) -> bool {
    if let Some(value) = job.catch_up {
        return value;
    }
    job.schedule_kind != ScheduleKind::Once && job.grace_minutes.is_none()
}

fn is_terminal(job: &CronJob) -> bool {
    match job.state.as_str() {
        "completed" => true,
        // A recurring job wedged in `error` is recoverable (`_is_recoverable_error_job`).
        "error" => job.schedule_kind == ScheduleKind::Once,
        _ => false,
    }
}

/// Pure due-job selection: enabled, non-terminal, non-paused jobs whose `next_run_ms` has
/// arrived. Returns each selection annotated with its lateness class. Jobs classified as
/// [`Lateness::Misfire`] are included only when the job opts into catch-up (the Python default:
/// recurring jobs catch up, one-shots and jobs with an explicit grace do not).
///
/// Output is sorted by `(profile, id, scheduled_ms)` so it is deterministic. The caller is
/// responsible for passing one profile scope — this function never reads a profile from the
/// environment.
pub fn classify_due(jobs: &[CronJob], now_ms: i64, grace_ms: i64) -> Vec<DueJob> {
    let mut due = Vec::new();
    for job in jobs {
        if !job.enabled || job.paused_at.is_some() || job.state == "paused" || is_terminal(job) {
            continue;
        }
        let Some(scheduled_ms) = job.next_run_ms else {
            continue;
        };
        if scheduled_ms > now_ms {
            continue;
        }
        let lateness_ms = now_ms.saturating_sub(scheduled_ms);
        let lateness = classify_lateness(lateness_ms, grace_ms);
        if lateness == Lateness::Misfire && !job_catches_up(job) {
            continue;
        }
        due.push(DueJob {
            id: job.id.clone(),
            profile: job.profile.clone(),
            scheduled_ms,
            lateness_ms,
            lateness,
        });
    }
    due.sort_by(|a, b| {
        (&a.profile, &a.id, a.scheduled_ms).cmp(&(&b.profile, &b.id, b.scheduled_ms))
    });
    due
}
