//! Bounded HTTP ingress for signed workflow events on the local machine.

use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

const MAX_HEADER_BYTES: usize = 8 * 1024;
const MAX_BODY_BYTES: usize = 512 * 1024;
const MAX_CLOCK_SKEW_SECS: u64 = 300;
const READ_TIME: Duration = Duration::from_secs(3);
pub(crate) const ROUTE_PATH: &str = "/v1/webhooks/";

pub(crate) struct Delivery {
    pub route: String,
    pub id: String,
    pub timestamp: String,
    pub signature: String,
    pub body: Vec<u8>,
}

pub(crate) struct Listener {
    pub port: u16,
    stop: Arc<AtomicBool>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(
            &(Ipv4Addr::LOCALHOST, self.port).into(),
            Duration::from_millis(100),
        );
    }
}

pub(crate) fn listen(
    port: u16,
    receive: impl Fn(Delivery) -> u16 + Send + 'static,
) -> io::Result<Listener> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    let port = listener.local_addr()?.port();
    let authority = format!("127.0.0.1:{port}");
    let stop = Arc::new(AtomicBool::new(false));
    let cancelled = stop.clone();
    std::thread::Builder::new()
        .name("workflow-webhooks".into())
        .spawn(move || {
            for stream in listener.incoming() {
                if cancelled.load(Ordering::Acquire) {
                    break;
                }
                let Ok(mut stream) = stream else { continue };
                let result =
                    read_request(&mut stream, &authority).map_or_else(|status| status, &receive);
                let _ = respond(&mut stream, result);
            }
        })?;
    Ok(Listener { port, stop })
}

fn timed_read(stream: &mut TcpStream, buffer: &mut [u8], deadline: Instant) -> Result<usize, u16> {
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .filter(|time| !time.is_zero())
        .ok_or(408u16)?;
    stream
        .set_read_timeout(Some(remaining))
        .map_err(|_| 400u16)?;
    stream.read(buffer).map_err(|error| match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => 408,
        _ => 400,
    })
}

fn header<'a>(headers: &'a [httparse::Header<'_>], name: &str) -> Result<Option<&'a str>, u16> {
    let mut values = headers
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case(name));
    let value = values.next();
    if values.next().is_some() {
        return Err(400);
    }
    value
        .map(|header| std::str::from_utf8(header.value.trim_ascii()).map_err(|_| 400u16))
        .transpose()
}

fn read_request(stream: &mut TcpStream, authority: &str) -> Result<Delivery, u16> {
    let deadline = Instant::now() + READ_TIME;
    let mut buffer = [0; 4096];
    let mut head = Vec::new();
    let end = loop {
        let read = timed_read(stream, &mut buffer, deadline)?;
        if read == 0 {
            return Err(400);
        }
        let start = head.len().saturating_sub(3);
        head.extend_from_slice(&buffer[..read]);
        if let Some(offset) = head[start..]
            .windows(4)
            .position(|bytes| bytes == b"\r\n\r\n")
        {
            let end = start + offset + 4;
            if end > MAX_HEADER_BYTES {
                return Err(431);
            }
            break end;
        }
        if head.len() >= MAX_HEADER_BYTES {
            return Err(431);
        }
    };
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut parsed = httparse::Request::new(&mut headers);
    if !matches!(parsed.parse(&head[..end]), Ok(httparse::Status::Complete(n)) if n == end) {
        return Err(400);
    }
    if parsed.version != Some(1)
        || header(parsed.headers, "host")? != Some(authority)
        || header(parsed.headers, "transfer-encoding")?.is_some()
        || header(parsed.headers, "expect")?.is_some()
    {
        return Err(400);
    }
    if parsed.method != Some("POST") {
        return Err(405);
    }
    let route = parsed
        .path
        .and_then(|path| path.strip_prefix(ROUTE_PATH))
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
        .ok_or(404u16)?
        .to_owned();
    let required = |name| {
        header(parsed.headers, name)?
            .map(str::to_owned)
            .ok_or(400u16)
    };
    let size = required("content-length")?;
    if size.is_empty() || !size.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(400);
    }
    let size = size.parse::<usize>().map_err(|_| 413u16)?;
    if size > MAX_BODY_BYTES {
        return Err(413);
    }
    let id = required("x-openbot-delivery-id")?;
    let timestamp = required("x-openbot-timestamp")?;
    let signature = required("x-openbot-signature")?;
    let mut body = head.split_off(end);
    if body.len() > size {
        return Err(400);
    }
    while body.len() < size {
        let remaining = (size - body.len()).min(buffer.len());
        let read = timed_read(stream, &mut buffer[..remaining], deadline)?;
        if read == 0 {
            return Err(400);
        }
        body.extend_from_slice(&buffer[..read]);
    }
    Ok(Delivery {
        route,
        id,
        timestamp,
        signature,
        body,
    })
}

fn respond(stream: &mut TcpStream, status: u16) -> io::Result<()> {
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        _ => "Service Unavailable",
    };
    stream.set_write_timeout(Some(READ_TIME))?;
    write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nConnection: close\r\nContent-Length: 0\r\nCache-Control: no-store\r\n\r\n"
    )
}

fn digest(secret: &str, delivery: &Delivery) -> Hmac<Sha256> {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(delivery.timestamp.as_bytes());
    mac.update(b".");
    mac.update(delivery.id.as_bytes());
    mac.update(b".");
    mac.update(&delivery.body);
    mac
}

pub(crate) fn authentic(secret: &str, delivery: &Delivery, now: u64) -> bool {
    if delivery.body.len() > MAX_BODY_BYTES {
        return false;
    }
    let timestamp = &delivery.timestamp;
    let valid_time = !timestamp.is_empty()
        && timestamp.len() <= 12
        && timestamp.bytes().all(|byte| byte.is_ascii_digit())
        && timestamp
            .parse::<u64>()
            .is_ok_and(|time| time.abs_diff(now) <= MAX_CLOCK_SKEW_SECS);
    let id = delivery.id.as_bytes();
    if !valid_time
        || id.len() > 256
        || !id.first().is_some_and(u8::is_ascii_alphanumeric)
        || !id
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'.' | b'_' | b':' | b'-'))
    {
        return false;
    }
    let signature = delivery.signature.as_bytes();
    if signature.len() != 71 || !signature[..7].eq_ignore_ascii_case(b"sha256=") {
        return false;
    }
    let mut candidate = [0; 32];
    for (pair, byte) in signature[7..].chunks_exact(2).zip(&mut candidate) {
        let nibble = |digit: u8| match digit {
            b'0'..=b'9' => Some(digit - b'0'),
            b'a'..=b'f' => Some(digit - b'a' + 10),
            b'A'..=b'F' => Some(digit - b'A' + 10),
            _ => None,
        };
        let (Some(hi), Some(lo)) = (nibble(pair[0]), nibble(pair[1])) else {
            return false;
        };
        *byte = (hi << 4) | lo;
    }
    digest(secret, delivery).verify_slice(&candidate).is_ok()
}

#[cfg(test)]
#[test]
fn signature_matches_the_openbot_message_layout() {
    let mut delivery = Delivery {
        route: "fixture".into(),
        id: "fixture-1".into(),
        timestamp: "1767225600".into(),
        signature: "sha256=6e694d2843857972881e43c78a3b2fd7ca60d7dcfa28a8e7464b3517b6507c8e".into(),
        body: br#"{"type":"fixture.created"}"#.to_vec(),
    };
    // Base64 of the synthetic 32-byte sequence 0, 1, ... 31.
    let key = "whsec_AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
    assert!(authentic(key, &delivery, 1_767_225_600));
    delivery.body.push(b' ');
    assert!(!authentic(key, &delivery, 1_767_225_600));
}

#[cfg(all(test, windows))]
pub(crate) fn sign(secret: &str, delivery: &Delivery) -> String {
    format!(
        "sha256={:x}",
        digest(secret, delivery).finalize().into_bytes()
    )
}
