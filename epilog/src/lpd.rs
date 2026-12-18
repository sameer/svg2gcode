//! RFC 1179 Line Printer Daemon (LPD) client for sending jobs to Epilog laser cutters.
//!
//! Matches the Epilog `LPDJobServer` (`legendmini.bin`) behavior:
//! - Subcommand `\x03<len> dfA...\n` ignores `<len>` and streams directly into the PJL/PCL
//!   interpreter until `@PJL EOJ`, so callers can stream from stdin without buffering.
//! - After `@PJL EOJ`, the firmware reads 7 bytes (checking for `&NPg&\r\n`) plus 1 null byte
//!   before replying with `\x00` ACK (satisfied by `EpilogDriver::end_job`'s null padding).

use std::{
    io::{self, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    time::Duration,
};

use log::warn;

/// Default RFC 1179 LPD port.
pub const DEFAULT_LPD_PORT: u16 = 515;

const ACK_TIMEOUT: Duration = Duration::from_secs(30);

/// Stream a raw Epilog job from `reader` to an LPD server at `host:port`, returning bytes sent.
///
/// `len_hint` is placed in the RFC 1179 `dfA` header (`0` is accepted by Epilog's `LPDJobServer`
/// when streaming from stdin, as the firmware ignores the declared length).
/// `title` is written to the LPD control file (`J` line); on Epilog firmware, `@PJL JOB NAME=`
/// in the job stream takes precedence over the LPD control file.
pub fn send<R: Read>(
    host: &str,
    port: u16,
    mut reader: R,
    len_hint: u64,
    title: &str,
) -> io::Result<u64> {
    let hostname = local_hostname();
    let jobname = sanitize_jobname(title);
    let clean_title: String = title
        .chars()
        .filter(|&c| c != '\r' && c != '\n' && c != '\0')
        .collect();
    let display_title = if clean_title.is_empty() {
        jobname.as_str()
    } else {
        clean_title.as_str()
    };

    let ctrl = format!(
        "H{hostname}\nPuser\nJ{display_title}\nldfA{jobname}{hostname}\nUdfA{jobname}{hostname}\nN{display_title}\n"
    );

    let mut stream = connect_with_timeout(host, port, ACK_TIMEOUT)?;
    stream.set_read_timeout(Some(ACK_TIMEOUT))?;
    stream.set_write_timeout(Some(ACK_TIMEOUT))?;

    // 1. Receive a printer job (empty queue name)
    stream.write_all(b"\x02\n")?;
    recv_ack(&mut stream, "start-job")?;

    // 2. Receive control file header + payload
    writeln!(stream, "\x02{} cfA{jobname}{hostname}", ctrl.len())?;
    recv_ack(&mut stream, "ctrl-header")?;

    stream.write_all(ctrl.as_bytes())?;
    stream.write_all(b"\x00")?;
    recv_ack(&mut stream, "ctrl-data")?;

    // 3. Receive data file header + streamed payload
    writeln!(stream, "\x03{len_hint} dfA{jobname}{hostname}")?;
    recv_ack(&mut stream, "data-header")?;

    // The printer may take a long time to buffer/process large raster jobs.
    stream.set_write_timeout(None)?;
    let bytes_sent = io::copy(&mut reader, &mut stream)?;
    stream.flush()?;

    // Epilog replies with \x00 ACK once it reads 8 trailing null bytes after `@PJL EOJ`;
    // warn rather than fail if a custom stream omitted null padding and timed out.
    if let Err(err) = recv_ack(&mut stream, "data") {
        warn!("{err} (closing anyway)");
    }

    Ok(bytes_sent)
}

fn connect_with_timeout(host: &str, port: u16, timeout: Duration) -> io::Result<TcpStream> {
    let mut last_err = None;
    for addr in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => return Ok(stream),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            format!("could not resolve {host}:{port}"),
        )
    }))
}

fn recv_ack(stream: &mut TcpStream, label: &str) -> io::Result<()> {
    let mut ack = [0u8; 1];
    match stream.read_exact(&mut ack) {
        Ok(()) if ack[0] == 0 => Ok(()),
        Ok(()) => Err(io::Error::other(format!(
            "{label}: expected ACK 0x00, got 0x{:02x}",
            ack[0]
        ))),
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("{label}: connection closed by printer"),
        )),
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) =>
        {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{label}: timed out waiting for ACK"),
            ))
        }
        Err(err) => Err(err),
    }
}

fn local_hostname() -> String {
    let raw = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "localhost".to_string());
    let sanitized: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    if sanitized.is_empty() {
        "localhost".to_string()
    } else {
        sanitized
    }
}

fn sanitize_jobname(title: &str) -> String {
    let sanitized: String = title
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(32)
        .collect();
    if sanitized.is_empty() {
        "job".to_string()
    } else {
        sanitized
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        thread,
    };

    use svg2star::lower::ConversionOptions;

    use super::*;
    use crate::{
        EpilogConfig, RasterConfig, VectorConfig,
        simulator::{LaserEvent, Simulator},
        svg_to_epilog,
    };

    struct MockLpdResult {
        payload: Vec<u8>,
        data_ack: u8,
        ctrl_seen: bool,
    }

    /// Simulates the Epilog Legend Mini `LPDJobServer` (`FUN_a009d0a8` / `FUN_a009d300` / `FUN_a009d5f8`):
    /// ignores `<len>` on `dfA`, reads until `@PJL EOJ` + `\n`, then reads 7 bytes (checking for
    /// `&NPg&\r\n`) plus 1 null-terminator byte before replying `\x00` ACK or `\x01` NACK.
    fn spawn_epilog_lpd_mock() -> (u16, thread::JoinHandle<MockLpdResult>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();

        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;

            // 1. start-job (`\x02\n`)
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "\x02\n");
            writer.write_all(&[0]).unwrap();

            let mut ctrl_seen = false;
            let mut payload = Vec::new();
            let mut data_ack = 1u8;

            // 2. subcommand loop (`\x02` = cfA, `\x03` = dfA)
            loop {
                line.clear();
                let n = reader.read_line(&mut line).unwrap();
                if n == 0 {
                    break;
                }
                match line.as_bytes().first() {
                    Some(2) => {
                        let ctrl_len: usize = line
                            .trim_start_matches('\x02')
                            .split_whitespace()
                            .next()
                            .unwrap()
                            .parse()
                            .unwrap();
                        writer.write_all(&[0]).unwrap();

                        let mut ctrl_buf = vec![0u8; ctrl_len + 1];
                        reader.read_exact(&mut ctrl_buf).unwrap();
                        assert_eq!(ctrl_buf.last(), Some(&0));
                        ctrl_seen = true;
                        writer.write_all(&[0]).unwrap();
                    }
                    Some(3) => {
                        // Epilog ignores `<len>` in `\x03<len> dfA...\n` and reads until `@PJL EOJ`.
                        writer.write_all(&[0]).unwrap();

                        let mut raw_line = Vec::new();
                        loop {
                            raw_line.clear();
                            let read = reader.read_until(b'\n', &mut raw_line).unwrap();
                            assert!(read > 0, "unexpected EOF before @PJL EOJ");
                            payload.extend_from_slice(&raw_line);
                            if raw_line
                                .windows(b"@PJL EOJ".len())
                                .any(|w| w == b"@PJL EOJ")
                            {
                                break;
                            }
                        }

                        // After `@PJL EOJ`, Epilog reads 7 bytes checking for `&NPg&\r\n`
                        // followed by 1 null byte before sending `\x00` ACK (else `\x01` NACK).
                        let mut tail = [0u8; 8];
                        let ok = reader.read_exact(&mut tail).is_ok()
                            && tail.get(..7) != Some(b"&NPg&\r\n".as_slice())
                            && tail[7] == 0;
                        payload.extend_from_slice(&tail);
                        data_ack = u8::from(!ok);
                        writer.write_all(&[data_ack]).unwrap();
                    }
                    other => panic!("unexpected LPD subcommand byte: {other:?}"),
                }
            }

            MockLpdResult {
                payload,
                data_ack,
                ctrl_seen,
            }
        });

        (port, handle)
    }

    #[test]
    fn epilog_lpd_streaming_roundtrip() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="20mm" height="20mm" viewBox="0 0 20 20">
            <rect x="2" y="2" width="4" height="4" fill="black" stroke="none"/>
            <line x1="2" y1="10" x2="10" y2="10" stroke="black"/>
        </svg>"#;
        let doc = roxmltree::Document::parse(svg).unwrap();
        let config = EpilogConfig {
            title: "lpd-e2e".to_string(),
            dpi: 300,
            rasters: vec![RasterConfig {
                power: 60,
                speed: 80,
                ..Default::default()
            }],
            vectors: vec![VectorConfig {
                power: 90,
                speed: 25,
                frequency: 500,
                ..Default::default()
            }],
            ..Default::default()
        };

        let mut job_bytes = Vec::new();
        svg_to_epilog(&doc, &config, ConversionOptions::default(), &mut job_bytes)
            .expect("svg_to_epilog");

        let (port, server) = spawn_epilog_lpd_mock();
        // `len_hint = 0` exercises the exact stdin streaming path of `epilog-send`.
        let sent =
            send("127.0.0.1", port, job_bytes.as_slice(), 0, "fallback-title").expect("lpd send");
        assert_eq!(sent, job_bytes.len() as u64);

        let result = server.join().expect("mock server thread");
        assert!(result.ctrl_seen);
        assert_eq!(
            result.data_ack, 0,
            "expected clean 0x00 ACK from Epilog LPD"
        );
        assert_eq!(result.payload, job_bytes);

        let events = Simulator::parse(&result.payload).expect("simulator parse");
        assert!(events.iter().any(|e| matches!(
            e,
            LaserEvent::JobStart { title } if title == "lpd-e2e"
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            LaserEvent::BeginRaster {
                power: 60,
                speed: 80,
                ..
            }
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            LaserEvent::VectorSettings {
                power: 90,
                speed: 25,
                freq: 500,
                ..
            }
        )));
        assert!(events.iter().any(|e| matches!(e, LaserEvent::JobEnd)));
    }

    #[test]
    fn epilog_lpd_non_null_tail_nacks() {
        let payload = b"\x1b%-12345X@PJL JOB NAME=bad\r\n\x1b%-12345X@PJL EOJ \r\n1234567X";
        let (port, server) = spawn_epilog_lpd_mock();
        // `send()` logs a warning on NACK/timeout and still returns Ok; the server records data_ack = 1.
        send("127.0.0.1", port, payload.as_slice(), 0, "bad").expect("lpd send");
        let result = server.join().expect("mock server thread");
        assert_eq!(result.data_ack, 1, "expected 0x01 NACK for non-null tail");
    }
}
