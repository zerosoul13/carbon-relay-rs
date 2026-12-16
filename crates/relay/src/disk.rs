//! The Spool's on-disk queue: numbered segment files of length-prefixed records.
//!
//! Delivery after a crash is at-least-once. A new process never appends to an old segment,
//! so a record torn by a crash is at the end of a segment and is skipped.

use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Longer than any line an Input accepts.
const MAX_RECORD: u32 = 16 * 1024 * 1024;

pub struct DiskQueue {
    dir: PathBuf,
    name: String,
    max_segment: u64,
    writer: Option<(BufWriter<File>, u64)>,
    newest: u64,
    read_segment: u64,
    read_offset: u64,
    reader: Option<File>,
}

/// Refuses a `spool_dir` still holding points the Go relay spooled (ADR 0002).
fn check_go_spool(dir: &Path, name: &str) -> io::Result<()> {
    match fs::read_to_string(dir.join(format!("{name}.diskqueue.meta.dat"))) {
        Ok(meta) if meta.lines().next() != Some("0") => Err(io::Error::other(format!(
            "{name} in {dir:?} still holds points spooled by the Go relay; drain them first"
        ))),
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

impl DiskQueue {
    pub fn open(dir: &Path, name: &str, max_segment: u64) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        check_go_spool(dir, name)?;
        let prefix = format!("{name}.");
        let mut segments: Vec<u64> = fs::read_dir(dir)?
            .filter_map(|entry| {
                let file = entry.ok()?.file_name().into_string().ok()?;
                file.strip_prefix(&prefix)?
                    .strip_suffix(".seg")?
                    .parse()
                    .ok()
            })
            .collect();
        segments.sort_unstable();
        let newest = segments.last().copied().unwrap_or(0);
        let mut queue = Self {
            dir: dir.into(),
            name: name.into(),
            max_segment,
            writer: None,
            newest,
            read_segment: segments.first().copied().unwrap_or(newest),
            read_offset: 0,
            reader: None,
        };
        if let Ok(saved) = fs::read_to_string(queue.position_path())
            && let Some((segment, offset)) = saved.split_once(' ')
            && segment.parse() == Ok(queue.read_segment)
        {
            queue.read_offset = offset.parse().unwrap_or(0);
        }
        Ok(queue)
    }

    fn segment_path(&self, segment: u64) -> PathBuf {
        self.dir.join(format!("{}.{segment:010}.seg", self.name))
    }

    fn position_path(&self) -> PathBuf {
        self.dir.join(format!("{}.pos", self.name))
    }

    pub fn push(&mut self, record: &[u8]) -> io::Result<()> {
        let length = u32::try_from(record.len())
            .ok()
            .filter(|n| *n <= MAX_RECORD)
            .ok_or_else(|| io::Error::other("record too large"))?;
        let size = 4 + u64::from(length);
        let full = self
            .writer
            .as_ref()
            .is_none_or(|(_, written)| written + size > self.max_segment);
        if full {
            self.sync()?;
            self.newest += 1;
            let file = File::create_new(self.segment_path(self.newest))?;
            self.writer = Some((BufWriter::new(file), 0));
        }
        if let Some((out, written)) = &mut self.writer {
            let result = out
                .write_all(&length.to_le_bytes())
                .and_then(|()| out.write_all(record));
            if let Err(error) = result {
                // Part of the record may be on disk. Nothing more goes after it.
                self.abandon_segment();
                return Err(error);
            }
            *written += size;
        }
        Ok(())
    }

    /// Stops writing the current segment, discarding what is buffered for it.
    fn abandon_segment(&mut self) {
        if let Some((out, _)) = self.writer.take() {
            drop(out.into_parts());
        }
    }

    /// Hands buffered records to the OS, which keeps them if this process is killed.
    pub fn flush(&mut self) -> io::Result<()> {
        match &mut self.writer {
            Some((out, _)) => out.flush(),
            None => Ok(()),
        }
    }

    /// Makes records and the read position durable.
    pub fn sync(&mut self) -> io::Result<()> {
        self.flush()?;
        if let Some((out, _)) = &self.writer {
            out.get_ref().sync_data()?;
        }
        let temporary = self.position_path().with_extension("pos.tmp");
        fs::write(
            &temporary,
            format!("{} {}", self.read_segment, self.read_offset),
        )?;
        fs::rename(temporary, self.position_path())
    }

    /// The oldest record, without removing it.
    pub fn peek(&mut self) -> io::Result<Option<Vec<u8>>> {
        self.flush()?;
        loop {
            if let Some(record) = self.read_here()? {
                return Ok(Some(record));
            }
            if self.read_segment >= self.newest {
                return Ok(None);
            }
            // Exhausted or torn, and a newer segment exists.
            self.reader = None;
            match fs::remove_file(self.segment_path(self.read_segment)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
            self.read_segment += 1;
            self.read_offset = 0;
        }
    }

    fn read_here(&mut self) -> io::Result<Option<Vec<u8>>> {
        if self.reader.is_none() {
            match File::open(self.segment_path(self.read_segment)) {
                Ok(file) => self.reader = Some(file),
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            }
        }
        let Some(file) = &mut self.reader else {
            return Ok(None);
        };
        file.seek(SeekFrom::Start(self.read_offset))?;
        let mut length = [0; 4];
        // Only a short file is a torn or unfinished record. Any other failure is returned,
        // so that a segment is never deleted because it could not be read.
        match file.read_exact(&mut length) {
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            result => result?,
        }
        let length = u32::from_le_bytes(length);
        if length > MAX_RECORD {
            return Ok(None);
        }
        let mut record = Vec::new();
        file.take(length.into()).read_to_end(&mut record)?;
        Ok((record.len() == length as usize).then_some(record))
    }

    /// Removes the record `peek` returned.
    pub fn advance(&mut self, record: &[u8]) {
        self.read_offset += 4 + record.len() as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("spool-{}-{test}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn drain(queue: &mut DiskQueue) -> Vec<Vec<u8>> {
        std::iter::from_fn(|| {
            let record = queue.peek().expect("peek")?;
            queue.advance(&record);
            Some(record)
        })
        .collect()
    }

    fn records(n: usize) -> Vec<Vec<u8>> {
        (0..n)
            .map(|i| format!("series.{i} 1 2").into_bytes())
            .collect()
    }

    #[test]
    fn keeps_order_across_segments_and_removes_them() {
        let dir = scratch("order");
        let mut queue = DiskQueue::open(&dir, "q", 64).expect("open");
        records(50)
            .iter()
            .for_each(|r| queue.push(r).expect("push"));
        assert_eq!(drain(&mut queue), records(50));
        let segments = fs::read_dir(&dir)
            .expect("dir")
            .filter(|e| {
                e.as_ref()
                    .expect("entry")
                    .path()
                    .extension()
                    .is_some_and(|x| x == "seg")
            })
            .count();
        assert_eq!(segments, 1, "only the newest segment remains");
    }

    #[test]
    fn survives_a_restart_without_sync_and_skips_a_torn_record() {
        let dir = scratch("torn");
        let mut queue = DiskQueue::open(&dir, "q", 1 << 20).expect("open");
        records(3).iter().for_each(|r| queue.push(r).expect("push"));
        queue.flush().expect("flush");
        drop(queue);
        let segment = fs::read_dir(&dir)
            .expect("dir")
            .next()
            .expect("one")
            .expect("entry")
            .path();
        let mut torn = fs::OpenOptions::new()
            .append(true)
            .open(segment)
            .expect("open segment");
        torn.write_all(&[200, 0, 0, 0, b'x']).expect("tear");

        let mut queue = DiskQueue::open(&dir, "q", 1 << 20).expect("reopen");
        queue.push(b"after 1 2").expect("push");
        let mut want = records(3);
        want.push(b"after 1 2".to_vec());
        assert_eq!(drain(&mut queue), want);
    }

    #[test]
    fn resumes_from_the_synced_position() {
        let dir = scratch("position");
        let mut queue = DiskQueue::open(&dir, "q", 1 << 20).expect("open");
        records(4).iter().for_each(|r| queue.push(r).expect("push"));
        for _ in 0..2 {
            let record = queue.peek().expect("peek").expect("some");
            queue.advance(&record);
        }
        queue.sync().expect("sync");
        drop(queue);
        let mut queue = DiskQueue::open(&dir, "q", 1 << 20).expect("reopen");
        assert_eq!(drain(&mut queue), records(4)[2..]);
    }

    #[test]
    fn refuses_an_undrained_go_spool() {
        let dir = scratch("go");
        fs::create_dir_all(&dir).expect("dir");
        fs::write(dir.join("q.diskqueue.meta.dat"), "7\n0,0\n0,9\n").expect("meta");
        assert!(DiskQueue::open(&dir, "q", 64).is_err());
        fs::write(dir.join("q.diskqueue.meta.dat"), "0\n0,9\n0,9\n").expect("meta");
        assert!(DiskQueue::open(&dir, "q", 64).is_ok());
    }
}
