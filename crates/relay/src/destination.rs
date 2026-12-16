//! Delivery to one carbon endpoint.
//!
//! The channel shapes are upstream's: Routes hand a Point over a rendezvous channel, so
//! they block while the Destination is busy. The Destination passes it to the connection
//! over a bounded channel and drops it when that is full or there is no connection.

use std::io::{BufWriter, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{
    Receiver, RecvTimeoutError, Sender, TrySendError, bounded, never, select, tick,
};

use crate::pickle;
use crate::stats::{self, Counter};

pub type Line = Arc<[u8]>;

/// How long shutdown waits for a connection to take what is queued.
const DRAIN_LIMIT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub address: String,
    pub instance: String,
    pub flush: Duration,
    pub reconnect: Duration,
    pub connection_buffer: usize,
    pub io_buffer: usize,
    pub pickle: bool,
}

pub struct Destination {
    points: Sender<Line>,
    stop: Sender<()>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Destination {
    pub fn start(settings: Settings) -> Self {
        let (points, inbox) = bounded(0);
        let (stop, stopped) = bounded(1);
        let thread = thread::spawn(move || run(&settings, &inbox, &stopped));
        Self {
            points,
            stop,
            thread: Mutex::new(Some(thread)),
        }
    }

    pub fn send(&self, line: Line) {
        // Fails only once the Destination thread is gone, during shutdown.
        let _ = self.points.send(line);
    }

    /// Flushes what the connection holds and stops.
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

fn drop_counter(address: &str, reason: &str) -> Counter {
    let key = address.replace(['.', ':'], "_");
    stats::counter(format!(
        "dest={key}.unit=Metric.action=drop.reason={reason}"
    ))
}

/// How a connection puts a line on the wire.
struct Encoder {
    pickle: bool,
    bad: Counter,
}

impl Encoder {
    fn write(&self, out: &mut impl Write, line: &[u8]) -> std::io::Result<()> {
        if !self.pickle {
            out.write_all(line)?;
            return out.write_all(b"\n");
        }
        match pickle::encode(line) {
            Some(frame) => out.write_all(&frame),
            None => {
                self.bad.inc();
                Ok(())
            }
        }
    }
}

struct Connection {
    queue: Sender<Line>,
    /// Disconnects when the writer exits.
    closed: Receiver<()>,
    writer: JoinHandle<()>,
    socket: TcpStream,
}

fn dial(address: &str, settings: &Settings) -> Option<Connection> {
    let stream = match TcpStream::connect(address) {
        Ok(stream) => stream,
        Err(error) => {
            eprintln!("dest {address}: connect failed: {error}");
            return None;
        }
    };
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
    let (flush, capacity) = (settings.flush, settings.io_buffer);
    let name = address.to_string();
    let encoder = Encoder {
        pickle: settings.pickle,
        bad: drop_counter(address, "bad_pickle"),
    };
    let writer = thread::spawn(move || {
        let _held = alive;
        if let Err(error) = write_loop(stream, &inbox, &peer, flush, capacity, &encoder) {
            eprintln!("dest {name}: write failed: {error}");
        }
        // Releases the reader thread, which holds its own handle on the socket.
        let _ = hang_up.shutdown(Shutdown::Both);
    });
    Some(Connection {
        queue,
        closed,
        writer,
        socket,
    })
}

fn write_loop(
    stream: TcpStream,
    inbox: &Receiver<Line>,
    peer: &Receiver<()>,
    flush: Duration,
    capacity: usize,
    encoder: &Encoder,
) -> std::io::Result<()> {
    let mut out = BufWriter::with_capacity(capacity, stream);
    let ticker = tick(flush);
    loop {
        select! {
            recv(inbox) -> line => {
                let Ok(line) = line else { break };
                encoder.write(&mut out, &line)?;
            }
            recv(ticker) -> _ => out.flush()?,
            recv(peer) -> _ => return Err(std::io::ErrorKind::ConnectionReset.into()),
        }
    }
    out.flush()
}

fn run(settings: &Settings, points: &Receiver<Line>, stopped: &Receiver<()>) {
    let slow = drop_counter(&settings.address, "slow_conn");
    let down = drop_counter(&settings.address, "conn_down_no_spool");

    let (dialled, dials) = bounded::<Option<Connection>>(1);
    let start_dial = |settings: &Settings| {
        let (dialled, settings) = (dialled.clone(), settings.clone());
        thread::spawn(move || {
            let _ = dialled.send(dial(&settings.address, &settings));
        });
    };
    start_dial(settings);
    let mut dialling = true;
    let mut connection: Option<Connection> = None;
    let retry = tick(settings.reconnect);

    loop {
        let closed = connection.as_ref().map_or_else(never, |c| c.closed.clone());
        select! {
            recv(stopped) -> _ => break,
            recv(points) -> line => {
                let Ok(line) = line else { break };
                match connection.as_ref().map(|c| c.queue.try_send(line)) {
                    Some(Ok(())) => {}
                    Some(Err(TrySendError::Full(_))) => slow.inc(),
                    Some(Err(TrySendError::Disconnected(_))) | None => down.inc(),
                }
            }
            recv(dials) -> result => {
                dialling = false;
                connection = result.ok().flatten();
            }
            recv(closed) -> _ => connection = None,
            recv(retry) -> _ => {
                if connection.is_none() && !dialling {
                    dialling = true;
                    start_dial(settings);
                }
            }
        }
    }
    if let Some(connection) = connection {
        drain(connection);
    }
}

/// Lets the writer send what is queued, then cuts off a peer that will not take it.
fn drain(connection: Connection) {
    let Connection {
        queue,
        closed,
        writer,
        socket,
    } = connection;
    drop(queue);
    if closed.recv_timeout(DRAIN_LIMIT) == Err(RecvTimeoutError::Timeout) {
        eprintln!("shutdown: destination did not drain in time, discarding what is queued");
        let _ = socket.shutdown(Shutdown::Both);
    }
    let _ = writer.join();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::time::Instant;

    #[test]
    fn stop_returns_even_when_the_peer_stops_reading() {
        let sink = TcpListener::bind("127.0.0.1:0").expect("bind");
        let destination = Destination::start(Settings {
            address: sink.local_addr().expect("address").to_string(),
            instance: String::new(),
            flush: Duration::from_millis(10),
            reconnect: Duration::from_secs(60),
            connection_buffer: 100,
            io_buffer: 1024,
            pickle: false,
        });
        let _held_but_never_read = sink.accept().expect("accept");
        thread::sleep(Duration::from_millis(100));
        let line: Line = vec![b'x'; 64 * 1024].into();
        (0..2000).for_each(|_| destination.send(line.clone()));

        let start = Instant::now();
        destination.stop();
        assert!(start.elapsed() < DRAIN_LIMIT + Duration::from_secs(2));
    }
}
