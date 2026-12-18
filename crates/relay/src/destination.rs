//! Delivery to one carbon endpoint.
//!
//! The channel shapes are upstream's: Routes hand a Point over a rendezvous channel, so
//! they block while the Destination is busy. The Destination passes it to the connection
//! over a bounded channel. Without a connection it goes to the Spool, or is dropped.

use std::collections::VecDeque;
use std::io::{self, BufWriter, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{
    Receiver, RecvTimeoutError, Sender, TrySendError, bounded, never, select, tick,
};

use crate::pickle;
use crate::prom;
use crate::spool::{Spool, SpoolSettings};
use crate::stats::{self, Counter, Gauge, Histogram, Timer};

pub type Line = Arc<[u8]>;

const HANDOFF: usize = 1024;
/// How long shutdown waits for a connection to take what is queued.
const DRAIN_LIMIT: Duration = Duration::from_secs(2);
/// A connection keeps what it wrote for between one and two of these, to send again if it
/// fails: a successful write does not mean the peer received it.
const KEEP_WRITTEN: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub address: String,
    pub instance: String,
    pub flush: Duration,
    pub reconnect: Duration,
    pub connection_buffer: usize,
    pub io_buffer: usize,
    pub pickle: bool,
    pub spool: Option<SpoolSettings>,
}

pub struct Destination {
    points: Sender<Line>,
    stop: Sender<()>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

/// The name a Destination has in counters and Spool files.
fn key(route: &str, address: &str) -> String {
    format!(
        "{route}_{}",
        address.replace(['.', ':'], "_").replace('/', "")
    )
}

fn drop_counter(key: &str, reason: &str) -> Counter {
    let name = format!("dest={key}.unit=Metric.action=drop.reason={reason}");
    let prom = prom::counter(
        "carbon_relay_points_dropped_total",
        "Points dropped before delivery, by destination and reason.",
        &[("destination", key), ("reason", reason)],
    );
    stats::dual_counter(name, prom)
}

fn destination_error_counter(key: &str, kind: &str) -> prom::Counter {
    prom::counter(
        "carbon_relay_destination_errors_total",
        "Delivery errors by destination and kind: connect, write, flush or truncated.",
        &[("destination", key), ("kind", kind)],
    )
}

fn sent_counter(key: &str) -> prom::Counter {
    prom::counter(
        "carbon_relay_points_sent_total",
        "Points delivered to a destination.",
        &[("destination", key)],
    )
}

impl Destination {
    pub fn start(route: &str, settings: Settings) -> io::Result<Self> {
        let key = key(route, &settings.address);
        sent_counter(&key);
        for kind in ["connect", "write", "flush", "truncated"] {
            destination_error_counter(&key, kind);
        }
        for reason in [
            "slow_conn",
            "slow_spool",
            "conn_down_no_spool",
            "bad_pickle",
            "spool_write",
            "queue_full",
        ] {
            prom::counter(
                "carbon_relay_points_dropped_total",
                "Points dropped before delivery, by destination and reason.",
                &[("destination", &key), ("reason", reason)],
            );
        }
        let spool = settings
            .spool
            .as_ref()
            .map(|s| {
                Spool::start(
                    &format!("spool_{key}"),
                    s,
                    drop_counter(&key, "spool_write"),
                )
            })
            .transpose()?;
        match spool
            .as_ref()
            .map(|spool| (spool.live.clone(), spool.redo.clone()))
        {
            Some((live, redo)) => {
                prom::gauge_fn(
                    "carbon_relay_spool_live_depth",
                    "Points waiting in the destination's spool intake and redo queues.",
                    &[("destination", &key)],
                    move || (live.len() + redo.len()) as f64,
                );
            }
            None => {
                prom::gauge(
                    "carbon_relay_spool_live_depth",
                    "Points waiting in the destination's spool intake and redo queues.",
                    &[("destination", &key)],
                )
                .set(0);
            }
        }
        // Buffered because a rendezvous per Point parks and wakes both threads every time.
        let (points, inbox) = bounded(HANDOFF);
        let points_for_gauge = points.clone();
        let conn_queue: Arc<Mutex<Option<Sender<Line>>>> = Arc::new(Mutex::new(None));
        let conn_queue_for_gauge = conn_queue.clone();
        prom::gauge_fn(
            "carbon_relay_destination_queue_depth",
            "Points waiting in the destination's worker inbox and connection queue.",
            &[("destination", &key)],
            move || {
                let inbox = points_for_gauge.len();
                let queued = conn_queue_for_gauge
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .as_ref()
                    .map_or(0, Sender::len);
                (inbox + queued) as f64
            },
        );
        let connected = prom::gauge(
            "carbon_relay_destination_connected",
            "Whether the TCP destination currently has an open connection (1) or not (0).",
            &[("destination", &key)],
        );
        connected.set(0);
        // `/readyz` policy: every configured TCP destination must hold an open connection.
        // Connect failures, write/flush failures and peer closes all leave this gauge at 0
        // until a reconnect succeeds.
        let connected_for_readiness = connected.clone();
        prom::readiness_check(key.clone(), move || {
            if connected_for_readiness.get() >= 1.0 {
                Ok(())
            } else {
                Err("destination disconnected".into())
            }
        });
        let flush_duration = prom::histogram(
            "carbon_relay_destination_flush_duration_seconds",
            "Time spent flushing a destination connection.",
            &[("destination", &key)],
            prom::LATENCY_BUCKETS,
        );
        let (stop, stopped) = bounded(1);
        let thread = thread::spawn(move || {
            Worker::new(key, settings, spool, conn_queue, connected, flush_duration)
                .run(&inbox, &stopped)
        });
        Ok(Self {
            points,
            stop,
            thread: Mutex::new(Some(thread)),
        })
    }

    pub fn send(&self, line: Line) {
        // Fails only once the Destination thread is gone, during shutdown.
        let _ = self.points.send(line);
    }

    /// Delivers or spools what is queued, and stops.
    pub fn stop(&self) {
        let _ = self.stop.try_send(());
        let thread = self
            .thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(thread) = thread {
            let _ = thread.join();
        }
    }
}

struct Connection {
    queue: Sender<Line>,
    /// The writer's inbox, so that nothing queued is lost when the writer dies.
    unsent: Receiver<Line>,
    /// Disconnects when the writer exits.
    closed: Receiver<()>,
    /// Returns the lines to send again.
    writer: JoinHandle<Vec<Line>>,
    socket: TcpStream,
}

fn conn_counter(key: &str, what: &str) -> Counter {
    let name = format!("dest={key}.{what}");
    let prom = match what {
        "unit=Metric.direction=out" => sent_counter(key),
        "unit=Err.type=write" => destination_error_counter(key, "write"),
        "unit=Err.type=flush" => destination_error_counter(key, "flush"),
        "unit=Err.type=truncated" => destination_error_counter(key, "truncated"),
        _ => return stats::counter(name),
    };
    stats::dual_counter(name, prom)
}

fn dial(
    key: &str,
    settings: &Settings,
    bad_pickle: Counter,
    flush_duration: prom::Histogram,
) -> Option<Connection> {
    let address = &settings.address;
    let stream = match TcpStream::connect(address) {
        Ok(stream) => stream,
        Err(error) => {
            destination_error_counter(key, "connect").inc();
            eprintln!("dest {address}: connect failed: {error}");
            return None;
        }
    };
    conn_counter(key, "unit=Err.type=truncated");
    let (queue, inbox) = bounded::<Line>(settings.connection_buffer);
    let (alive, closed) = bounded::<()>(0);
    let (peer_gone, peer) = bounded::<()>(0);
    // A closed peer is only noticed by reading; writes can keep succeeding for a while.
    let mut reader = stream.try_clone().ok()?;
    let (socket, hang_up) = (stream.try_clone().ok()?, stream.try_clone().ok()?);
    thread::spawn(move || {
        let _held = peer_gone;
        let mut scratch = [0u8; 4096];
        while matches!(reader.read(&mut scratch), Ok(1..)) {}
    });
    // One-shot value: the queue capacity never changes for a connection.
    stats::gauge(format!("dest={key}.unit=Metric.what=bufferSize"))
        .set(settings.connection_buffer as i64);
    // The Go bufwriter times the flush a write triggers when it overflows the buffer.
    // std::io::BufWriter does that internally with no hook, so this stays at zero.
    stats::timer(format!("dest={key}.what=durationFlush.type=overflow"));
    let writer = Writer {
        sent: conn_counter(key, "unit=Metric.direction=out"),
        write_errors: conn_counter(key, "unit=Err.type=write"),
        flush_errors: conn_counter(key, "unit=Err.type=flush"),
        duration_write: stats::timer(format!("dest={key}.what=durationWrite")),
        duration_tick_flush: stats::timer(format!("dest={key}.what=durationFlush.type=ticker")),
        duration_manu_flush: stats::timer(format!("dest={key}.what=durationFlush.type=manual")),
        tick_flush_size: stats::histogram(format!("dest={key}.unit=B.what=FlushSize.type=ticker")),
        manu_flush_size: stats::histogram(format!("dest={key}.unit=B.what=FlushSize.type=manual")),
        num_buffered: stats::gauge(format!("dest={key}.unit=Metric.what=numBuffered")),
        inbox: inbox.clone(),
        peer,
        flush: settings.flush,
        pickle: settings.pickle,
        bad_pickle,
        keep: settings.spool.is_some(),
        flush_duration,
        written: VecDeque::new(),
        older: 0,
        flush_size: 0,
    };
    let (capacity, name) = (settings.io_buffer, address.clone());
    let writer = thread::spawn(move || {
        let _held = alive;
        let mut writer = writer;
        let mut out = BufWriter::with_capacity(capacity, stream);
        let failed = writer.run(&mut out);
        // Releases the reader thread, which holds its own handle on the socket.
        let _ = hang_up.shutdown(Shutdown::Both);
        match failed {
            Ok(()) => Vec::new(),
            Err(error) => {
                eprintln!("dest {name}: write failed: {error}");
                writer.written.into()
            }
        }
    });
    Some(Connection {
        queue,
        unsent: inbox,
        closed,
        writer,
        socket,
    })
}

struct Writer {
    sent: Counter,
    write_errors: Counter,
    flush_errors: Counter,
    duration_write: Timer,
    duration_tick_flush: Timer,
    duration_manu_flush: Timer,
    tick_flush_size: Histogram,
    manu_flush_size: Histogram,
    num_buffered: Gauge,
    inbox: Receiver<Line>,
    peer: Receiver<()>,
    flush: Duration,
    pickle: bool,
    bad_pickle: Counter,
    flush_duration: prom::Histogram,
    /// Whether written lines are remembered, which only a Spool can use.
    keep: bool,
    written: VecDeque<Line>,
    /// How many of `written` predate the last rotation.
    older: usize,
    /// Bytes written since the last flush, reported by the FlushSize histograms.
    flush_size: usize,
}

impl Writer {
    fn run(&mut self, out: &mut BufWriter<TcpStream>) -> io::Result<()> {
        let flush = tick(self.flush);
        let rotate = tick(KEEP_WRITTEN);
        loop {
            select! {
                recv(self.inbox) -> line => {
                    let Ok(line) = line else { break };
                    self.num_buffered.set(self.inbox.len() as i64);
                    if self.keep {
                        self.written.push_back(line.clone());
                    }
                    let start = Instant::now();
                    let written =
                        self.write(out, &line).inspect_err(|_| self.write_errors.inc())?;
                    self.duration_write.update(start.elapsed());
                    self.sent.inc();
                    self.flush_size += written;
                }
                recv(flush) -> _ => {
                    let started = Instant::now();
                    let result = out.flush();
                    let elapsed = started.elapsed();
                    self.flush_duration.observe(elapsed.as_secs_f64());
                    if result.is_ok() {
                        self.duration_tick_flush.update(elapsed);
                        self.tick_flush_size.update(self.flush_size as i64);
                        self.flush_size = 0;
                    }
                    result.inspect_err(|_| self.flush_errors.inc())?;
                }
                recv(rotate) -> _ => {
                    self.written.drain(..self.older);
                    self.older = self.written.len();
                }
                recv(self.peer) -> _ => return Err(io::ErrorKind::ConnectionReset.into()),
            }
        }
        let started = Instant::now();
        let result = out.flush();
        let elapsed = started.elapsed();
        self.flush_duration.observe(elapsed.as_secs_f64());
        if result.is_ok() {
            self.duration_manu_flush.update(elapsed);
            self.manu_flush_size.update(self.flush_size as i64);
        }
        result
    }

    fn write(&self, out: &mut impl Write, line: &[u8]) -> io::Result<usize> {
        if !self.pickle {
            out.write_all(line)?;
            out.write_all(b"\n")?;
            return Ok(line.len() + 1);
        }
        match pickle::encode(line) {
            Some(frame) => {
                let written = frame.len();
                out.write_all(&frame)?;
                Ok(written)
            }
            None => {
                self.bad_pickle.inc();
                Ok(0)
            }
        }
    }
}

struct Worker {
    key: String,
    settings: Settings,
    spool: Option<Spool>,
    connection: Option<Connection>,
    slow: Counter,
    slow_spool: Counter,
    down: Counter,
    bad_pickle: Counter,
    /// Set when the connection queue was full; replay waits until a whole period passes
    /// without it.
    slow_now: bool,
    slow_before: bool,
    conn_queue: Arc<Mutex<Option<Sender<Line>>>>,
    connected: prom::Gauge,
    flush_duration: prom::Histogram,
}

impl Worker {
    fn new(
        key: String,
        settings: Settings,
        spool: Option<Spool>,
        conn_queue: Arc<Mutex<Option<Sender<Line>>>>,
        connected: prom::Gauge,
        flush_duration: prom::Histogram,
    ) -> Self {
        Self {
            slow: drop_counter(&key, "slow_conn"),
            slow_spool: drop_counter(&key, "slow_spool"),
            down: drop_counter(&key, "conn_down_no_spool"),
            bad_pickle: drop_counter(&key, "bad_pickle"),
            key,
            settings,
            spool,
            connection: None,
            slow_now: false,
            slow_before: false,
            conn_queue,
            connected,
            flush_duration,
        }
    }

    fn run(mut self, points: &Receiver<Line>, stopped: &Receiver<()>) {
        let (dialled, dials) = bounded::<Option<Connection>>(1);
        let start_dial = |worker: &Self| {
            let (dialled, settings) = (dialled.clone(), worker.settings.clone());
            let (bad_pickle, key) = (worker.bad_pickle.clone(), worker.key.clone());
            let flush_duration = worker.flush_duration.clone();
            thread::spawn(move || {
                let _ = dialled.send(dial(&key, &settings, bad_pickle, flush_duration));
            });
        };
        start_dial(&self);
        let mut dialling = true;
        let retry = tick(self.settings.reconnect);

        loop {
            let closed = self
                .connection
                .as_ref()
                .map_or_else(never, |c| c.closed.clone());
            let replay = match &self.spool {
                Some(spool) if self.connection.is_some() && !self.slow_now && !self.slow_before => {
                    spool.out.clone()
                }
                _ => never(),
            };
            select! {
                recv(stopped) -> _ => break,
                recv(points) -> line => {
                    let Ok(line) = line else { break };
                    self.accept(line);
                }
                recv(replay) -> line => {
                    if let Ok(line) = line {
                        self.replay(line);
                    }
                }
                recv(dials) -> result => {
                    dialling = false;
                    let connection = result.ok().flatten();
                    self.connected.set(if connection.is_some() { 1 } else { 0 });
                    *self.conn_queue.lock().unwrap_or_else(PoisonError::into_inner) =
                        connection.as_ref().map(|connection| connection.queue.clone());
                    self.connection = connection;
                    (self.slow_now, self.slow_before) = (false, false);
                }
                recv(closed) -> _ => self.retire(),
                recv(retry) -> _ => {
                    if self.connection.is_none() && !dialling {
                        dialling = true;
                        start_dial(&self);
                    }
                    (self.slow_before, self.slow_now) = (self.slow_now, false);
                }
            }
        }
        // Points handed over before the stop are still delivered.
        for line in points.try_iter() {
            self.accept(line);
        }
        self.retire();
        if let Some(spool) = self.spool.take() {
            spool.stop();
        }
    }

    fn accept(&mut self, line: Line) {
        if let Some(connection) = &self.connection {
            match connection.queue.try_send(line) {
                Ok(()) => return,
                Err(TrySendError::Full(_)) => {
                    self.slow_now = true;
                    return self.slow.inc();
                }
                Err(TrySendError::Disconnected(line)) => {
                    self.retire();
                    return self.accept(line);
                }
            }
        }
        match &self.spool {
            Some(spool) => {
                if spool.live.try_send(line).is_err() {
                    self.slow_spool.inc();
                }
            }
            None => self.down.inc(),
        }
    }

    /// Spooled Points are never dropped: one that does not fit goes back to disk.
    fn replay(&mut self, line: Line) {
        let rejected = match &self.connection {
            Some(connection) => connection.queue.try_send(line).err(),
            None => Some(TrySendError::Disconnected(line)),
        };
        if let (Some(error), Some(spool)) = (rejected, &self.spool) {
            self.slow_now = true;
            let _ = spool.redo.send(error.into_inner());
        }
    }

    /// Closes the connection, letting it send what is queued, and returns everything that
    /// may not have arrived to the Spool.
    fn retire(&mut self) {
        self.connected.set(0);
        *self
            .conn_queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        let Some(connection) = self.connection.take() else {
            return;
        };
        let Connection {
            queue,
            unsent,
            closed,
            writer,
            socket,
        } = connection;
        drop(queue);
        if closed.recv_timeout(DRAIN_LIMIT) == Err(RecvTimeoutError::Timeout) {
            eprintln!("dest {}: did not drain in time", self.settings.address);
            let _ = socket.shutdown(Shutdown::Both);
        }
        let written = writer.join().unwrap_or_default();
        if let Some(spool) = &self.spool {
            for line in written.into_iter().chain(unsent.try_iter()) {
                let _ = spool.redo.send(line);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::time::Instant;

    #[test]
    fn stop_returns_even_when_the_peer_stops_reading() {
        let sink = TcpListener::bind("127.0.0.1:0").expect("bind");
        let destination = Destination::start(
            "r",
            Settings {
                address: sink.local_addr().expect("address").to_string(),
                instance: String::new(),
                flush: Duration::from_millis(10),
                reconnect: Duration::from_secs(60),
                connection_buffer: 100,
                io_buffer: 1024,
                pickle: false,
                spool: None,
            },
        )
        .expect("start");
        let _held_but_never_read = sink.accept().expect("accept");
        thread::sleep(Duration::from_millis(100));
        let line: Line = vec![b'x'; 64 * 1024].into();
        (0..2000).for_each(|_| destination.send(line.clone()));

        let start = Instant::now();
        destination.stop();
        assert!(start.elapsed() < DRAIN_LIMIT + Duration::from_secs(2));
    }

    #[test]
    fn stop_delivers_every_point_already_handed_over() {
        let sink = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = sink.local_addr().expect("address").to_string();
        for _ in 0..20 {
            let destination = Destination::start(
                "r",
                Settings {
                    address: address.clone(),
                    instance: String::new(),
                    flush: Duration::from_millis(10),
                    reconnect: Duration::from_secs(60),
                    connection_buffer: 10_000,
                    io_buffer: 1024,
                    pickle: false,
                    spool: None,
                },
            )
            .expect("start");
            let (mut peer, _) = sink.accept().expect("accept");
            let reader = thread::spawn(move || {
                let mut received = Vec::new();
                std::io::Read::read_to_end(&mut peer, &mut received).expect("read");
                received.len() / 2
            });
            thread::sleep(Duration::from_millis(20));
            let line: Line = b"x".to_vec().into();
            (0..2000).for_each(|_| destination.send(line.clone()));
            destination.stop();
            assert_eq!(reader.join().expect("reader"), 2000);
        }
    }
}
