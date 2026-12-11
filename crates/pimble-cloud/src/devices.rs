//! Which Pimble each device runs (docs/FORMAT_GATE_CONTRACT.md section 7).
//! Every `POST /api/v1/token` says it in `X-Pimble-Format`; the service
//! keeps the last one per device (a session) for 30 days, for the operator
//! to see, before a format rises, who would be left behind. Diagnosis only:
//! nothing is refused for it, and a failure to record it is only logged.

use std::time::Duration;

use axum::http::HeaderMap;
use pimble_core::format::{PeerFormat, HEADER};

use crate::db::{DeviceVersionRow, RhypeDb};
use crate::state::AppState;

/// How long a device is remembered after its last `/token`.
pub const REMEMBERED_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// How often the devices not seen for [`REMEMBERED_MS`] are forgotten.
const FORGET_EVERY: Duration = Duration::from_secs(60 * 60);

/// What a request's `X-Pimble-Format` says: unannounced (`1/1`, no
/// version) when it says nothing that parses, which is what a build from
/// before the gate sends.
pub fn announced(headers: &HeaderMap) -> PeerFormat {
    PeerFormat::parse(headers.get(HEADER).and_then(|v| v.to_str().ok()))
}

/// Record what `/token`'s request said for the device signed in as
/// `session_rid`. Never fails the request.
pub async fn record(db: &RhypeDb, user_uuid: &str, session_rid: u64, headers: &HeaderMap) {
    let format = announced(headers);
    if let Err(e) = db.record_device_version(user_uuid, session_rid, &format, chrono::Utc::now().timestamp_millis()).await {
        tracing::warn!(error = %e, "which Pimble a device runs could not be recorded");
    }
}

/// The moment before which a device last seen is forgotten, at `now_ms`:
/// [`REMEMBERED_MS`] ago. What the hourly task passes to
/// `forget_device_versions_before`.
pub fn forget_before(now_ms: i64) -> i64 {
    now_ms - REMEMBERED_MS
}

/// Forget, every hour, the devices not seen for 30 days.
pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(FORGET_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let before = forget_before(chrono::Utc::now().timestamp_millis());
            if let Err(e) = state.db.forget_device_versions_before(before).await {
                tracing::warn!(error = %e, "the devices not seen for 30 days could not be forgotten");
            }
        }
    });
}

/// The operator's table (`pimble-cloud --device-versions`): one line per
/// device, the most recently seen first, then how many run each version.
pub fn table(rows: &[DeviceVersionRow]) -> String {
    use std::collections::BTreeMap;
    use std::fmt::Write;

    let mut out = String::new();
    let _ = writeln!(out, "{:<24}  {:<10}  {:>5}  {:>6}  {:<36}  session", "last seen (UTC)", "app", "reads", "writes", "account");
    let mut versions: BTreeMap<(&str, u64, u64), usize> = BTreeMap::new();
    for row in rows {
        let seen = chrono::DateTime::from_timestamp_millis(row.seen_at_ms).map(|t| t.format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default();
        let app = if row.app.is_empty() { "unknown" } else { row.app.as_str() };
        let _ = writeln!(out, "{seen:<24}  {app:<10}  {:>5}  {:>6}  {:<36}  {}", row.reads, row.writes, row.user_uuid, row.session_rid);
        *versions.entry((app, row.reads, row.writes)).or_default() += 1;
    }
    let _ = writeln!(out, "\n{} devices seen in the last 30 days", rows.len());
    for ((app, reads, writes), count) in versions {
        let _ = writeln!(out, "  {count:>5}  {app} (reads {reads}, writes {writes})");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_that_says_nothing_is_a_build_from_before_the_gate() {
        let mut headers = HeaderMap::new();
        assert_eq!(announced(&headers), PeerFormat::unannounced());
        headers.insert(HEADER, "reads=2; writes=1; app=0.38.0".parse().unwrap());
        let said = announced(&headers);
        assert_eq!((said.formats.reads, said.formats.writes, said.app.as_deref()), (2, 1, Some("0.38.0")));
    }

    #[test]
    fn the_table_counts_devices_per_version() {
        let row = |app: &str, reads, session_rid| DeviceVersionRow { user_uuid: "u".into(), session_rid, app: app.into(), reads, writes: 1, seen_at_ms: 0 };
        let table = table(&[row("0.38.0", 2, 1), row("0.38.0", 2, 2), row("", 1, 3)]);
        assert!(table.contains("3 devices seen"), "{table}");
        assert!(table.contains("    2  0.38.0 (reads 2, writes 1)"), "{table}");
        assert!(table.contains("    1  unknown (reads 1, writes 1)"), "{table}");
    }
}
