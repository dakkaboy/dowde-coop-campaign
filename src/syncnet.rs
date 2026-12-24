#![allow(non_snake_case)]

use crate::world::{self, Reject, World, WorldDelta, FLAG_KEEP};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const PROTO: u16 = 1;
const HDR_LEN: usize = 28;
const KIND_SNAPSHOT: u16 = 1;
const KIND_WORLD: u16 = 2;
const KIND_HEARTBEAT: u16 = 9;
const MAGIC_SNAP: &[u8; 4] = b"KRNS";
const MAGIC_WORLD: &[u8; 4] = b"KRNW";
const MAGIC_EVT: &[u8; 4] = b"KRNE";
const KIND_BATTLE_START: u16 = 1;
pub const KIND_CONTROL: u16 = 2;
pub const KIND_CURSOR: u16 = 4;
const HELLO_EVENTS_VER: &str = "2";

#[repr(C)]
struct CursorPoint {
    x: i32,
    y: i32,
}

#[repr(C)]
struct CursorRect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[link(name = "user32")]
extern "system" {
    fn GetCursorPos(p: *mut CursorPoint) -> i32;
    fn ScreenToClient(hwnd: *mut std::ffi::c_void, p: *mut CursorPoint) -> i32;
    fn GetClientRect(hwnd: *mut std::ffi::c_void, r: *mut CursorRect) -> i32;
    fn EnumWindows(cb: extern "system" fn(*mut std::ffi::c_void, isize) -> i32, lp: isize) -> i32;
    fn GetWindowThreadProcessId(hwnd: *mut std::ffi::c_void, pid: *mut u32) -> u32;
    fn IsWindowVisible(hwnd: *mut std::ffi::c_void) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcessId() -> u32;
}
const WORLD_FULL_MARK: u32 = u32::MAX;
const MAX_PAYLOAD: usize = 8 * 1024 * 1024;
const DEFAULT_PORT: u16 = 25565;

static HOST_GEN: AtomicU64 = AtomicU64::new(0);
static HOST_RUNNING: AtomicU32 = AtomicU32::new(0);
static SERVER_CLIENTS: AtomicU32 = AtomicU32::new(0);
static SERVER_LAST_SEQ: AtomicU32 = AtomicU32::new(0);
static SERVER_WORLD_DELTAS: AtomicU32 = AtomicU32::new(0);
static SERVER_WORLD_REJECTS: AtomicU32 = AtomicU32::new(0);
static SERVER_LAST_WORLD: AtomicU32 = AtomicU32::new(0);
static HOST_RACE: AtomicU32 = AtomicU32::new(0);
static NEXT_CONN: AtomicU64 = AtomicU64::new(1);
static LAST_SUBMIT: Mutex<Option<(u32, Vec<(u32, u32, u32)>)>> = Mutex::new(None);
static HOST_LOCAL: Mutex<Option<(Vec<u32>, Vec<u32>)>> = Mutex::new(None);
static PENDING_INIT: Mutex<Option<(u32, Vec<u32>, Vec<u32>)>> = Mutex::new(None);
static LAST_INIT: Mutex<Option<(u32, String)>> = Mutex::new(None);
static AUTOGEN: AtomicBool = AtomicBool::new(true);
static TICKS: AtomicU32 = AtomicU32::new(0);
static LAST_BODY: Mutex<String> = Mutex::new(String::new());
static ENV_FORCED: AtomicU32 = AtomicU32::new(0);
static ENV_FORCED_INIT: AtomicU32 = AtomicU32::new(0);
static REMOTE_CURSOR_X: AtomicU32 = AtomicU32::new(0);
static REMOTE_CURSOR_Y: AtomicU32 = AtomicU32::new(0);
static REMOTE_CURSOR_VALID: AtomicU32 = AtomicU32::new(0);
static REMOTE_CURSOR_MS: AtomicU64 = AtomicU64::new(0);
static REMOTE_CURSOR_LOG_MS: AtomicU64 = AtomicU64::new(0);
static HOST_CURSOR_SEND_MS: AtomicU64 = AtomicU64::new(0);

fn encode_cursor_payload(nx: f32, ny: f32, valid: bool) -> String {
    format!("{:.4},{:.4},{}", nx.clamp(0.0, 1.0), ny.clamp(0.0, 1.0), if valid { 1 } else { 0 })
}

fn parse_cursor_payload(bytes: &[u8]) -> Option<(f32, f32, bool)> {
    let s = std::str::from_utf8(bytes).ok()?.trim();
    let mut it = s.split(',');
    let x: f32 = it.next()?.trim().parse().ok()?;
    let y: f32 = it.next()?.trim().parse().ok()?;
    let v: u32 = it.next()?.trim().parse().ok()?;
    if it.next().is_some() {
        return None;
    }
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let valid = v != 0;
    if valid && (x < 0.0 || x > 1.0 || y < 0.0 || y > 1.0) {
        return None;
    }
    Some((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0), valid))
}

fn normalize_cursor(px: i32, py: i32, w: i32, h: i32) -> (f32, f32, bool) {
    if w <= 0 || h <= 0 {
        return (0.0, 0.0, false);
    }
    let inside = px >= 0 && py >= 0 && px < w && py < h;
    ((px as f32 / w as f32).clamp(0.0, 1.0), (py as f32 / h as f32).clamp(0.0, 1.0), inside)
}

fn parse_cursor_override(v: &str) -> Option<(f32, f32, bool)> {
    let parts: Vec<&str> = v.trim().split(',').collect();
    if parts.len() < 2 {
        return None;
    }
    let x: f32 = parts[0].trim().parse().ok()?;
    let y: f32 = parts[1].trim().parse().ok()?;
    let valid = if parts.len() >= 3 { parts[2].trim() != "0" } else { true };
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    if valid && (x < 0.0 || x > 1.0 || y < 0.0 || y > 1.0) {
        return None;
    }
    Some((x.clamp(0.0, 1.0), y.clamp(0.0, 1.0), valid))
}

struct HostState {
    world: Option<World>,
    dir: PathBuf,
}

static HOST_STATE: Mutex<Option<HostState>> = Mutex::new(None);
static HOST_CONNS: Mutex<Vec<(u64, Arc<Mutex<TcpStream>>, bool)>> = Mutex::new(Vec::new());
static ACTIVE_CLIENT: Mutex<Option<Arc<ClientShared>>> = Mutex::new(None);
static STORED_HOST: Mutex<String> = Mutex::new(String::new());
static STORED_PASS: Mutex<String> = Mutex::new(String::new());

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

struct Request {
    action: String,
    host: String,
    port: String,
    pass: String,
    race: u32,
}

fn parse_request(body: &str) -> Option<Request> {
    let mut action = String::new();
    let mut host = String::new();
    let mut port = String::new();
    let mut pass = String::new();
    let mut race = 0u32;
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
        } else if let Some(v) = line.strip_prefix("RACE=") {
            race = v.trim().parse::<u32>().unwrap_or(0);
        }
    }
    if action.is_empty() {
        None
    } else {
        Some(Request { action, host, port, pass, race })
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

fn make_frame(magic: &[u8; 4], kind: u16, seq: u32, turn: u32, hash: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HDR_LEN + payload.len());
    out.extend_from_slice(magic);
    out.extend_from_slice(&PROTO.to_le_bytes());
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&turn.to_le_bytes());
    out.extend_from_slice(&hash.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn world_full_frame(w: &World) -> Vec<u8> {
    let payload = world::encode_world_payload(&w.owners, &w.flags);
    make_frame(MAGIC_WORLD, KIND_WORLD, w.version, WORLD_FULL_MARK, fnv64(&payload), &payload)
}

fn world_delta_frame(d: &WorldDelta) -> Vec<u8> {
    let payload = world::encode_changes(&d.changes);
    make_frame(MAGIC_WORLD, KIND_WORLD, d.version, d.base, fnv64(&payload), &payload)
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

fn load_cmp_world(path: &PathBuf, version: u32) -> Option<World> {
    let bytes = read_shared(path)?;
    World::from_cmp(&bytes, version)
}

fn load_host_world(dir: &PathBuf) -> Option<World> {
    if let Ok(text) = std::fs::read_to_string(dir.join("world_state.txt")) {
        if let Some(w) = world::parse_world(&text) {
            return Some(w);
        }
    }
    let version = std::fs::read_to_string(dir.join("world.version")).ok().and_then(|s| s.trim().parse::<u32>().ok()).unwrap_or(0);
    load_cmp_world(&dir.join("world.cmp"), version)
}

fn host_persist_world(dir: &PathBuf, w: &World) {
    let _ = world::write_atomic(&dir.join("world_state.txt"), world::format_world(w).as_bytes());
}

fn host_persist_pending(dir: &PathBuf, d: &WorldDelta) {
    let _ = world::write_atomic(&dir.join("world_pending.txt"), world::format_delta(d).as_bytes());
}

fn broadcast_frame(frame: &[u8]) {
    let targets: Vec<Arc<Mutex<TcpStream>>> = match HOST_CONNS.lock() {
        Ok(g) => g.iter().map(|c| c.1.clone()).collect(),
        Err(_) => return,
    };
    for t in targets {
        if let Ok(mut s) = t.lock() {
            let _ = s.write_all(frame);
        }
    }
}

pub fn broadcast_battle_start(scen: &str) -> usize {
    broadcast_event(KIND_BATTLE_START, scen.as_bytes())
}

pub fn broadcast_event(kind: u16, payload: &[u8]) -> usize {
    broadcast_event_impl(kind, payload, true)
}

fn broadcast_event_impl(kind: u16, payload: &[u8], write_log: bool) -> usize {
    let frame = make_frame(MAGIC_EVT, kind, 1, 0, fnv64(payload), payload);
    let targets: Vec<Arc<Mutex<TcpStream>>> = match HOST_CONNS.lock() {
        Ok(g) => g.iter().filter(|c| c.2).map(|c| c.1.clone()).collect(),
        Err(_) => return 0,
    };
    let mut sent = 0usize;
    for t in targets {
        if let Ok(mut s) = t.lock() {
            if s.write_all(&frame).is_ok() {
                sent += 1;
            }
        }
    }
    if write_log {
        log(&format!("host: event kind={} len={} sent={}", kind, payload.len(), sent));
    }
    sent
}

extern "system" fn cursor_enum_cb(hwnd: *mut std::ffi::c_void, lp: isize) -> i32 {
    unsafe {
        let st = &mut *(lp as *mut (u32, usize, i64));
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == st.0 && IsWindowVisible(hwnd) != 0 {
            let mut rc = CursorRect { left: 0, top: 0, right: 0, bottom: 0 };
            if GetClientRect(hwnd, &mut rc) != 0 {
                let area = (rc.right - rc.left) as i64 * (rc.bottom - rc.top) as i64;
                if area > st.2 {
                    st.1 = hwnd as usize;
                    st.2 = area;
                }
            }
        }
        1
    }
}

unsafe fn game_window() -> usize {
    let mut st = (GetCurrentProcessId(), 0usize, 0i64);
    EnumWindows(cursor_enum_cb, &mut st as *mut (u32, usize, i64) as isize);
    st.1
}

unsafe fn live_cursor_norm() -> (f32, f32, bool) {
    let hwnd = game_window();
    if hwnd == 0 {
        return (0.0, 0.0, false);
    }
    let mut pt = CursorPoint { x: 0, y: 0 };
    if GetCursorPos(&mut pt) == 0 {
        return (0.0, 0.0, false);
    }
    if ScreenToClient(hwnd as *mut std::ffi::c_void, &mut pt) == 0 {
        return (0.0, 0.0, false);
    }
    let mut rc = CursorRect { left: 0, top: 0, right: 0, bottom: 0 };
    if GetClientRect(hwnd as *mut std::ffi::c_void, &mut rc) == 0 {
        return (0.0, 0.0, false);
    }
    normalize_cursor(pt.x, pt.y, rc.right - rc.left, rc.bottom - rc.top)
}

pub fn cursor_host_tick() {
    if HOST_RUNNING.load(Ordering::SeqCst) == 0 {
        return;
    }
    if !crate::ui::campaign_view_active() {
        return;
    }
    let clients = HOST_CONNS.lock().map(|g| g.iter().filter(|c| c.2).count()).unwrap_or(0);
    if clients == 0 {
        return;
    }
    let now = now_ms() as u64;
    if now.saturating_sub(HOST_CURSOR_SEND_MS.load(Ordering::Relaxed)) < 40 {
        return;
    }
    HOST_CURSOR_SEND_MS.store(now, Ordering::Relaxed);
    let (nx, ny, valid) = match std::env::var("KRONUS_CURSOR_TEST").ok().and_then(|v| parse_cursor_override(&v)) {
        Some(v) => v,
        None => unsafe { live_cursor_norm() },
    };
    let payload = encode_cursor_payload(nx, ny, valid);
    broadcast_event_impl(KIND_CURSOR, payload.as_bytes(), false);
}

pub fn remote_cursor() -> Option<(f32, f32)> {
    if REMOTE_CURSOR_VALID.load(Ordering::SeqCst) == 0 {
        return None;
    }
    let last = REMOTE_CURSOR_MS.load(Ordering::SeqCst);
    if last == 0 || (now_ms() as u64).saturating_sub(last) > 1500 {
        return None;
    }
    let x = f32::from_bits(REMOTE_CURSOR_X.load(Ordering::SeqCst));
    let y = f32::from_bits(REMOTE_CURSOR_Y.load(Ordering::SeqCst));
    if !x.is_finite() || !y.is_finite() || !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
        return None;
    }
    Some((x, y))
}

pub fn clear_remote_cursor() {
    REMOTE_CURSOR_VALID.store(0, Ordering::SeqCst);
    REMOTE_CURSOR_MS.store(0, Ordering::SeqCst);
}

pub fn send_client_ctrl(line: &str) -> bool {
    let shared = match ACTIVE_CLIENT.lock() {
        Ok(g) => g.clone(),
        Err(_) => None,
    };
    match shared {
        Some(s) => send_client_line(&s, line),
        None => false,
    }
}

pub fn password_of_last_request() -> String {
    STORED_PASS.lock().map(|g| g.clone()).unwrap_or_default()
}

pub fn publish_snapshot(bytes: &[u8], turn: u32) -> bool {
    if HOST_RUNNING.load(Ordering::SeqCst) == 0 || bytes.len() < 16 {
        return false;
    }
    let dir = sync_root();
    let _ = std::fs::create_dir_all(&dir);
    let tmp = dir.join("host_snapshot.tmp");
    let snap = dir.join("host_snapshot.cmp");
    if std::fs::write(&tmp, bytes).is_err() {
        return false;
    }
    if std::fs::rename(&tmp, &snap).is_err() {
        return false;
    }
    let _ = std::fs::create_dir_all(&dir);
    let seq = match std::fs::read_to_string(dir.join("host_snapshot.meta")).ok().and_then(|m| parse_u32_field(&m, "seq")) {
        Some(prev) => crate::metamap::host_next_seq().max(prev.saturating_add(1)),
        None => crate::metamap::host_next_seq(),
    };
    let filehash = fnv64(bytes);
    let meta = format!(
        "seq={}\nturn={}\npublished_hash=0\nstate_hash=0\nfile_hash={:016x}\nsize={}\ntime_ms={}\n",
        seq,
        turn,
        filehash,
        bytes.len(),
        now_ms()
    );
    if !world::write_atomic(&dir.join("host_snapshot.meta"), meta.as_bytes()) {
        return false;
    }
    log(&format!("host: published battle snapshot seq={} turn={} file_hash={:016x} size={}", seq, turn, filehash, bytes.len()));
    true
}

fn send_locked(writer: &Arc<Mutex<TcpStream>>, bytes: &[u8]) -> bool {
    match writer.lock() {
        Ok(mut s) => s.write_all(bytes).is_ok(),
        Err(_) => false,
    }
}

fn parse_u32_csv(s: &str) -> Option<Vec<u32>> {
    let mut out = Vec::new();
    if s.is_empty() {
        return Some(out);
    }
    for p in s.split(',') {
        out.push(p.trim().parse::<u32>().ok()?);
    }
    Some(out)
}

fn parse_world_init_line(line: &str) -> Option<(u32, Vec<u32>, Vec<u32>)> {
    let mut it = line.split_whitespace();
    if it.next()? != "WORLD_INIT" {
        return None;
    }
    let race: u32 = it.next()?.parse().ok()?;
    let owners = parse_u32_csv(it.next()?)?;
    let flags = parse_u32_csv(it.next()?)?;
    Some((race, owners, flags))
}

fn host_dir() -> PathBuf {
    match HOST_STATE.lock() {
        Ok(g) => g.as_ref().map(|h| h.dir.clone()).unwrap_or_else(sync_root),
        Err(_) => sync_root(),
    }
}

pub fn host_set_local(race: u32, owners: Vec<u32>, flags: Vec<u32>) {
    HOST_RACE.store(race, Ordering::SeqCst);
    if let Ok(mut g) = HOST_LOCAL.lock() {
        *g = Some((owners, flags));
    }
}

fn host_try_init(race: u32, co: &[u32], cf: &[u32]) -> Result<World, Reject> {
    let mut st = match HOST_STATE.lock() {
        Ok(g) => g,
        Err(_) => return Err(Reject::NoWorld),
    };
    let hs = match st.as_mut() {
        Some(h) => h,
        None => return Err(Reject::NoWorld),
    };
    if let Some(w) = hs.world.as_ref() {
        return Ok(w.clone());
    }
    let local = match HOST_LOCAL.lock() {
        Ok(g) => g.clone(),
        Err(_) => None,
    };
    let (lo, lf) = match local {
        Some(v) => v,
        None => return Err(Reject::NoWorld),
    };
    let mut hrace = HOST_RACE.load(Ordering::SeqCst);
    if hrace == 0 {
        if let Some(r) = crate::metamap::local_race() {
            hrace = r;
        }
    }
    if hrace == 0 {
        return Err(Reject::NoWriter);
    }
    let w = world::init_world(&lo, &lf, hrace, co, cf, race)?;
    let pull = world::pull_delta(&lo, &lf, &w, hrace);
    hs.world = Some(w.clone());
    let dir = hs.dir.clone();
    drop(st);
    HOST_RACE.store(hrace, Ordering::SeqCst);
    host_persist_world(&dir, &w);
    if !pull.is_empty() {
        let d = WorldDelta { base: w.version, version: w.version, changes: pull };
        host_persist_pending(&dir, &d);
    }
    broadcast_frame(&world_full_frame(&w));
    Ok(w)
}

fn parse_world_delta_line(line: &str) -> Option<(u32, Vec<(u32, u32, u32)>)> {
    let mut it = line.split_whitespace();
    if it.next()? != "WORLD_DELTA" {
        return None;
    }
    let base: u32 = it.next()?.parse().ok()?;
    let mut ch = Vec::new();
    for tok in it {
        let f: Vec<&str> = tok.split(':').collect();
        if f.len() != 3 {
            return None;
        }
        let terr: u32 = f[0].parse().ok()?;
        let owner: u32 = f[1].parse().ok()?;
        let flag: u32 = if f[2] == "-" { FLAG_KEEP } else { f[2].parse().ok()? };
        ch.push((terr, owner, flag));
    }
    Some((base, ch))
}

fn submit_world_delta(race: u32, base: u32, changes: &[(u32, u32, u32)]) -> Result<WorldDelta, Reject> {
    let mut st = match HOST_STATE.lock() {
        Ok(g) => g,
        Err(_) => return Err(Reject::NoWorld),
    };
    let hs = match st.as_mut() {
        Some(h) => h,
        None => return Err(Reject::NoWorld),
    };
    let w = match hs.world.as_mut() {
        Some(w) => w,
        None => return Err(Reject::NoWorld),
    };
    let delta = world::arbitrate(w, base, race, changes)?;
    host_persist_world(&hs.dir, w);
    host_persist_pending(&hs.dir, &delta);
    drop(st);
    let frame = world_delta_frame(&delta);
    broadcast_frame(&frame);
    SERVER_WORLD_DELTAS.fetch_add(1, Ordering::SeqCst);
    SERVER_LAST_WORLD.store(delta.version, Ordering::SeqCst);
    Ok(delta)
}

pub fn host_world_snapshot() -> Option<World> {
    match HOST_STATE.lock() {
        Ok(g) => g.as_ref().and_then(|h| h.world.clone()),
        Err(_) => None,
    }
}

pub fn host_world_counters() -> (u32, u32) {
    (SERVER_WORLD_DELTAS.load(Ordering::SeqCst), SERVER_WORLD_REJECTS.load(Ordering::SeqCst))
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
    let events = parts[1].trim() == HELLO_EVENTS_VER;
    let welcome = if events { b"WELCOME 2\n" } else { b"WELCOME 1\n" };
    if stream.write_all(welcome).is_err() {
        return;
    }
    let writer = match stream.try_clone() {
        Ok(s) => Arc::new(Mutex::new(s)),
        Err(_) => return,
    };
    let conn_id = NEXT_CONN.fetch_add(1, Ordering::SeqCst);
    if let Ok(mut g) = HOST_CONNS.lock() {
        g.push((conn_id, writer.clone(), events));
    }
    log(&format!("host: {} hello_ver={} events={}", peer, parts[1], events));
    if let Some(w) = host_world_snapshot() {
        let _ = send_locked(&writer, &world_full_frame(&w));
    }
    SERVER_CLIENTS.fetch_add(1, Ordering::SeqCst);
    log(&format!("host: {} authenticated", peer));
    let mut race = 0u32;
    let mut last_seq: Option<u32> = None;
    let mut last_hb = Instant::now();
    let dir = match HOST_STATE.lock() {
        Ok(g) => g.as_ref().map(|h| h.dir.clone()).unwrap_or_else(sync_root),
        Err(_) => sync_root(),
    };
    let _ = std::fs::create_dir_all(&dir);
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
        let mut items: Vec<String> = Vec::new();
        loop {
            let pos = match rbuf.iter().position(|&c| c == b'\n') {
                Some(p) => p,
                None => break,
            };
            let line: Vec<u8> = rbuf.drain(..=pos).collect();
            items.push(String::from_utf8_lossy(&line).trim().to_string());
        }
        let mut quit = false;
        for line in items {
            if line == "PING" {
                let _ = send_locked(&writer, b"PONG\n");
            } else if line == "QUIT" {
                log(&format!("host: {} quit", peer));
                quit = true;
                break;
            } else if let Some(v) = line.strip_prefix("IDENT ") {
                race = v.trim().parse::<u32>().unwrap_or(0);
                log(&format!("host: {} ident race={}", peer, race));
            } else if let Some(v) = line.strip_prefix("WORLD_SYNC") {
                let _ = v;
                if let Some(w) = host_world_snapshot() {
                    let _ = send_locked(&writer, &world_full_frame(&w));
                    log(&format!("host: {} world sync -> version={}", peer, w.version));
                }
            } else if line.starts_with("WORLD_INIT") {
                match parse_world_init_line(&line) {
                    Some((crace, co, cf)) => {
                        if race == 0 {
                            race = crace;
                        }
                        match host_try_init(crace, &co, &cf) {
                            Ok(w) => {
                                if let Ok(mut g) = PENDING_INIT.lock() {
                                    *g = None;
                                }
                                let _ = send_locked(&writer, &world_full_frame(&w));
                                log(&format!("host: {} world init accepted race={} version={} n={}", peer, crace, w.version, w.len()));
                            }
                            Err(Reject::NoWorld) => {
                                if let Ok(mut g) = PENDING_INIT.lock() {
                                    *g = Some((crace, co, cf));
                                }
                                log(&format!("host: {} world init queued (no local world yet) race={}", peer, crace));
                            }
                            Err(e) => {
                                SERVER_WORLD_REJECTS.fetch_add(1, Ordering::SeqCst);
                                log(&format!("host: {} world init rejected reason={} race={}", peer, e.tag(), crace));
                            }
                        }
                    }
                    None => {
                        SERVER_WORLD_REJECTS.fetch_add(1, Ordering::SeqCst);
                        log(&format!("host: {} world init malformed", peer));
                    }
                }
            } else if line.starts_with("WORLD_DELTA") {
                match parse_world_delta_line(&line) {
                    Some((base, changes)) => match submit_world_delta(race, base, &changes) {
                        Ok(d) => {
                            log(&format!("host: {} world delta accepted base={} version={} changes={}", peer, d.base, d.version, d.changes.len()));
                        }
                        Err(e) => {
                            SERVER_WORLD_REJECTS.fetch_add(1, Ordering::SeqCst);
                            log(&format!("host: {} world delta rejected reason={} race={} base={} [{}]", peer, e.tag(), race, base, line));
                        }
                    },
                    None => {
                        SERVER_WORLD_REJECTS.fetch_add(1, Ordering::SeqCst);
                        log(&format!("host: {} world delta malformed [{}]", peer, line));
                    }
                }
            } else if line.starts_with("CTRL ") {
                crate::control::on_host_line(&line);
            } else if line.starts_with("ACK") {
                log(&format!("host: {} ack [{}]", peer, line));
            }
        }
        if quit {
            break;
        }
        if let Some((seq, turn, bytes)) = read_snapshot(&dir) {
            if last_seq != Some(seq) {
                let h = fnv64(&bytes);
                let frame = make_frame(MAGIC_SNAP, KIND_SNAPSHOT, seq, turn, h, &bytes);
                if !send_locked(&writer, &frame) {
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
            let frame = make_frame(MAGIC_SNAP, KIND_HEARTBEAT, last_seq.unwrap_or(0), 0, 0, &[]);
            if !send_locked(&writer, &frame) {
                break;
            }
            last_hb = Instant::now();
        }
    }
    if let Ok(mut g) = HOST_CONNS.lock() {
        g.retain(|c| c.0 != conn_id);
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
    start_host_at(port, password, sync_root());
}

pub fn start_host_at(port: u16, password: String, dir: PathBuf) {
    let port = if port == 0 { DEFAULT_PORT } else { port };
    let _ = std::fs::create_dir_all(&dir);
    let stale = dir.join("host_snapshot.meta").metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).map(|e| e.as_secs() >= 3).unwrap_or(false);
    if stale {
        let _ = std::fs::remove_file(dir.join("host_snapshot.cmp"));
        let _ = std::fs::remove_file(dir.join("host_snapshot.meta"));
    }
    let world = load_host_world(&dir);
    if let Ok(mut g) = HOST_STATE.lock() {
        *g = Some(HostState { world: world.clone(), dir: dir.clone() });
    }
    if let Ok(mut g) = HOST_CONNS.lock() {
        g.clear();
    }
    let gen = HOST_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    HOST_RUNNING.store(1, Ordering::SeqCst);
    SERVER_CLIENTS.store(0, Ordering::SeqCst);
    SERVER_WORLD_DELTAS.store(0, Ordering::SeqCst);
    SERVER_WORLD_REJECTS.store(0, Ordering::SeqCst);
    HOST_RACE.store(0, Ordering::SeqCst);
    if let Ok(mut g) = HOST_LOCAL.lock() {
        *g = None;
    }
    if let Ok(mut g) = PENDING_INIT.lock() {
        *g = None;
    }
    if let Ok(mut g) = LAST_INIT.lock() {
        *g = None;
    }
    if let Ok(mut g) = LAST_SUBMIT.lock() {
        *g = None;
    }
    SERVER_LAST_WORLD.store(world.as_ref().map(|w| w.version).unwrap_or(0), Ordering::SeqCst);
    log(&format!(
        "start_host port={} password_len={} world={} version={} n={}",
        port,
        password.len(),
        world.is_some(),
        world.as_ref().map(|w| w.version).unwrap_or(0),
        world.as_ref().map(|w| w.len()).unwrap_or(0)
    ));
    std::thread::spawn(move || host_thread(gen, port, password));
}

pub fn stop_host() {
    HOST_GEN.fetch_add(1, Ordering::SeqCst);
    HOST_RUNNING.store(0, Ordering::SeqCst);
    SERVER_CLIENTS.store(0, Ordering::SeqCst);
    if let Ok(mut g) = HOST_CONNS.lock() {
        g.clear();
    }
    if let Ok(mut g) = HOST_STATE.lock() {
        *g = None;
    }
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

pub struct ClientShared {
    stop: AtomicBool,
    world: Mutex<World>,
    has_world: AtomicBool,
    last_seq: AtomicU32,
    applied: AtomicU32,
    connected: AtomicU32,
    denied: AtomicU32,
    reconnects: AtomicU32,
    world_applied: AtomicU32,
    race: AtomicU32,
    dir: PathBuf,
    conn: Mutex<Option<TcpStream>>,
}

impl ClientShared {
    fn new(race: u32, dir: PathBuf) -> ClientShared {
        ClientShared {
            stop: AtomicBool::new(false),
            world: Mutex::new(World { version: 0, owners: Vec::new(), flags: Vec::new() }),
            has_world: AtomicBool::new(false),
            last_seq: AtomicU32::new(0),
            applied: AtomicU32::new(0),
            connected: AtomicU32::new(0),
            denied: AtomicU32::new(0),
            reconnects: AtomicU32::new(0),
            world_applied: AtomicU32::new(0),
            race: AtomicU32::new(race),
            dir,
            conn: Mutex::new(None),
        }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.connected.store(0, Ordering::SeqCst);
    }

    pub fn world_snapshot(&self) -> Option<World> {
        if !self.has_world.load(Ordering::SeqCst) {
            return None;
        }
        self.world.lock().ok().map(|w| w.clone())
    }

    pub fn owners(&self) -> Option<Vec<u32>> {
        self.world_snapshot().map(|w| w.owners)
    }

    pub fn world_version(&self) -> Option<u32> {
        self.world_snapshot().map(|w| w.version)
    }

    pub fn race(&self) -> u32 {
        self.race.load(Ordering::SeqCst)
    }
}

fn send_client_line(shared: &ClientShared, line: &str) -> bool {
    match shared.conn.lock() {
        Ok(g) => match g.as_ref() {
            Some(s) => match s.try_clone() {
                Ok(mut c) => c.write_all(line.as_bytes()).is_ok(),
                Err(_) => false,
            },
            None => false,
        },
        Err(_) => false,
    }
}

pub fn client_send_init(shared: &Arc<ClientShared>, race: u32, owners: &[u32], flags: &[u32]) -> bool {
    if race == 0 || owners.len() != flags.len() || owners.is_empty() {
        return false;
    }
    let line = format!("WORLD_INIT {} {} {}\n", race, world::list_text(owners), world::list_text(flags));
    send_client_line(shared, &line)
}

pub fn client_set_race(shared: &Arc<ClientShared>, race: u32) -> bool {
    if race == 0 || shared.race.swap(race, Ordering::SeqCst) == race {
        return false;
    }
    send_client_line(shared, &format!("IDENT {}\n", race))
}

pub fn client_submit_delta(shared: &Arc<ClientShared>, base: u32, changes: &[(u32, u32, u32)]) -> bool {
    if changes.is_empty() {
        return false;
    }
    let mut line = format!("WORLD_DELTA {}", base);
    for &(terr, owner, flag) in changes {
        if flag == FLAG_KEEP {
            line.push_str(&format!(" {}:{}:-", terr, owner));
        } else {
            line.push_str(&format!(" {}:{}:{}", terr, owner, flag));
        }
    }
    line.push('\n');
    send_client_line(shared, &line)
}

fn run_client_session(shared: &Arc<ClientShared>, mut stream: TcpStream) -> bool {
    let dir = shared.dir.clone();
    let mut hdr = [0u8; HDR_LEN];
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            return true;
        }
        match read_exact_timeout(&mut stream, &mut hdr, Duration::from_secs(8)) {
            Ok(()) => {}
            Err(()) => return false,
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
        let magic = &hdr[0..4];
        if magic == MAGIC_SNAP {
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
            shared.last_seq.store(seq, Ordering::SeqCst);
            shared.applied.fetch_add(1, Ordering::SeqCst);
            log(&format!("client: got snapshot seq={} turn={} hash={:016x} size={}", seq, turn, h, payload.len()));
        } else if magic == MAGIC_WORLD {
            if kind != KIND_WORLD || len > MAX_PAYLOAD {
                log(&format!("client: bad world frame kind={} len={}", kind, len));
                return false;
            }
            let mut payload = vec![0u8; len];
            if read_exact_timeout(&mut stream, &mut payload, Duration::from_secs(10)).is_err() {
                log("client: world payload read timeout");
                return false;
            }
            let h = fnv64(&payload);
            if h != hash {
                log(&format!("client: world hash mismatch seq={} got={:016x} want={:016x}", seq, h, hash));
                continue;
            }
            if turn == WORLD_FULL_MARK {
                match world::decode_world_payload(&payload) {
                    Some((owners, flags)) => {
                        let w = World { version: seq, owners, flags };
                        let n = w.len();
                        if let Ok(mut g) = shared.world.lock() {
                            *g = w.clone();
                        }
                        shared.has_world.store(true, Ordering::SeqCst);
                        let _ = world::write_atomic(&dir.join("client_world.txt"), world::format_world(&w).as_bytes());
                        log(&format!("client: world full version={} n={}", w.version, n));
                    }
                    None => log("client: bad world full payload"),
                }
            } else {
                let changes = match world::decode_changes(&payload) {
                    Some(c) => c,
                    None => {
                        log("client: bad world delta payload");
                        continue;
                    }
                };
                let delta = WorldDelta { base: turn, version: seq, changes };
                let mut applied = false;
                let mut need_sync = false;
                if let Ok(mut g) = shared.world.lock() {
                    if shared.has_world.load(Ordering::SeqCst) {
                        match g.apply_checked(&delta) {
                            Ok(next) => {
                                *g = next.clone();
                                applied = true;
                                let _ = world::write_atomic(&dir.join("client_world.txt"), world::format_world(&next).as_bytes());
                                let _ = world::write_atomic(&dir.join("world_pending.txt"), world::format_delta(&delta).as_bytes());
                            }
                            Err(_) => need_sync = true,
                        }
                    } else {
                        need_sync = true;
                    }
                }
                if applied {
                    shared.world_applied.fetch_add(1, Ordering::SeqCst);
                    log(&format!("client: world delta applied base={} version={} changes={} n={}", delta.base, delta.version, delta.changes.len(), payload.len()));
                } else if need_sync {
                    let cur = shared.world_version().unwrap_or(0);
                    let _ = stream.write_all(format!("WORLD_SYNC {}\n", cur).as_bytes());
                    log(&format!("client: world delta out of sync base={} version={} local={} -> resync", delta.base, delta.version, cur));
                }
            }
        } else if magic == MAGIC_EVT {
            if len > 4096 {
                log(&format!("client: bad event len={}", len));
                continue;
            }
            let mut payload = vec![0u8; len];
            if read_exact_timeout(&mut stream, &mut payload, Duration::from_secs(10)).is_err() {
                log("client: event payload read timeout");
                return false;
            }
            let h = fnv64(&payload);
            if h != hash {
                log(&format!("client: event hash mismatch got={:016x} want={:016x}", h, hash));
                continue;
            }
            if kind == KIND_BATTLE_START {
                let scen = String::from_utf8_lossy(&payload).trim().to_string();
                log(&format!("client: battle start event scen=[{}]", scen));
                crate::net::request_auto_join(&scen);
            } else if kind == KIND_CONTROL {
                crate::control::on_state_payload(&payload);
            } else if kind == KIND_CURSOR {
                if let Some((x, y, valid)) = parse_cursor_payload(&payload) {
                    REMOTE_CURSOR_X.store(x.to_bits(), Ordering::SeqCst);
                    REMOTE_CURSOR_Y.store(y.to_bits(), Ordering::SeqCst);
                    REMOTE_CURSOR_VALID.store(if valid { 1 } else { 0 }, Ordering::SeqCst);
                    let now = now_ms() as u64;
                    REMOTE_CURSOR_MS.store(now, Ordering::SeqCst);
                    if now.saturating_sub(REMOTE_CURSOR_LOG_MS.load(Ordering::Relaxed)) > 1000 {
                        REMOTE_CURSOR_LOG_MS.store(now, Ordering::Relaxed);
                        log(&format!("client: cursor x={:.3} y={:.3} valid={}", x, y, valid));
                    }
                } else {
                    log("client: bad cursor payload");
                }
            } else {
                log(&format!("client: unknown event kind={}", kind));
            }
        } else {
            log("client: bad frame magic");
            return false;
        }
    }
}

fn client_thread(shared: Arc<ClientShared>, host: String, port: u16, password: String) {
    let mut backoff = Duration::from_millis(300);
    let mut first_fail = true;
    loop {
        if shared.stop.load(Ordering::SeqCst) {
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
                shared.reconnects.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(backoff);
                backoff = (backoff * 2).min(Duration::from_secs(2));
                continue;
            }
            Ok(mut stream) => {
                let _ = stream.set_nodelay(true);
                let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
                if stream.write_all(format!("HELLO {} {}\n", HELLO_EVENTS_VER, password).as_bytes()).is_err() {
                    std::thread::sleep(backoff);
                    continue;
                }
                let mut rbuf: Vec<u8> = Vec::new();
                let reply = read_line_timeout(&mut stream, &mut rbuf, Duration::from_secs(6));
                match reply {
                    Some(l) if l.starts_with("WELCOME") => {
                        first_fail = true;
                        backoff = Duration::from_millis(300);
                        let race = shared.race.load(Ordering::SeqCst);
                        log(&format!("client: connected to {} [{}] race={}", target, l, race));
                        match stream.try_clone() {
                            Ok(c) => {
                                if let Ok(mut g) = shared.conn.lock() {
                                    *g = Some(c);
                                }
                            }
                            Err(_) => {}
                        }
                        shared.connected.store(1, Ordering::SeqCst);
                        if race != 0 {
                            let _ = stream.write_all(format!("IDENT {}\n", race).as_bytes());
                        }
                        let _ = run_client_session(&shared, stream);
                        shared.connected.store(0, Ordering::SeqCst);
                        if let Ok(mut g) = shared.conn.lock() {
                            *g = None;
                        }
                        if shared.stop.load(Ordering::SeqCst) {
                            return;
                        }
                        shared.reconnects.fetch_add(1, Ordering::SeqCst);
                        log("client: disconnected, retry");
                        std::thread::sleep(Duration::from_millis(300));
                    }
                    Some(l) if l.starts_with("DENY") => {
                        shared.denied.fetch_add(1, Ordering::SeqCst);
                        log(&format!("client: denied by host [{}]", l));
                        std::thread::sleep(Duration::from_millis(1500));
                    }
                    _ => {
                        if first_fail {
                            log("client: no welcome reply");
                            first_fail = false;
                        }
                        shared.reconnects.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(backoff);
                        backoff = (backoff * 2).min(Duration::from_secs(2));
                    }
                }
            }
        }
    }
}

pub fn start_client_instance(host: &str, port: u16, password: &str, race: u32, dir: PathBuf) -> Arc<ClientShared> {
    let host = if host.trim().is_empty() { "127.0.0.1".to_string() } else { host.trim().to_string() };
    let port = if port == 0 { DEFAULT_PORT } else { port };
    let shared = Arc::new(ClientShared::new(race, dir));
    log(&format!("start_client host={} port={} password_len={} race={}", host, port, password.len(), race));
    let s2 = shared.clone();
    let pw = password.to_string();
    std::thread::spawn(move || client_thread(s2, host, port, pw));
    shared
}

pub fn start_client(host: &str, port: u16, password: String) {
    start_client_race(host, port, password, 0);
}

pub fn start_client_race(host: &str, port: u16, password: String, race: u32) {
    if let Ok(mut g) = ACTIVE_CLIENT.lock() {
        if let Some(old) = g.take() {
            old.stop();
        }
    }
    if let Ok(mut g) = LAST_SUBMIT.lock() {
        *g = None;
    }
    if let Ok(mut g) = LAST_INIT.lock() {
        *g = None;
    }
    let shared = start_client_instance(host, port, &password, race, sync_root());
    clear_remote_cursor();
    if let Ok(mut g) = ACTIVE_CLIENT.lock() {
        *g = Some(shared);
    }
}

pub fn stop_client() {
    clear_remote_cursor();
    if let Ok(mut g) = ACTIVE_CLIENT.lock() {
        if let Some(c) = g.take() {
            c.stop();
        }
    }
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

fn apply_request(req: &Request) {
    let port: u16 = req.port.trim().parse::<u16>().ok().filter(|&p| p != 0).unwrap_or(DEFAULT_PORT);
    let forced = env_forced() != 4;
    if let Ok(mut g) = STORED_PASS.lock() {
        *g = req.pass.clone();
    }
    if let Ok(mut g) = STORED_HOST.lock() {
        *g = req.host.clone();
    }
    if req.action.eq_ignore_ascii_case("join") {
        if !forced {
            let _ = crate::metamap::metamap_sync_set_role(2);
        }
        let role = crate::metamap::metamap_sync_role();
        let addr = req.host.rsplit_once('@').map(|(_, b)| b.trim()).unwrap_or(req.host.trim());
        log(&format!("request join host={} addr={} port={} forced={} race={} sync_role={}", req.host, addr, port, forced, req.race, role));
        start_client_race(addr, port, req.pass.clone(), req.race);
    } else if req.action.eq_ignore_ascii_case("host") || req.action.eq_ignore_ascii_case("campaign_test") || req.action.eq_ignore_ascii_case("campaigntest") {
        if !forced {
            let _ = crate::metamap::metamap_sync_set_role(1);
        }
        log(&format!("request host action={} port={} forced={} race={}", req.action, port, forced, req.race));
        start_host(port, req.pass.clone());
        HOST_RACE.store(req.race, Ordering::SeqCst);
        let role = crate::metamap::metamap_sync_role();
        log(&format!("request host sync_role={}", role));
    }
}

fn world_tick() {
    let dir = sync_root();
    let pending = dir.join("world_pending.txt");
    if !pending.exists() {
        return;
    }
    let active = match ACTIVE_CLIENT.lock() {
        Ok(g) => g.clone(),
        Err(_) => None,
    };
    let host_has_world = HOST_RUNNING.load(Ordering::SeqCst) != 0 && host_world_snapshot().is_some();
    let client_has_world = active.as_ref().map(|c| c.has_world.load(Ordering::SeqCst)).unwrap_or(false);
    if !host_has_world && !client_has_world {
        return;
    }
    if !crate::metamap::has_backend() {
        return;
    }
    let text = match std::fs::read_to_string(&pending) {
        Ok(t) => t,
        Err(_) => return,
    };
    let delta = match world::parse_delta(&text) {
        Some(d) => d,
        None => return,
    };
    let mut cmp = match crate::metamap::metamap_capture() {
        Some(b) => b,
        None => return,
    };
    if world::apply_delta_to_cmp(&mut cmp, &delta).is_err() {
        log(&format!("world: delta apply failed base={} version={}", delta.base, delta.version));
        return;
    }
    let mut cmd_meta = String::new();
    if let Some(race) = crate::metamap::local_race() {
        if let Some((from, to)) = crate::metamap::relocate_commander(&mut cmp, race) {
            cmd_meta = format!("commander_race={}\ncommander_from={}\ncommander_to={}\n", race, from, to);
            log(&format!("world: commander relocated race={} from={} to={}", race, from, to));
        }
    }
    let ok = crate::metamap::metamap_apply_now(&cmp);
    let owners_text = crate::metamap::territory_owners(&cmp).map(|v| world::list_text(&v)).unwrap_or_default();
    let flags_text = crate::metamap::territory_flags(&cmp).map(|v| world::list_text(&v)).unwrap_or_default();
    let mut meta = format!(
        "version={}\nbase={}\nchanges={}\nok={}\nowners={}\nflags={}\n",
        delta.version,
        delta.base,
        delta.changes.len(),
        ok as u8,
        owners_text,
        flags_text
    );
    meta.push_str(&cmd_meta);
    if ok {
        if let Some(c2) = crate::metamap::metamap_capture() {
            let vo = crate::metamap::territory_owners(&c2).map(|v| world::list_text(&v)).unwrap_or_default();
            let vf = crate::metamap::territory_flags(&c2).map(|v| world::list_text(&v)).unwrap_or_default();
            meta.push_str(&format!("verify_owners={}\nverify_flags={}\n", vo, vf));
        }
    }
    meta.push_str(&format!("time_ms={}\n", now_ms()));
    let _ = world::write_atomic(&dir.join("world_applied.meta"), meta.as_bytes());
    if ok {
        let _ = std::fs::remove_file(&pending);
    }
    log(&format!("world: applied local delta base={} version={} changes={} ok={}", delta.base, delta.version, delta.changes.len(), ok));
}

fn autogen_tick() {
    if !AUTOGEN.load(Ordering::SeqCst) {
        return;
    }
    let host_on = HOST_RUNNING.load(Ordering::SeqCst) != 0;
    let active = match ACTIVE_CLIENT.lock() {
        Ok(g) => g.clone(),
        Err(_) => None,
    };
    let has_backend = crate::metamap::has_backend();
    if let Some(c) = active.as_ref() {
        if c.connected.load(Ordering::SeqCst) != 0 && c.race.load(Ordering::SeqCst) == 0 && has_backend {
            if let Some(r) = crate::metamap::local_race() {
                if client_set_race(c, r) {
                    log(&format!("client: race detected from campaign: {}", r));
                }
            }
        }
    }
    let host_world = if host_on { host_world_snapshot() } else { None };
    let client_ready = active
        .as_ref()
        .map(|c| c.connected.load(Ordering::SeqCst) != 0 && c.has_world.load(Ordering::SeqCst))
        .unwrap_or(false);
    let client_needs_init = active
        .as_ref()
        .map(|c| c.connected.load(Ordering::SeqCst) != 0 && !c.has_world.load(Ordering::SeqCst) && c.race.load(Ordering::SeqCst) != 0)
        .unwrap_or(false);
    let host_needs_local = host_on && host_world.is_none();
    if !client_ready && !client_needs_init && host_world.is_none() && !host_needs_local {
        return;
    }
    if !has_backend {
        return;
    }
    let dir = sync_root();
    let hdir = host_dir();
    if dir.join("world_pending.txt").exists() || (host_on && hdir.join("world_pending.txt").exists()) {
        return;
    }
    let cmp = match crate::metamap::metamap_capture() {
        Some(b) => b,
        None => return,
    };
    let lo = match crate::metamap::territory_owners(&cmp) {
        Some(v) => v,
        None => return,
    };
    let lf = match crate::metamap::territory_flags(&cmp) {
        Some(v) => v,
        None => return,
    };
    if host_on {
        let mut race = HOST_RACE.load(Ordering::SeqCst);
        if race == 0 {
            if let Some(r) = crate::metamap::local_race() {
                HOST_RACE.store(r, Ordering::SeqCst);
                race = r;
                log(&format!("host: race detected from campaign: {}", r));
            }
        }
        if let Ok(mut g) = HOST_LOCAL.lock() {
            *g = Some((lo.clone(), lf.clone()));
        }
        if host_world.is_none() {
            let pend = match PENDING_INIT.lock() {
                Ok(mut g) => g.take(),
                Err(_) => None,
            };
            if let Some((crace, co, cf)) = pend {
                match host_try_init(crace, &co, &cf) {
                    Ok(w) => {
                        log(&format!("host: world init accepted race={} version={} n={}", crace, w.version, w.len()));
                    }
                    Err(e) => {
                        SERVER_WORLD_REJECTS.fetch_add(1, Ordering::SeqCst);
                        log(&format!("host: world init rejected reason={} race={}", e.tag(), crace));
                    }
                }
            }
            return;
        }
        let world = match host_world {
            Some(w) => w,
            None => return,
        };
        if race == 0 {
            return;
        }
        let changes = world::local_delta(&lo, &lf, &world, race);
        if !changes.is_empty() {
            match submit_world_delta(race, world.version, &changes) {
                Ok(d) => {
                    let _ = std::fs::remove_file(hdir.join("world_pending.txt"));
                    log(&format!("host: local delta accepted base={} version={} changes={}", d.base, d.version, d.changes.len()));
                }
                Err(e) => log(&format!("host: local delta rejected reason={} changes={}", e.tag(), changes.len())),
            }
            return;
        }
        let pull = world::pull_delta(&lo, &lf, &world, race);
        if !pull.is_empty() {
            let d = WorldDelta { base: world.version, version: world.version, changes: pull.clone() };
            host_persist_pending(&hdir, &d);
            log(&format!("host: local pull queued version={} changes={}", world.version, pull.len()));
        }
    } else if let Some(c) = active {
        if client_ready {
            let race = c.race.load(Ordering::SeqCst);
            if race != 0 {
                let world = match c.world_snapshot() {
                    Some(w) => w,
                    None => return,
                };
                let changes = world::local_delta(&lo, &lf, &world, race);
                if !changes.is_empty() {
                    let dup = match LAST_SUBMIT.lock() {
                        Ok(g) => g.as_ref() == Some(&(world.version, changes.clone())),
                        Err(_) => false,
                    };
                    if !dup {
                        if let Ok(mut g) = LAST_SUBMIT.lock() {
                            *g = Some((world.version, changes.clone()));
                        }
                        if client_submit_delta(&c, world.version, &changes) {
                            log(&format!(
                                "client: local delta sent base={} version={} changes={}",
                                world.version,
                                world.version.wrapping_add(1),
                                changes.len()
                            ));
                        }
                    }
                }
                let pull = world::pull_delta(&lo, &lf, &world, race);
                if !pull.is_empty() {
                    let d = WorldDelta { base: world.version, version: world.version, changes: pull.clone() };
                    let _ = world::write_atomic(&dir.join("world_pending.txt"), world::format_delta(&d).as_bytes());
                    log(&format!("client: local pull queued version={} changes={}", world.version, pull.len()));
                }
            }
        } else if client_needs_init {
            let race = c.race.load(Ordering::SeqCst);
            let key = format!("{}/{}/{}", race, world::list_text(&lo), world::list_text(&lf));
            let dup = match LAST_INIT.lock() {
                Ok(g) => g.as_ref().map(|(r, k)| *r == race && *k == key).unwrap_or(false),
                Err(_) => false,
            };
            if !dup {
                if let Ok(mut g) = LAST_INIT.lock() {
                    *g = Some((race, key));
                }
                if client_send_init(&c, race, &lo, &lf) {
                    log(&format!("client: world init sent race={} n={}", race, lo.len()));
                }
            }
        }
    }
}

pub fn syncnet_tick() {
    let n = TICKS.fetch_add(1, Ordering::Relaxed);
    let req = match std::env::var("KRONUS_SYNC_REQ") {
        Ok(p) if !p.trim().is_empty() => PathBuf::from(p.trim()),
        _ => game_dir().join("KronusCoop").join("coop_request.txt"),
    };
    match std::fs::read_to_string(&req) {
        Ok(body) => {
            let mut last = match LAST_BODY.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            if *last != body {
                *last = body.clone();
                drop(last);
                if let Some(r) = parse_request(&body) {
                    apply_request(&r);
                }
            }
        }
        Err(_) => {
            if let Ok(mut last) = LAST_BODY.lock() {
                last.clear();
            }
        }
    }
    world_tick();
    if n % 120 == 0 {
        autogen_tick();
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
    let active = match ACTIVE_CLIENT.lock() {
        Ok(g) => g.clone(),
        Err(_) => None,
    };
    let hw = host_world_snapshot();
    let (world_version, world_applied) = match &active {
        Some(c) => (c.world_version().unwrap_or(0), c.world_applied.load(Ordering::SeqCst)),
        None => (0, 0),
    };
    format!(
        "host_running={} clients={} server_last_seq={} world={} world_version={} deltas={} rejects={} race={}\nclient_running={} connected={} denied={} last_seq={} applied={} reconnects={} world_version={} world_applied={} race={}\nroot={}\n",
        HOST_RUNNING.load(Ordering::SeqCst),
        SERVER_CLIENTS.load(Ordering::SeqCst),
        SERVER_LAST_SEQ.load(Ordering::SeqCst),
        hw.is_some() as u8,
        hw.as_ref().map(|w| w.version).unwrap_or(0),
        SERVER_WORLD_DELTAS.load(Ordering::SeqCst),
        SERVER_WORLD_REJECTS.load(Ordering::SeqCst),
        HOST_RACE.load(Ordering::SeqCst),
        active.is_some() as u8,
        active.as_ref().map(|c| c.connected.load(Ordering::SeqCst)).unwrap_or(0),
        active.as_ref().map(|c| c.denied.load(Ordering::SeqCst)).unwrap_or(0),
        active.as_ref().map(|c| c.last_seq.load(Ordering::SeqCst)).unwrap_or(0),
        active.as_ref().map(|c| c.applied.load(Ordering::SeqCst)).unwrap_or(0),
        active.as_ref().map(|c| c.reconnects.load(Ordering::SeqCst)).unwrap_or(0),
        world_version,
        world_applied,
        active.as_ref().map(|c| c.race.load(Ordering::SeqCst)).unwrap_or(0),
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
pub extern "C" fn syncnet_client_race_export(host: *const u8, port: u32, password: *const u8, race: u32) -> i32 {
    if host.is_null() || password.is_null() {
        return 0;
    }
    let h = unsafe { std::ffi::CStr::from_ptr(host as *const i8) };
    let p = unsafe { std::ffi::CStr::from_ptr(password as *const i8) };
    start_client_race(h.to_str().unwrap_or(""), port as u16, p.to_str().unwrap_or("").to_string(), race);
    1
}

#[no_mangle]
pub extern "C" fn syncnet_submit_delta_export(terr: u32, owner: u32, flag: u32) -> i32 {
    let active = match ACTIVE_CLIENT.lock() {
        Ok(g) => g.clone(),
        Err(_) => None,
    };
    let c = match active {
        Some(c) => c,
        None => return 0,
    };
    let base = match c.world_version() {
        Some(v) => v,
        None => return 0,
    };
    if client_submit_delta(&c, base, &[(terr, owner, flag)]) {
        1
    } else {
        0
    }
}

#[no_mangle]
pub extern "C" fn syncnet_stop_export() -> i32 {
    stop_all();
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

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
            std::thread::sleep(Duration::from_millis(40));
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

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("krns_syncnet_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn syncnet_roundtrip() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_root("mode1");
        std::env::set_var("KRONUS_SYNC_DIR", &dir);
        let s1 = load_or_fake(r"D:\Dev\AgentWork\scratch\dow-coop\A2_patched.cmp", 1);
        let s2 = load_or_fake(r"D:\Dev\AgentWork\scratch\dow-coop\A2_live3.cmp", 2);
        let s3 = load_or_fake(r"D:\Dev\AgentWork\scratch\dow-coop\A7_ss_new.cmp", 3);
        write_snap(&dir, 1, 5, &s1);
        write_snap(&dir, 1, 5, &s1);
        let port = free_port();
        start_host_at(port, "secret".to_string(), dir.clone());
        std::thread::sleep(Duration::from_millis(300));

        let bad = start_client_instance("127.0.0.1", port, "wrong", 0, dir.clone());
        assert!(wait_for(4000, || bad.denied.load(Ordering::SeqCst) >= 1), "wrong password must be denied");
        assert!(!dir.join("incoming.cmp").exists(), "no incoming on denied");
        assert_eq!(bad.last_seq.load(Ordering::SeqCst), 0);
        bad.stop();

        let c = start_client_instance("127.0.0.1", port, "secret", 0, dir.clone());
        assert!(wait_for(5000, || c.last_seq.load(Ordering::SeqCst) == 1), "seq 1 received");
        assert_eq!(std::fs::read(dir.join("incoming.cmp")).unwrap(), s1);

        write_snap(&dir, 2, 6, &s2);
        assert!(wait_for(5000, || c.last_seq.load(Ordering::SeqCst) == 2), "seq 2 received");
        assert_eq!(std::fs::read(dir.join("incoming.cmp")).unwrap(), s2);
        assert!(c.world_version().is_none(), "mode 1 must not produce world state");

        stop_host();
        std::thread::sleep(Duration::from_millis(200));
        write_snap(&dir, 3, 7, &s3);
        start_host_at(port, "secret".to_string(), dir.clone());
        assert!(wait_for(8000, || c.last_seq.load(Ordering::SeqCst) == 3), "seq 3 after reconnect");
        assert_eq!(std::fs::read(dir.join("incoming.cmp")).unwrap(), s3);
        assert!(c.applied.load(Ordering::SeqCst) >= 3);
        c.stop();
        stop_all();
        println!("{}", syncnet_status());
    }

    #[test]
    fn syncnet_mode2_world_delta() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = temp_root("mode2");
        let host_dir = root.join("host");
        std::fs::create_dir_all(&host_dir).unwrap();
        std::env::set_var("KRONUS_SYNC_DIR", &root);
        let cmp = load_or_fake(r"D:\Dev\AgentWork\scratch\dow-coop\A2_patched.cmp", 7);
        let base_world = match World::from_cmp(&cmp, 0) {
            Some(w) => w,
            None => World { version: 0, owners: (0..25u32).map(|i| 1 + i % 5).collect(), flags: (0..25u32).map(|i| if i == 0 { 10 } else { 3 }).collect() },
        };
        std::fs::write(host_dir.join("world.cmp"), &cmp).unwrap();
        let n = base_world.len();
        let port = free_port();
        start_host_at(port, "pw2".to_string(), host_dir.clone());
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(host_world_snapshot().unwrap().version, 0);

        let race_a = base_world.owners[0];
        let race_b = match base_world.owners.iter().find(|&&o| o != race_a) {
            Some(&o) => o,
            None => 2,
        };
        assert_ne!(race_a, race_b);
        let target = 2usize.min(n - 1);
        let other = (3usize).min(n - 1);
        let c1 = start_client_instance("127.0.0.1", port, "pw2", race_a, root.join("c1"));
        let c2 = start_client_instance("127.0.0.1", port, "pw2", race_b, root.join("c2"));
        assert!(wait_for(5000, || c1.owners() == Some(base_world.owners.clone()) && c2.owners() == Some(base_world.owners.clone())), "both clients get full world");
        assert_eq!(c1.world_version(), Some(0));
        assert_eq!(c2.world_version(), Some(0));

        let changes = vec![(target as u32, race_a, FLAG_KEEP), (other as u32, race_a, 7u32)];
        assert!(client_submit_delta(&c1, 0, &changes), "submit from c1");
        assert!(wait_for(5000, || {
            let ok = |c: &Arc<ClientShared>| {
                c.world_snapshot()
                    .map(|w| w.version == 1 && w.owners[target] == race_a && w.owners[other] == race_a && w.flags[other] == 7 && w.flags[target] == base_world.flags[target])
                    .unwrap_or(false)
            };
            ok(&c1) && ok(&c2)
        }), "both clients apply delta from c1");
        assert_eq!(host_world_snapshot().unwrap().version, 1);
        assert_eq!(c1.owners(), c2.owners());
        assert_eq!(host_world_snapshot().unwrap().owners, c1.owners().unwrap());
        assert_eq!(host_world_counters(), (1, 0));

        assert!(client_submit_delta(&c2, 0, &[(other as u32, race_b, FLAG_KEEP)]), "stale base submit");
        assert!(wait_for(4000, || host_world_counters().1 == 1), "stale version rejected");
        assert_eq!(host_world_snapshot().unwrap().version, 1);
        assert_eq!(c1.owners().unwrap()[other], race_a);
        assert_eq!(c2.owners().unwrap()[other], race_a);

        assert!(client_submit_delta(&c2, 1, &[(other as u32, race_a, FLAG_KEEP)]), "wrong writer submit");
        assert!(wait_for(4000, || host_world_counters().1 == 2), "foreign owner rejected");
        assert_eq!(host_world_snapshot().unwrap().version, 1);
        assert_eq!(c1.world_version(), Some(1));
        assert_eq!(c2.world_version(), Some(1));

        assert!(client_submit_delta(&c2, 1, &[(other as u32, race_b, FLAG_KEEP)]), "valid submit from c2");
        assert!(wait_for(5000, || c1.world_version() == Some(2) && c2.world_version() == Some(2)), "delta from c2 applied by both");
        assert_eq!(c1.owners(), c2.owners());
        assert_eq!(c1.owners().unwrap()[other], race_b);
        assert_eq!(host_world_snapshot().unwrap().version, 2);
        assert_eq!(host_world_counters(), (2, 2));

        let c3 = start_client_instance("127.0.0.1", port, "pw2", 4, root.join("c3"));
        assert!(wait_for(5000, || c3.world_version() == Some(2)), "late client gets full world");
        assert_eq!(c3.owners(), c1.owners());
        let txt = std::fs::read_to_string(host_dir.join("world_state.txt")).unwrap();
        assert_eq!(world::parse_world(&txt).unwrap().version, 2);

        let c4 = start_client_instance("127.0.0.1", port, "pw2", 0, root.join("c4"));
        assert!(wait_for(5000, || c4.world_version() == Some(2)), "observer gets full world");
        assert!(client_submit_delta(&c4, 2, &[(4u32, race_b, FLAG_KEEP)]));
        assert!(wait_for(4000, || host_world_counters().1 == 3), "observer delta must be rejected");
        assert_eq!(host_world_snapshot().unwrap().version, 2);
        assert!(client_set_race(&c4, race_b), "late race ident");
        std::thread::sleep(Duration::from_millis(300));
        assert!(client_submit_delta(&c4, 2, &[(4u32, race_b, FLAG_KEEP)]));
        assert!(wait_for(5000, || c1.world_version() == Some(3) && c2.world_version() == Some(3) && c4.world_version() == Some(3)), "late identified client delta applied");
        assert_eq!(c1.owners(), c4.owners());
        assert_eq!(host_world_snapshot().unwrap().owners[4], race_b);
        assert_eq!(host_world_counters(), (3, 3));

        c1.stop();
        c2.stop();
        c3.stop();
        c4.stop();
        stop_all();
        println!("{}", syncnet_status());
    }

    #[test]
    fn syncnet_mode2_init_world() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = temp_root("init");
        let host_dir = root.join("host");
        std::fs::create_dir_all(&host_dir).unwrap();
        std::env::set_var("KRONUS_SYNC_DIR", &root);
        let ho: Vec<u32> = vec![1, 1, 6, 5, 6, 6, 7, 7, 5, 2, 5, 7, 3, 2, 5, 7, 3, 2, 5, 3, 2, 5, 5, 5, 2];
        let hf: Vec<u32> = vec![10, 4, 3, 6, 4, 6, 10, 8, 3, 10, 1, 7, 6, 4, 7, 5, 10, 7, 10, 3, 4, 3, 4, 10, 3];
        let mut ca_o = ho.clone();
        let mut ca_f = hf.clone();
        for &t in &[0usize, 1, 6, 7] {
            ca_o[t] = 8;
            ca_f[t] = if t == 0 { 7 } else { 5 };
        }
        let mut bad_o = ho.clone();
        let mut bad_f = hf.clone();
        bad_o[3] = 7;
        bad_f[3] = 4;
        bad_o[10] = 7;
        let port = free_port();
        start_host_at(port, "pw3".to_string(), host_dir.clone());
        host_set_local(5, ho.clone(), hf.clone());
        std::thread::sleep(Duration::from_millis(250));
        assert!(host_world_snapshot().is_none());
        let cbad = start_client_instance("127.0.0.1", port, "pw3", 0, root.join("bad"));
        let ca = start_client_instance("127.0.0.1", port, "pw3", 0, root.join("ca"));
        assert!(wait_for(4000, || cbad.connected.load(Ordering::SeqCst) != 0 && ca.connected.load(Ordering::SeqCst) != 0), "clients connected");
        assert!(client_send_init(&cbad, 7, &bad_o, &bad_f));
        assert!(wait_for(4000, || host_world_counters().1 == 1), "overlap with host home rejected");
        assert!(host_world_snapshot().is_none());
        assert!(cbad.world_version().is_none());
        assert!(client_send_init(&ca, 8, &ca_o, &ca_f));
        assert!(wait_for(5000, || ca.world_version() == Some(0) && host_world_snapshot().is_some()), "merged world v0");
        let w = host_world_snapshot().unwrap();
        assert_eq!(w.version, 0);
        for t in 0..25usize {
            if ca_o[t] == 8 {
                assert_eq!(w.owners[t], 8);
                assert_eq!(w.flags[t], ca_f[t]);
            } else {
                assert_eq!(w.owners[t], ho[t]);
                assert_eq!(w.flags[t], hf[t]);
            }
        }
        assert_eq!(w.owners[3], 5);
        assert_eq!(ca.owners(), Some(w.owners.clone()));
        assert_eq!(cbad.world_version(), Some(0));
        assert!(host_dir.join("world_pending.txt").exists(), "host pull queued for local campaign");
        assert!(world::parse_delta(&std::fs::read_to_string(host_dir.join("world_pending.txt")).unwrap()).unwrap().changes.contains(&(0u32, 8u32, 7u32)));
        let cb = start_client_instance("127.0.0.1", port, "pw3", 8, root.join("cb"));
        assert!(wait_for(5000, || cb.owners() == Some(w.owners.clone())), "late client gets merged world");
        assert!(client_send_init(&cb, 8, &ca_o, &ca_f));
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(host_world_snapshot().unwrap(), w);
        assert_eq!(host_world_counters(), (0, 1));
        assert!(client_submit_delta(&ca, 0, &[(4u32, 8, FLAG_KEEP)]));
        assert!(wait_for(5000, || ca.world_version() == Some(1) && cb.world_version() == Some(1)), "delta after init");
        assert_eq!(ca.owners().unwrap()[4], 8);
        assert_eq!(cb.owners().unwrap()[4], 8);
        assert_eq!(host_world_snapshot().unwrap().owners[4], 8);
        assert!(client_submit_delta(&cb, 0, &[(5u32, 8, FLAG_KEEP)]));
        assert!(wait_for(4000, || host_world_counters().1 == 2), "stale base after init");
        assert!(client_submit_delta(&cb, 1, &[(5u32, 5, FLAG_KEEP)]));
        assert!(wait_for(4000, || host_world_counters().1 == 3), "foreign owner after init");
        assert_eq!(host_world_snapshot().unwrap().version, 1);
        assert_eq!(host_world_counters(), (1, 3));
        cbad.stop();
        ca.stop();
        cb.stop();
        stop_all();
        println!("{}", syncnet_status());
    }

    #[test]
    fn battle_event_frame_layout() {
        let payload = b"coop_4p_eres_badlands";
        let f = make_frame(MAGIC_EVT, KIND_BATTLE_START, 1, 0, fnv64(payload), payload);
        assert_eq!(f.len(), HDR_LEN + payload.len());
        assert_eq!(&f[0..4], MAGIC_EVT);
        assert_eq!(u16::from_le_bytes([f[4], f[5]]), PROTO);
        assert_eq!(u16::from_le_bytes([f[6], f[7]]), KIND_BATTLE_START);
        let hl = u64::from_le_bytes([f[16], f[17], f[18], f[19], f[20], f[21], f[22], f[23]]);
        assert_eq!(hl, fnv64(payload));
        assert_eq!(u32::from_le_bytes([f[24], f[25], f[26], f[27]]) as usize, payload.len());
        assert_eq!(&f[HDR_LEN..], payload);
        assert_ne!(MAGIC_EVT, MAGIC_SNAP);
        assert_ne!(MAGIC_EVT, MAGIC_WORLD);
        assert_eq!(HELLO_EVENTS_VER, "2");
        assert_ne!(HELLO_EVENTS_VER, "1");
    }

    #[test]
    fn cursor_payload_and_normalization() {
        let p = encode_cursor_payload(0.5, 0.25, true);
        assert_eq!(p, "0.5000,0.2500,1");
        assert_eq!(parse_cursor_payload(p.as_bytes()), Some((0.5, 0.25, true)));
        assert_eq!(parse_cursor_payload(b"0.2,0.3,0"), Some((0.2, 0.3, false)));
        assert!(parse_cursor_payload(b"1.2,0.3,1").is_none());
        assert!(parse_cursor_payload(b"-0.1,0.3,1").is_none());
        assert!(parse_cursor_payload(b"bad").is_none());
        assert!(parse_cursor_payload(b"0.1,0.2,1,9").is_none());
        assert_eq!(normalize_cursor(50, 25, 200, 100), (0.25, 0.25, true));
        assert_eq!(normalize_cursor(250, 25, 200, 100), (1.0, 0.25, false));
        assert_eq!(normalize_cursor(-10, 25, 200, 100), (0.0, 0.25, false));
        assert_eq!(normalize_cursor(10, 10, 0, 100), (0.0, 0.0, false));
        assert_eq!(parse_cursor_override("0.5,0.5"), Some((0.5, 0.5, true)));
        assert_eq!(parse_cursor_override("0.25,0.75,0"), Some((0.25, 0.75, false)));
        assert!(parse_cursor_override("2,0.5").is_none());
    }

    #[test]
    fn control_sync_roundtrip() {
        let _sync = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ctl = crate::control::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_root("control");
        std::env::set_var("KRONUS_SYNC_DIR", &dir);
        let port = free_port();
        start_host_at(port, "pw".to_string(), dir.clone());
        std::thread::sleep(Duration::from_millis(250));
        let c = start_client_instance("127.0.0.1", port, "pw", 0, dir.clone());
        *ACTIVE_CLIENT.lock().unwrap() = Some(c.clone());
        assert!(wait_for(5000, || c.connected.load(Ordering::SeqCst) == 1), "client connected");
        assert!(wait_for(
            5000,
            || HOST_CONNS.lock().map(|g| g.iter().any(|e| e.2)).unwrap_or(false)
        ), "host sees event-capable client");

        assert!(send_client_ctrl("CTRL CLAIM 1003 3:50000,2:2513\n"), "send CTRL line");
        assert!(wait_for(5000, || {
            crate::control::take_host_lines_for_test()
                .iter()
                .any(|l| l == "CTRL CLAIM 1003 3:50000,2:2513")
        }), "host receives CTRL line");

        crate::control::apply_wire_state_for_test("S|500|");
        assert_eq!(broadcast_event(KIND_CONTROL, b"S|501|3:50000:1000|2:2513:1003"), 1);
        assert!(wait_for(5000, || {
            let t = crate::control::table_snapshot_for_test();
            t.contains(&(3, 50000, 1000)) && t.contains(&(2, 2513, 1003))
        }), "client applies control state frame");
        c.stop();
        stop_all();
        if let Ok(mut g) = ACTIVE_CLIENT.lock() {
            *g = None;
        }
    }
}
