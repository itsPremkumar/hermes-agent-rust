//! F8 battery — pure status-bar battery gating decisions.
//!
//! Source of truth: `agent/battery.py`. Every observation is an injected fact;
//! this module performs no OS battery read, `psutil` import, clock read,
//! environment read, filesystem access, network call or secret access.
//!
//! Honest mapping to the real helpers (six module-level `def`s plus the
//! `BatteryStatus.charging` property):
//! * [`BatteryStatus::charging`] mirrors the `charging` property: `bool(plugged)`;
//! * [`from_raw_reading`] is the decision core of `_read_battery_uncached`: the
//!   real percent clamp/round and plugged normalisation over an injected
//!   [`RawReading`]. The `psutil` import/read and its exception are injected as
//!   `battery_present` / `read_raises`, so both `UNAVAILABLE` branches collapse
//!   into `available = false`;
//! * [`read_battery_decision`] + [`read_battery_status`] are the cache-decision
//!   core of `read_battery`: injected monotonic `now`, cached entry, TTL and
//!   fresh reading replace `time.monotonic()` and the global `_cache`;
//! * [`clear_cache_decision`] models `clear_cache`: an injected slot is emptied;
//!   the global mutation itself stays a no-op fact here;
//! * [`battery_category`], [`battery_glyph`] and [`format_battery`] are direct
//!   ports of the three pure helpers over an injected [`BatteryStatus`].
//!
//! Scope limits (PARTIAL, documented rather than invented): Python's `round()`
//! is implemented as half-to-even for finite inputs; exotic `float()` inputs
//! (booleans, `inf`/`nan` text, whitespace-padded strings) are out of scope and
//! are reported as "no percent". The real psutil call, clock and global cache
//! mutation remain Python-owned. Fixtures: `migration/gen_battery_fixtures.py`;
//! replay: `rust/hermes_backend/tests/battery_parity.rs`.

#![forbid(unsafe_code)]

use serde_json::Value;

/// Python `_CACHE_TTL_SECONDS`.
pub const CACHE_TTL_SECONDS: f64 = 8.0;
/// Python `CATEGORY_GOOD`.
pub const CATEGORY_GOOD: &str = "good";
/// Python `CATEGORY_WARN`.
pub const CATEGORY_WARN: &str = "warn";
/// Python `CATEGORY_BAD`.
pub const CATEGORY_BAD: &str = "bad";
/// Python `CATEGORY_CRITICAL`.
pub const CATEGORY_CRITICAL: &str = "critical";
/// Python `CATEGORY_DIM`.
pub const CATEGORY_DIM: &str = "dim";
/// Python `battery_glyph`: a bolt while charging.
pub const GLYPH_CHARGING: &str = "\u{26a1}";
/// Python `battery_glyph`: a battery otherwise.
pub const GLYPH_DISCHARGING: &str = "\u{1f50b}";

/// One reading, mirroring the frozen `BatteryStatus` dataclass.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct BatteryStatus {
    pub available: bool,
    /// Clamped 0-100; `None` when the platform can't tell / read failed.
    pub percent: Option<i32>,
    /// `None` when the platform can't tell.
    pub plugged: Option<bool>,
}

impl BatteryStatus {
    /// Python `UNAVAILABLE`: `BatteryStatus(available=False)`.
    pub fn unavailable() -> Self {
        Self {
            available: false,
            percent: None,
            plugged: None,
        }
    }

    /// Pure port of the `BatteryStatus.charging` property: `bool(self.plugged)`.
    pub fn charging(&self) -> bool {
        self.plugged.unwrap_or(false)
    }
}

/// Stable names for the three named decision outputs (category, cache, clear).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum BatteryVerdict {
    // `battery_category`
    Good,
    Warn,
    Bad,
    Critical,
    Dim,
    // `read_battery` cache decision
    CacheHit,
    Refresh,
    // `clear_cache`
    Cleared,
}

impl BatteryVerdict {
    /// Stable wire name used by the parity fixtures.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Good => CATEGORY_GOOD,
            Self::Warn => CATEGORY_WARN,
            Self::Bad => CATEGORY_BAD,
            Self::Critical => CATEGORY_CRITICAL,
            Self::Dim => CATEGORY_DIM,
            Self::CacheHit => "cache_hit",
            Self::Refresh => "refresh",
            Self::Cleared => "cleared",
        }
    }
}

/// The raw percent observation injected into [`from_raw_reading`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RawPercent {
    /// `getattr(batt, "percent", None)` returned `None` (or the field was absent).
    Absent,
    /// A finite numeric observation; clamped and rounded by Python's rules.
    Value(f64),
    /// `float(raw)` raised `TypeError` / `ValueError` in Python.
    Invalid,
}

/// The injected observation behind `_read_battery_uncached`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RawReading {
    /// `psutil.sensors_battery()` returned a non-`None` object.
    pub battery_present: bool,
    /// `raw_percent` could not be converted (Python raised) -> `UNAVAILABLE`.
    pub read_raises: bool,
    pub raw_percent: RawPercent,
    pub raw_plugged: Option<bool>,
}

/// An injected `_cache` entry: `(monotonic timestamp, reading)`.
#[derive(Debug, Clone, PartialEq)]
pub struct CacheEntry {
    pub timestamp: f64,
    pub status: BatteryStatus,
}

/// Every observation the `read_battery` cache decision needs.
#[derive(Debug, Clone, PartialEq)]
pub struct CacheFacts {
    /// The `use_cache` keyword argument (Python default: `True`).
    pub use_cache: bool,
    /// Injected `time.monotonic()` value in seconds.
    pub now: f64,
    /// Injected cache TTL in seconds (Python default: 8.0).
    pub ttl: f64,
    /// Injected `_cache` slot.
    pub cached: Option<CacheEntry>,
    /// Injected `_read_battery_uncached()` result for a refresh.
    pub fresh_status: BatteryStatus,
}

impl CacheFacts {
    /// Build cache facts from a JSON fact object, matching Python defaults.
    pub fn from_value(raw: &Value) -> Self {
        let cached = raw.get("cached").and_then(|value| {
            if value.is_null() {
                return None;
            }
            Some(CacheEntry {
                timestamp: value["timestamp"].as_f64().unwrap_or(0.0),
                status: battery_status_from_value(&value["status"]),
            })
        });
        Self {
            use_cache: raw["use_cache"].as_bool().unwrap_or(true),
            now: raw["now"].as_f64().unwrap_or(0.0),
            ttl: raw["ttl"].as_f64().unwrap_or(CACHE_TTL_SECONDS),
            cached,
            fresh_status: battery_status_from_value(&raw["fresh_status"]),
        }
    }
}

/// All injected facts for the battery decisions, built from a fixture case.
#[derive(Debug, Clone, PartialEq)]
pub struct BatteryFacts {
    pub status: BatteryStatus,
    pub raw: RawReading,
    pub cache: CacheFacts,
}

impl BatteryFacts {
    /// Build facts from a fixture `facts` object. Optional fields fall back to
    /// the same defaults as Python's `BatteryStatus` / `read_battery` signature.
    pub fn from_value(raw: &Value) -> Self {
        Self {
            status: battery_status_from_value(&raw["status"]),
            raw: raw_reading_from_value(&raw["raw"]),
            cache: CacheFacts::from_value(&raw["cache"]),
        }
    }
}

/// Parse a `BatteryStatus` fact. `percent` / `plugged` default to `None` exactly
/// as the Python dataclass does; `available` defaults to `false` when absent.
pub fn battery_status_from_value(raw: &Value) -> BatteryStatus {
    BatteryStatus {
        available: raw["available"].as_bool().unwrap_or(false),
        percent: raw["percent"].as_i64().map(|value| value as i32),
        plugged: raw["plugged"].as_bool(),
    }
}

/// Parse a `RawReading` fact, tolerating a missing `psutil` result sub-object.
pub fn raw_reading_from_value(raw: &Value) -> RawReading {
    let raw_percent = match raw.get("raw_percent") {
        None | Some(Value::Null) => RawPercent::Absent,
        Some(Value::Number(number)) => number
            .as_f64()
            .filter(|value| value.is_finite())
            .map(RawPercent::Value)
            .unwrap_or(RawPercent::Invalid),
        Some(Value::String(text)) => text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .map(RawPercent::Value)
            .unwrap_or(RawPercent::Invalid),
        Some(_) => RawPercent::Invalid,
    };
    RawReading {
        battery_present: raw["battery_present"].as_bool().unwrap_or(false),
        read_raises: raw["read_raises"].as_bool().unwrap_or(false),
        raw_percent,
        raw_plugged: raw["raw_plugged"].as_bool(),
    }
}

/// Python's `round()` on a finite float: half-to-even (banker's rounding).
fn py_round_half_even(value: f64) -> i64 {
    let floor = value.floor();
    let fraction = value - floor;
    if fraction < 0.5 {
        floor as i64
    } else if fraction > 0.5 {
        (floor + 1.0) as i64
    } else if (floor as i64) % 2 == 0 {
        floor as i64
    } else {
        (floor + 1.0) as i64
    }
}

/// Python's `max(0, min(100, round(float(raw_percent))))` for a finite value.
fn clamp_percent(value: f64) -> i32 {
    py_round_half_even(value).clamp(0, 100) as i32
}

/// Decision core of `_read_battery_uncached` over an injected reading.
pub fn from_raw_reading(raw: &RawReading) -> BatteryStatus {
    if raw.read_raises || !raw.battery_present {
        return BatteryStatus::unavailable();
    }
    let percent = match raw.raw_percent {
        RawPercent::Value(value) => Some(clamp_percent(value)),
        RawPercent::Absent | RawPercent::Invalid => None,
    };
    BatteryStatus {
        available: true,
        percent,
        plugged: raw.raw_plugged,
    }
}

/// Decision core of `read_battery`: return the cached reading iff caching is
/// enabled, a slot exists and its age is strictly less than the TTL.
pub fn read_battery_decision(facts: &CacheFacts) -> BatteryVerdict {
    if facts.use_cache {
        if let Some(entry) = &facts.cached {
            if facts.now - entry.timestamp < facts.ttl {
                return BatteryVerdict::CacheHit;
            }
        }
    }
    BatteryVerdict::Refresh
}

/// The status `read_battery` would return for the injected cache facts.
pub fn read_battery_status(facts: &CacheFacts) -> BatteryStatus {
    if read_battery_decision(facts) == BatteryVerdict::CacheHit {
        if let Some(entry) = &facts.cached {
            return entry.status.clone();
        }
    }
    facts.fresh_status.clone()
}

/// Decision core of `clear_cache`: the injected slot is emptied. The real
/// global mutation stays Python-owned; the stable name is all that is ported.
pub fn clear_cache_decision(_facts: &CacheFacts) -> BatteryVerdict {
    BatteryVerdict::Cleared
}

/// `(upper bound inclusive, category)` for a discharging battery; first match wins.
const LEVEL_CATEGORIES: [(i32, BatteryVerdict); 3] = [
    (10, BatteryVerdict::Critical),
    (20, BatteryVerdict::Bad),
    (50, BatteryVerdict::Warn),
];

/// Pure port of `battery_category`: dim when unavailable/unknown, good on AC
/// power, otherwise the first matching level bucket or good.
pub fn battery_category(status: &BatteryStatus) -> BatteryVerdict {
    let percent = match status.percent {
        Some(percent) if status.available => percent,
        _ => return BatteryVerdict::Dim,
    };
    if status.charging() {
        return BatteryVerdict::Good;
    }
    for (bound, category) in LEVEL_CATEGORIES {
        if percent <= bound {
            return category;
        }
    }
    BatteryVerdict::Good
}

/// Pure port of `battery_glyph`: a bolt while charging, else a battery.
pub fn battery_glyph(status: &BatteryStatus) -> &'static str {
    if status.charging() {
        GLYPH_CHARGING
    } else {
        GLYPH_DISCHARGING
    }
}

/// Pure port of `format_battery`: `"<glyph> <percent>%"` or empty when N/A.
pub fn format_battery(status: &BatteryStatus) -> String {
    match status.percent {
        Some(percent) if status.available => format!("{} {}%", battery_glyph(status), percent),
        _ => String::new(),
    }
}
