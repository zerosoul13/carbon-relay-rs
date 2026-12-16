//! Plaintext and pickle listeners, each on TCP and UDP.

use std::io::{BufRead, BufReader, Read};
use std::net::{TcpListener, UdpSocket};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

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
        Protocol::Plain => read_lines(source, table),
        Protocol::Pickle => {
            if let Err(error) = pickle::read_frames(BufReader::new(source), table) {
                eprintln!("pickle input: {error}");
            }
        }
    }
}

pub fn listen(
    protocol: Protocol,
    address: &str,
    read_timeout: Duration,
    table: &Arc<Table>,
) -> std::io::Result<()> {
    let tcp = TcpListener::bind(address)?;
    let udp = UdpSocket::bind(address)?;

    let shared = table.clone();
    thread::spawn(move || {
        for stream in tcp.incoming() {
            let Ok(stream) = stream else {
                thread::sleep(Duration::from_millis(500));
                continue;
            };
            let timeout = (!read_timeout.is_zero()).then_some(read_timeout);
            if stream.set_read_timeout(timeout).is_err() {
                continue;
            }
            let table = shared.clone();
            thread::spawn(move || handle(protocol, stream, &table));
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

/// Splits like Go's `ScanLines`: one trailing `\r` is removed and a final line needs no `\n`.
fn read_lines(source: impl Read, table: &Table) {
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
                    eprintln!("plain input: line too long");
                    return;
                }
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                table.dispatch(&line);
            }
            Err(error) => {
                eprintln!("plain input: {error}");
                return;
            }
        }
    }
}
