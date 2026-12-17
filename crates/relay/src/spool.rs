//! Holds Points on disk while a Destination cannot take them.

use std::io;
use std::path::PathBuf;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded, select, tick, unbounded};

use crate::destination::Line;
use crate::disk::DiskQueue;
use crate::stats::{self, Counter, Gauge, Timer};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpoolSettings {
    pub dir: PathBuf,
    /// New Points that may wait for the disk before more are dropped.
    pub buffer: usize,
    pub max_bytes_per_file: u64,
    pub sync_every: u64,
    pub sync_period: Duration,
    pub unspool_sleep: Duration,
}

pub struct Spool {
    /// New Points. Bounded, so a slow disk drops instead of blocking delivery.
    pub live: Sender<Line>,
    /// Points taken back from a failed connection. Never dropped.
    pub redo: Sender<Line>,
    /// Oldest first, for replay.
    pub out: Receiver<Line>,
    stop: Sender<()>,
    thread: JoinHandle<()>,
}

impl Spool {
    pub fn start(name: &str, settings: &SpoolSettings, lost: Counter) -> io::Result<Self> {
        let key = name.strip_prefix("spool_").unwrap_or(name);
        let write_timer = stats::timer(format!("spool={key}.operation=write"));
        let buffer_timer = stats::timer(format!("spool={key}.operation=buffer"));
        let buffered_gauge = stats::gauge(format!("spool={key}.unit=Metric.status=buffered"));
        let incoming_rt = stats::counter(format!("spool={key}.unit=Metric.status=incomingRT"));
        let incoming_bulk = stats::counter(format!("spool={key}.unit=Metric.status=incomingBulk"));
        let queue = DiskQueue::open(&settings.dir, name, settings.max_bytes_per_file)?;
        let (live, live_in) = bounded(settings.buffer);
        let (redo, redo_in) = unbounded();
        let (out_in, out) = bounded(0);
        let (stop, stopped) = bounded(1);
        let worker = Worker {
            queue,
            lost,
            unsynced: 0,
            sync_every: settings.sync_every,
            write_timer,
            buffer_timer,
            buffered_gauge,
            buffered: 0,
            incoming_rt,
            incoming_bulk,
        };
        let (period, pause) = (settings.sync_period, settings.unspool_sleep);
        let thread =
            thread::spawn(move || worker.run(&live_in, &redo_in, &out_in, &stopped, period, pause));
        Ok(Self {
            live,
            redo,
            out,
            stop,
            thread,
        })
    }

    /// Writes everything still queued, syncs and stops.
    pub fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.thread.join();
    }
}

struct Worker {
    queue: DiskQueue,
    lost: Counter,
    unsynced: u64,
    sync_every: u64,
    write_timer: Timer,
    buffer_timer: Timer,
    buffered_gauge: Gauge,
    buffered: i64,
    incoming_rt: Counter,
    incoming_bulk: Counter,
}

impl Worker {
    fn run(
        mut self,
        live: &Receiver<Line>,
        redo: &Receiver<Line>,
        out: &Sender<Line>,
        stopped: &Receiver<()>,
        sync_period: Duration,
        unspool_pause: Duration,
    ) {
        let sync = tick(sync_period);
        // A send on this never completes: nothing receives, but the channel stays open.
        let (blocked, _unread) = bounded::<Line>(0);
        let mut head: Option<Line> = None;
        loop {
            if head.is_none() {
                head = match self.queue.peek() {
                    Ok(record) => record.map(Line::from),
                    Err(error) => {
                        eprintln!("spool: read failed: {error}");
                        None
                    }
                };
            }
            let replay = if head.is_some() { out } else { &blocked };
            select! {
                recv(stopped) -> _ => break,
                recv(live) -> line => {
                    let Ok(line) = line else { break };
                    self.incoming_rt.inc();
                    let start = Instant::now();
                    self.store(&line);
                    self.buffer_timer.update(start.elapsed());
                }
                recv(redo) -> line => {
                    let Ok(line) = line else { break };
                    self.incoming_bulk.inc();
                    let start = Instant::now();
                    self.store(&line);
                    self.buffer_timer.update(start.elapsed());
                }
                send(replay, head.clone().unwrap_or_else(|| Line::from([]))) -> sent => {
                    if let (Ok(()), Some(line)) = (sent, head.take()) {
                        self.queue.advance(&line);
                        self.buffered = self.buffered.saturating_sub(1);
                        self.buffered_gauge.set(self.buffered);
                        self.count_toward_sync();
                        thread::sleep(unspool_pause);
                    }
                }
                recv(sync) -> _ => self.sync(),
            }
            if live.is_empty()
                && redo.is_empty()
                && let Err(error) = self.queue.flush()
            {
                eprintln!("spool: flush failed: {error}");
            }
        }
        live.try_iter()
            .chain(redo.try_iter())
            .for_each(|line| self.store(&line));
        self.sync();
    }

    fn store(&mut self, line: &[u8]) {
        let start = Instant::now();
        let result = self.queue.push(line);
        self.write_timer.update(start.elapsed());
        match result {
            Ok(()) => {
                self.buffered += 1;
                self.buffered_gauge.set(self.buffered);
                self.count_toward_sync();
            }
            Err(error) => {
                eprintln!("spool: write failed, point lost: {error}");
                self.lost.inc();
            }
        }
    }

    fn count_toward_sync(&mut self) {
        self.unsynced += 1;
        if self.unsynced >= self.sync_every {
            self.sync();
        }
    }

    fn sync(&mut self) {
        self.unsynced = 0;
        if let Err(error) = self.queue.sync() {
            eprintln!("spool: sync failed: {error}");
        }
    }
}
