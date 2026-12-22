#![allow(non_snake_case)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const PROTO: u16 = 1;
const HDR_LEN: usize = 28;
const KIND_SNAPSHOT: u16 = 1;
const KIND_HEARTBEAT: u16 = 2;
const MAX_PAYLOAD: usize = 8 * 1024 * 1024;
const DEFAULT_PORT: u16 = 25565;

static HOST_GEN: AtomicU64 = AtomicU64::new(0);
static CLIENT_GEN: AtomicU64 = AtomicU64::new(0);
static HOST_RUNNING: AtomicU32 = AtomicU32::new(0);
static CLIENT_RUNNING: AtomicU32 = AtomicU32::new(0);
static CLIENT_DENIED: AtomicU32 = AtomicU32::new(0);
static CLIENT_CONNECTED: AtomicU32 = AtomicU32::new(0);
static CLIENT_LAST_SEQ: AtomicU32 = AtomicU32::new(0);
static CLIENT_APPLIED: AtomicU32 = AtomicU32::new(0);
static CLIENT_RECONNECTS: AtomicU32 = AtomicU32::new(0);
static SERVER_CLIENTS: AtomicU32 = AtomicU32::new(0);
static SERVER_LAST_SEQ: AtomicU32 = AtomicU32::new(0);
static TICKS: AtomicU32 = AtomicU32::new(0);
static LAST_BODY: Mutex<String> = Mutex::new(String::new());
static ENV_FORCED: AtomicU32 = AtomicU32::new(0);
static ENV_FORCED_INIT: AtomicU32 = AtomicU32::new(0);

fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

fn game_dir() -> PathBuf {
    let mut dir = crate::orig_dir();
    while dir.last() == Some(&b'\\') || dir.last() == Some(&b'/') {
        dir.pop();
    }
    PathBuf::from(String::from_utf8_lossy(&dir).into_owned())
}

pub fn sync_root() -> PathBuf {
    if let Ok(d) = std::env::var("KRONUS_SYNC_DIR") {
        if !d.trim().is_empty() {
            return PathBuf::from(d.trim());
        }
    }
    game_dir().join("KronusCoop").join("sync")
}

fn log(msg: &str) {
    use std::io::Write as _;
    let path = if std::env::var("KRONUS_SYNC_DIR").map(|d| !d.trim().is_empty()).unwrap_or(false) {
        sync_root().join("syncnet.log")
    } else {
        game_dir().join("KronusCoop").join("syncnet.log")
    };
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} pid={} {}", now_ms(), std::process::id(), msg);
    }
}

fn fnv64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn parse_request(body: &str) -> Option<(String, String, String, String)> {
    let mut action = String::new();
    let mut host = String::new();
    let mut port = String::new();
    let mut pass = String::new();
    for line in body.split(|c| c == '\n' || c == '\r') {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("ACTION=") {
            action = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("HOST=") {
            host = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("PORT=") {
            port = v.trim().to_string();
        } else if let Some(v) = line.strip_prefix("PASSWORD=") {
            pass = v.trim().to_string();
        }
    }
    if action.is_empty() {
        None
    } else {
        Some((action, host, port, pass))
    }
}

fn parse_u32_field(text: &str, key: &str) -> Option<u32> {
    for line in text.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix(key) {
            if let Some(v) = v.strip_prefix('=') {
                if let Ok(n) = v.trim().parse::<u32>() {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn read_shared(path: &PathBuf) -> Option<Vec<u8>> {
    use std::os::windows::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new().read(true).share_mode(0x7).open(path).ok()?;
    let mut out = Vec::new();
    f.read_to_end(&mut out).ok()?;
    Some(out)
}

fn read_snapshot(dir: &PathBuf) -> Option<(u32, u32, Vec<u8>)> {
    let meta = String::from_utf8(read_shared(&dir.join("host_snapshot.meta"))?).ok()?;
    let seq = parse_u32_field(&meta, "seq")?;
    let turn = parse_u32_field(&meta, "turn").unwrap_or(0);
    let bytes = read_shared(&dir.join("host_snapshot.cmp"))?;
    if bytes.len() < 16 || bytes.len() > MAX_PAYLOAD {
        return None;
    }
    Some((seq, turn, bytes))
}

fn make_frame(kind: u16, seq: u32, turn: u32, hash: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HDR_LEN + payload.len());
    out.extend_from_slice(b"KRNS");
    out.extend_from_slice(&PROTO.to_le_bytes());
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&turn.to_le_bytes());
    out.extend_from_slice(&hash.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn read_exact_timeout(s: &mut TcpStream, buf: &mut [u8], timeout: Duration) -> Result<(), ()> {
    let start = Instant::now();
    let mut got = 0usize;
    while got < buf.len() {
        match s.read(&mut buf[got..]) {
            Ok(0) => return Err(()),
            Ok(n) => {
                got += n;
                continue;
            }
            Err(e) => {
                let k = e.kind();
                if k == std::io::ErrorKind::WouldBlock || k == std::io::ErrorKind::TimedOut || k == std::io::ErrorKind::Interrupted {
                    if start.elapsed() > timeout {
                        return Err(());
                    }
                    continue;
                }
                return Err(());
            }
        }
    }
    Ok(())
}

fn read_line_timeout(s: &mut TcpStream, buf: &mut Vec<u8>, timeout: Duration) -> Option<String> {
    let start = Instant::now();
    let mut b = [0u8; 1];
    loop {
        if let Some(pos) = buf.iter().position(|&c| c == b'\n') {
            let line: Vec<u8> = buf.drain(..=pos).collect();
            let s = String::from_utf8_lossy(&line).trim().to_string();
            return Some(s);
        }
        if buf.len() > 4096 {
            return None;
        }
        match s_read_byte(s, &mut b) {
            Ok(0) => return None,
            Ok(_) => buf.push(b[0]),
            Err(_) => {
                if start.elapsed() > timeout {
                    return None;
                }
            }
        }
    }
}

fn s_read_byte(s: &mut TcpStream, b: &mut [u8; 1]) -> Result<usize, ()> {
    match s.read(b) {
        Ok(n) => Ok(n),
        Err(e) => {
            let k = e.kind();
            if k == std::io::ErrorKind::WouldBlock || k == std::io::ErrorKind::TimedOut || k == std::io::ErrorKind::Interrupted {
                std::thread::sleep(Duration::from_millis(10));
                Err(())
            } else {
                Ok(0)
            }
        }
    }
}

fn handle_client(gen: u64, mut stream: TcpStream, peer: String, password: String) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let mut rbuf: Vec<u8> = Vec::new();
    let hello = match read_line_timeout(&mut stream, &mut rbuf, Duration::from_secs(10)) {
        Some(l) => l,
        None => {
            log(&format!("host: {} no hello", peer));
            return;
        }
    };
    let parts: Vec<&str> = hello.splitn(3, ' ').collect();
    if parts.len() < 2 || parts[0] != "HELLO" {
        let _ = stream.write_all(b"DENY bad request\n");
        log(&format!("host: {} bad hello [{}]", peer, hello));
        return;
    }
    let given = if parts.len() >= 3 { parts[2] } else { "" };
    if given != password {
        let _ = stream.write_all(b"DENY bad password\n");
        log(&format!("host: {} denied (bad password)", peer));
        return;
    }
    if stream.write_all(b"WELCOME 1\n").is_err() {
        return;
    }
    SERVER_CLIENTS.fetch_add(1, Ordering::SeqCst);
    log(&format!("host: {} authenticated", peer));
    let mut last_seq: Option<u32> = None;
    let mut last_hb = Instant::now();
    let dir = sync_root();
    loop {
        if HOST_GEN.load(Ordering::SeqCst) != gen {
            break;
        }
        let mut tmp = [0u8; 1024];
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => rbuf.extend_from_slice(&tmp[..n]),
            Err(_) => {}
        }
        loop {
            let pos = match rbuf.iter().position(|&c| c == b'\n') {
                Some(p) => p,
                None => break,
            };
            let line: Vec<u8> = rbuf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line).trim().to_string();
            if line == "PING" {
                let _ = stream.write_all(b"PONG\n");
            } else if line == "QUIT" {
                log(&format!("host: {} quit", peer));
                SERVER_CLIENTS.fetch_sub(1, Ordering::SeqCst);
                return;
            } else if line.starts_with("ACK") {
                log(&format!("host: {} ack [{}]", peer, line));
            }
        }
        if let Some((seq, turn, bytes)) = read_snapshot(&dir) {
            if last_seq != Some(seq) {
                let h = fnv64(&bytes);
                let frame = make_frame(KIND_SNAPSHOT, seq, turn, h, &bytes);
                if stream.write_all(&frame).is_err() {
                    break;
                }
                last_seq = Some(seq);
                SERVER_LAST_SEQ.store(seq, Ordering::SeqCst);
                log(&format!("host: {} sent snapshot seq={} turn={} hash={:016x} size={}", peer, seq, turn, h, bytes.len()));
                last_hb = Instant::now();
                continue;
            }
        }
        if last_hb.elapsed() > Duration::from_secs(3) {
            let frame = make_frame(KIND_HEARTBEAT, last_seq.unwrap_or(0), 0, 0, &[]);
            if stream.write_all(&frame).is_err() {
                break;
            }
            last_hb = Instant::now();
        }
    }
    SERVER_CLIENTS.fetch_sub(1, Ordering::SeqCst);
    log(&format!("host: {} disconnected", peer));
}

fn host_thread(gen: u64, port: u16, password: String) {
    loop {
        if HOST_GEN.load(Ordering::SeqCst) != gen {
            return;
        }
        let listener = match TcpListener::bind(("0.0.0.0", port)) {
            Ok(l) => l,
            Err(e) => {
                log(&format!("host: bind port {} failed: {} (retry in 2s)", port, e));
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
        };
        let _ = listener.set_nonblocking(true);
        log(&format!("host: listening on 0.0.0.0:{}", port));
        loop {
            if HOST_GEN.load(Ordering::SeqCst) != gen {
                return;
            }
            match listener.accept() {
                Ok((stream, addr)) => {
                    let pw = password.clone();
                    log(&format!("host: accept {}", addr));
                    std::thread::spawn(move || handle_client(gen, stream, addr.to_string(), pw));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(40));
                }
                Err(e) => {
                    log(&format!("host: accept error {}", e));
                    std::thread::sleep(Duration::from_millis(200));
                    break;
                }
            }
        }
    }
}

pub fn start_host(port: u16, password: String) {
    let gen = HOST_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    HOST_RUNNING.store(1, Ordering::SeqCst);
    SERVER_CLIENTS.store(0, Ordering::SeqCst);
    let port = if port == 0 { DEFAULT_PORT } else { port };
    log(&format!("start_host port={} password_len={}", port, password.len()));
    std::thread::spawn(move || host_thread(gen, port, password));
}

pub fn stop_host() {
    HOST_GEN.fetch_add(1, Ordering::SeqCst);
    HOST_RUNNING.store(0, Ordering::SeqCst);
    SERVER_CLIENTS.store(0, Ordering::SeqCst);
}

fn write_incoming(dir: &PathBuf, bytes: &[u8]) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let tmp = dir.join("incoming.tmp");
    let dst = dir.join("incoming.cmp");
    if std::fs::write(&tmp, bytes).is_err() {
        return false;
    }
    std::fs::rename(&tmp, &dst).is_ok()
}

fn run_client_session(gen: u64, mut stream: TcpStream) -> bool {
    let dir = sync_root();
    let mut last_send = Instant::now();
    let mut hdr = [0u8; HDR_LEN];
    loop {
        if CLIENT_GEN.load(Ordering::SeqCst) != gen {
            return true;
        }
        match read_exact_timeout(&mut stream, &mut hdr, Duration::from_secs(8)) {
            Ok(()) => {}
            Err(()) => return false,
        }
        if &hdr[0..4] != b"KRNS" {
            log("client: bad frame magic");
            return false;
        }
        let ver = u16::from_le_bytes([hdr[4], hdr[5]]);
        let kind = u16::from_le_bytes([hdr[6], hdr[7]]);
        let seq = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
        let turn = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]);
        let hash = u64::from_le_bytes([hdr[16], hdr[17], hdr[18], hdr[19], hdr[20], hdr[21], hdr[22], hdr[23]]);
        let len = u32::from_le_bytes([hdr[24], hdr[25], hdr[26], hdr[27]]) as usize;
        if ver != PROTO {
            log(&format!("client: unsupported proto {}", ver));
            return false;
        }
        if kind == KIND_HEARTBEAT {
            continue;
        }
        if kind != KIND_SNAPSHOT || len > MAX_PAYLOAD {
            log(&format!("client: bad frame kind={} len={}", kind, len));
            return false;
        }
        let mut payload = vec![0u8; len];
        if read_exact_timeout(&mut stream, &mut payload, Duration::from_secs(10)).is_err() {
            log("client: payload read timeout");
            return false;
        }
        let h = fnv64(&payload);
        if h != hash {
            log(&format!("client: hash mismatch seq={} got={:016x} want={:016x}", seq, h, hash));
            continue;
        }
        if !write_incoming(&dir, &payload) {
            log("client: write incoming.cmp failed");
            continue;
        }
        let _ = stream.write_all(format!("ACK {}\n", seq).as_bytes());
        last_send = Instant::now();
        CLIENT_LAST_SEQ.store(seq, Ordering::SeqCst);
        CLIENT_APPLIED.fetch_add(1, Ordering::SeqCst);
        log(&format!("client: got snapshot seq={} turn={} hash={:016x} size={}", seq, turn, h, payload.len()));
    }
}

fn client_thread(gen: u64, host: String, port: u16, password: String) {
    let mut backoff = Duration::from_millis(300);
    let mut first_fail = true;
    loop {
        if CLIENT_GEN.load(Ordering::SeqCst) != gen {
            return;
        }
        let target = format!("{}:{}", host, port);
        let addr = match target.to_socket_addrs().ok().and_then(|mut it| it.next()) {
            Some(a) => a,
            None => {
                if first_fail {
                    log(&format!("client: resolve failed [{}]", target));
                    first_fail = false;
                }
                std::thread::sleep(backoff);
                backoff = (backoff * 2).min(Duration::from_secs(2));
                continue;
            }
        };
        match TcpStream::connect_timeout(&addr, Duration::from_secs(4)) {
            Err(e) => {
                if first_fail {
                    log(&format!("client: connect {} failed: {}", target, e));
                    first_fail = false;
                }
                CLIENT_RECONNECTS.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(backoff);
                backoff = (backoff * 2).min(Duration::from_secs(2));
                continue;
            }
            Ok(mut stream) => {
                let _ = stream.set_nodelay(true);
                let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
                if stream.write_all(format!("HELLO {} {}\n", PROTO, password).as_bytes()).is_err() {
                    std::thread::sleep(backoff);
                    continue;
                }
                let mut rbuf: Vec<u8> = Vec::new();
                let reply = read_line_timeout(&mut stream, &mut rbuf, Duration::from_secs(6));
                match reply {
                    Some(l) if l.starts_with("WELCOME") => {
                        CLIENT_CONNECTED.store(1, Ordering::SeqCst);
                        first_fail = true;
                        backoff = Duration::from_millis(300);
                        log(&format!("client: connected to {} [{}]", target, l));
                        let _ = run_client_session(gen, stream);
                        CLIENT_CONNECTED.store(0, Ordering::SeqCst);
                        if CLIENT_GEN.load(Ordering::SeqCst) != gen {
                            return;
                        }
                        CLIENT_RECONNECTS.fetch_add(1, Ordering::SeqCst);
                        log("client: disconnected, retry");
                        std::thread::sleep(Duration::from_millis(300));
                    }
                    Some(l) if l.starts_with("DENY") => {
                        CLIENT_DENIED.fetch_add(1, Ordering::SeqCst);
                        log(&format!("client: denied by host [{}]", l));
                        std::thread::sleep(Duration::from_millis(1500));
                    }
                    _ => {
                        if first_fail {
                            log("client: no welcome reply");
                            first_fail = false;
                        }
                        CLIENT_RECONNECTS.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(backoff);
                        backoff = (backoff * 2).min(Duration::from_secs(2));
                    }
                }
            }
        }
    }
}

pub fn start_client(host: &str, port: u16, password: String) {
    let gen = CLIENT_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    CLIENT_RUNNING.store(1, Ordering::SeqCst);
    CLIENT_DENIED.store(0, Ordering::SeqCst);
    CLIENT_CONNECTED.store(0, Ordering::SeqCst);
    CLIENT_LAST_SEQ.store(0, Ordering::SeqCst);
    CLIENT_APPLIED.store(0, Ordering::SeqCst);
    CLIENT_RECONNECTS.store(0, Ordering::SeqCst);
    let host = if host.trim().is_empty() { "127.0.0.1".to_string() } else { host.trim().to_string() };
    let port = if port == 0 { DEFAULT_PORT } else { port };
    log(&format!("start_client host={} port={} password_len={}", host, port, password.len()));
    std::thread::spawn(move || client_thread(gen, host, port, password));
}

pub fn stop_client() {
    CLIENT_GEN.fetch_add(1, Ordering::SeqCst);
    CLIENT_RUNNING.store(0, Ordering::SeqCst);
    CLIENT_CONNECTED.store(0, Ordering::SeqCst);
}

pub fn stop_all() {
    stop_host();
    stop_client();
}

fn env_forced() -> u32 {
    if ENV_FORCED_INIT.load(Ordering::SeqCst) == 0 {
        let r = match std::env::var("KRONUS_SYNC").map(|s| s.trim().to_ascii_lowercase()) {
            Ok(s) if s == "host" => 1,
            Ok(s) if s == "client" => 2,
            Ok(s) if s == "off" => 3,
            _ => 4,
        };
        ENV_FORCED.store(r, Ordering::SeqCst);
        ENV_FORCED_INIT.store(1, Ordering::SeqCst);
    }
    ENV_FORCED.load(Ordering::SeqCst)
}

fn apply_request(action: &str, host: &str, port_text: &str, pass: &str) {
    let port: u16 = port_text.trim().parse::<u16>().ok().filter(|&p| p != 0).unwrap_or(DEFAULT_PORT);
    let forced = env_forced() != 4;
    if action.eq_ignore_ascii_case("join") {
        if !forced {
            let _ = crate::metamap::metamap_sync_set_role(2);
        }
        log(&format!("request join host={} port={} forced={}", host, port, forced));
        start_client(host, port, pass.to_string());
    } else if action.eq_ignore_ascii_case("host") {
        if !forced {
            let _ = crate::metamap::metamap_sync_set_role(1);
        }
        log(&format!("request host port={} forced={}", port, forced));
        start_host(port, pass.to_string());
    }
}

pub fn syncnet_tick() {
    let n = TICKS.fetch_add(1, Ordering::Relaxed);
    let req = game_dir().join("KronusCoop").join("coop_request.txt");
    match std::fs::read_to_string(&req) {
        Ok(body) => {
            let mut last = match LAST_BODY.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            if *last != body {
                *last = body.clone();
                drop(last);
                if let Some((action, host, port, pass)) = parse_request(&body) {
                    apply_request(&action, &host, &port, &pass);
                }
            }
        }
        Err(_) => {
            if let Ok(mut last) = LAST_BODY.lock() {
                last.clear();
            }
        }
    }
    if HOST_RUNNING.load(Ordering::SeqCst) != 0 && n % 45 == 0 {
        let dir = sync_root();
        if !dir.join("host_snapshot.meta").exists() {
            let r = crate::metamap::metamap_host_publish_now();
            if r != 0 {
                log("host: initial snapshot published");
            }
        }
    }
}

pub fn syncnet_status() -> String {
    format!(
        "host_running={} clients={} server_last_seq={}\nclient_running={} connected={} denied={} last_seq={} applied={} reconnects={}\nroot={}\n",
        HOST_RUNNING.load(Ordering::SeqCst),
        SERVER_CLIENTS.load(Ordering::SeqCst),
        SERVER_LAST_SEQ.load(Ordering::SeqCst),
        CLIENT_RUNNING.load(Ordering::SeqCst),
        CLIENT_CONNECTED.load(Ordering::SeqCst),
        CLIENT_DENIED.load(Ordering::SeqCst),
        CLIENT_LAST_SEQ.load(Ordering::SeqCst),
        CLIENT_APPLIED.load(Ordering::SeqCst),
        CLIENT_RECONNECTS.load(Ordering::SeqCst),
        sync_root().display()
    )
}

#[no_mangle]
pub extern "C" fn syncnet_status_export(buf: *mut u8, len: usize) -> i32 {
    if buf.is_null() || len == 0 {
        return -1;
    }
    let text = syncnet_status();
    let b = text.as_bytes();
    let n = b.len().min(len.saturating_sub(1));
    unsafe {
        std::ptr::copy_nonoverlapping(b.as_ptr(), buf, n);
        *buf.add(n) = 0;
    }
    n as i32
}

#[no_mangle]
pub extern "C" fn syncnet_host_export(port: u32, password: *const u8) -> i32 {
    if password.is_null() {
        return 0;
    }
    let pw = unsafe { std::ffi::CStr::from_ptr(password as *const i8) };
    let pw = pw.to_str().unwrap_or("").to_string();
    start_host(port as u16, pw);
    1
}

#[no_mangle]
pub extern "C" fn syncnet_client_export(host: *const u8, port: u32, password: *const u8) -> i32 {
    if host.is_null() || password.is_null() {
        return 0;
    }
    let h = unsafe { std::ffi::CStr::from_ptr(host as *const i8) };
    let p = unsafe { std::ffi::CStr::from_ptr(password as *const i8) };
    start_client(h.to_str().unwrap_or(""), port as u16, p.to_str().unwrap_or("").to_string());
    1
}

#[no_mangle]
pub extern "C" fn syncnet_stop_export() -> i32 {
    stop_all();
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn free_port() -> u16 {
        let l = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let p = l.local_addr().unwrap().port();
        drop(l);
        p
    }

    fn replace_retry(src: &PathBuf, dst: &PathBuf) {
        for _ in 0..40 {
            if std::fs::rename(src, dst).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        std::fs::rename(src, dst).unwrap();
    }

    fn write_snap(dir: &PathBuf, seq: u32, turn: u32, bytes: &[u8]) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("host_snapshot.cmp.tmp"), bytes).unwrap();
        replace_retry(&dir.join("host_snapshot.cmp.tmp"), &dir.join("host_snapshot.cmp"));
        let meta = format!("seq={}\nturn={}\nfile_hash={:016x}\nsize={}\n", seq, turn, fnv64(bytes), bytes.len());
        std::fs::write(dir.join("host_snapshot.meta.tmp"), meta).unwrap();
        replace_retry(&dir.join("host_snapshot.meta.tmp"), &dir.join("host_snapshot.meta"));
    }

    fn wait_for<F: Fn() -> bool>(timeout_ms: u64, f: F) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(timeout_ms) {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    fn load_or_fake(path: &str, seed: u8) -> Vec<u8> {
        match std::fs::read(path) {
            Ok(b) if b.len() > 32 => b,
            _ => {
                let mut v = b"Relic Chunky\r\n\x1a\x00fake-snapshot-".to_vec();
                v.extend(std::iter::repeat(seed).take(1500));
                v
            }
        }
    }

    #[test]
    fn syncnet_roundtrip() {
        let dir = std::env::temp_dir().join(format!("krns_syncnet_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("KRONUS_SYNC_DIR", &dir);
        let s1 = load_or_fake(r"D:\Dev\AgentWork\scratch\dow-coop\A2_patched.cmp", 1);
        let s2 = load_or_fake(r"D:\Dev\AgentWork\scratch\dow-coop\A2_live3.cmp", 2);
        let s3 = load_or_fake(r"D:\Dev\AgentWork\scratch\dow-coop\A7_ss_new.cmp", 3);
        write_snap(&dir, 1, 5, &s1);
        let port = free_port();
        start_host(port, "secret".to_string());
        std::thread::sleep(Duration::from_millis(300));

        start_client("127.0.0.1", port, "wrong".to_string());
        assert!(wait_for(4000, || CLIENT_DENIED.load(Ordering::SeqCst) >= 1), "wrong password must be denied");
        assert!(!dir.join("incoming.cmp").exists(), "no incoming on denied");
        assert_eq!(CLIENT_LAST_SEQ.load(Ordering::SeqCst), 0);

        start_client("127.0.0.1", port, "secret".to_string());
        assert!(wait_for(5000, || CLIENT_LAST_SEQ.load(Ordering::SeqCst) == 1), "seq 1 received");
        assert_eq!(std::fs::read(dir.join("incoming.cmp")).unwrap(), s1);

        write_snap(&dir, 2, 6, &s2);
        assert!(wait_for(5000, || CLIENT_LAST_SEQ.load(Ordering::SeqCst) == 2), "seq 2 received");
        assert_eq!(std::fs::read(dir.join("incoming.cmp")).unwrap(), s2);

        stop_host();
        std::thread::sleep(Duration::from_millis(200));
        write_snap(&dir, 3, 7, &s3);
        start_host(port, "secret".to_string());
        assert!(wait_for(8000, || CLIENT_LAST_SEQ.load(Ordering::SeqCst) == 3), "seq 3 after reconnect");
        assert_eq!(std::fs::read(dir.join("incoming.cmp")).unwrap(), s3);
        assert!(CLIENT_APPLIED.load(Ordering::SeqCst) >= 3);
        stop_all();
        println!("{}", syncnet_status());
    }
}
