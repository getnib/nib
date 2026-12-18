// Minimal RFC 6455 WebSocket client over std TcpStream + rustls (ws:// and wss://).
// Reuses crates already in Cargo.lock via ureq so nib adds zero extra dependencies.

use base64::Engine as _;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::collections::hash_map::RandomState;
use std::env;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use url::Url;

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_WS_MESSAGE_BYTES: usize = 128 * 1024 * 1024;
const POLL_READ_TIMEOUT: Duration = Duration::from_millis(500);
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

static NONCE_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
pub enum WsError {
    HandshakeStatus {
        status: u16,
        headers: Vec<(String, String)>,
        body: String,
    },
    Closed(Option<u16>, String),
    Timeout,
    Cancelled,
    Io(String),
}

impl std::fmt::Display for WsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WsError::HandshakeStatus { status, body, .. } => {
                if body.is_empty() {
                    write!(f, "HTTP {status}")
                } else {
                    write!(f, "HTTP {status}: {body}")
                }
            }
            WsError::Closed(Some(code), reason) if !reason.is_empty() => {
                write!(f, "websocket closed ({code}): {reason}")
            }
            WsError::Closed(Some(code), _) => write!(f, "websocket closed ({code})"),
            WsError::Closed(None, reason) if !reason.is_empty() => {
                write!(f, "websocket closed: {reason}")
            }
            WsError::Closed(None, _) => write!(f, "websocket closed"),
            WsError::Timeout => write!(f, "websocket timeout"),
            WsError::Cancelled => write!(f, "interrupted by user"),
            WsError::Io(s) => write!(f, "{s}"),
        }
    }
}

pub fn http_to_ws_url(url: &str) -> Option<String> {
    if let Some(rest) = url.strip_prefix("https://") {
        Some(format!("wss://{rest}"))
    } else if let Some(rest) = url.strip_prefix("http://") {
        Some(format!("ws://{rest}"))
    } else if url.starts_with("wss://") || url.starts_with("ws://") {
        Some(url.to_string())
    } else {
        None
    }
}

pub fn ws_to_http_url(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("wss://") {
        format!("https://{rest}")
    } else if let Some(rest) = url.strip_prefix("ws://") {
        format!("http://{rest}")
    } else {
        url.to_string()
    }
}

pub fn proxy_blocks_ws(ws_url: &str) -> bool {
    let Ok(parsed) = Url::parse(ws_url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]") {
        return false;
    }
    let proxy_vars: &[&str] = if parsed.scheme() == "wss" {
        &["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
    } else {
        &["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"]
    };
    let has_proxy = proxy_vars
        .iter()
        .any(|k| env::var(k).ok().is_some_and(|v| !v.trim().is_empty()));
    if !has_proxy {
        return false;
    }
    let no_proxy = env::var("NO_PROXY")
        .or_else(|_| env::var("no_proxy"))
        .unwrap_or_default();
    let host_lc = host.to_ascii_lowercase();
    for entry in no_proxy.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if entry == "*" {
            return false;
        }
        let pat = entry
            .split(':')
            .next()
            .unwrap_or(entry)
            .trim_start_matches('.')
            .to_ascii_lowercase();
        if !pat.is_empty() && (host_lc == pat || host_lc.ends_with(&format!(".{pat}"))) {
            return false;
        }
    }
    true
}

/// Path of an extra PEM CA bundle to trust beside the built-in roots: `NIB_CA_FILE`, else
/// `SSL_CERT_FILE`. Egress proxies that re-sign TLS (e.g. Sailbox credential injection) publish
/// their CA this way; without it nib cannot reach the API through them.
pub fn extra_ca_file() -> Option<std::path::PathBuf> {
    ["NIB_CA_FILE", "SSL_CERT_FILE"]
        .iter()
        .filter_map(|k| std::env::var_os(k))
        .find(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
}

/// Built-in webpki roots plus every certificate in `extra_ca_file()`; unreadable or invalid
/// entries are skipped so a bad bundle never removes the default roots.
pub fn tls_roots() -> RootCertStore {
    let mut roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(path) = extra_ca_file() {
        add_pem_roots(&mut roots, &path);
    }
    roots
}

pub fn add_pem_roots(roots: &mut RootCertStore, path: &std::path::Path) -> usize {
    use rustls::pki_types::{pem::PemObject, CertificateDer};
    let Ok(iter) = CertificateDer::pem_file_iter(path) else {
        return 0;
    };
    let mut added = 0;
    for cert in iter.flatten() {
        if roots.add(cert).is_ok() {
            added += 1;
        }
    }
    added
}

/// rustls client config for HTTP (ureq): same roots as the WebSocket client, no ALPN override.
pub fn http_tls_config() -> Arc<ClientConfig> {
    static CFG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| {
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("rustls default protocol versions")
            .with_root_certificates(tls_roots())
            .with_no_client_auth();
        Arc::new(cfg)
    })
    .clone()
}

fn tls_client_config() -> Arc<ClientConfig> {
    static CFG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| {
        let roots = tls_roots();
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut cfg = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("rustls default protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        Arc::new(cfg)
    })
    .clone()
}

fn random_bytes(out: &mut [u8]) {
    let mut off = 0;
    while off < out.len() {
        let mut h = RandomState::new().build_hasher();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
        h.write_u128(now);
        h.write_u64(seq);
        h.write_u32(std::process::id());
        let bytes = h.finish().to_le_bytes();
        let take = (out.len() - off).min(bytes.len());
        out[off..off + take].copy_from_slice(&bytes[..take]);
        off += take;
    }
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for base in (0..msg.len()).step_by(64) {
        let chunk = &msg[base..base + 64];
        let mut w = [0u32; 80];
        for (i, slot) in w.iter_mut().enumerate().take(16) {
            let o = i * 4;
            *slot = u32::from_be_bytes([chunk[o], chunk[o + 1], chunk[o + 2], chunk[o + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC_u32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

pub fn expected_accept_key(ws_key: &str) -> String {
    let mut input = Vec::with_capacity(ws_key.len() + WS_GUID.len());
    input.extend_from_slice(ws_key.as_bytes());
    input.extend_from_slice(WS_GUID.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(sha1(&input))
}

enum WsStream {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl WsStream {
    fn set_read_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        match self {
            WsStream::Plain(s) => s.set_read_timeout(t),
            WsStream::Tls(s) => s.sock.set_read_timeout(t),
        }
    }

    fn set_write_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        match self {
            WsStream::Plain(s) => s.set_write_timeout(t),
            WsStream::Tls(s) => s.sock.set_write_timeout(t),
        }
    }
}

impl Read for WsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            WsStream::Plain(s) => s.read(buf),
            WsStream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for WsStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            WsStream::Plain(s) => s.write(buf),
            WsStream::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            WsStream::Plain(s) => s.flush(),
            WsStream::Tls(s) => s.flush(),
        }
    }
}

pub struct WsConn {
    stream: WsStream,
    rx_buf: Vec<u8>,
    rx_pos: usize,
    closed: bool,
}

impl Drop for WsConn {
    fn drop(&mut self) {
        if !self.closed {
            let _ = self.send_frame(0x8, &[]);
            self.closed = true;
        }
    }
}

impl WsConn {
    pub fn connect(
        ws_url: &str,
        headers: &[(String, String)],
        connect_timeout: Duration,
    ) -> Result<(Self, Vec<(String, String)>), WsError> {
        let parsed = Url::parse(ws_url).map_err(|e| WsError::Io(format!("invalid ws url: {e}")))?;
        let use_tls = match parsed.scheme() {
            "wss" => true,
            "ws" => false,
            other => return Err(WsError::Io(format!("unsupported ws scheme: {other}"))),
        };
        let host = parsed
            .host_str()
            .ok_or_else(|| WsError::Io("ws url missing host".into()))?;
        let port = parsed
            .port_or_known_default()
            .ok_or_else(|| WsError::Io("ws url missing port".into()))?;
        let default_port = if use_tls { 443 } else { 80 };
        let host_hdr = if port == default_port {
            host.to_string()
        } else {
            format!("{host}:{port}")
        };
        let mut path = parsed.path().to_string();
        if path.is_empty() {
            path.push('/');
        }
        if let Some(q) = parsed.query() {
            path.push('?');
            path.push_str(q);
        }

        let addrs: Vec<_> = (host, port)
            .to_socket_addrs()
            .map_err(|e| WsError::Io(format!("dns resolve {host}:{port}: {e}")))?
            .collect();
        if addrs.is_empty() {
            return Err(WsError::Io(format!(
                "dns resolve returned no addresses for {host}:{port}"
            )));
        }
        let mut tcp = None;
        let mut last_err = None;
        for addr in addrs {
            match TcpStream::connect_timeout(&addr, connect_timeout) {
                Ok(s) => {
                    tcp = Some(s);
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        let tcp = tcp.ok_or_else(|| {
            WsError::Io(format!(
                "tcp connect {host}:{port}: {}",
                last_err
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "failed".into())
            ))
        })?;
        let _ = tcp.set_nodelay(true);
        let _ = tcp.set_read_timeout(Some(connect_timeout));
        let _ = tcp.set_write_timeout(Some(connect_timeout));

        let mut stream = if use_tls {
            let server_name = ServerName::try_from(host.to_string())
                .map_err(|_| WsError::Io(format!("invalid TLS server name: {host}")))?;
            let conn = ClientConnection::new(tls_client_config(), server_name)
                .map_err(|e| WsError::Io(format!("tls init: {e}")))?;
            WsStream::Tls(Box::new(StreamOwned::new(conn, tcp)))
        } else {
            WsStream::Plain(tcp)
        };

        let mut key_raw = [0u8; 16];
        random_bytes(&mut key_raw);
        let ws_key = base64::engine::general_purpose::STANDARD.encode(key_raw);

        let mut req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {host_hdr}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {ws_key}\r\n\
             Sec-WebSocket-Version: 13\r\n"
        );
        for (k, v) in headers {
            if !k.contains('\r') && !k.contains('\n') && !v.contains('\r') && !v.contains('\n') {
                req.push_str(k);
                req.push_str(": ");
                req.push_str(v);
                req.push_str("\r\n");
            }
        }
        req.push_str("\r\n");

        stream
            .write_all(req.as_bytes())
            .and_then(|_| stream.flush())
            .map_err(|e| WsError::Io(format!("ws handshake write: {e}")))?;

        let mut rx_buf = Vec::with_capacity(4096);
        let mut tmp = [0u8; 4096];
        let header_end;
        loop {
            if let Some(pos) = find_crlf2(&rx_buf) {
                header_end = pos + 4;
                break;
            }
            if rx_buf.len() > 64 * 1024 {
                return Err(WsError::Io("ws handshake headers exceeded 64KiB".into()));
            }
            let n = stream
                .read(&mut tmp)
                .map_err(|e| WsError::Io(format!("ws handshake read: {e}")))?;
            if n == 0 {
                return Err(WsError::Io(
                    "ws handshake closed before response headers".into(),
                ));
            }
            rx_buf.extend_from_slice(&tmp[..n]);
        }

        let head_str = String::from_utf8_lossy(&rx_buf[..header_end - 4]);
        let mut lines = head_str.split("\r\n");
        let status_line = lines
            .next()
            .ok_or_else(|| WsError::Io("empty ws handshake response".into()))?;
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| WsError::Io(format!("bad ws status line: {status_line}")))?;

        let mut resp_headers = Vec::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                resp_headers.push((k.trim().to_string(), v.trim().to_string()));
            }
        }

        if status != 101 {
            let mut body_bytes = rx_buf[header_end..].to_vec();
            let content_len = resp_headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, v)| v.parse::<usize>().ok());
            if let Some(cl) = content_len {
                let want = cl.min(4096);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                while body_bytes.len() < want {
                    match stream.read(&mut tmp) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => body_bytes.extend_from_slice(&tmp[..n]),
                    }
                }
            } else if body_bytes.is_empty() {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
                if let Ok(n) = stream.read(&mut tmp) {
                    body_bytes.extend_from_slice(&tmp[..n]);
                }
            }
            let body = String::from_utf8_lossy(&body_bytes[..body_bytes.len().min(2048)])
                .trim()
                .to_string();
            return Err(WsError::HandshakeStatus {
                status,
                headers: resp_headers,
                body,
            });
        }

        let expected = expected_accept_key(&ws_key);
        let got_accept = resp_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("sec-websocket-accept"))
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        if got_accept != expected {
            return Err(WsError::Io(format!(
                "ws handshake bad Sec-WebSocket-Accept: got {got_accept:?}"
            )));
        }

        let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
        let leftover = rx_buf.split_off(header_end);
        Ok((
            Self {
                stream,
                rx_buf: leftover,
                rx_pos: 0,
                closed: false,
            },
            resp_headers,
        ))
    }

    pub fn send_text(&mut self, text: &str) -> Result<(), WsError> {
        self.send_frame(0x1, text.as_bytes())
    }

    pub fn read_text(
        &mut self,
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<String, WsError> {
        let mut msg: Vec<u8> = Vec::new();
        let mut in_fragment = false;
        let mut ignore_fragment = false;
        loop {
            let (fin, opcode, payload) = self.read_frame(deadline, cancelled)?;
            match opcode {
                0x1 => {
                    if in_fragment || ignore_fragment {
                        return Err(WsError::Io(
                            "unexpected text frame during fragmented ws message".into(),
                        ));
                    }
                    if fin {
                        return String::from_utf8(payload).map_err(|e| {
                            WsError::Io(format!("invalid utf-8 in ws text frame: {e}"))
                        });
                    }
                    msg = payload;
                    in_fragment = true;
                }
                0x0 => {
                    if ignore_fragment {
                        if fin {
                            ignore_fragment = false;
                        }
                        continue;
                    }
                    if !in_fragment {
                        return Err(WsError::Io("unexpected continuation ws frame".into()));
                    }
                    if msg.len().saturating_add(payload.len()) > MAX_WS_MESSAGE_BYTES {
                        return Err(WsError::Io("ws message exceeded max size".into()));
                    }
                    msg.extend_from_slice(&payload);
                    if fin {
                        return String::from_utf8(msg).map_err(|e| {
                            WsError::Io(format!("invalid utf-8 in ws text message: {e}"))
                        });
                    }
                }
                0x2 => {
                    // Ignore binary frames if any ever occur.
                    if !fin {
                        ignore_fragment = true;
                    }
                }
                0x9 => {
                    // Ping -> reply with Pong echoing payload.
                    let pong_payload = if payload.len() > 125 {
                        &payload[..125]
                    } else {
                        &payload
                    };
                    let _ = self.send_frame(0xA, pong_payload);
                }
                0xA => {
                    // Pong -> ignore.
                }
                0x8 => {
                    let (code, reason) = if payload.len() >= 2 {
                        let code = u16::from_be_bytes([payload[0], payload[1]]);
                        let reason = String::from_utf8_lossy(&payload[2..]).to_string();
                        (Some(code), reason)
                    } else {
                        (None, String::new())
                    };
                    if !self.closed {
                        let _ = self.send_frame(0x8, &[]);
                        self.closed = true;
                    }
                    return Err(WsError::Closed(code, reason));
                }
                other => {
                    return Err(WsError::Io(format!("unsupported ws opcode: 0x{other:x}")));
                }
            }
        }
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), WsError> {
        let len = payload.len();
        let mut frame = Vec::with_capacity(14 + len);
        frame.push(0x80 | (opcode & 0x0F));
        if len < 126 {
            frame.push(0x80 | (len as u8));
        } else if len <= 65535 {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        let mut mask = [0u8; 4];
        random_bytes(&mut mask);
        frame.extend_from_slice(&mask);
        let start = frame.len();
        frame.extend_from_slice(payload);
        for (i, b) in frame[start..].iter_mut().enumerate() {
            *b ^= mask[i & 3];
        }
        if let Err(e) = self
            .stream
            .write_all(&frame)
            .and_then(|_| self.stream.flush())
        {
            self.closed = true;
            return Err(WsError::Io(format!("ws write: {e}")));
        }
        Ok(())
    }

    fn read_frame(
        &mut self,
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(bool, u8, Vec<u8>), WsError> {
        let mut hdr = [0u8; 2];
        self.read_exact_poll(&mut hdr, deadline, cancelled)?;
        let fin = (hdr[0] & 0x80) != 0;
        let opcode = hdr[0] & 0x0F;
        let masked = (hdr[1] & 0x80) != 0;
        let len_code = hdr[1] & 0x7F;
        let len: usize = match len_code {
            0..=125 => len_code as usize,
            126 => {
                let mut ext = [0u8; 2];
                self.read_exact_poll(&mut ext, deadline, cancelled)?;
                u16::from_be_bytes(ext) as usize
            }
            127 => {
                let mut ext = [0u8; 8];
                self.read_exact_poll(&mut ext, deadline, cancelled)?;
                let n = u64::from_be_bytes(ext);
                usize::try_from(n).map_err(|_| WsError::Io("ws frame length overflow".into()))?
            }
            _ => unreachable!(),
        };
        if len > MAX_WS_MESSAGE_BYTES {
            return Err(WsError::Io(format!("ws frame too large: {len} bytes")));
        }
        let mask = if masked {
            let mut m = [0u8; 4];
            self.read_exact_poll(&mut m, deadline, cancelled)?;
            Some(m)
        } else {
            None
        };
        let mut payload = vec![0u8; len];
        if len > 0 {
            self.read_exact_poll(&mut payload, deadline, cancelled)?;
        }
        if let Some(m) = mask {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= m[i & 3];
            }
        }
        Ok((fin, opcode, payload))
    }

    fn read_exact_poll(
        &mut self,
        mut out: &mut [u8],
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), WsError> {
        while !out.is_empty() {
            if self.rx_pos < self.rx_buf.len() {
                let avail = self.rx_buf.len() - self.rx_pos;
                let take = avail.min(out.len());
                out[..take].copy_from_slice(&self.rx_buf[self.rx_pos..self.rx_pos + take]);
                self.rx_pos += take;
                if self.rx_pos == self.rx_buf.len() {
                    self.rx_buf.clear();
                    self.rx_pos = 0;
                }
                out = &mut out[take..];
                continue;
            }
            if cancelled() {
                return Err(WsError::Cancelled);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(WsError::Timeout);
            }
            let wait = (deadline - now).min(POLL_READ_TIMEOUT);
            let _ = self.stream.set_read_timeout(Some(wait));
            let mut tmp = [0u8; 8192];
            match self.stream.read(&mut tmp) {
                Ok(0) => {
                    self.closed = true;
                    return Err(WsError::Closed(None, "eof".into()));
                }
                Ok(n) => {
                    let take = n.min(out.len());
                    out[..take].copy_from_slice(&tmp[..take]);
                    out = &mut out[take..];
                    if n > take {
                        self.rx_buf.clear();
                        self.rx_buf.extend_from_slice(&tmp[take..n]);
                        self.rx_pos = 0;
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(e) => {
                    if cancelled() {
                        return Err(WsError::Cancelled);
                    }
                    self.closed = true;
                    return Err(WsError::Io(format!("ws read: {e}")));
                }
            }
        }
        Ok(())
    }
}

fn find_crlf2(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn test_rfc6455_accept_key_vector() {
        // RFC 6455 Section 1.3 test vector
        assert_eq!(
            expected_accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn test_ws_url_conversion() {
        assert_eq!(
            http_to_ws_url("https://chatgpt.com/backend-api/codex/responses").as_deref(),
            Some("wss://chatgpt.com/backend-api/codex/responses")
        );
        assert_eq!(
            http_to_ws_url("http://127.0.0.1:8080/codex/responses").as_deref(),
            Some("ws://127.0.0.1:8080/codex/responses")
        );
        assert_eq!(
            ws_to_http_url("wss://chatgpt.com/backend-api/codex/responses"),
            "https://chatgpt.com/backend-api/codex/responses"
        );
    }

    fn write_server_frame(s: &mut TcpStream, fin: bool, opcode: u8, payload: &[u8]) {
        let mut out = Vec::new();
        out.push((if fin { 0x80 } else { 0 }) | (opcode & 0x0F));
        let len = payload.len();
        if len < 126 {
            out.push(len as u8);
        } else if len <= 65535 {
            out.push(126);
            out.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            out.push(127);
            out.extend_from_slice(&(len as u64).to_be_bytes());
        }
        out.extend_from_slice(payload);
        s.write_all(&out).unwrap();
        s.flush().unwrap();
    }

    fn read_client_frame(s: &mut TcpStream) -> (u8, Vec<u8>) {
        let mut hdr = [0u8; 2];
        s.read_exact(&mut hdr).unwrap();
        let opcode = hdr[0] & 0x0F;
        let masked = (hdr[1] & 0x80) != 0;
        assert!(masked, "client frames must be masked per RFC 6455");
        let len_code = hdr[1] & 0x7F;
        let len = match len_code {
            0..=125 => len_code as usize,
            126 => {
                let mut b = [0u8; 2];
                s.read_exact(&mut b).unwrap();
                u16::from_be_bytes(b) as usize
            }
            127 => {
                let mut b = [0u8; 8];
                s.read_exact(&mut b).unwrap();
                u64::from_be_bytes(b) as usize
            }
            _ => unreachable!(),
        };
        let mut mask = [0u8; 4];
        s.read_exact(&mut mask).unwrap();
        let mut payload = vec![0u8; len];
        s.read_exact(&mut payload).unwrap();
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i & 3];
        }
        (opcode, payload)
    }

    #[test]
    fn test_ws_fragmented_ping_pong_and_large_payload() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 1024];
            while find_crlf2(&req).is_none() {
                let n = sock.read(&mut buf).unwrap();
                req.extend_from_slice(&buf[..n]);
            }
            let req_s = String::from_utf8_lossy(&req);
            let key = req_s
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    if k.eq_ignore_ascii_case("sec-websocket-key") {
                        Some(v.trim().to_string())
                    } else {
                        None
                    }
                })
                .unwrap();
            let accept = expected_accept_key(&key);
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\n\
                 Upgrade: websocket\r\n\
                 Connection: Upgrade\r\n\
                 Sec-WebSocket-Accept: {accept}\r\n\
                 Set-Cookie: __oailb=tok123; Path=/\r\n\r\n"
            );
            sock.write_all(resp.as_bytes()).unwrap();
            sock.flush().unwrap();

            // Read large >65535 byte client message
            let (op, body) = read_client_frame(&mut sock);
            assert_eq!(op, 0x1);
            assert_eq!(body.len(), 70000);

            // Send fragmented response with interleaved Ping
            write_server_frame(&mut sock, false, 0x1, b"hello ");
            write_server_frame(&mut sock, true, 0x9, b"ping1");
            write_server_frame(&mut sock, true, 0x0, b"world");

            // Client must have sent Pong for ping1
            let (pong_op, pong_body) = read_client_frame(&mut sock);
            assert_eq!(pong_op, 0xA);
            assert_eq!(pong_body, b"ping1");

            // Send Close frame
            write_server_frame(&mut sock, true, 0x8, &1000u16.to_be_bytes());
        });

        let (mut conn, hdrs) = WsConn::connect(
            &format!("ws://{addr}/test"),
            &[("session-id".into(), "sid-1".into())],
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(hdrs
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("set-cookie") && v.contains("__oailb=tok123")));
        conn.send_text(&"x".repeat(70000)).unwrap();
        let got = conn
            .read_text(Instant::now() + Duration::from_secs(5), &|| false)
            .unwrap();
        assert_eq!(got, "hello world");
        let closed = conn.read_text(Instant::now() + Duration::from_secs(5), &|| false);
        assert!(matches!(closed, Err(WsError::Closed(Some(1000), _))));
        handle.join().unwrap();
    }

    #[test]
    fn extra_ca_bundle_adds_roots_and_bad_bundle_keeps_defaults() {
        let base = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()).len();
        let mut roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let pem =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/extra-ca.pem");
        assert_eq!(add_pem_roots(&mut roots, &pem), 1);
        assert_eq!(roots.len(), base + 1);
        let missing = std::path::Path::new("/nonexistent/nib-ca.pem");
        assert_eq!(add_pem_roots(&mut roots, missing), 0);
        assert_eq!(roots.len(), base + 1);
    }
}
