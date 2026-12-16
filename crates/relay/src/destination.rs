//! Delivery to one carbon endpoint.
//!
//! The channel shapes are upstream's: Routes hand a Point over a rendezvous channel, so
//! they block while the Destination is busy. The Destination passes it to the connection
//! over a bounded channel and drops it when that is full or there is no connection.

use std::io::{BufWriter, Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded, never, select, tick};

use crate::stats::{self, Counter};

pub type Line = Arc<[u8]>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub address: String,
    pub instance: String,
    pub flush: Duration,
    pub reconnect: Duration,
    pub connection_buffer: usize,
    pub io_buffer: usize,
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

struct Connection {
    queue: Sender<Line>,
    /// Disconnects when the writer exits.
    closed: Receiver<()>,
    writer: JoinHandle<()>,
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
    thread::spawn(move || {
        let _held = peer_gone;
        let mut scratch = [0u8; 4096];
        while matches!(reader.read(&mut scratch), Ok(1..)) {}
    });
    let (flush, capacity) = (settings.flush, settings.io_buffer);
    let name = address.to_string();
    let writer = thread::spawn(move || {
        let _held = alive;
        if let Err(error) = write_loop(stream, &inbox, &peer, flush, capacity) {
            eprintln!("dest {name}: write failed: {error}");
        }
    });
    Some(Connection {
        queue,
        closed,
        writer,
    })
}

fn write_loop(
    stream: TcpStream,
    inbox: &Receiver<Line>,
    peer: &Receiver<()>,
    flush: Duration,
    capacity: usize,
) -> std::io::Result<()> {
    let mut out = BufWriter::with_capacity(capacity, stream);
    let ticker = tick(flush);
    loop {
        select! {
            recv(inbox) -> line => {
                let Ok(line) = line else { break };
                out.write_all(&line)?;
                out.write_all(b"\n")?;
            }
            recv(ticker) -> _ => out.flush()?,
            recv(peer) -> _ => return Err(std::io::ErrorKind::ConnectionReset.into()),
        }
    }
    out.flush()
}

fn run(settings: &Settings, points: &Receiver<Line>, stopped: &Receiver<()>) {
    let key = settings.address.replace(['.', ':'], "_");
    let drops = |reason: &str| -> Counter {
        stats::counter(format!(
            "dest={key}.unit=Metric.action=drop.reason={reason}"
        ))
    };
    let (slow, down) = (drops("slow_conn"), drops("conn_down_no_spool"));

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
    if let Some(Connection { queue, writer, .. }) = connection {
        drop(queue);
        let _ = writer.join();
    }
}
