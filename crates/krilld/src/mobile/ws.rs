//! 제한된 RFC 6455 서버: 클라이언트 마스킹 필수, 확장·fragmentation 거부, 길이 검사 후 할당.
use super::e2ee::{MAX_PLAINTEXT, invalid};
use ring::digest;
use std::io::{self, Read, Write};
use std::net::TcpStream;

pub const BINARY: u8 = 2;
pub const TEXT: u8 = 1;

pub fn base64(bytes: &[u8], url: bool) -> String {
    let alphabet = if url {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
    } else {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
    };
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let a = u32::from(*chunk.first().unwrap_or(&0));
        let b = u32::from(*chunk.get(1).unwrap_or(&0));
        let c = u32::from(*chunk.get(2).unwrap_or(&0));
        let value = (a << 16) | (b << 8) | c;
        let n = chunk.len().saturating_add(1);
        for shift in [18, 12, 6, 0].into_iter().take(n) {
            out.push(char::from(
                *alphabet
                    .get(usize::try_from((value >> shift) & 63).unwrap_or(0))
                    .unwrap_or(&b'?'),
            ));
        }
        if !url {
            for _ in n..4 {
                out.push('=');
            }
        }
    }
    out
}

/// 요청 하나만 읽는다. body·pipelining은 처리하지 않는다. 정적 에셋은 MK-125가 이 라우터에 등록한다.
#[cfg(test)]
pub fn upgrade(stream: &mut TcpStream, allowed_origin: Option<&str>) -> io::Result<bool> {
    let origins: Vec<&str> = allowed_origin.into_iter().collect();
    upgrade_with_origins(stream, &origins)
}

/// Reads HTTP upgrade headers up to `\r\n\r\n` using `peek` + `read_exact` (typically 2 syscalls
/// instead of ~600 1-byte reads) while leaving any pipelined post-header WebSocket frame bytes
/// untouched in the TCP receive buffer.
fn read_http_header(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    const MAX_HEADER: usize = 8192;
    let mut bytes = Vec::with_capacity(512);
    let mut buf = [0u8; 2048];
    loop {
        let remaining = MAX_HEADER.saturating_sub(bytes.len());
        if remaining == 0 {
            return Err(invalid());
        }
        let max_peek = remaining.min(buf.len());
        let peek_slice = buf.get_mut(..max_peek).ok_or_else(invalid)?;
        let n = loop {
            match stream.peek(peek_slice) {
                Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof")),
                Ok(n) => break n,
                Err(ref e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        };
        let peeked = peek_slice.get(..n).ok_or_else(invalid)?;
        let overlap = bytes.len().min(3);
        let prev_len = bytes.len();
        bytes.extend_from_slice(peeked);
        let search_start = prev_len.saturating_sub(overlap);
        let found_end = bytes
            .get(search_start..)
            .and_then(|window| window.windows(4).position(|w| w == b"\r\n\r\n"))
            .map(|pos| search_start + pos + 4);
        if let Some(total_len) = found_end {
            let consume = total_len.saturating_sub(prev_len);
            bytes.truncate(total_len);
            let discard = buf.get_mut(..consume).ok_or_else(invalid)?;
            stream.read_exact(discard)?;
            return Ok(bytes);
        }
        let discard = buf.get_mut(..n).ok_or_else(invalid)?;
        stream.read_exact(discard)?;
    }
}

fn xor_mask_in_place(data: &mut [u8], mask: [u8; 4]) {
    let mask64 = u64::from_ne_bytes([
        mask[0], mask[1], mask[2], mask[3], mask[0], mask[1], mask[2], mask[3],
    ]);
    let (chunks, remainder) = data.as_chunks_mut::<8>();
    for chunk in chunks {
        let xored = u64::from_ne_bytes(*chunk) ^ mask64;
        *chunk = xored.to_ne_bytes();
    }
    for (byte, key) in remainder.iter_mut().zip(mask.into_iter().cycle()) {
        *byte ^= key;
    }
}

/// 여러 허용 Origin(예: 고정 Pages 출처 + 활성 Tailscale Serve 출처)을 받아 WebSocket 업그레이드한다.
pub fn upgrade_with_origins(stream: &mut TcpStream, allowed_origins: &[&str]) -> io::Result<bool> {
    let bytes = read_http_header(stream)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| invalid())?;
    let mut lines = text.split("\r\n");
    let mut request = lines.next().ok_or_else(invalid)?.split_whitespace();
    if request.next() != Some("GET") {
        stream
            .write_all(
                b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .ok();
        return Err(invalid());
    }
    let target = request.next().ok_or_else(invalid)?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if request.next() != Some("HTTP/1.1") || request.next().is_some() {
        stream
            .write_all(
                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .ok();
        return Err(invalid());
    }
    let mut headers: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for line in lines.filter(|s| !s.is_empty()) {
        let (name, value) = line.split_once(':').ok_or_else(invalid)?;
        let key = name.trim().to_ascii_lowercase();
        let val = value.trim();
        let singleton = matches!(
            key.as_str(),
            "host"
                | "origin"
                | "sec-websocket-key"
                | "sec-websocket-version"
                | "upgrade"
                | "content-length"
                | "transfer-encoding"
        );
        if let Some(existing) = headers.get_mut(&key) {
            if singleton {
                stream
                    .write_all(
                        b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .ok();
                return Err(invalid());
            }
            // RFC 9110 §5.3: reverse proxies (including tailscale serve) and browsers may repeat
            // list-valued headers such as X-Forwarded-For, Via, Connection, Accept-Encoding, Cookie.
            let sep = if key == "cookie" { "; " } else { ", " };
            existing.push_str(sep);
            existing.push_str(val);
        } else {
            headers.insert(key, val.to_owned());
        }
    }
    if path != "/ws" {
        let gzip = headers
            .get("accept-encoding")
            .is_some_and(|v| v.split(',').any(|part| part.trim() == "gzip"));
        super::pwa::serve_request(stream, path, query, gzip)?;
        return Ok(false);
    }
    // UI asset hashes do not define wire compatibility. Saved older PWAs must
    // reach E2EE authentication and the daemon's protocol negotiation.
    let mut versions = query
        .split('&')
        .filter_map(|part| part.split_once('='))
        .filter_map(|(name, value)| (name == "v").then_some(value));
    if versions.next().is_some_and(|value| {
        value.len() != 16
            || !value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || versions.next().is_some()
    }) {
        stream.write_all(
            b"HTTP/1.1 409 Conflict\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )?;
        return Ok(false);
    }
    if !headers
        .get("upgrade")
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
        || !headers.get("connection").is_some_and(|v| {
            v.split(',')
                .any(|s| s.trim().eq_ignore_ascii_case("upgrade"))
        })
        || headers.get("sec-websocket-version").map(String::as_str) != Some("13")
    {
        stream
            .write_all(
                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .ok();
        return Err(invalid());
    }
    let host = headers.get("host").ok_or_else(invalid)?;
    if let Some(origin) = headers.get("origin")
        && !allowed_origins.iter().any(|allowed| *allowed == origin)
        && *origin != format!("http://{host}")
        && *origin != format!("https://{host}")
    {
        stream
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .ok();
        return Err(invalid());
    }
    let key = headers.get("sec-websocket-key").ok_or_else(invalid)?;
    if key.len() != 24
        || !key.ends_with("==")
        || !key
            .bytes()
            .take(22)
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
    {
        stream
            .write_all(
                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .ok();
        return Err(invalid());
    }
    let challenge = format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let accept = base64(
        digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, challenge.as_bytes()).as_ref(),
        false,
    );
    // `write!` on an unbuffered socket sends one segment per format fragment.
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nCache-Control: no-store\r\n\r\n"
    );
    stream.write_all(response.as_bytes())?;
    Ok(true)
}

/// TCP keepalive를 활성화해 NAT 매핑 만료·침묵 단절을 커널 수준에서 빠르게 감지한다.
pub fn set_tcp_keepalive(stream: &TcpStream) {
    use rustix::net::sockopt;
    sockopt::set_socket_keepalive(stream, true).ok();
    #[cfg(unix)]
    {
        use std::time::Duration;
        sockopt::set_tcp_keepidle(stream, Duration::from_secs(20)).ok();
        sockopt::set_tcp_keepintvl(stream, Duration::from_secs(5)).ok();
        sockopt::set_tcp_keepcnt(stream, 3).ok();
    }
}

#[cfg(test)]
pub fn read(stream: &mut impl Read) -> io::Result<(u8, Vec<u8>)> {
    read_limited(stream, MAX_PLAINTEXT.saturating_add(24))
}

pub fn read_with_ping(
    stream: &mut impl Read,
    mut on_ping: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<(u8, Vec<u8>)> {
    read_limited_with_ping(stream, MAX_PLAINTEXT.saturating_add(24), &mut on_ping)
}

pub fn read_limited(stream: &mut impl Read, limit: usize) -> io::Result<(u8, Vec<u8>)> {
    read_limited_with_ping(stream, limit, &mut |_| Ok(()))
}

fn read_limited_with_ping(
    stream: &mut impl Read,
    limit: usize,
    on_ping: &mut impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<(u8, Vec<u8>)> {
    const MAX_FRAGMENTS: usize = 64;
    let read_frame = |stream: &mut dyn Read, max_len: usize| -> io::Result<(bool, u8, Vec<u8>)> {
        let mut header = [0; 2];
        stream.read_exact(&mut header)?;
        let [flags, length] = header;
        // Reject RSV bits and unmasked client frames.
        if flags & 0x70 != 0 || length & 0x80 == 0 {
            return Err(invalid());
        }
        let fin = flags & 0x80 != 0;
        let opcode = flags & 0x0f;
        if opcode >= 8 && !fin {
            return Err(invalid());
        }
        let small = length & 0x7f;
        let len = match small {
            126 => {
                let mut b = [0; 2];
                stream.read_exact(&mut b)?;
                let n = u64::from(u16::from_be_bytes(b));
                if n < 126 {
                    return Err(invalid());
                }
                n
            }
            127 => {
                let mut b = [0; 8];
                stream.read_exact(&mut b)?;
                let n = u64::from_be_bytes(b);
                if n < 65_536 {
                    return Err(invalid());
                }
                n
            }
            n => u64::from(n),
        };
        let len = usize::try_from(len).map_err(|_| invalid())?;
        if len > max_len || (opcode >= 8 && len > 125) || (opcode == TEXT && len > 4096) {
            return Err(invalid());
        }
        let mut mask = [0; 4];
        stream.read_exact(&mut mask)?;
        let mut body = vec![0; len];
        stream.read_exact(&mut body)?;
        xor_mask_in_place(&mut body, mask);
        Ok((fin, opcode, body))
    };

    let (mut fin, opcode, mut body) = read_frame(stream, limit)?;
    if ![TEXT, BINARY, 8, 9, 10].contains(&opcode) {
        return Err(invalid());
    }
    if !fin {
        // Only BINARY data frames may be fragmented (browsers split >128 KiB binary messages).
        if opcode != BINARY {
            return Err(invalid());
        }
        let mut fragments = 1usize;
        while !fin {
            let remaining = limit.saturating_sub(body.len());
            let (next_fin, next_op, chunk) = read_frame(stream, remaining.max(125))?;
            // RFC 6455 §5.4: 제어 프레임은 분할 메시지 중간에 끼어들 수 있다.
            match next_op {
                8 => return Ok((8, chunk)),
                9 => on_ping(&chunk)?,
                10 => {}
                0 => {
                    if chunk.len() > remaining {
                        return Err(invalid());
                    }
                    fragments = fragments.saturating_add(1);
                    if fragments > MAX_FRAGMENTS {
                        return Err(invalid());
                    }
                    body.extend_from_slice(&chunk);
                    fin = next_fin;
                }
                _ => return Err(invalid()),
            }
        }
    }
    if opcode == TEXT && std::str::from_utf8(&body).is_err() {
        return Err(invalid());
    }
    Ok((opcode, body))
}
/// 헤더와 본문을 한 버퍼로 모아 한 번에 쓴다(`TCP_NODELAY`라 나눠 쓰면 세그먼트가 갈린다).
pub fn write(stream: &mut impl Write, opcode: u8, body: &[u8]) -> io::Result<()> {
    let n = body.len();
    let mut frame = Vec::with_capacity(n.saturating_add(10));
    frame.push(0x80 | opcode);
    if n < 126 {
        frame.push(u8::try_from(n).map_err(|_| invalid())?);
    } else if n <= 65_535 {
        frame.push(126);
        frame.extend(u16::try_from(n).map_err(|_| invalid())?.to_be_bytes());
    } else {
        frame.push(127);
        frame.extend(u64::try_from(n).map_err(|_| invalid())?.to_be_bytes());
    }
    frame.extend_from_slice(body);
    stream.write_all(&frame)
}

/// 클라이언트 → 서버 RFC 6455 마스킹 프레임을 인코딩한다(DO 릴레이 호스트 연결용).
pub fn encode_masked(opcode: u8, body: &[u8], mask: [u8; 4]) -> io::Result<Vec<u8>> {
    let n = body.len();
    let mut frame = Vec::with_capacity(n.saturating_add(14));
    frame.push(0x80 | opcode);
    if n < 126 {
        frame.push(0x80 | u8::try_from(n).map_err(|_| invalid())?);
    } else if n <= 65_535 {
        frame.push(0x80 | 0x7e);
        frame.extend(u16::try_from(n).map_err(|_| invalid())?.to_be_bytes());
    } else {
        frame.push(0x80 | 0x7f);
        frame.extend(u64::try_from(n).map_err(|_| invalid())?.to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    let payload_start = frame.len();
    frame.extend_from_slice(body);
    if let Some(payload) = frame.get_mut(payload_start..) {
        xor_mask_in_place(payload, mask);
    }
    Ok(frame)
}

/// DO 릴레이 서버 → 클라이언트 비마스킹 프레임을 누적 버퍼에서 비차단으로 하나 꺼낸다.
/// RFC 6455 §5.4 분할 BINARY 프레임과 중간 삽입 제어 프레임(Ping/Pong/Close)을 상태 기반으로 조립한다.
#[derive(Debug, Default)]
pub struct UnmaskedDecoder {
    fragmented: Option<Vec<u8>>,
    fragments: usize,
}

impl UnmaskedDecoder {
    pub fn in_progress(&self) -> bool {
        self.fragmented.is_some()
    }
    pub fn decode(&mut self, buf: &mut Vec<u8>, limit: usize) -> io::Result<Option<(u8, Vec<u8>)>> {
        const MAX_FRAGMENTS: usize = 64;
        loop {
            let (Some(&flags), Some(&length)) = (buf.first(), buf.get(1)) else {
                return Ok(None);
            };
            if flags & 0x70 != 0 || length & 0x80 != 0 {
                return Err(invalid());
            }
            let fin = flags & 0x80 != 0;
            let opcode = flags & 0x0f;
            if ![0, TEXT, BINARY, 8, 9, 10].contains(&opcode) {
                return Err(invalid());
            }
            if opcode >= 8 && !fin {
                return Err(invalid());
            }
            let small = length & 0x7f;
            let (header_len, len) = match small {
                126 => {
                    let Some(slice) = buf.get(2..4) else {
                        return Ok(None);
                    };
                    let b: [u8; 2] = slice.try_into().map_err(|_| invalid())?;
                    let n = usize::from(u16::from_be_bytes(b));
                    if n < 126 {
                        return Err(invalid());
                    }
                    (4_usize, n)
                }
                127 => {
                    let Some(slice) = buf.get(2..10) else {
                        return Ok(None);
                    };
                    let b: [u8; 8] = slice.try_into().map_err(|_| invalid())?;
                    let n = usize::try_from(u64::from_be_bytes(b)).map_err(|_| invalid())?;
                    if n < 65_536 {
                        return Err(invalid());
                    }
                    (10_usize, n)
                }
                n => (2_usize, usize::from(n)),
            };
            if len > limit || (opcode >= 8 && len > 125) || (opcode == TEXT && len > 4096) {
                return Err(invalid());
            }
            if opcode == 0 {
                let Some(accum) = self.fragmented.as_ref() else {
                    return Err(invalid());
                };
                if accum.len().checked_add(len).is_none_or(|n| n > limit) {
                    return Err(invalid());
                }
            } else if (opcode < 8 && self.fragmented.is_some()) || (opcode == TEXT && !fin) {
                return Err(invalid());
            }
            let total = header_len.checked_add(len).ok_or_else(invalid)?;
            if buf.len() < total {
                return Ok(None);
            }
            let body = buf.get(header_len..total).ok_or_else(invalid)?.to_vec();
            buf.drain(..total);
            if opcode >= 8 {
                return Ok(Some((opcode, body)));
            }
            if opcode == TEXT {
                if std::str::from_utf8(&body).is_err() {
                    return Err(invalid());
                }
                return Ok(Some((TEXT, body)));
            }
            if opcode == BINARY {
                if fin {
                    return Ok(Some((BINARY, body)));
                }
                self.fragmented = Some(body);
                self.fragments = 1;
                continue;
            }
            // Continuation frame (`opcode == 0`).
            self.fragments = self.fragments.saturating_add(1);
            if self.fragments > MAX_FRAGMENTS {
                return Err(invalid());
            }
            let Some(accum) = self.fragmented.as_mut() else {
                return Err(invalid());
            };
            accum.extend_from_slice(&body);
            if fin {
                self.fragments = 0;
                return Ok(self.fragmented.take().map(|full| (BINARY, full)));
            }
        }
    }
}

/// 단일 완결 비마스킹 프레임 디코더(기존 호출자·테스트 호환).
#[cfg(test)]
pub fn try_decode_unmasked(buf: &mut Vec<u8>, limit: usize) -> io::Result<Option<(u8, Vec<u8>)>> {
    UnmaskedDecoder::default().decode(buf, limit)
}

/// DO 릴레이(`GET /r/<rid>...`)로 아웃바운드 WebSocket 클라이언트 핸드셰이크를 수행한다.
pub fn connect_client(
    stream: &mut (impl Read + Write),
    host: &str,
    path: &str,
    bearer: &str,
    session: &str,
) -> io::Result<()> {
    if session.is_empty() || !session.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let raw_nonce = super::e2ee::random()?;
    let sec_key = base64(raw_nonce.get(..16).ok_or_else(invalid)?, false);
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {sec_key}\r\nAuthorization: Bearer {bearer}\r\nx-krill-session: {session}\r\n\r\n"
    )?;
    stream.flush()?;
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        if bytes.len() >= 8192 {
            return Err(invalid());
        }
        let mut byte = [0];
        stream.read_exact(&mut byte)?;
        bytes.extend(byte);
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| invalid())?;
    let mut lines = text.split("\r\n");
    let status = lines.next().ok_or_else(invalid)?;
    if !status.starts_with("HTTP/1.1 101") {
        let code = status
            .split_whitespace()
            .nth(1)
            .filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_digit()))
            .unwrap_or("unknown");
        tracing::warn!(http_status = code, "mobile relay upgrade rejected");
        let is_transient_http = code
            .parse::<u16>()
            .is_ok_and(|n| n == 429 || (500..=599).contains(&n));
        return Err(io::Error::new(
            // Only 401 means the sign-in is invalid. The relay answers 403 for an origin, account or
            // host-key mismatch, and a proxy can answer 403 for a temporary block. 429/5xx are
            // transient edge/origin failures that should retry smoothly before failing QR mint.
            if status.starts_with("HTTP/1.1 401") {
                io::ErrorKind::PermissionDenied
            } else if is_transient_http {
                io::ErrorKind::Other
            } else {
                io::ErrorKind::ConnectionRefused
            },
            format!("relay upgrade failed (HTTP {code})"),
        ));
    }
    let mut headers = std::collections::HashMap::new();
    for line in lines.filter(|s| !s.is_empty()) {
        let (name, value) = line.split_once(':').ok_or_else(invalid)?;
        headers.insert(name.to_ascii_lowercase(), value.trim());
    }
    let challenge = format!("{sec_key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let expected_accept = base64(
        digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, challenge.as_bytes()).as_ref(),
        false,
    );
    if !headers
        .get("upgrade")
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
        || headers.get("sec-websocket-accept") != Some(&expected_accept.as_str())
    {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rfc_accept_and_base64_vectors() {
        assert_eq!(
            base64(
                digest::digest(
                    &digest::SHA1_FOR_LEGACY_USE_ONLY,
                    b"dGhlIHNhbXBsZSBub25jZQ==258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
                )
                .as_ref(),
                false
            ),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
        assert_eq!(base64(&[255, 255, 255], true), "____");
        assert_eq!(base64(b"f", false), "Zg==");
        assert_eq!(base64(b"fo", false), "Zm8=");
    }
    #[test]
    fn rejects_unmasked_fragmented_and_oversized_frames() {
        for b in [
            vec![0x82, 1, 0],
            vec![0x02, 0x80, 0, 0, 0, 0],
            vec![0x82, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
        ] {
            assert!(read(&mut b.as_slice()).is_err());
        }
        assert_eq!(
            read(&mut [0x82, 0x82, 1, 2, 3, 4, b'a' ^ 1, b'b' ^ 2].as_slice()).unwrap(),
            (BINARY, b"ab".to_vec())
        );
        // Valid 2-fragment masked BINARY message (e.g. Chromium splitting >128 KiB payloads) reassembles.
        let mut fragmented = vec![0x02, 0x82, 1, 2, 3, 4, b'a' ^ 1, b'b' ^ 2];
        fragmented.extend_from_slice(&[0x80, 0x82, 5, 6, 7, 8, b'c' ^ 5, b'd' ^ 6]);
        assert_eq!(
            read(&mut fragmented.as_slice()).unwrap(),
            (BINARY, b"abcd".to_vec())
        );
    }
    #[test]
    fn masked_encode_and_unmasked_sans_io_decode_roundtrip() {
        for len in [0, 5, 125, 126, 1024] {
            let payload: Vec<u8> = (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect();
            let masked = encode_masked(BINARY, &payload, [11, 22, 33, 44]).unwrap();
            assert_eq!(
                read(&mut masked.as_slice()).unwrap(),
                (BINARY, payload.clone())
            );
            let mut unmasked = Vec::new();
            write(&mut unmasked, BINARY, &payload).unwrap();
            let mut partial = unmasked.get(..1).unwrap().to_vec();
            assert!(try_decode_unmasked(&mut partial, 4096).unwrap().is_none());
            assert_eq!(partial.len(), 1);
            assert_eq!(
                try_decode_unmasked(&mut unmasked, 4096).unwrap(),
                Some((BINARY, payload))
            );
            assert!(unmasked.is_empty());
        }
    }
    fn handshake(origin: &str, allowed: Option<&str>, query: &str) -> (io::Result<bool>, String) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        write!(client, "GET /ws{query} HTTP/1.1\r\nHost: tunnel.test\r\nOrigin: {origin}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n").unwrap();
        let result = upgrade(&mut server, allowed);
        drop(server);
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        (result, response)
    }
    #[test]
    fn fixed_origin_is_opt_in_and_same_origin_is_preserved() {
        let origin = "https://krill-mobile.pages.dev";
        assert!(handshake(origin, None, "").0.is_err());
        assert!(handshake("https://evil.test", Some(origin), "").0.is_err());
        assert!(
            handshake(&format!("{origin}.evil.test"), Some(origin), "")
                .0
                .is_err()
        );
        for own in ["http://tunnel.test", "https://tunnel.test"] {
            assert!(handshake(own, None, "").0.unwrap());
        }
        let (result, response) = handshake(
            origin,
            Some(origin),
            &format!("?v={}", super::super::pwa::asset_hash()),
        );
        assert!(result.unwrap());
        assert!(response.starts_with("HTTP/1.1 101"));
    }
    #[test]
    fn malformed_asset_version_returns_empty_409() {
        for query in ["?v=old", "?other=1&v=", "?v=old&v=older"] {
            let (result, response) = handshake("https://tunnel.test", None, query);
            assert!(!result.unwrap());
            assert_eq!(
                response,
                "HTTP/1.1 409 Conflict\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        }
        assert!(
            handshake("https://tunnel.test", None, "?other=1")
                .0
                .unwrap()
        );
    }
    #[test]
    fn older_valid_asset_version_reaches_protocol_negotiation() {
        let (result, response) = handshake(
            "https://krill-mobile.pages.dev",
            Some("https://krill-mobile.pages.dev"),
            "?v=fedcba9876543210",
        );
        assert!(result.unwrap());
        assert!(response.starts_with("HTTP/1.1 101"));
    }
    #[test]
    fn duplicate_proxy_headers_are_merged_and_dual_tailscale_origin_is_allowed() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        write!(
            client,
            "GET /ws HTTP/1.1\r\n\
             Host: 127.0.0.1:53538\r\n\
             Origin: https://macstudio.tail187d9d.ts.net:18449\r\n\
             Upgrade: websocket\r\n\
             Connection: keep-alive\r\n\
             Connection: Upgrade\r\n\
             X-Forwarded-For: 100.67.157.64\r\n\
             X-Forwarded-For: 100.98.104.78\r\n\
             Cookie: a=1\r\n\
             Cookie: b=2\r\n\
             Sec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
        )
        .unwrap();
        let result = upgrade_with_origins(
            &mut server,
            &[
                "https://krill-mobile.pages.dev",
                "https://macstudio.tail187d9d.ts.net:18449",
            ],
        );
        drop(server);
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        assert!(result.unwrap(), "proxied Tailscale upgrade must succeed");
        assert!(response.starts_with("HTTP/1.1 101"));

        // Duplicate singleton header (Host) returns HTTP 400 instead of abrupt TCP RST.
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        write!(
            client,
            "GET /ws HTTP/1.1\r\nHost: a\r\nHost: b\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
        )
        .unwrap();
        assert!(upgrade(&mut server, None).is_err());
        drop(server);
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 400"));

        // Disallowed origin returns HTTP 403.
        let (res, resp) = handshake(
            "https://evil.test",
            Some("https://krill-mobile.pages.dev"),
            "",
        );
        assert!(res.is_err());
        assert!(resp.starts_with("HTTP/1.1 403"));
    }
    #[test]
    fn unmasked_decoder_reassembles_fragmented_binary_with_interleaved_controls() {
        fn unmasked(fin: bool, opcode: u8, body: &[u8]) -> Vec<u8> {
            let mut out = vec![if fin { 0x80 } else { 0x00 } | opcode];
            assert!(body.len() < 126);
            out.push(u8::try_from(body.len()).unwrap());
            out.extend_from_slice(body);
            out
        }
        let mut buf = Vec::new();
        buf.extend(unmasked(false, BINARY, b"hello "));
        buf.extend(unmasked(true, 9, b"ping"));
        buf.extend(unmasked(false, 0, b"frag "));
        buf.extend(unmasked(true, 10, b"pong"));
        buf.extend(unmasked(true, 0, b"world"));

        let mut dec = UnmaskedDecoder::default();
        assert!(!dec.in_progress());
        let first = dec.decode(&mut buf, 1024).unwrap().unwrap();
        assert_eq!(first, (9, b"ping".to_vec()));
        assert!(dec.in_progress());
        let second = dec.decode(&mut buf, 1024).unwrap().unwrap();
        assert_eq!(second, (10, b"pong".to_vec()));
        assert!(dec.in_progress());
        let third = dec.decode(&mut buf, 1024).unwrap().unwrap();
        assert_eq!(third, (BINARY, b"hello frag world".to_vec()));
        assert!(!dec.in_progress());
        assert!(buf.is_empty());

        // Reject orphan continuation, fragmented control, and oversized fragmented binary.
        let mut orphan = unmasked(true, 0, b"x");
        assert!(
            UnmaskedDecoder::default()
                .decode(&mut orphan, 1024)
                .is_err()
        );
        let mut frag_ping = unmasked(false, 9, b"x");
        assert!(
            UnmaskedDecoder::default()
                .decode(&mut frag_ping, 1024)
                .is_err()
        );
        let mut too_big = unmasked(false, BINARY, b"12345");
        too_big.extend(unmasked(true, 0, b"67890"));
        assert!(UnmaskedDecoder::default().decode(&mut too_big, 8).is_err());
    }
    #[test]
    fn read_with_ping_handles_interleaved_controls_inside_fragmented_binary() {
        fn masked(fin: bool, opcode: u8, body: &[u8]) -> Vec<u8> {
            let mask = [0x12_u8, 0x34, 0x56, 0x78];
            let mut out = vec![if fin { 0x80 } else { 0x00 } | opcode];
            assert!(body.len() < 126);
            out.push(0x80 | u8::try_from(body.len()).unwrap());
            out.extend_from_slice(&mask);
            for (b, k) in body.iter().zip(mask.into_iter().cycle()) {
                out.push(b ^ k);
            }
            out
        }
        let mut wire = Vec::new();
        wire.extend(masked(false, BINARY, b"part1-"));
        wire.extend(masked(true, 9, b"hb"));
        wire.extend(masked(true, 10, b"ack"));
        wire.extend(masked(true, 0, b"part2"));
        let mut pings = Vec::new();
        let (op, body) = read_with_ping(&mut wire.as_slice(), |payload| {
            pings.push(payload.to_vec());
            Ok(())
        })
        .unwrap();
        assert_eq!(op, BINARY);
        assert_eq!(body, b"part1-part2");
        assert_eq!(pings, vec![b"hb".to_vec()]);

        // Fragmented Ping control frame violates RFC 6455 and must be rejected.
        let bad = masked(false, 9, b"bad");
        assert!(read_with_ping(&mut bad.as_slice(), |_| Ok(())).is_err());
    }
    #[test]
    fn buffered_http_upgrade_handles_split_terminator_and_preserves_pipelined_ws_frame() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let payload = b"pipelined-ws-payload-0123456789abcdef";
        let masked_frame = encode_masked(BINARY, payload, [0xde, 0xad, 0xbe, 0xef]).unwrap();

        let client_handle = std::thread::spawn(move || {
            let mut client = TcpStream::connect(addr).unwrap();
            client.set_nodelay(true).unwrap();
            // Split the `\r\n\r\n` terminator across writes AND pipeline a WS frame right after.
            let part1 = b"GET /ws HTTP/1.1\r\nHost: tunnel.test\r\nOrigin: https://tunnel.test\r\n\
                          Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\n\
                          Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r";
            client.write_all(part1).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(15));
            let mut part2 = Vec::with_capacity(1 + masked_frame.len());
            part2.push(b'\n');
            part2.extend_from_slice(&masked_frame);
            client.write_all(&part2).unwrap();
            // Read to EOF: closing with unread response bytes would reset the server's connection.
            let mut response = String::new();
            client.read_to_string(&mut response).unwrap();
            response
        });

        let (mut server, _) = listener.accept().unwrap();
        assert!(upgrade(&mut server, None).unwrap());
        let (op, body) = read(&mut server).unwrap();
        assert_eq!(op, BINARY);
        assert_eq!(body.as_slice(), payload);
        drop(server);
        let response = client_handle.join().unwrap();
        assert!(response.starts_with("HTTP/1.1 101"));
    }
    #[test]
    fn u64_chunked_masking_matches_bytewise_across_all_alignments() {
        let mask = [0x37u8, 0xfa, 0x21, 0x3d];
        for len in (0..=64).chain([127, 128, 129, 4095, 4096, 4097]) {
            let input: Vec<u8> = (0..len)
                .map(|i| u8::try_from((i * 31 + 7) % 256).unwrap())
                .collect();
            let expected: Vec<u8> = input
                .iter()
                .zip(mask.into_iter().cycle())
                .map(|(b, k)| b ^ k)
                .collect();
            let mut actual = input.clone();
            xor_mask_in_place(&mut actual, mask);
            assert_eq!(actual, expected, "xor_mask_in_place mismatch at len={len}");
            // Roundtrip through encode_masked -> read must recover exact input.
            let wire = encode_masked(BINARY, &input, mask).unwrap();
            let (op, decoded) = read(&mut wire.as_slice()).unwrap();
            assert_eq!(op, BINARY);
            assert_eq!(
                decoded, input,
                "encode_masked/read roundtrip mismatch at len={len}"
            );
        }
    }
    proptest::proptest! {
        #[test]
        fn arbitrary_wire_never_panics(bytes in proptest::collection::vec(proptest::num::u8::ANY,0..1024)) {read(&mut bytes.as_slice()).ok();}
    }
}
