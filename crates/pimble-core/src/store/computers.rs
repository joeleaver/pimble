//! The other computers that open a store's folder through a sync tool
//! (docs/STORE_FOLDERS_CONTRACT.md rule 5).

use serde::{Deserialize, Serialize};

/// Another computer that opens a store's folder (docs/STORE_FOLDERS_CONTRACT.md
/// rule 5): its name, when it last said it was there, and its Pimble.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtherComputer {
    pub name: String,
    pub last_seen: chrono::DateTime<chrono::Utc>,
    pub version: String,
    /// Whether its Pimble is older than the one answering.
    #[serde(default)]
    pub older: bool,
    /// Whether its Pimble cannot read this store's documents: its `reads`
    /// (in its `computers/` file; absent, 1) is below the store's format
    /// (docs/FORMAT_GATE_CONTRACT.md section 6).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cannot_read: bool,
}

impl OtherComputer {
    /// "Also open on joe-desktop (seen 2 minutes ago); changes arrive
    /// through the folder's sync."
    pub fn sentence(&self, now: chrono::DateTime<chrono::Utc>) -> String {
        format!("Also open on {} (seen {}); changes arrive through the folder's sync.", self.name, ago(now - self.last_seen))
    }

    /// For a computer running an older Pimble, the sentence that asks for it
    /// to be updated; `None` otherwise.
    pub fn update_sentence(&self) -> Option<String> {
        if self.cannot_read {
            return Some(format!(
                "{} runs Pimble {}, which cannot read this store's newer changes and can write over changes made here in this folder. Please update Pimble on {}.",
                self.name, self.version, self.name
            ));
        }
        self.older.then(|| {
            format!(
                "{} runs Pimble {}, which can write over changes made here in this folder. Please update Pimble on {}.",
                self.name, self.version, self.name
            )
        })
    }
}

/// "just now", "1 minute ago", "3 hours ago", "2 days ago".
fn ago(elapsed: chrono::Duration) -> String {
    let minutes = elapsed.num_minutes().max(0);
    let plural = |n: i64, unit: &str| if n == 1 { format!("1 {unit} ago") } else { format!("{n} {unit}s ago") };
    match minutes {
        0 => "just now".to_string(),
        m if m < 60 => plural(m, "minute"),
        m if m < 60 * 24 => plural(m / 60, "hour"),
        m => plural(m / (60 * 24), "day"),
    }
}

/// Whether Pimble version `a` is older than `b` (dotted numbers; a part that
/// does not parse counts as 0, and a version that says nothing is older than
/// any that does).
pub fn version_older(a: &str, b: &str) -> bool {
    let parts = |v: &str| -> Vec<u64> { v.trim().trim_start_matches('v').split(['.', '-', '+']).take(3).map(|p| p.parse().unwrap_or(0)).collect() };
    let (mut a, mut b) = (parts(a), parts(b));
    a.resize(3, 0);
    b.resize(3, 0);
    a < b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_computers_are_named_in_sentences() {
        let now = chrono::Utc::now();
        let seen = |minutes: i64, version: &str, older: bool| OtherComputer {
            name: "joe-desktop".into(),
            last_seen: now - chrono::Duration::minutes(minutes),
            version: version.into(),
            older,
            cannot_read: false,
        };
        assert_eq!(seen(2, "0.29.0", false).sentence(now), "Also open on joe-desktop (seen 2 minutes ago); changes arrive through the folder's sync.");
        assert_eq!(seen(0, "0.29.0", false).sentence(now), "Also open on joe-desktop (seen just now); changes arrive through the folder's sync.");
        assert!(seen(61, "0.29.0", false).sentence(now).contains("seen 1 hour ago"));
        assert!(seen(3 * 24 * 60, "0.29.0", false).sentence(now).contains("seen 3 days ago"));
        assert_eq!(seen(2, "0.29.0", false).update_sentence(), None);
        assert_eq!(
            seen(2, "0.28.8", true).update_sentence().as_deref(),
            Some("joe-desktop runs Pimble 0.28.8, which can write over changes made here in this folder. Please update Pimble on joe-desktop.")
        );
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(version_older("0.28.8", "0.28.9"));
        assert!(version_older("0.9.0", "0.10.0"));
        assert!(version_older("", "0.1.0"));
        assert!(!version_older("0.28.9", "0.28.9"));
        assert!(!version_older("v1.0.0", "0.99.99"));
        assert!(!version_older("0.29.0-beta", "0.29.0"));
    }

    #[test]
    fn a_computer_that_cannot_read_the_store_is_told_so() {
        let other = OtherComputer { name: "old-laptop".into(), last_seen: chrono::Utc::now(), version: "0.37.2".into(), older: true, cannot_read: true };
        assert_eq!(
            other.update_sentence().as_deref(),
            Some("old-laptop runs Pimble 0.37.2, which cannot read this store's newer changes and can write over changes made here in this folder. Please update Pimble on old-laptop.")
        );
    }
}
