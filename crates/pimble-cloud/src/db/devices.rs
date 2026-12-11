//! The Pimble each device runs (`DeviceVersion`,
//! docs/FORMAT_GATE_CONTRACT.md section 7): what its last `/token` request
//! said in `X-Pimble-Format`, for the operator. Diagnosis only.

use pimble_core::format::PeerFormat;

use super::*;

/// One device's last `/token` (`DeviceVersion`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceVersionRow {
    pub user_uuid: String,
    /// The session the device signed in with: a device, as the service
    /// knows one.
    pub session_rid: u64,
    /// Its version; `""` when it did not say (a build from before the gate).
    pub app: String,
    pub reads: u64,
    pub writes: u64,
    pub seen_at_ms: i64,
}

fn device_key(user_uuid: &str, session_rid: u64) -> String {
    format!("{user_uuid}/{session_rid}")
}

fn device_version_from_object(o: &Object) -> CloudResult<DeviceVersionRow> {
    Ok(DeviceVersionRow {
        user_uuid: get_string(o, "user_uuid")?.to_string(),
        session_rid: get_u64(o, "session_rid")?,
        app: get_string(o, "app")?.to_string(),
        reads: get_u64(o, "reads")?,
        writes: get_u64(o, "writes")?,
        seen_at_ms: get_datetime_ms(o, "seen_at")?,
    })
}

impl RhypeDb {
    /// Record that `user_uuid`'s device signed in as `session_rid` runs
    /// `format`, seen at `at_ms`: its row made, or brought up to date.
    pub async fn record_device_version(&self, user_uuid: &str, session_rid: u64, format: &PeerFormat, at_ms: i64) -> CloudResult<()> {
        let key = device_key(user_uuid, session_rid);
        let app = ql_str(format.app.as_deref().unwrap_or(""));
        let (reads, writes, seen) = (format.formats.reads, format.formats.writes, datetime_literal(at_ms));
        let found = self.one(&format!("DeviceVersion.filter(.device_key == {})", ql_str(&key))).await?;
        let q = match found {
            Some(o) => format!("DeviceVersion.get({}).update({{ app: {app}, reads: {reads}, writes: {writes}, seen_at: {seen} }})", o.id),
            None => format!(
                "DeviceVersion.create({{ device_key: {}, user_uuid: {}, session_rid: {session_rid}, app: {app}, reads: {reads}, writes: {writes}, seen_at: {seen} }})",
                ql_str(&key),
                ql_str(user_uuid),
            ),
        };
        match self.query(&q).await {
            Ok(_) => Ok(()),
            // Two `/token`s of one device at once: the other made the row,
            // and said the same.
            Err(e) if is_unique_violation(&e, "device_key") => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Every device seen in the last 30 days, the most recently seen first.
    pub async fn device_versions(&self) -> CloudResult<Vec<DeviceVersionRow>> {
        let mut rows = self.objects("DeviceVersion").await?.iter().map(device_version_from_object).collect::<CloudResult<Vec<_>>>()?;
        rows.sort_by_key(|row| std::cmp::Reverse(row.seen_at_ms));
        Ok(rows)
    }

    /// Forget every device of `user_uuid` (the account is being deleted).
    pub async fn forget_device_versions_of(&self, user_uuid: &str) -> CloudResult<()> {
        for o in self.objects(&format!("DeviceVersion.filter(.user_uuid == {})", ql_str(user_uuid))).await? {
            match self.query(&format!("DeviceVersion.get({}).delete()", o.id)).await {
                Ok(_) => {}
                Err(e) if is_not_found(&e) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    /// Forget the devices last seen before `before_ms`. Answers how many.
    pub async fn forget_device_versions_before(&self, before_ms: i64) -> CloudResult<usize> {
        let mut forgotten = 0;
        for o in self.objects("DeviceVersion").await? {
            if get_datetime_ms(&o, "seen_at")? < before_ms {
                match self.query(&format!("DeviceVersion.get({}).delete()", o.id)).await {
                    Ok(_) => {}
                    Err(e) if is_not_found(&e) => {}
                    Err(e) => return Err(e.into()),
                }
                forgotten += 1;
            }
        }
        Ok(forgotten)
    }
}
