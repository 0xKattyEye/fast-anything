//! A small HTTP/1.1 client for one local server. A numeric address and nothing else: no name to resolve,
//! no redirect to follow, no proxy from the environment.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use serde_json::Value;

use super::scenario::{Route, Scenario};
use super::server::Live;
use crate::sha256;

const HEAD_LIMIT: u64 = 16 * 1024;

#[derive(Debug)]
enum Fault {
    /// The server may only need more time.
    Transport(String),
    Refused(String),
}

impl Fault {
    fn text(self) -> String {
        match self {
            Fault::Transport(text) | Fault::Refused(text) => text,
        }
    }
}

fn failed() -> Fault {
    Fault::Transport("HTTP exchange failed".into())
}

struct Reply {
    status: u16,
    /// Names in lower case. Repeated headers are joined.
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }
}

/// A socket that gives up at a moment in time, however the bytes dribble in.
#[derive(Debug)]
struct Timed {
    stream: TcpStream,
    until: Instant,
}

impl Read for Timed {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(into)
    }
}

/// One kept-alive connection.
#[derive(Debug, Default)]
struct Connection(Option<BufReader<Timed>>);

/// Whether a kept connection is still open and has nothing unasked for waiting.
fn idle(stream: &TcpStream) -> bool {
    let quiet =
        stream.set_nonblocking(true).is_ok() && stream.peek(&mut [0]).is_err_and(|e| e.kind() == ErrorKind::WouldBlock);
    stream.set_nonblocking(false).is_ok() && quiet
}

impl Connection {
    fn exchange(&mut self, port: u16, request: &[u8], limits: Limits) -> Result<Reply, Fault> {
        let mut reader = match self.0.take().filter(|r| r.buffer().is_empty() && idle(&r.get_ref().stream)) {
            Some(reader) => reader,
            None => {
                let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
                let wait = limits.connect.min(limits.until.saturating_duration_since(Instant::now()));
                let stream =
                    TcpStream::connect_timeout(&address, wait.max(Duration::from_millis(1))).map_err(|_| failed())?;
                stream.set_nodelay(true).map_err(|_| failed())?;
                BufReader::new(Timed { stream, until: limits.until })
            }
        };
        reader.get_mut().until = limits.until;
        let left = limits.until.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
        let stream = &mut reader.get_mut().stream;
        stream.set_write_timeout(Some(left)).map_err(|_| failed())?;
        stream.write_all(request).map_err(|_| failed())?;
        let (reply, keep) = read_reply(&mut reader, limits)?;
        if keep {
            self.0 = Some(reader);
        }
        Ok(reply)
    }
}

#[derive(Debug, Clone, Copy)]
struct Limits {
    until: Instant,
    connect: Duration,
    body: usize,
    /// The answer to HEAD announces a body and has none.
    head: bool,
}

/// One line without its end, taking at most `left` bytes.
fn line(reader: &mut impl BufRead, left: &mut u64) -> Result<String, Fault> {
    let mut bytes = Vec::new();
    let read = reader.take(*left).read_until(b'\n', &mut bytes).map_err(|_| failed())?;
    *left -= read as u64;
    if bytes.pop() != Some(b'\n') {
        return Err(failed());
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    // Header bytes are Latin-1.
    Ok(bytes.into_iter().map(char::from).collect())
}

fn read_headers(reader: &mut impl BufRead, left: &mut u64) -> Result<Vec<(String, String)>, Fault> {
    let mut headers: Vec<(String, String)> = Vec::new();
    loop {
        let text = line(reader, left)?;
        if text.is_empty() {
            return Ok(headers);
        }
        let (name, value) = text.split_once(':').ok_or_else(failed)?;
        let (name, value) = (name.to_ascii_lowercase(), value.trim_matches([' ', '\t']));
        match headers.iter_mut().find(|(key, _)| *key == name) {
            // Node keeps the first of these.
            Some(_) if matches!(name.as_str(), "content-type" | "content-length" | "location" | "etag") => {}
            Some((_, joined)) => {
                joined.push_str(if name == "set-cookie" { "\n" } else { ", " });
                joined.push_str(value);
            }
            None => headers.push((name, value.to_string())),
        }
    }
}

/// The reply, and whether the connection can carry another request.
fn read_reply(reader: &mut BufReader<Timed>, limits: Limits) -> Result<(Reply, bool), Fault> {
    let (status, old, headers) = loop {
        let mut left = HEAD_LIMIT;
        let first = line(reader, &mut left)?;
        let mut words = first.split(' ');
        let version = words.next().filter(|v| v.starts_with("HTTP/1.")).ok_or_else(failed)?;
        let status: u16 = words.next().and_then(|s| s.parse().ok()).ok_or_else(failed)?;
        let headers = read_headers(reader, &mut left)?;
        if status == 101 {
            return Err(Fault::Refused("HTTP protocol upgrades are unsupported".into()));
        }
        if status >= 200 {
            break (status, version == "HTTP/1.0", headers);
        }
    };
    let mut reply = Reply { status, headers, body: Vec::new() };
    let asked = reply.header("connection").unwrap_or_default().to_ascii_lowercase();
    let mut keep = if old { asked.contains("keep-alive") } else { !asked.contains("close") };
    let too_large = || Fault::Refused(format!("response exceeds {} bytes", limits.body));
    let chunked = reply.header("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    let length = match reply.header("content-length") {
        Some(text) => Some(text.parse::<u64>().map_err(|_| failed())?),
        None => None,
    };
    let body = &mut reply.body;
    let mut take = |reader: &mut BufReader<Timed>, size: u64| -> Result<(), Fault> {
        if size > (limits.body - body.len()) as u64 {
            return Err(too_large());
        }
        let read = reader.take(size).read_to_end(body).map_err(|_| failed())?;
        if read as u64 == size { Ok(()) } else { Err(failed()) }
    };
    if limits.head || status == 204 || status == 304 {
    } else if chunked {
        loop {
            let mut left = 1024;
            let text = line(reader, &mut left)?;
            let size = u64::from_str_radix(text.split(';').next().unwrap_or_default().trim(), 16);
            let size = size.map_err(|_| failed())?;
            if size == 0 {
                break;
            }
            take(reader, size)?;
            if !line(reader, &mut 2)?.is_empty() {
                return Err(failed());
            }
        }
        let mut left = HEAD_LIMIT;
        read_headers(reader, &mut left)?;
    } else if let Some(length) = length {
        take(reader, length)?;
    } else {
        keep = false;
        reader.take(limits.body as u64 + 1).read_to_end(body).map_err(|_| failed())?;
        if body.len() > limits.body {
            return Err(too_large());
        }
    }
    Ok((reply, keep))
}

/// The request as it goes on the wire.
fn encode(port: u16, method: &str, path: &str, route: Option<&Route>) -> Vec<u8> {
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: keep-alive\r\n");
    let mut body = None;
    if let Some(route) = route {
        for (name, value) in &route.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        if route.json.is_some() && !route.headers.keys().any(|k| k.eq_ignore_ascii_case("content-type")) {
            head.push_str("content-type: application/json\r\n");
        }
        body = route.json.as_ref().map(Value::to_string).or_else(|| route.text.clone());
    }
    if let Some(body) = &body {
        head.push_str(&format!("content-length: {}\r\n", body.len()));
    } else if matches!(method, "POST" | "PUT" | "PATCH") {
        head.push_str("content-length: 0\r\n");
    }
    head.push_str("\r\n");
    let mut bytes = head.into_bytes();
    bytes.extend(body.unwrap_or_default().into_bytes());
    bytes
}

/// JSON equality as JavaScript sees it: `1` and `1.0` are one number.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b)),
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, a)| b.get(k).is_some_and(|b| same(a, b)))
        }
        _ => a == b,
    }
}

/// Headers that say what a response means. Dates, request IDs and the like change on their own.
fn meaningful(name: &str) -> bool {
    const NAMES: [&str; 15] = [
        "cache-control",
        "vary",
        "content-disposition",
        "content-language",
        "content-range",
        "etag",
        "set-cookie",
        "allow",
        "www-authenticate",
        "x-content-type-options",
        "x-frame-options",
        "referrer-policy",
        "content-security-policy",
        "content-security-policy-report-only",
        "strict-transport-security",
    ];
    NAMES.contains(&name) || name.starts_with("access-control-") || name.starts_with("cross-origin-")
}

/// Checks a reply against the scenario and returns what two runs have to agree on.
fn check(route: &Route, reply: &Reply) -> Result<String, String> {
    let expect = &route.expect;
    if expect.status != reply.status {
        return Err(format!("expected HTTP {}, received {}", expect.status, reply.status));
    }
    if expect.headers.iter().any(|(key, value)| reply.header(&key.to_ascii_lowercase()) != Some(value)) {
        return Err("response header mismatch".into());
    }
    if expect.text.as_ref().is_some_and(|text| text.as_bytes() != reply.body) {
        return Err("text body mismatch".into());
    }
    if let Some(json) = &expect.json {
        let found: Value = serde_json::from_slice(&reply.body).map_err(|_| "invalid JSON response")?;
        if !same(&found, json) {
            return Err("JSON body mismatch".into());
        }
    }
    let hash = sha256::hex(&reply.body);
    if expect.sha256.as_ref().is_some_and(|wanted| *wanted != hash) {
        return Err("response SHA-256 mismatch".into());
    }
    let mut kept: Vec<&(String, String)> = reply.headers.iter().filter(|(name, _)| meaningful(name)).collect();
    kept.sort();
    let observed = serde_json::json!([
        reply.status,
        hash,
        reply.header("content-type"),
        reply.header("content-encoding"),
        reply.header("location"),
        kept,
    ]);
    Ok(sha256::hex(observed.to_string().as_bytes()))
}

/// The first request that did not go as the scenario says.
#[derive(Debug)]
pub(crate) struct Failure {
    pub round: usize,
    pub route: String,
    pub message: String,
    /// The same request was answered differently before.
    pub changed: bool,
}

#[derive(Debug)]
pub(crate) struct Client<'a> {
    scenario: &'a Scenario,
    port: u16,
    connections: Vec<Connection>,
    /// What each request was answered the first time.
    seen: Vec<OnceLock<String>>,
}

impl<'a> Client<'a> {
    pub fn new(scenario: &'a Scenario, port: u16) -> Client<'a> {
        Client {
            scenario,
            port,
            connections: (0..scenario.concurrency).map(|_| Connection::default()).collect(),
            seen: scenario.requests.iter().map(|_| OnceLock::new()).collect(),
        }
    }

    /// All the answers, once every request has had one.
    pub fn signature(&self) -> String {
        self.seen.iter().filter_map(|s| s.get().map(String::as_str)).collect::<Vec<_>>().join(".")
    }

    /// Asks for the `ready` path until the answer is 2xx.
    pub fn ready(&mut self, live: &Live) -> Result<()> {
        let scenario = self.scenario;
        let limit = Duration::from_millis(scenario.ready_timeout_ms);
        let until = Instant::now() + limit;
        let request = encode(self.port, "GET", &scenario.ready, None);
        let mut last = String::new();
        while Instant::now() < until {
            live.check()?;
            let limits = Limits {
                until: until.min(Instant::now() + Duration::from_millis(scenario.request_timeout_ms)),
                // Windows retries a refused connection for two seconds, and a listening local server
                // takes one at once.
                connect: Duration::from_millis(200),
                body: scenario.max_response_bytes,
                head: false,
            };
            match self.connections[0].exchange(self.port, &request, limits) {
                Ok(reply) if (200..300).contains(&reply.status) => return Ok(()),
                Ok(reply) => last = format!(" (last HTTP status {})", reply.status),
                Err(Fault::Transport(text)) => last = format!(" ({text})"),
                Err(Fault::Refused(text)) => bail!("{text}"),
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        live.check()?;
        bail!("Service readiness timed out after {} ms{last}. Check HOST, PORT and ready.", scenario.ready_timeout_ms)
    }

    /// Runs the request list `rounds` times, `concurrency` of them at once, each in order.
    /// Returns the milliseconds each request took.
    pub fn phase(&mut self, rounds: usize, live: &Live) -> Result<Vec<Vec<f64>>, Failure> {
        let (scenario, port, seen) = (self.scenario, self.port, &self.seen);
        let next = AtomicUsize::new(0);
        let stop = AtomicBool::new(false);
        let failure = Mutex::new(None);
        let times = Mutex::new(vec![Vec::new(); scenario.requests.len()]);
        let requests: Vec<Vec<u8>> =
            scenario.requests.iter().map(|r| encode(port, &r.method, &r.path, Some(r))).collect();
        std::thread::scope(|scope| {
            for connection in self.connections.iter_mut().take(rounds) {
                scope.spawn(|| {
                    loop {
                        let round = next.fetch_add(1, Ordering::Relaxed) + 1;
                        if round > rounds {
                            return;
                        }
                        for (i, route) in scenario.requests.iter().enumerate() {
                            if stop.load(Ordering::Relaxed) || live.check().is_err() {
                                return;
                            }
                            let started = Instant::now();
                            let timeout = Duration::from_millis(scenario.request_timeout_ms);
                            let limits = Limits {
                                until: started + timeout,
                                connect: timeout,
                                body: scenario.max_response_bytes,
                                head: route.method == "HEAD",
                            };
                            let answer = connection.exchange(port, &requests[i], limits);
                            let took = started.elapsed().as_secs_f64() * 1000.0;
                            let answer = answer
                                .map_err(|fault| {
                                    if started.elapsed() >= timeout {
                                        format!("request timed out after {} ms", scenario.request_timeout_ms)
                                    } else {
                                        fault.text()
                                    }
                                })
                                .and_then(|reply| check(route, &reply));
                            let (message, changed) = match answer {
                                Ok(signature) if *seen[i].get_or_init(|| signature.clone()) == signature => {
                                    times.lock().unwrap_or_else(PoisonError::into_inner)[i].push(took);
                                    continue;
                                }
                                Ok(_) => ("response changed between iterations".to_string(), true),
                                Err(message) => (message, false),
                            };
                            stop.store(true, Ordering::Relaxed);
                            failure.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert(Failure {
                                round,
                                route: route.name.clone(),
                                message,
                                changed,
                            });
                            return;
                        }
                    }
                });
            }
        });
        match failure.into_inner().unwrap_or_else(PoisonError::into_inner) {
            Some(failure) => Err(failure),
            None => Ok(times.into_inner().unwrap_or_else(PoisonError::into_inner)),
        }
    }
}
