//! Plaintext and pickle listeners, each on TCP and UDP.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::net::{Shutdown, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::pickle;
use crate::table::Table;

/// Go's `bufio.Scanner` limit: a longer line ends the connection.
const MAX_LINE: u64 = 64 * 1024;

#[derive(Clone, Copy)]
pub enum Protocol {
    Plain,
    Pickle,
}

fn handle(protocol: Protocol, source: impl Read, table: &Table) {
    match protocol {
        Protocol::Plain => read_lines(source, table, protocol),
        Protocol::Pickle => {
            if let Err(error) = pickle::read_frames(BufReader::new(source), table) {
                table.framing_error(protocol);
                eprintln!("pickle input: {error}");
            }
        }
    }
}

/// How long open connections get to deliver what they already sent, once told to stop.
const SETTLE: Duration = Duration::from_millis(500);
/// How long shutdown waits for their readers in all.
const DRAIN_LIMIT: Duration = Duration::from_secs(10);

/// The inbound connections that are still being read.
#[derive(Clone, Default)]
pub struct Inputs {
    open: Arc<Mutex<HashMap<u64, TcpStream>>>,
    stopping: Arc<AtomicBool>,
}

impl Inputs {
    fn open(&self) -> MutexGuard<'_, HashMap<u64, TcpStream>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait(&self, limit: Duration) {
        let start = Instant::now();
        while !self.open().is_empty() && start.elapsed() < limit {
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Refuses new connections and returns once those open have been read out.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.wait(SETTLE);
        // Unblocks idle readers; data already received can still be read.
        for stream in self.open().values() {
            let _ = stream.shutdown(Shutdown::Read);
        }
        self.wait(DRAIN_LIMIT);
    }

    pub fn listen(
        &self,
        protocol: Protocol,
        address: &str,
        read_timeout: Duration,
        table: &Arc<Table>,
    ) -> std::io::Result<()> {
        let tcp = TcpListener::bind(address)?;
        let udp = UdpSocket::bind(address)?;

        let (inputs, shared) = (self.clone(), table.clone());
        thread::spawn(move || {
            let mut pause = Duration::from_millis(500);
            for (id, stream) in tcp.incoming().enumerate() {
                let stream = match stream {
                    Ok(stream) => stream,
                    Err(error) => {
                        eprintln!("input: accept failed, retrying in {pause:?}: {error}");
                        thread::sleep(pause);
                        pause = (pause * 2).min(Duration::from_secs(60));
                        continue;
                    }
                };
                pause = Duration::from_millis(500);
                if inputs.stopping.load(Ordering::SeqCst) {
                    continue;
                }
                let timeout = (!read_timeout.is_zero()).then_some(read_timeout);
                let (Ok(()), Ok(handle)) = (stream.set_read_timeout(timeout), stream.try_clone())
                else {
                    continue;
                };
                // Listeners of both protocols share the map, so ids must not collide.
                let id = (id as u64) << 1 | u64::from(matches!(protocol, Protocol::Pickle));
                inputs.open().insert(id, handle);
                let (inputs, table) = (inputs.clone(), shared.clone());
                thread::spawn(move || {
                    self::handle(protocol, stream, &table);
                    inputs.open().remove(&id);
                });
            }
        });

        let shared = table.clone();
        thread::spawn(move || {
            let mut datagram = [0u8; 65535];
            loop {
                match udp.recv(&mut datagram) {
                    Ok(n) => handle(protocol, &datagram[..n], &shared),
                    Err(_) => thread::sleep(Duration::from_millis(500)),
                }
            }
        });
        Ok(())
    }
}

/// Splits like Go's `ScanLines`: one trailing `\r` is removed and a final line needs no `\n`.
fn read_lines(source: impl Read, table: &Table, protocol: Protocol) {
    let mut reader = BufReader::new(source);
    let mut line = Vec::new();
    loop {
        line.clear();
        match (&mut reader).take(MAX_LINE).read_until(b'\n', &mut line) {
            Ok(0) => return,
            Ok(n) => {
                if line.last() == Some(&b'\n') {
                    line.pop();
                } else if n as u64 == MAX_LINE {
                    table.framing_error(protocol);
                    eprintln!("plain input: line too long");
                    return;
                }
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                table.dispatch(protocol, &line);
            }
            Err(error) => {
                eprintln!("plain input: {error}");
                return;
            }
        }
    }
}
