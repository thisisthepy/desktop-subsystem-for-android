//! A VHDX's log, replayed over the file without writing it.
//!
//! A VHDX whose writer ended without closing it (a VM, or the service that held it, stopped
//! uncleanly) may keep changes of its own structures (the allocation table, the metadata, and
//! payload sectors) in its log only. The current header names the log (`LogGuid`, not zero),
//! and the file is what the format means only once the log is replayed. [`Replayed`] reads the
//! file as replay would leave it, as the published format describes replay:
//!
//! - an entry is valid when it has the `loge` signature, a length of whole 4 KiB sectors that
//!   fits the log, the header's `LogGuid`, descriptors whose sequence numbers are the entry's,
//!   data sectors (`data`) that carry the entry's sequence number in their two halves, and a
//!   CRC-32C over the whole entry that holds;
//! - a sequence is entries one after another in the circular log, each with the sequence
//!   number after the one before. The active sequence is the one whose last entry (its head)
//!   has the highest sequence number, and it starts at the entry the head names as its tail,
//!   which has to be one of the sequence's;
//! - replay applies the entries from the tail to the head, each descriptor in order: a data
//!   descriptor writes the 4 KiB sector made of its leading 8 bytes, the 4084 bytes of its data
//!   sector and its trailing 4 bytes; a zero descriptor writes zeros over its length. The file
//!   is then at least as long as the head's `LastFileOffset`, and a file shorter than the head's
//!   `FlushedFileOffset` lost what the log relied on and is refused;
//! - after replay the header names no log: the current header is read with its `LogGuid` zero
//!   and its checksum made again.
//!
//! The user's file is never written. What replay changes is kept as a list of ranges, each
//! pointing at the log's sector in the file (or zeros), so the memory held is the log's
//! descriptors and nothing of the data.

use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom};

use super::{checksum, invalid, read_at, u32_at, u64_at, HEADER_OFFSETS, MIB};

/// The size of a log sector, and the unit of every descriptor.
const SECTOR: u64 = 4096;
/// The largest log read. The format's writers make one of 1 MiB; a damaged header may say
/// anything, and each descriptor of the log is kept in memory.
const MOST_LOG_BYTES: u64 = 64 * MIB;
/// Where a log entry's descriptors start, after its 64-byte header.
const ENTRY_HEADER: u64 = 64;
const DESCRIPTOR: u64 = 32;

/// Where the bytes of a replayed range come from.
#[derive(Clone)]
enum Source {
    Zeros,
    /// A 4 KiB sector of the log: its data sector at `at` in the file, between the
    /// descriptor's leading and trailing bytes.
    Logged {
        at: u64,
        leading: [u8; 8],
        trailing: [u8; 4],
    },
    /// Bytes kept here: the current header as replay leaves it.
    Bytes(Box<[u8]>),
}

/// The ranges replay changed, by their first byte: where each ends, what it holds, and how far
/// into that source it starts.
#[derive(Default)]
struct Overlay {
    ranges: BTreeMap<u64, (u64, Source, u64)>,
}

impl Overlay {
    /// Puts `source` over `start..end`, over whatever was there.
    fn put(&mut self, start: u64, end: u64, source: Source) {
        let over: Vec<u64> = self
            .ranges
            .range(..end)
            .rev()
            .take_while(|(_, (until, _, _))| *until > start)
            .map(|(at, _)| *at)
            .collect();
        for at in over {
            let (until, old, skip) = self.ranges.remove(&at).expect("a range just found");
            if at < start {
                self.ranges.insert(at, (start, old.clone(), skip));
            }
            if until > end {
                self.ranges.insert(end, (until, old, skip + (end - at)));
            }
        }
        self.ranges.insert(start, (end, source, 0));
    }

    fn end(&self) -> u64 {
        self.ranges
            .values()
            .map(|(end, _, _)| *end)
            .max()
            .unwrap_or(0)
    }
}

/// One descriptor of a log entry.
enum Descriptor {
    Zero {
        at: u64,
        len: u64,
    },
    Data {
        at: u64,
        leading: [u8; 8],
        trailing: [u8; 4],
        /// The file offset of its data sector.
        sector: u64,
    },
}

/// A valid log entry.
struct Entry {
    /// Its first byte, from the start of the log.
    start: u64,
    len: u64,
    sequence: u64,
    tail: u64,
    flushed: u64,
    last: u64,
    descriptors: Vec<Descriptor>,
}

/// The log of a VHDX: where it is and the `LogGuid` its entries carry.
struct Log<'a> {
    at: u64,
    len: u64,
    guid: &'a [u8],
}

impl Log<'_> {
    /// The file offset of the log's byte `offset` (counted from the log's start), which the
    /// log wraps around.
    fn file_offset(&self, offset: u64) -> u64 {
        self.at + offset % self.len
    }

    /// The valid entry at `start`, if there is one, whose sequence number follows `after`
    /// when that is given. A damaged entry is not an error: it is where a sequence ends.
    fn entry(
        &self,
        file: &mut (impl Read + Seek),
        start: u64,
        after: Option<u64>,
    ) -> io::Result<Option<Entry>> {
        let first = read_at(file, self.file_offset(start), SECTOR as usize)?;
        let len = u64::from(u32_at(&first, 8));
        let tail = u64::from(u32_at(&first, 12));
        let sequence = u64_at(&first, 16);
        let count = u64::from(u32_at(&first, 24));
        if &first[0..4] != b"loge"
            || len == 0
            || len % SECTOR != 0
            || len > self.len
            || tail % SECTOR != 0
            || tail >= self.len
            || sequence == 0
            || after.is_some_and(|before| before.checked_add(1) != Some(sequence))
            || &first[32..48] != self.guid
        {
            return Ok(None);
        }
        let descriptor_sectors = (ENTRY_HEADER + count * DESCRIPTOR).div_ceil(SECTOR);
        if descriptor_sectors > len / SECTOR {
            return Ok(None);
        }
        let mut descriptors = Vec::new();
        // Which descriptors are data descriptors, in order, and how many of their sectors came.
        let mut data_slots = Vec::new();
        let mut data_seen = 0usize;
        let mut crc = dsa_ext4::crc32c(!0, &first[..4]);
        crc = dsa_ext4::crc32c(crc, &[0; 4]);
        crc = dsa_ext4::crc32c(crc, &first[8..]);
        for index in 0..len / SECTOR {
            let at = self.file_offset(start + index * SECTOR);
            let sector = if index == 0 {
                first.clone()
            } else {
                let sector = read_at(file, at, SECTOR as usize)?;
                crc = dsa_ext4::crc32c(crc, &sector);
                sector
            };
            if index < descriptor_sectors {
                // The descriptors in this sector: none straddles two, as both the header and a
                // descriptor are a whole fraction of a sector.
                let from = (index * SECTOR).max(ENTRY_HEADER);
                let to = ((index + 1) * SECTOR).min(ENTRY_HEADER + count * DESCRIPTOR);
                let mut offset = from;
                while offset < to {
                    let bytes = &sector[(offset - index * SECTOR) as usize..][..32];
                    if u64_at(bytes, 24) != sequence {
                        return Ok(None);
                    }
                    let at = u64_at(bytes, 16);
                    match &bytes[0..4] {
                        b"zero" => {
                            let zeros = u64_at(bytes, 8);
                            if at % SECTOR != 0 || zeros % SECTOR != 0 {
                                return Ok(None);
                            }
                            descriptors.push(Descriptor::Zero { at, len: zeros });
                        }
                        b"desc" => {
                            if at % SECTOR != 0 {
                                return Ok(None);
                            }
                            data_slots.push(descriptors.len());
                            descriptors.push(Descriptor::Data {
                                at,
                                leading: bytes[8..16].try_into().unwrap(),
                                trailing: bytes[4..8].try_into().unwrap(),
                                sector: 0,
                            });
                        }
                        _ => return Ok(None),
                    }
                    offset += DESCRIPTOR;
                }
            } else {
                // The data sectors, one for each data descriptor in their order.
                let Some(&slot) = data_slots.get(data_seen) else {
                    // Sectors past the last data sector are padding the checksum covers.
                    continue;
                };
                if &sector[0..4] != b"data"
                    || u32_at(&sector, 4) != (sequence >> 32) as u32
                    || u32_at(&sector, 4092) != sequence as u32
                {
                    return Ok(None);
                }
                if let Descriptor::Data { sector: place, .. } = &mut descriptors[slot] {
                    *place = at;
                }
                data_seen += 1;
            }
        }
        if data_seen != data_slots.len() || !crc != u32_at(&first, 4) {
            return Ok(None);
        }
        Ok(Some(Entry {
            start: start % self.len,
            len,
            sequence,
            tail,
            flushed: u64_at(&first, 48),
            last: u64_at(&first, 56),
            descriptors,
        }))
    }

    /// The active sequence, from its tail to its head; empty when the log holds no valid entry.
    fn active(&self, file: &mut (impl Read + Seek)) -> io::Result<Vec<Entry>> {
        let mut best: Vec<Entry> = Vec::new();
        let mut start = 0;
        while start < self.len {
            let Some(first) = self.entry(file, start, None)? else {
                start += SECTOR;
                continue;
            };
            let mut covered = first.len;
            let mut sequence = vec![first];
            while covered < self.len {
                let last = sequence.last().expect("a sequence has an entry");
                match self.entry(file, start + covered, Some(last.sequence))? {
                    Some(next) if covered + next.len <= self.len => {
                        covered += next.len;
                        sequence.push(next);
                    }
                    _ => break,
                }
            }
            let head = sequence.last().map(|e| e.sequence);
            let better = best.last().is_none_or(|e| {
                head > Some(e.sequence) || (head == Some(e.sequence) && sequence.len() > best.len())
            });
            if better {
                best = sequence;
            }
            // The scan goes on after the sequence, once around the log.
            start += covered;
        }
        let Some(head) = best.last() else {
            return Ok(best);
        };
        let tail = head.tail;
        let Some(from) = best.iter().position(|e| e.start == tail) else {
            return Err(invalid(format!(
                "the VHDX's log is damaged: its newest entry (sequence {}) starts its changes at \
                 byte {tail} of the log, where none of its entries is",
                head.sequence
            )));
        };
        Ok(best.split_off(from))
    }
}

/// A VHDX file read as its log's replay leaves it: [`super::layout`] and [`super::VirtualDisk`]
/// read through it see the allocation table, the metadata and the payload the log holds. The
/// file itself is never written.
pub struct Replayed<F> {
    file: F,
    /// How long the file is, and how long it reads after replay.
    file_len: u64,
    len: u64,
    overlay: Overlay,
    at: u64,
    replayed: bool,
}

impl<F: Read + Seek> Replayed<F> {
    /// `file` as its log's replay leaves it; as it is when it has no log to replay.
    pub fn new(mut file: F) -> io::Result<Replayed<F>> {
        let file_len = file.seek(SeekFrom::End(0))?;
        let mut replayed = Replayed {
            file_len,
            len: file_len,
            overlay: Overlay::default(),
            at: 0,
            replayed: false,
            file,
        };
        // The current header, chosen as the reader of the layout chooses it.
        let mut current: Option<(u64, u64, Vec<u8>)> = None;
        for at in HEADER_OFFSETS {
            let Ok(header) = read_at(&mut replayed.file, at, SECTOR as usize) else {
                continue;
            };
            if &header[0..4] != b"head" {
                continue;
            }
            let sequence = u64_at(&header, 8);
            if current.as_ref().is_none_or(|(seen, _, _)| sequence > *seen) {
                current = Some((sequence, at, header));
            }
        }
        let Some((_, header_at, mut header)) = current else {
            return Ok(replayed);
        };
        if header[48..64].iter().all(|&b| b == 0) {
            return Ok(replayed);
        }
        if u32_at(&header, 4) != checksum(&header) {
            return Err(invalid(
                "the VHDX names a log to replay in a header whose checksum does not hold",
            ));
        }
        let log = Log {
            at: u64_at(&header, 72),
            len: u64::from(u32_at(&header, 68)),
            guid: &header[48..64],
        };
        if log.len == 0
            || log.len % MIB != 0
            || log.at % MIB != 0
            || log.len > MOST_LOG_BYTES
            || log.at.checked_add(log.len).is_none_or(|end| end > file_len)
        {
            return Err(invalid(format!(
                "the VHDX's log ({} bytes at {}) is not plausible",
                log.len, log.at
            )));
        }
        let entries = log.active(&mut replayed.file)?;
        if let Some(head) = entries.last() {
            if file_len < head.flushed {
                return Err(invalid(format!(
                    "the VHDX is {file_len} bytes, shorter than the {} its log was written for",
                    head.flushed
                )));
            }
            replayed.len = file_len.max(head.last);
        }
        for entry in &entries {
            for descriptor in &entry.descriptors {
                match *descriptor {
                    Descriptor::Zero { at, len } if len > 0 => {
                        let end = at
                            .checked_add(len)
                            .ok_or_else(|| invalid("a VHDX log entry zeroes past any file"))?;
                        replayed.overlay.put(at, end, Source::Zeros);
                    }
                    Descriptor::Zero { .. } => {}
                    Descriptor::Data {
                        at,
                        leading,
                        trailing,
                        sector,
                    } => {
                        let end = at
                            .checked_add(SECTOR)
                            .ok_or_else(|| invalid("a VHDX log entry writes past any file"))?;
                        replayed.overlay.put(
                            at,
                            end,
                            Source::Logged {
                                at: sector,
                                leading,
                                trailing,
                            },
                        );
                    }
                }
            }
        }
        // After replay the header names no log.
        header[48..64].fill(0);
        let sum = checksum(&header);
        header[4..8].copy_from_slice(&sum.to_le_bytes());
        replayed.overlay.put(
            header_at,
            header_at + SECTOR,
            Source::Bytes(header.into_boxed_slice()),
        );
        replayed.len = replayed.len.max(replayed.overlay.end());
        replayed.replayed = true;
        Ok(replayed)
    }

    /// Whether the file had a log, which this reads replayed.
    pub fn replayed_a_log(&self) -> bool {
        self.replayed
    }

    /// Fills `out` from the file's own bytes at `at`; past its end, zeros.
    fn read_file(&mut self, at: u64, out: &mut [u8]) -> io::Result<()> {
        let held = self.file_len.saturating_sub(at).min(out.len() as u64) as usize;
        if held > 0 {
            self.file.seek(SeekFrom::Start(at))?;
            self.file.read_exact(&mut out[..held])?;
        }
        out[held..].fill(0);
        Ok(())
    }
}

impl<F: Read + Seek> Read for Replayed<F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.at >= self.len {
            return Ok(0);
        }
        let at = self.at;
        let want = (buf.len() as u64).min(self.len - at);
        let inside = self
            .overlay
            .ranges
            .range(..=at)
            .next_back()
            .filter(|(_, (end, _, _))| *end > at)
            .map(|(start, (end, source, skip))| (*start, *end, source.clone(), *skip));
        let n = match inside {
            Some((start, end, source, skip)) => {
                let n = want.min(end - at) as usize;
                let from = skip + (at - start);
                match source {
                    Source::Zeros => buf[..n].fill(0),
                    Source::Bytes(bytes) => {
                        buf[..n].copy_from_slice(&bytes[from as usize..from as usize + n])
                    }
                    Source::Logged {
                        at: sector,
                        leading,
                        trailing,
                    } => {
                        let mut whole = [0u8; SECTOR as usize];
                        whole[..8].copy_from_slice(&leading);
                        self.read_file(sector + 8, &mut whole[8..4092])?;
                        whole[4092..].copy_from_slice(&trailing);
                        buf[..n].copy_from_slice(&whole[from as usize..from as usize + n]);
                    }
                }
                n
            }
            None => {
                let next = self
                    .overlay
                    .ranges
                    .range(at + 1..)
                    .next()
                    .map_or(self.len, |(start, _)| *start);
                let n = want.min(next - at) as usize;
                self.read_file(at, &mut buf[..n])?;
                n
            }
        };
        self.at += n as u64;
        Ok(n)
    }
}

impl<F: Read + Seek> Seek for Replayed<F> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(by) => self.len.checked_add_signed(by),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
        };
        self.at = at.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "a seek before the file's start",
            )
        })?;
        Ok(self.at)
    }
}

/// Logs written into a VHDX made by [`super::test_image`], as an unclean writer leaves them.
#[cfg(any(test, feature = "test-images"))]
pub mod test_log {
    use super::*;

    /// One change a log entry carries.
    pub enum Change {
        /// The 4 KiB at the file offset become these bytes.
        Data(u64, Vec<u8>),
        /// The bytes at the file offset, this many, become zeros.
        Zero(u64, u64),
    }

    /// The `LogGuid` the entries carry.
    pub const LOG_GUID: [u8; 16] = [0x1a; 16];
    /// Where the test images keep their log, and how long it is.
    pub const LOG_AT: u64 = MIB;
    pub const LOG_LEN: u64 = MIB;

    /// Writes into `file` (a VHDX of [`super::super::test_image`]) a log entry at `start` bytes
    /// into its log, of sequence number `sequence`, whose tail is `tail`, carrying `changes`;
    /// returns the entry's length. The file's headers are not changed: [`name_log`] does that.
    pub fn write_entry(
        file: &mut [u8],
        start: u64,
        sequence: u64,
        tail: u64,
        flushed: u64,
        last: u64,
        changes: &[Change],
    ) -> u64 {
        let descriptor_sectors =
            (ENTRY_HEADER + changes.len() as u64 * DESCRIPTOR).div_ceil(SECTOR);
        let data: Vec<&Vec<u8>> = changes
            .iter()
            .filter_map(|c| match c {
                Change::Data(_, bytes) => Some(bytes),
                Change::Zero(..) => None,
            })
            .collect();
        let len = (descriptor_sectors + data.len() as u64) * SECTOR;
        let mut entry = vec![0u8; len as usize];
        entry[0..4].copy_from_slice(b"loge");
        entry[8..12].copy_from_slice(&(len as u32).to_le_bytes());
        entry[12..16].copy_from_slice(&(tail as u32).to_le_bytes());
        entry[16..24].copy_from_slice(&sequence.to_le_bytes());
        entry[24..28].copy_from_slice(&(changes.len() as u32).to_le_bytes());
        entry[32..48].copy_from_slice(&LOG_GUID);
        entry[48..56].copy_from_slice(&flushed.to_le_bytes());
        entry[56..64].copy_from_slice(&last.to_le_bytes());
        let mut data_index = 0;
        for (i, change) in changes.iter().enumerate() {
            let d = ENTRY_HEADER as usize + i * DESCRIPTOR as usize;
            match change {
                Change::Zero(at, zeros) => {
                    entry[d..d + 4].copy_from_slice(b"zero");
                    entry[d + 8..d + 16].copy_from_slice(&zeros.to_le_bytes());
                    entry[d + 16..d + 24].copy_from_slice(&at.to_le_bytes());
                }
                Change::Data(at, bytes) => {
                    entry[d..d + 4].copy_from_slice(b"desc");
                    entry[d + 4..d + 8].copy_from_slice(&bytes[4092..4096]);
                    entry[d + 8..d + 16].copy_from_slice(&bytes[0..8]);
                    entry[d + 16..d + 24].copy_from_slice(&at.to_le_bytes());
                    let s = ((descriptor_sectors + data_index) * SECTOR) as usize;
                    entry[s..s + 4].copy_from_slice(b"data");
                    entry[s + 4..s + 8].copy_from_slice(&((sequence >> 32) as u32).to_le_bytes());
                    entry[s + 8..s + 4092].copy_from_slice(&bytes[8..4092]);
                    entry[s + 4092..s + 4096].copy_from_slice(&(sequence as u32).to_le_bytes());
                    data_index += 1;
                }
            }
            entry[d + 24..d + 32].copy_from_slice(&sequence.to_le_bytes());
        }
        let crc = dsa_ext4::crc32c(!0, &entry);
        entry[4..8].copy_from_slice(&(!crc).to_le_bytes());
        // The log is circular: an entry may wrap around its end.
        for (i, byte) in entry.iter().enumerate() {
            let at = LOG_AT + (start + i as u64) % LOG_LEN;
            file[at as usize] = *byte;
        }
        len
    }

    /// Has the current header of `file` name the log, as a writer does while it has one.
    pub fn name_log(file: &mut [u8]) {
        for at in HEADER_OFFSETS {
            file[at as usize + 48..at as usize + 64].copy_from_slice(&LOG_GUID);
        }
        super::super::test_image::seal(file);
    }
}

#[cfg(test)]
mod tests {
    use super::test_log::*;
    use super::*;
    use crate::vhdx::test_image::{vhdx_like_qemu_img, BAT_AT};
    use crate::vhdx::{layout, ReadAt, VirtualDisk, PAYLOAD_FULLY_PRESENT};
    use std::io::Cursor;

    /// A 3 MiB disk: its first block 0xa5, its second block zeros (absent from the file), its
    /// third block one byte.
    fn disk() -> Vec<u8> {
        let mut disk = vec![0u8; 3 * MIB as usize];
        disk[..MIB as usize].fill(0xa5);
        disk[2 * MIB as usize + 100] = 0x5a;
        disk
    }

    fn sector(fill: u8) -> Vec<u8> {
        let mut bytes = vec![fill; SECTOR as usize];
        // Distinct leading and trailing bytes, which the descriptor carries.
        bytes[..8].copy_from_slice(b"LEADING!");
        bytes[4092..].copy_from_slice(b"TAIL");
        bytes
    }

    fn read_disk(file: Vec<u8>) -> Vec<u8> {
        let mut disk = VirtualDisk::open_replayed(Cursor::new(file)).unwrap();
        let mut bytes = vec![0u8; disk.len() as usize];
        disk.read_exact_at(0, &mut bytes).unwrap();
        bytes
    }

    #[test]
    fn fr51_a_vhdx_whose_log_is_replayed_reads_the_logs_changes() {
        let mut file = vhdx_like_qemu_img(&disk(), MIB as usize);
        let len = file.len() as u64;
        // The first block's second sector is changed; the third block's first 8 KiB zeroed.
        let block = 4 * MIB;
        let third = 5 * MIB;
        write_entry(
            &mut file,
            0,
            7,
            0,
            len,
            len,
            &[
                Change::Data(block + SECTOR, sector(0x3c)),
                Change::Zero(third, 2 * SECTOR),
            ],
        );
        name_log(&mut file);
        // The plain reader refuses the file, as before.
        assert!(layout(&mut Cursor::new(file.clone()))
            .unwrap_err()
            .to_string()
            .contains("log"));
        let read = read_disk(file.clone());
        let mut expected = disk();
        expected[SECTOR as usize..2 * SECTOR as usize].copy_from_slice(&sector(0x3c));
        expected[2 * MIB as usize..2 * MIB as usize + 2 * SECTOR as usize].fill(0);
        assert!(read == expected, "the replayed disk differs");
        let mut replayed = Replayed::new(Cursor::new(file.clone())).unwrap();
        assert!(replayed.replayed_a_log());
        // The user's file is untouched: the replay is a view.
        let mut whole = Vec::new();
        replayed.seek(SeekFrom::Start(0)).unwrap();
        replayed.read_to_end(&mut whole).unwrap();
        assert_eq!(whole.len(), file.len());
        assert_ne!(whole, file);
    }

    #[test]
    fn fr51_a_replayed_log_changes_the_allocation_table() {
        // The log gives the absent middle block a place at the end of the file, and that
        // block's first sector its data: the file is longer after replay.
        let mut file = vhdx_like_qemu_img(&disk(), MIB as usize);
        let len = file.len() as u64;
        let new_block = len;
        let mut table = file[BAT_AT..BAT_AT + SECTOR as usize].to_vec();
        let entry = PAYLOAD_FULLY_PRESENT | ((new_block / MIB) << 20);
        table[8..16].copy_from_slice(&entry.to_le_bytes());
        // The writer had grown the file by the block; replay makes it that long again.
        write_entry(
            &mut file,
            0,
            3,
            0,
            len,
            len + MIB,
            &[
                Change::Data(BAT_AT as u64, table),
                Change::Data(new_block, sector(0x77)),
            ],
        );
        name_log(&mut file);
        let found = layout(&mut Replayed::new(Cursor::new(file.clone())).unwrap()).unwrap();
        assert_eq!(found.blocks[1], Some(new_block));
        let read = read_disk(file);
        let mut expected = disk();
        expected[MIB as usize..MIB as usize + SECTOR as usize].copy_from_slice(&sector(0x77));
        assert!(read == expected, "the replayed disk differs");
    }

    #[test]
    fn fr51_only_the_active_sequence_from_its_tail_is_replayed() {
        let mut file = vhdx_like_qemu_img(&disk(), MIB as usize);
        let len = file.len() as u64;
        let block = 4 * MIB;
        // An old entry (sequence 4), then a sequence 10, 11, 12 whose head names 11 as its
        // tail: 10 was already applied, and replay starts at 11. 12 wraps around the log's end.
        let one = |at: u64, fill: u8| [Change::Data(at, sector(fill))];
        let mut at = write_entry(&mut file, 0, 4, 0, len, len, &one(block, 0x04));
        // A sector that is no entry between the two sequences.
        at += SECTOR;
        let ten = at;
        at += write_entry(&mut file, at, 10, ten, len, len, &one(block, 0x10));
        let eleven = at;
        at += write_entry(&mut file, at, 11, ten, len, len, &one(block + SECTOR, 0x11));
        write_entry(
            &mut file,
            at,
            12,
            eleven,
            len,
            len,
            &one(block + 2 * SECTOR, 0x12),
        );
        name_log(&mut file);
        let read = read_disk(file);
        let mut expected = disk();
        // 4 is an older sequence and 10 is before the tail: neither is replayed.
        expected[SECTOR as usize..2 * SECTOR as usize].copy_from_slice(&sector(0x11));
        expected[2 * SECTOR as usize..3 * SECTOR as usize].copy_from_slice(&sector(0x12));
        assert!(read == expected, "the replayed disk differs");
    }

    #[test]
    fn fr51_an_entry_that_wraps_around_the_logs_end_is_replayed() {
        let mut file = vhdx_like_qemu_img(&disk(), MIB as usize);
        let len = file.len() as u64;
        // Its descriptor sector is the log's last; its data sector is the log's first.
        let start = LOG_LEN - SECTOR;
        write_entry(
            &mut file,
            start,
            9,
            start,
            len,
            len,
            &[Change::Data(4 * MIB, sector(0x99))],
        );
        name_log(&mut file);
        assert_eq!(read_disk(file)[..SECTOR as usize], sector(0x99)[..]);
    }

    #[test]
    fn fr51_an_entry_whose_checksum_or_guid_fails_ends_the_sequence() {
        let base = vhdx_like_qemu_img(&disk(), MIB as usize);
        let len = base.len() as u64;
        let block = 4 * MIB;
        let entries = |file: &mut Vec<u8>| {
            let first = write_entry(file, 0, 1, 0, len, len, &[Change::Data(block, sector(1))]);
            write_entry(
                file,
                first,
                2,
                0,
                len,
                len,
                &[Change::Data(block, sector(2))],
            );
            first
        };
        // Damage the second entry's data: its checksum fails, and only the first is replayed.
        let mut file = base.clone();
        let second = entries(&mut file);
        file[(LOG_AT + second + 2 * SECTOR - 100) as usize] ^= 1;
        name_log(&mut file);
        assert_eq!(read_disk(file)[..SECTOR as usize], sector(1)[..]);
        // Give the second entry another LogGuid: the same.
        let mut file = base.clone();
        let second = entries(&mut file);
        file[(LOG_AT + second + 40) as usize] ^= 1;
        name_log(&mut file);
        assert_eq!(read_disk(file)[..SECTOR as usize], sector(1)[..]);
        // Both whole: the second wins.
        let mut file = base;
        entries(&mut file);
        name_log(&mut file);
        assert_eq!(read_disk(file)[..SECTOR as usize], sector(2)[..]);
    }

    #[test]
    fn nfr5_a_log_whose_tail_is_not_in_its_sequence_or_a_file_cut_short_is_refused() {
        let mut file = vhdx_like_qemu_img(&disk(), MIB as usize);
        let len = file.len() as u64;
        write_entry(
            &mut file,
            0,
            5,
            8 * SECTOR,
            len,
            len,
            &[Change::Zero(4 * MIB, SECTOR)],
        );
        name_log(&mut file);
        let why = Replayed::new(Cursor::new(file)).err().unwrap().to_string();
        assert!(why.contains("damaged"), "{why}");
        let mut file = vhdx_like_qemu_img(&disk(), MIB as usize);
        let len = file.len() as u64;
        write_entry(
            &mut file,
            0,
            5,
            0,
            len + MIB,
            len + MIB,
            &[Change::Zero(4 * MIB, SECTOR)],
        );
        name_log(&mut file);
        let why = Replayed::new(Cursor::new(file)).err().unwrap().to_string();
        assert!(why.contains("shorter"), "{why}");
    }

    #[test]
    fn fr51_a_named_log_without_a_valid_entry_changes_nothing() {
        let mut file = vhdx_like_qemu_img(&disk(), MIB as usize);
        name_log(&mut file);
        assert_eq!(read_disk(file), disk());
    }

    #[test]
    fn fr51_a_sequence_that_wraps_around_the_logs_end_is_replayed() {
        let block = 4 * MIB;
        let one = |at: u64, fill: u8| [Change::Data(at, sector(fill))];

        // Tail before the wrap, head at byte 0 of the log.
        let mut file = vhdx_like_qemu_img(&disk(), MIB as usize);
        let len = file.len() as u64;
        let tail = LOG_LEN - 2 * SECTOR;
        write_entry(&mut file, tail, 10, tail, len, len, &one(block, 0x10));
        write_entry(&mut file, 0, 11, tail, len, len, &one(block + SECTOR, 0x11));
        name_log(&mut file);
        let read = read_disk(file);
        let mut expected = disk();
        expected[..SECTOR as usize].copy_from_slice(&sector(0x10));
        expected[SECTOR as usize..2 * SECTOR as usize].copy_from_slice(&sector(0x11));
        assert!(
            read == expected,
            "wrapped sequence with pre-wrap tail differs"
        );

        // Sequence wraps past the end, and its tail has already advanced to byte 0.
        let mut file = vhdx_like_qemu_img(&disk(), MIB as usize);
        let len = file.len() as u64;
        write_entry(&mut file, tail, 10, tail, len, len, &one(block, 0x10));
        write_entry(&mut file, 0, 11, 0, len, len, &one(block + SECTOR, 0x11));
        write_entry(
            &mut file,
            2 * SECTOR,
            12,
            0,
            len,
            len,
            &one(block + 2 * SECTOR, 0x12),
        );
        name_log(&mut file);
        let read = read_disk(file);
        let mut expected = disk();
        expected[SECTOR as usize..2 * SECTOR as usize].copy_from_slice(&sector(0x11));
        expected[2 * SECTOR as usize..3 * SECTOR as usize].copy_from_slice(&sector(0x12));
        assert!(
            read == expected,
            "wrapped sequence with post-wrap tail differs"
        );
    }
}
