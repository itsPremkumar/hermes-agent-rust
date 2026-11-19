//! Minimal UTC time formatting — replaces the unmaintained `chrono` dep with
//! the same std-based date math the persistence crate uses (RustSec
//! advisory: chrono maintenance status, see RUST_MIGRATION_PLAN.md §11).

use std::time::{SystemTime, UNIX_EPOCH};

/// `Utc::now().to_rfc3339()` equivalent: `YYYY-MM-DDTHH:MM:SS.mmm+00:00`.
pub fn now_rfc3339() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let (y, mo, d, h, mi, s) = civil_parts(now.as_secs() as i64);
    format!(
        "{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{:03}+00:00",
        now.subsec_millis()
    )
}

/// `Utc::now().format("%Y%m%dT%H%M%S%3f")` equivalent.
pub fn now_millis_stamp() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let (y, mo, d, h, mi, s) = civil_parts(now.as_secs() as i64);
    format!(
        "{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}{:03}",
        now.subsec_millis()
    )
}

/// Howard Hinnant's civil_from_days (public-domain algorithm shape), shared
/// shape with `hermes_persistence::init`.
fn civil_parts(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if month <= 2 { y + 1 } else { y };
    (
        year,
        month,
        day,
        (rem / 3600) as u32,
        ((rem % 3600) / 60) as u32,
        (rem % 60) as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_shape_and_epoch() {
        let stamp = now_rfc3339();
        // YYYY-MM-DDTHH:MM:SS.mmm+00:00 = 29 chars
        assert_eq!(stamp.len(), 29, "{stamp}");
        assert_eq!(&stamp[4..5], "-");
        assert_eq!(&stamp[10..11], "T");
        assert!(stamp.ends_with("+00:00"));
        let millis = now_millis_stamp();
        assert_eq!(millis.len(), 18, "{millis}");
    }
}
