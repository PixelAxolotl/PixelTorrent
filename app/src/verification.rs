//! Full, read-only piece verification against a torrent's metadata.
//!
//! Used by Force recheck (PT-11) and by Set location / Point to existing
//! (PT-12). It streams local files through the engine's piece verifier (v1
//! SHA-1, v2 merkle tree, both for hybrids), without a live backend handle.

use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PieceOutcome {
    Verified,
    Missing,
    Damaged,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PieceReport {
    pub index: u32,
    pub outcome: PieceOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileOutcome {
    Ok,
    Missing,
    Damaged,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileReport {
    pub index: usize,
    pub path: String,
    pub len: u64,
    /// Where the file starts in the torrent's piece space. In a v2-only
    /// torrent every file starts on a piece boundary.
    pub offset: u64,
    pub outcome: FileOutcome,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VerificationReport {
    pub pieces: Vec<PieceReport>,
    pub files: Vec<FileReport>,
    pub piece_length: u32,
    pub total_bytes: u64,
    pub verified_pieces: usize,
    pub missing_pieces: usize,
    pub damaged_pieces: usize,
    pub skipped_pieces: usize,
    /// Files that exist and match every piece they touch.
    pub complete: bool,
}

impl VerificationReport {
    pub fn verified_files(&self) -> usize {
        self.files
            .iter()
            .filter(|f| f.outcome == FileOutcome::Ok)
            .count()
    }

    pub fn missing_files(&self) -> usize {
        self.files
            .iter()
            .filter(|f| f.outcome == FileOutcome::Missing)
            .count()
    }

    pub fn damaged_files(&self) -> usize {
        self.files
            .iter()
            .filter(|f| f.outcome == FileOutcome::Damaged)
            .count()
    }

    pub fn damaged_or_missing_pieces(&self) -> usize {
        self.missing_pieces + self.damaged_pieces
    }

    /// Summary line for the UI / command result.
    pub fn summary(&self) -> String {
        if self.complete {
            return format!(
                "All {} verified; files are complete.",
                pieces(self.verified_pieces)
            );
        }
        let mut parts = Vec::new();
        if self.missing_pieces > 0 {
            parts.push(format!(
                "{} missing {}",
                self.missing_pieces,
                if self.missing_pieces == 1 {
                    "piece"
                } else {
                    "pieces"
                }
            ));
        }
        if self.damaged_pieces > 0 {
            parts.push(format!(
                "{} damaged {}",
                self.damaged_pieces,
                if self.damaged_pieces == 1 {
                    "piece"
                } else {
                    "pieces"
                }
            ));
        }
        let files = self.missing_files() + self.damaged_files();
        if files > 0 {
            parts.push(format!(
                "{files} affected {}",
                if files == 1 { "file" } else { "files" }
            ));
        }
        formatdag(parts, self.verified_pieces)
    }
}

fn pieces(n: usize) -> String {
    format!("{n} {}", if n == 1 { "piece" } else { "pieces" })
}

fn formatdag(parts: Vec<String>, verified: usize) -> String {
    format!("{} verified; {}", verified, parts.join(", "))
}

#[derive(Debug, Clone)]
struct Span {
    index: usize,
    start: u64,
    end: u64,
    path: PathBuf,
    padding: bool,
    selected: bool,
}

/// Verify all selected files of a torrent under `content_root`.
///
/// `selected`: `None` means every file; `Some(set)` verifies only those file
/// indexes (unselected files are reported as `Skipped`).
pub fn verify_torrent(
    torrent_bytes: &[u8],
    content_root: &Path,
    selected: Option<&HashSet<usize>>,
) -> Result<VerificationReport, String> {
    verify_with(torrent_bytes, selected, |_, relative, offset, buf| {
        read_exact_at(&content_root.join(relative), offset, buf)
    })
}

/// `verify_torrent` over the caller's own way of reading a file: given its
/// index and relative path, `Ok(false)` means the bytes are not there.
pub fn verify_with(
    torrent_bytes: &[u8],
    selected: Option<&HashSet<usize>>,
    mut read: impl FnMut(usize, &Path, u64, &mut [u8]) -> std::io::Result<bool>,
) -> Result<VerificationReport, String> {
    let meta = librqbit::torrent_from_bytes(torrent_bytes).map_err(|e| e.to_string())?;
    let validated = meta
        .validate_with_known_piece_layers()
        .map_err(|e| e.to_string())?;
    let lengths = validated.lengths();
    let piece_length = lengths.default_piece_length();

    let mut spans: Vec<Span> = Vec::new();
    let mut files: Vec<FileReport> = Vec::new();
    for (index, fd) in validated.iter_file_details_ext().enumerate() {
        let offset = fd.offset;
        let fd = fd.details;
        let padding = fd.attrs().padding;
        let relative = fd.filename.to_pathbuf();
        let is_selected = selected.is_none_or(|set| set.contains(&index));
        let report_outcome = if padding || !is_selected {
            FileOutcome::Skipped
        } else {
            FileOutcome::Ok
        };
        files.push(FileReport {
            index,
            path: relative.to_string_lossy().into_owned(),
            len: fd.len,
            offset,
            outcome: report_outcome,
        });
        spans.push(Span {
            index,
            start: offset,
            end: offset + fd.len,
            path: relative,
            padding,
            selected: is_selected && !padding,
        });
    }

    let mut report = VerificationReport {
        piece_length,
        total_bytes: lengths.total_length(),
        files: files.clone(),
        ..Default::default()
    };
    let mut file_outcomes: Vec<FileOutcome> = files.iter().map(|f| f.outcome).collect();
    let mut buffer = vec![0u8; piece_length as usize];

    for info in lengths.iter_piece_infos() {
        let piece = info.piece_index.get();
        let piece_len = info.len as usize;
        let piece_start = u64::from(piece) * u64::from(piece_length);
        let piece_end = piece_start + u64::from(info.len);
        let spanning: Vec<&Span> = spans
            .iter()
            .filter(|s| s.end > piece_start && s.start < piece_end)
            .collect();
        let any_selected = spanning.iter().any(|s| s.selected);
        if !any_selected {
            report.pieces.push(PieceReport {
                index: piece,
                outcome: PieceOutcome::Skipped,
            });
            report.skipped_pieces += 1;
            continue;
        }

        let mut missing = false;
        let mut unreadable = false;
        // Fill the piece buffer. A missing or unreadable selected file makes
        // the piece missing/damaged. Unselected files are read when they are
        // on disk so a piece shared with a selected file can still be hashed;
        // if an unselected file is absent, the piece is unverifiable and
        // skipped (never blamed on the selected file).
        let mut fill = 0usize;
        for span in &spanning {
            let seg_start = piece_start.max(span.start);
            let seg_end = piece_end.min(span.end);
            let seg_len = (seg_end - seg_start) as usize;
            let buf_start = (seg_start - piece_start) as usize;
            if span.padding {
                buffer[buf_start..buf_start + seg_len].fill(0);
                fill += seg_len;
            } else {
                match read(
                    span.index,
                    &span.path,
                    seg_start - span.start,
                    &mut buffer[buf_start..buf_start + seg_len],
                ) {
                    Ok(true) => fill += seg_len,
                    Ok(false) if span.selected => {
                        missing = true;
                        file_outcomes[span.index] = FileOutcome::Missing;
                    }
                    Ok(false) => {}
                    Err(_) if span.selected => {
                        unreadable = true;
                        file_outcomes[span.index] = FileOutcome::Damaged;
                    }
                    Err(_) => {}
                }
            }
        }
        if missing || unreadable || fill != piece_len {
            if unreadable {
                for span in &spanning {
                    if span.selected && file_outcomes[span.index] == FileOutcome::Ok {
                        file_outcomes[span.index] = FileOutcome::Damaged;
                    }
                }
                report.pieces.push(PieceReport {
                    index: piece,
                    outcome: PieceOutcome::Damaged,
                });
                report.damaged_pieces += 1;
            } else if missing {
                for span in &spanning {
                    if span.selected && file_outcomes[span.index] == FileOutcome::Ok {
                        file_outcomes[span.index] = FileOutcome::Missing;
                    }
                }
                report.pieces.push(PieceReport {
                    index: piece,
                    outcome: PieceOutcome::Missing,
                });
                report.missing_pieces += 1;
            } else {
                // Unselected bytes are missing or unreadable on disk; this
                // piece cannot be hashed, but the selected files overlapping
                // it are not at fault.
                report.pieces.push(PieceReport {
                    index: piece,
                    outcome: PieceOutcome::Skipped,
                });
                report.skipped_pieces += 1;
            }
            continue;
        }
        let matches = match validated.piece_verifier(info.piece_index) {
            Some(mut verifier) => {
                verifier.update(&buffer[..piece_len]);
                verifier.finish()
            }
            // Not damage: nothing is known to compare the bytes with.
            None if !validated.can_verify_piece(info.piece_index) => {
                return Err(format!(
                    "cannot verify piece {piece}: the piece hashes of this v2 torrent \
                     are not known yet (they are fetched from peers)"
                ));
            }
            None => false,
        };
        if matches {
            report.pieces.push(PieceReport {
                index: piece,
                outcome: PieceOutcome::Verified,
            });
            report.verified_pieces += 1;
        } else {
            report.pieces.push(PieceReport {
                index: piece,
                outcome: PieceOutcome::Damaged,
            });
            report.damaged_pieces += 1;
            for span in &spanning {
                if span.selected && file_outcomes[span.index] == FileOutcome::Ok {
                    file_outcomes[span.index] = FileOutcome::Damaged;
                }
            }
        }
    }

    for (file, outcome) in report.files.iter_mut().zip(file_outcomes) {
        // Report only non-selected files as skipped; selected files keep
        // their computed state even when zero pieces overlap.
        if file.outcome != FileOutcome::Skipped {
            file.outcome = outcome;
        }
    }
    report.complete = report.missing_pieces == 0
        && report.damaged_pieces == 0
        && report
            .files
            .iter()
            .all(|f| matches!(f.outcome, FileOutcome::Ok | FileOutcome::Skipped));
    Ok(report)
}

/// Read exactly `buf.len()` bytes at `offset`. `Ok(false)` means the file is
/// missing or shorter than needed.
pub(crate) fn read_exact_at(path: &Path, offset: u64, buf: &mut [u8]) -> std::io::Result<bool> {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    file.seek(SeekFrom::Start(offset))?;
    let mut read = 0;
    while read < buf.len() {
        let n = file.read(&mut buf[read..])?;
        if n == 0 {
            return Ok(false);
        }
        read += n;
    }
    Ok(true)
}

/// Minimal SHA-1 (FIPS 180-4) for piece hashes.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_known_vectors() {
        let hex = |d: [u8; 20]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex(sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(
            hex(sha1(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hex(sha1(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }
}
