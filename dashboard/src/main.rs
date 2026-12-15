//! Live dashboard for the `sniffer` firmware's serial output.
//!
//!   cargo run                      # first /dev/ttyACM* or /dev/ttyUSB*, reconnecting after resets
//!   cargo run -- /dev/ttyACM1      # a specific port
//!   cat capture.log | cargo run -- -  # stdin, e.g. a saved log
//!
//! Then open http://127.0.0.1:7878. No dependencies: a std TCP listener serves the page and an
//! event stream (SSE) of JSON lines parsed from the firmware's `println!`s.

use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PAGE: &str = include_str!("index.html");
// The site's faces (SIL OFL, licences beside them), embedded so the page works offline.
const DISPLAY_FONT: &[u8] = include_bytes!("fonts/bodoni-moda.woff2");
const BODY_FONT: &[u8] = include_bytes!("fonts/atkinson-hyperlegible-next.woff2");
const ADDR: &str = "127.0.0.1:7878";
const HISTORY: usize = 720;

#[derive(Default)]
struct Hub {
    /// Latest channel / gain / band / link event, replayed to every new page.
    sticky: BTreeMap<&'static str, String>,
    sections: VecDeque<String>,
    clients: Vec<TcpStream>,
}

impl Hub {
    fn publish(&mut self, kind: &'static str, json: String) {
        if kind == "csi" {
            // too many to keep; pages fill their own buffers within seconds
        } else if kind == "section" {
            if self.sections.len() == HISTORY {
                self.sections.pop_front();
            }
            self.sections.push_back(json.clone());
        } else {
            self.sticky.insert(kind, json.clone());
        }
        let msg = format!("data: {json}\n\n");
        self.clients.retain_mut(|c| c.write_all(msg.as_bytes()).is_ok());
    }
}

#[derive(Default)]
struct Parser {
    /// Per transmitter since the last section: (packets, summed RSSI).
    sources: BTreeMap<String, (u32, i64)>,
}

impl Parser {
    /// One firmware line in; at most one (kind, JSON) event out.
    fn line(&mut self, raw: &str, now_ms: u128) -> Option<(&'static str, String)> {
        let line = strip_ansi(raw);
        let line = line.trim();

        // The CSI logger and the detector print from different tasks, so a report can land mid-way
        // through a CSI_DATA line: look for reports anywhere, and parse CSI last.
        let after = |marker: &str| line.split_once(marker).map(|(_, rest)| rest);
        if let Some(rest) = after("Turbulence Variance: ") {
            let (var, thr) = rest.strip_suffix(')')?.split_once(" (threshold ")?;
            let (var, thr): (f32, f32) = (var.parse().ok()?, thr.parse().ok()?);
            if !var.is_finite() || !thr.is_finite() {
                return None;
            }
            let src: Vec<String> = std::mem::take(&mut self.sources)
                .into_iter()
                .map(|(mac, (n, sum))| {
                    format!(r#"{{"mac":"{mac}","n":{n},"rssi":{:.1}}}"#, sum as f64 / n as f64)
                })
                .collect();
            let src = src.join(",");
            return Some((
                "section",
                format!(r#"{{"t":"section","var":{var},"thr":{thr},"at":{now_ms},"src":[{src}]}}"#),
            ));
        }

        if let Some(rest) = after("Gain locked: AGC ") {
            let (agc, fft) = rest.split_once(", FFT ")?;
            let (agc, fft): (i32, i32) = (agc.parse().ok()?, fft.parse().ok()?);
            return Some(("gain", format!(r#"{{"t":"gain","agc":{agc},"fft":{fft}}}"#)));
        }
        if line.starts_with("Gain lock skipped") {
            return Some(("gain", r#"{"t":"gain","agc":null,"fft":null}"#.into()));
        }

        if line.starts_with("Starting sniffer") {
            let ch: u8 = line.rsplit_once("channel ")?.1.parse().ok()?;
            return Some(("channel", format!(r#"{{"t":"channel","v":{ch}}}"#)));
        }

        if let Some(rest) = line.strip_prefix("NBVI band: [") {
            let band = rest.split_once(']')?.0;
            if !band.chars().all(|c| c.is_ascii_digit() || c == ',' || c == ' ') {
                return None;
            }
            return Some(("band", format!(r#"{{"t":"band","v":[{band}]}}"#)));
        }

        // Columns per esp-csi-rs ESP_CSI_TOOL_HEADER: type,role,mac,rssi,...
        if let Some(rest) = line.strip_prefix("CSI_DATA,") {
            let mut col = rest.split(',').skip(1);
            let mac = col.next().filter(|m| is_mac(m))?;
            let rssi: i64 = col.next()?.parse().ok()?;
            let s = self.sources.entry(mac.to_string()).or_default();
            s.0 += 1;
            s.1 += rssi;
            // Raw I/Q pairs, `[a b c ...]`; serial corruption shows up here, so every value must be an i8.
            let raw = rest.split_once('[')?.1.split_once(']')?.0;
            let vals: Vec<i8> = raw.split_whitespace().map(str::parse).collect::<Result<_, _>>().ok()?;
            if vals.is_empty() || vals.len() % 2 != 0 {
                return None;
            }
            let (k0, iq) = decode_iq(&vals);
            let iq: Vec<String> = iq.iter().map(i16::to_string).collect();
            let iq = iq.join(",");
            return Some((
                "csi",
                format!(r#"{{"t":"csi","mac":"{mac}","rssi":{rssi},"k0":{k0},"d":[{iq}]}}"#),
            ));
        }

        None
    }
}

/// I/Q pairs and the first pair's subcarrier index.
///
/// A 106-byte buffer is the ESP32-C5's L-LTF: 12-bit I and Q in little-endian words, of which the
/// first 26 subcarriers (k = 0..=25) fit. Anything else is the C6 layout: i8 pairs centred on
/// k = 0, so slot i is k = i - n/2.
fn decode_iq(vals: &[i8]) -> (i32, Vec<i16>) {
    if vals.len() == 106 {
        let word = |lo: i8, hi: i8| {
            let w = (lo as u8 as i16 | ((hi as u8 as i16) << 8)) & 0xfff;
            if w & 0x800 != 0 { w - 0x1000 } else { w }
        };
        let iq = vals.chunks_exact(4).flat_map(|c| [word(c[0], c[1]), word(c[2], c[3])]).collect();
        return (0, iq);
    }
    (-(vals.len() as i32 / 4), vals.iter().map(|&v| v as i16).collect())
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            // CSI sequence: ESC [ params final-byte
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn is_mac(s: &str) -> bool {
    s.len() == 17
        && s.split(':').count() == 6
        && s.split(':').all(|b| b.len() == 2 && b.chars().all(|c| c.is_ascii_hexdigit()))
}

fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis()
}

fn json_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Feed every line of `input` to the hub; echo non-CSI lines so the terminal keeps the firmware log.
fn pump(input: impl Read, hub: &Mutex<Hub>, parser: &mut Parser) {
    let mut reader = BufReader::new(input);
    let mut buf = Vec::new();
    while matches!(reader.read_until(b'\n', &mut buf), Ok(n) if n > 0) {
        let line = String::from_utf8_lossy(&buf);
        if !line.starts_with("CSI_DATA") {
            print!("{line}");
        }
        if let Some((kind, json)) = parser.line(&line, now_ms()) {
            hub.lock().unwrap().publish(kind, json);
        }
        buf.clear();
    }
}

/// USB serial ports, sorted, for when no port is given.
fn find_ports() -> Vec<String> {
    let Ok(dev) = std::fs::read_dir("/dev") else { return Vec::new() };
    let mut ports: Vec<String> = dev
        .flatten()
        .map(|e| e.path().display().to_string())
        .filter(|p| p.starts_with("/dev/ttyACM") || p.starts_with("/dev/ttyUSB"))
        .collect();
    ports.sort();
    ports
}

fn read_input(arg: String, hub: Arc<Mutex<Hub>>) {
    let mut parser = Parser::default();
    let link = |up: bool, dev: &str| {
        let json = format!(r#"{{"t":"link","up":{up},"dev":{}}}"#, json_str(dev));
        hub.lock().unwrap().publish("link", json);
    };
    let src = arg;
    if src == "-" {
        link(true, "stdin");
        pump(io::stdin().lock(), &hub, &mut parser);
        link(false, "stdin");
        return;
    }
    // The board re-enumerates on every flash or reset: keep reopening the port.
    let mut was_up = None;
    loop {
        let ports = if src.is_empty() { find_ports() } else { vec![src.clone()] };
        let Some(src) = ports.first().cloned() else {
            if was_up != Some(false) {
                eprintln!("csi-dash: no /dev/ttyACM* or /dev/ttyUSB* yet; plug in the board");
                link(false, "no serial port");
                was_up = Some(false);
            }
            thread::sleep(Duration::from_secs(1));
            continue;
        };
        // USB-serial-JTAG ignores baud, but the tty must not echo back into the board.
        let _ = Command::new("stty").args(["-F", &src, "raw", "-echo"]).status();
        match File::open(&src) {
            Ok(f) => {
                eprintln!("csi-dash: reading {src}");
                if ports.len() > 1 {
                    eprintln!("csi-dash: also found {}; pass the sniffer's port to pick it", ports[1..].join(", "));
                }
                link(true, &src);
                pump(f, &hub, &mut parser);
                parser = Parser::default();
                was_up = Some(true);
            }
            Err(e) if was_up != Some(false) => eprintln!("csi-dash: can't open {src}: {e}"),
            Err(_) => {}
        }
        if was_up != Some(false) {
            link(false, &src);
            was_up = Some(false);
        }
        thread::sleep(Duration::from_secs(1));
    }
}

fn serve(mut stream: TcpStream, hub: &Mutex<Hub>) -> io::Result<()> {
    let mut req = [0u8; 1024];
    let n = stream.read(&mut req)?;
    let req = String::from_utf8_lossy(&req[..n]);
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;

    if req.starts_with("GET /events ") {
        let mut hub = hub.lock().unwrap();
        let mut out = String::from(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\n\r\n",
        );
        for json in hub.sticky.values().chain(hub.sections.iter()) {
            out += &format!("data: {json}\n\n");
        }
        stream.write_all(out.as_bytes())?;
        hub.clients.push(stream);
        return Ok(());
    }
    let path = req.strip_prefix("GET ").and_then(|r| r.split(' ').next()).unwrap_or("");
    let (kind, body) = match path {
        "/" => ("text/html; charset=utf-8", PAGE.as_bytes()),
        "/display.woff2" => ("font/woff2", DISPLAY_FONT),
        "/body.woff2" => ("font/woff2", BODY_FONT),
        _ => return stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n"),
    };
    let head =
        format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n", body.len());
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)
}

fn main() {
    let src = std::env::args().nth(1).unwrap_or_default();
    let hub = Arc::new(Mutex::new(Hub::default()));

    let listener = TcpListener::bind(ADDR).unwrap_or_else(|e| panic!("can't bind {ADDR}: {e}"));
    eprintln!("csi-dash: http://{ADDR}");

    let h = hub.clone();
    thread::spawn(move || read_input(src, h));

    for stream in listener.incoming().flatten() {
        let h = hub.clone();
        thread::spawn(move || {
            let _ = serve(stream, &h);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sniffer_log() {
        let mut p = Parser::default();
        let events: Vec<_> =
            include_str!("../sample.log").lines().filter_map(|l| p.line(l, 1000)).collect();
        let kinds: Vec<_> = events.iter().map(|e| e.0).collect();
        assert_eq!(kinds, ["channel", "gain", "band", "csi", "csi", "csi", "section", "section", "section"]);
        assert_eq!(events[0].1, r#"{"t":"channel","v":7}"#);
        assert_eq!(events[1].1, r#"{"t":"gain","agc":42,"fft":3}"#);
        assert_eq!(events[2].1, r#"{"t":"band","v":[12, 14, 16]}"#);
        assert_eq!(
            events[3].1,
            r#"{"t":"csi","mac":"10:BD:A3:AD:9F:C8","rssi":-51,"k0":-1,"d":[0,0,-21,21]}"#
        );
        assert_eq!(
            events[6].1,
            r#"{"t":"section","var":0.0031,"thr":0.0016,"at":1000,"src":[{"mac":"10:BD:A3:AD:9F:C8","n":2,"rssi":-51.5},{"mac":"AA:BB:CC:DD:EE:FF","n":1,"rssi":-80.0}]}"#
        );
        // A report spliced into a CSI line still counts.
        assert_eq!(events[7].1, r#"{"t":"section","var":0.0004,"thr":0.0016,"at":1000,"src":[]}"#);
        // Sources reset per section; NaN lines and garbage are dropped.
        assert_eq!(
            events[8].1,
            r#"{"t":"section","var":0.0009,"thr":0.0016,"at":1000,"src":[]}"#
        );
    }

    #[test]
    fn decodes_c5_twelve_bit_words() {
        // (-4, 75) then (-33, 248), as little-endian 12-bit words; then padding.
        let mut raw: Vec<i8> = vec![-4, 15, 75, 0, -33, 15, -8, 0];
        raw.resize(106, 0);
        let (k0, iq) = decode_iq(&raw);
        assert_eq!(k0, 0);
        assert_eq!(iq.len(), 52);
        assert_eq!(&iq[..4], &[-4, 75, -33, 248]);
        // C6: 128 i8 values, centred.
        let (k0, iq) = decode_iq(&[1i8; 128]);
        assert_eq!((k0, iq.len()), (-32, 128));
    }

    #[test]
    fn strips_ansi() {
        assert_eq!(strip_ansi("\x1b[32mMOTION DETECTED!\x1b[0m"), "MOTION DETECTED!");
    }
}
