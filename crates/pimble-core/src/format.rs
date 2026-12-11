//! The document format numbers (docs/FORMAT_GATE_CONTRACT.md section 1).
//!
//! A format is what the documents of a store may contain, as a whole number.
//! Each build knows two: [`READS`], the highest format it reads correctly,
//! and [`WRITES`], the format of what it writes. A peer that announces
//! nothing counts as `reads = writes = 1`, as every build before the gate.
//! These two constants are the one place the numbers are defined; a server
//! carries its own as a [`Formats`] value (from its config, defaulting to
//! [`Formats::THIS_BUILD`]), so a test can run a server of another build.
//!
//! Carried on every connection as the `X-Pimble-Format` header
//! ([`HEADER`]) or the `pimble_format` query parameter ([`QUERY_PARAMETER`]),
//! whose value is `reads=2; writes=2; app=0.38.0` ([`PeerFormat`]).

use std::fmt;

use serde::{Deserialize, Serialize};

/// The highest format this build reads correctly.
pub const READS: u32 = 2;

/// The format of what this build writes.
pub const WRITES: u32 = 2;

/// The format of a store, a peer or a server that says nothing about it:
/// every build before the gate.
pub const UNANNOUNCED: u32 = 1;

/// The first format whose stores carry manifest version 5, so that every
/// build before the gate refuses to open their folders (section 3).
pub const FIRST_GATED_FORMAT: u32 = 2;

/// The request header a connection announces its formats in.
pub const HEADER: &str = "x-pimble-format";

/// The query parameter a browser's WebSocket announces them in (it cannot
/// set headers).
pub const QUERY_PARAMETER: &str = "pimble_format";

/// What a build reads and writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Formats {
    pub reads: u32,
    pub writes: u32,
}

impl Formats {
    /// This build's.
    pub const THIS_BUILD: Formats = Formats { reads: READS, writes: WRITES };

    /// A peer or server that says nothing: `1/1`.
    pub const UNANNOUNCED: Formats = Formats { reads: UNANNOUNCED, writes: UNANNOUNCED };

    /// Whether a store of `format` can be read by this side.
    pub fn can_read(self, format: u32) -> bool {
        format <= self.reads
    }

    /// The format of document bytes this peer sent, when it `stated` the
    /// format of the store they came from (docs/FORMAT_GATE_CONTRACT.md
    /// section 3): never less than what it writes, since what it encodes is
    /// in that. A peer that states nothing (one from before the format
    /// travelled with the bytes) sent bytes of its `writes`: such a peer
    /// relays only what it was sent, and nothing above what it reads was.
    pub fn format_of(self, stated: Option<u32>) -> u32 {
        stated.unwrap_or(UNANNOUNCED).max(self.writes)
    }
}

impl Default for Formats {
    fn default() -> Self {
        Formats::THIS_BUILD
    }
}

/// What the other end of a connection announced: its formats and, when it
/// said, its app version (for logs and the operator; nothing is judged on
/// it).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PeerFormat {
    pub formats: Formats,
    pub app: Option<String>,
}

impl PeerFormat {
    /// This build, announcing its own formats and its version.
    pub fn this_build() -> PeerFormat {
        PeerFormat { formats: Formats::THIS_BUILD, app: Some(env!("CARGO_PKG_VERSION").to_string()) }
    }

    /// A server of `formats`, of this build's version.
    pub fn of(formats: Formats) -> PeerFormat {
        PeerFormat { formats, app: Some(env!("CARGO_PKG_VERSION").to_string()) }
    }

    /// A peer that announced nothing (or nothing that parsed).
    pub fn unannounced() -> PeerFormat {
        PeerFormat { formats: Formats::UNANNOUNCED, app: None }
    }

    /// Read a header or query value, `reads=2; writes=2; app=0.38.0`. A
    /// value that is absent, or whose `reads` or `writes` is missing or not
    /// a whole number of at least 1, counts as `1/1` (section 2): a gap
    /// refuses, never lets through. Keys this build does not know are
    /// ignored, so a later build may add some.
    pub fn parse(value: Option<&str>) -> PeerFormat {
        let Some(value) = value else { return PeerFormat::unannounced() };
        let (mut reads, mut writes, mut app) = (None, None, None);
        for part in value.split(';') {
            let Some((key, val)) = part.split_once('=') else { continue };
            let val = val.trim();
            match key.trim() {
                "reads" => reads = val.parse::<u32>().ok().filter(|n| *n >= 1),
                "writes" => writes = val.parse::<u32>().ok().filter(|n| *n >= 1),
                "app" if !val.is_empty() => app = Some(val.to_string()),
                _ => {}
            }
        }
        match (reads, writes) {
            (Some(reads), Some(writes)) => PeerFormat { formats: Formats { reads, writes }, app },
            _ => PeerFormat::unannounced(),
        }
    }
}

impl fmt::Display for PeerFormat {
    /// The header value: `reads=2; writes=2; app=0.38.0` (`app` left out
    /// when unknown).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "reads={}; writes={}", self.formats.reads, self.formats.writes)?;
        if let Some(app) = &self.app {
            write!(f, "; app={app}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_header_value_round_trips() {
        let peer = PeerFormat { formats: Formats { reads: 2, writes: 1 }, app: Some("0.38.0".into()) };
        assert_eq!(peer.to_string(), "reads=2; writes=1; app=0.38.0");
        assert_eq!(PeerFormat::parse(Some(&peer.to_string())), peer);
        assert_eq!(PeerFormat::parse(Some("writes=2;reads=3")).formats, Formats { reads: 3, writes: 2 });
        assert_eq!(PeerFormat::parse(Some("reads=2; writes=2; app=0.38.0; later=x")).formats, Formats { reads: 2, writes: 2 });
    }

    #[test]
    fn absent_or_unparsable_is_one_one() {
        for value in [None, Some(""), Some("reads=2"), Some("reads=two; writes=2"), Some("reads=0; writes=1"), Some("garbage")] {
            assert_eq!(PeerFormat::parse(value).formats, Formats::UNANNOUNCED, "{value:?}");
        }
    }

    #[test]
    fn this_build_reads_at_least_what_it_writes() {
        assert!(Formats::THIS_BUILD.can_read(WRITES));
        assert!(Formats::THIS_BUILD.can_read(UNANNOUNCED));
        assert!(!Formats::UNANNOUNCED.can_read(FIRST_GATED_FORMAT));
    }

    #[test]
    fn bytes_are_in_what_their_sender_stated_and_never_below_what_it_writes() {
        let gate = Formats { reads: 2, writes: 1 };
        assert_eq!(gate.format_of(None), 1, "nothing stated: what it writes");
        assert_eq!(gate.format_of(Some(2)), 2, "relayed from a store of format 2");
        assert_eq!(Formats { reads: 3, writes: 2 }.format_of(Some(1)), 2, "what it encodes is in its writes");
        assert_eq!(Formats::UNANNOUNCED.format_of(None), 1);
    }
}
