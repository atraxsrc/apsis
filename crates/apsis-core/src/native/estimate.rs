// SPDX-License-Identifier: GPL-3.0-only

//! How much a create would add to the backup disk, read from an rsync dry run's output
//! ([`super::dry_run_argv`]) as it arrives.
//!
//! rsync's "Total transferred file size" counts a sparse file at its full length, holes and
//! all, but the create copies with `--sparse`, so a 100 GB disk image holding 5 GB takes 5 GB.
//! Taken as it is, that total would refuse snapshots that fit. So the holes of each file the
//! dry run lists as transferred are taken off again.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::progress::is_itemize;
use crate::restore::space::{TRANSFER_SIZE, transfer_size};

/// Smaller differences between a file's length and what it takes on disk aren't holes worth
/// counting: a filesystem can keep a tiny file in its inode, with no blocks at all.
const MIN_HOLES: u64 = 1 << 20;

/// Adds up a dry run's output, one piece at a time; it can be a line per file of the system,
/// so none of it is kept.
#[derive(Debug)]
pub(super) struct Estimate {
    source: PathBuf,
    total: Option<u64>,
    holes: u64,
}

impl Estimate {
    /// For a dry run copying `source`, which the listed names are relative to.
    pub(super) fn new(source: &Path) -> Self {
        Self {
            source: source.to_owned(),
            total: None,
            holes: 0,
        }
    }

    pub(super) fn read(&mut self, segment: &str) {
        if segment.starts_with(TRANSFER_SIZE) {
            self.total = transfer_size(segment);
        } else if is_itemize(segment) && matches!(segment.get(..2), Some(">f" | "<f")) {
            // `is_itemize`: 11 characters of ASCII, a space, the name.
            let path = self
                .source
                .join(OsStr::from_bytes(&unescape(&segment[12..])));
            // Gone already, or a name that didn't read back: counted at its full length.
            if let Ok(meta) = path.symlink_metadata() {
                let holes = meta.len().saturating_sub(meta.blocks().saturating_mul(512));
                if holes >= MIN_HOLES {
                    self.holes = self.holes.saturating_add(holes);
                }
            }
        }
    }

    /// Bytes the copy would write; `None` if the output had no size that could be read.
    pub(super) fn bytes(&self) -> Option<u64> {
        self.total.map(|total| total.saturating_sub(self.holes))
    }
}

/// A file name as rsync prints it, back to its bytes: `\#` and three octal digits stand for a
/// byte that can't be printed (and for the backslash of a name that has `\#ddd` in it).
fn unescape(name: &str) -> Vec<u8> {
    let bytes = name.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if let [
            b'\\',
            b'#',
            a @ b'0'..=b'3',
            b @ b'0'..=b'7',
            c @ b'0'..=b'7',
            ..,
        ] = bytes[at..]
        {
            out.push((a - b'0') * 64 + (b - b'0') * 8 + (c - b'0'));
            at += 5;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaped_names_read_back() {
        assert_eq!(unescape("etc/hosts"), b"etc/hosts");
        assert_eq!(unescape(r"a\#012b"), b"a\nb");
        assert_eq!(unescape(r"bad\#377"), b"bad\xff");
        assert_eq!(unescape(r"\#134#012"), br"\#012");
        // Not an escape: too short, or no byte.
        assert_eq!(unescape(r"x\#01"), br"x\#01");
        assert_eq!(unescape(r"x\#777"), br"x\#777");
    }

    #[test]
    fn without_a_readable_total_there_is_no_estimate() {
        let mut estimate = Estimate::new(Path::new("/nonexistent"));
        estimate.read(">f+++++++++ etc/hosts");
        assert_eq!(estimate.bytes(), None);
        estimate.read("Total transferred file size: 1.23M bytes");
        assert_eq!(estimate.bytes(), None);
        estimate.read("Total transferred file size: 1,234 bytes");
        assert_eq!(estimate.bytes(), Some(1234));
    }
}
