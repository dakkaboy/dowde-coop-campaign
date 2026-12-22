use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleA(name: *const u8) -> *mut c_void;
    fn GetModuleHandleExA(flags: u32, name: *const c_void, out: *mut *mut c_void) -> i32;
}

const SCENARIO: &str = "coop_kronus_deimos_peninsula";

const MODE_NONE: u32 = 0;
const MODE_HOST: u32 = 1;
const MODE_JOIN: u32 = 2;
const MODE_START: u32 = 3;

static MODE: AtomicU32 = AtomicU32::new(MODE_NONE);
static STAGE: AtomicU32 = AtomicU32::new(0);
static TICKS: AtomicU32 = AtomicU32::new(0);
static MAXP: AtomicU32 = AtomicU32::new(2);
static INITED: AtomicU32 = AtomicU32::new(0);
static W40K: AtomicUsize = AtomicUsize::new(0);
static HOST_FILTER: Mutex<String> = Mutex::new(String::new());
static PASSWORD: Mutex<String> = Mutex::new(String::new());
static OBSERVER: AtomicUsize = AtomicUsize::new(0);
static LIST_REQUESTED: AtomicU32 = AtomicU32::new(0);
static JOIN_SENT: AtomicU32 = AtomicU32::new(0);
static START_SENT: AtomicU32 = AtomicU32::new(0);
static PENDING_START: AtomicU32 = AtomicU32::new(0);
static SESSIONS: Mutex<Vec<(String, [usize; 2])>> = Mutex::new(Vec::new());

fn game_dir() -> String {
    let mut dir = crate::orig_dir();
    while dir.last() == Some(&b'\\') || dir.last() == Some(&b'/') {
        dir.pop();
    }
    String::from_utf8_lossy(&dir).into_owned()
}

fn log(msg: &str) {
    use std::io::Write;
    let path = format!("{}\\KronusCoop\\coop_net.log", game_dir());
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{}", msg);
    }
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

unsafe fn call1(f: usize, a: usize) -> usize {
    let func: extern "system" fn(usize) -> usize = std::mem::transmute(f);
    func(a)
}

unsafe fn call2(f: usize, a: usize, b: usize) -> usize {
    let func: extern "system" fn(usize, usize) -> usize = std::mem::transmute(f);
    func(a, b)
}

unsafe fn call4(f: usize, a: usize, b: usize, c: usize, d: usize) -> usize {
    let func: extern "system" fn(usize, usize, usize, usize) -> usize = std::mem::transmute(f);
    func(a, b, c, d)
}

unsafe fn read_u64(addr: usize) -> usize {
    if addr == 0 {
        0
    } else {
        *(addr as *const usize)
    }
}

fn wstring_from(buf: &[u8]) -> String {
    unsafe {
    if buf.len() < 0x20 {
        return String::new();
    }
    let ptr = usize::from_le_bytes(buf[0..8].try_into().unwrap());
    let len = usize::from_le_bytes(buf[0x10..0x18].try_into().unwrap()) as usize;
    let cap = usize::from_le_bytes(buf[0x18..0x20].try_into().unwrap()) as usize;
    let data = if cap > 7 { ptr } else { buf.as_ptr() as usize };
    if data == 0 || len == 0 || len > 256 {
        return String::new();
    }
    let slice = std::slice::from_raw_parts(data as *const u16, len);
    String::from_utf16_lossy(slice)
    }
}

static OBS_VTABLE: OnceLock<[usize; 2]> = OnceLock::new();

extern "system" fn obs_cb(_obs: *mut c_void, evt: usize) -> usize {
    unsafe {
        let w40k = W40K.load(Ordering::Relaxed);
        if evt == 0 || w40k == 0 {
            return 0;
        }
        let vt = read_u64(evt);
        if vt == w40k + 0x1341fb0 || vt == w40k + 0x1341fc0 {
            let mut out = [0u8; 32];
            call2(w40k + 0xd101e0, evt + 0x10, out.as_mut_ptr() as usize);
            let name = wstring_from(&out);
            let pair = [read_u64(evt + 0x10), read_u64(evt + 0x18)];
            log(&format!(
                "session event vt={:x} name=[{}] ptr={:x} next={}",
                vt.wrapping_sub(w40k),
                name,
                pair[0],
                name.chars().next().map(|c| c as u32 == 0x20).unwrap_or(false)
            ));
            let mut list = SESSIONS.lock().unwrap();
            if let Some(e) = list.iter_mut().find(|e| e.1[0] == pair[0]) {
                e.0 = name;
                e.1 = pair;
            } else {
                list.push((name, pair));
            }
        }
        0
    }
}

fn pin() {
    if INITED.swap(1, Ordering::SeqCst) != 0 {
        return;
    }
    unsafe {
        let mut h: *mut c_void = std::ptr::null_mut();
        GetModuleHandleExA(0x1 | 0x4, net_tick as *const c_void, &mut h);
    }
}

pub fn net_tick() {
    pin();
    unsafe {
        tick();
    }
}

unsafe fn send_input(lobby: usize, ev: &mut [usize; 8]) {
    let lvt = read_u64(lobby);
    let slot6 = read_u64(lvt + 0x30);
    call2(slot6, lobby, ev.as_mut_ptr() as usize);
}

unsafe fn human_slots(w40k: usize, app: usize) -> (usize, [u32; 8]) {
    let mut types = [0u32; 8];
    let gs = call1(w40k + 0xbd6c70, app);
    if gs == 0 {
        return (0, types);
    }
    let n = call1(w40k + 0xbf69f0, gs);
    let mut humans = 0;
    for i in 0..n.min(8) {
        let slot = call2(w40k + 0xbf7cf0, gs, i);
        if slot != 0 {
            let t = *(slot as *const u32);
            types[i] = t;
            if t == 0 {
                humans += 1;
            }
        }
    }
    (humans, types)
}

unsafe fn tick() {
    let stage = STAGE.load(Ordering::Relaxed);
    if stage == 0 {
        let dir = game_dir();
        let req = format!("{}\\KronusCoop\\coop_request.txt", dir);
        let body = match std::fs::read_to_string(&req) {
            Ok(b) => b,
            Err(_) => return,
        };
        let _ = std::fs::remove_file(&req);
        let (action, host, port, pass) = match parse_request(&body) {
            Some(v) => v,
            None => return,
        };
        let mode = if action.eq_ignore_ascii_case("join") {
            MODE_JOIN
        } else if action.eq_ignore_ascii_case("start") {
            MODE_START
        } else {
            MODE_HOST
        };
        if let Ok(mut h) = HOST_FILTER.lock() {
            *h = host.clone();
        }
        if let Ok(mut p) = PASSWORD.lock() {
            *p = pass.clone();
        }
        MODE.store(mode, Ordering::Relaxed);
        TICKS.store(0, Ordering::Relaxed);
        STAGE.store(1, Ordering::Relaxed);
        log(&format!(
            "request action={} host=[{}] port=[{}] password=[{}]",
            action, host, port, pass
        ));
        return;
    }
    if stage >= 8 {
        return;
    }
    if stage >= 1 {
        let req = format!("{}\\KronusCoop\\coop_request.txt", game_dir());
        if let Ok(body) = std::fs::read_to_string(&req) {
            let _ = std::fs::remove_file(&req);
            if let Some((action, _, _, _)) = parse_request(&body) {
                log(&format!("request action={} (while running)", action));
                if action.eq_ignore_ascii_case("start") || action.eq_ignore_ascii_case("startgame") {
                    PENDING_START.store(1, Ordering::Relaxed);
                }
            }
        }
    }
    let w40k = GetModuleHandleA(std::ptr::null()) as usize;
    if w40k == 0 {
        return;
    }
    W40K.store(w40k, Ordering::Relaxed);
    let nm = read_u64(w40k + 0x17de818);
    let acct = read_u64(nm + 0x16a0);
    let profile = read_u64(acct + 0x198);
    if nm == 0 || acct == 0 || profile == usize::MAX || profile == 0 {
        return;
    }
    let app = call1(w40k + 0xbd7820, 0);
    if app == 0 {
        return;
    }
    let appimpl = read_u64(app + 8);
    let mut lobby = read_u64(appimpl + 0x22f8);
    if lobby == 0 {
        call2(w40k + 0xbd66a0, app, 1);
        lobby = read_u64(appimpl + 0x22f8);
        log(&format!("created lobby {:x}", lobby));
        return;
    }
    if stage >= 1 && PENDING_START.swap(0, Ordering::Relaxed) == 1 {
        let mut ev = [0usize; 8];
        let ctor: extern "system" fn(usize, u32, usize) = std::mem::transmute(w40k + 0xd28e00);
        ctor(ev.as_mut_ptr() as usize, 0xc, 0);
        send_input(lobby, &mut ev);
        START_SENT.store(1, Ordering::Relaxed);
        log(&format!("sent StartGame input event lobby={:x}", lobby));
    }
    let mode = MODE.load(Ordering::Relaxed);
    if stage == 1 {
        if mode == MODE_START {
            let t = TICKS.fetch_add(1, Ordering::Relaxed) + 1;
            if t < 120 {
                return;
            }
            let mut ev = [0usize; 8];
            let ctor: extern "system" fn(usize, u32, usize) = std::mem::transmute(w40k + 0xd28e00);
            ctor(ev.as_mut_ptr() as usize, 0xc, 0);
            send_input(lobby, &mut ev);
            START_SENT.store(1, Ordering::Relaxed);
            log(&format!("start: sent StartGame input event lobby={:x}", lobby));
            STAGE.store(8, Ordering::Relaxed);
            return;
        }
        let busy_fn: extern "system" fn() -> u8 = std::mem::transmute(w40k + 0xd3d230);
        if busy_fn() != 0 {
            return;
        }
        let t = TICKS.fetch_add(1, Ordering::Relaxed) + 1;
        if t < 60 {
            return;
        }
        if mode == MODE_HOST {
            let holder: [usize; 2] = [0, lobby];
            let scen: Vec<u16> = SCENARIO.encode_utf16().chain(std::iter::once(0)).collect();
            let len = SCENARIO.chars().count();
            let wstr: [usize; 4] = [scen.as_ptr() as usize, 0, len, len];
            let maxp = MAXP.load(Ordering::Relaxed) as usize;
            let r = call4(
                w40k + 0xd13fb0,
                holder.as_ptr() as usize,
                wstr.as_ptr() as usize,
                maxp,
                0,
            );
            log(&format!(
                "host: sub_140d13fb0({}) lobby={:x} profile={:x}",
                r, lobby, profile
            ));
            TICKS.store(0, Ordering::Relaxed);
            STAGE.store(2, Ordering::Relaxed);
        } else {
            STAGE.store(3, Ordering::Relaxed);
        }
        return;
    }
    if mode == MODE_HOST && stage == 2 {
        let t = TICKS.fetch_add(1, Ordering::Relaxed) + 1;
        let (humans, types) = human_slots(w40k, app);
        if t % 200 == 0 {
            let mi = read_u64(nm + 0x16f8);
            let mid = if mi != 0 { *((mi + 8) as *const usize) as isize } else { -2 };
            log(&format!(
                "host: t={} matchId={} humans={} types={:?}",
                t, mid, humans, &types[..4.min(types.len())]
            ));
        }
        if humans >= 2 && t >= 60 && START_SENT.load(Ordering::Relaxed) == 0 {
            START_SENT.store(1, Ordering::Relaxed);
            let mut ev = [0usize; 8];
            let ctor: extern "system" fn(usize, u32, usize) = std::mem::transmute(w40k + 0xd28e00);
            ctor(ev.as_mut_ptr() as usize, 0xc, 0);
            send_input(lobby, &mut ev);
            log(&format!("host: humans={} -> sent StartGame", humans));
        }
        return;
    }
    if mode == MODE_JOIN && stage == 3 {
        if OBSERVER.load(Ordering::Relaxed) == 0 {
            let vt = OBS_VTABLE.get_or_init(|| [0, obs_cb as usize]);
            let obs = Box::leak(Box::new([vt.as_ptr() as usize, 0usize]));
            let p = obs.as_mut_ptr() as usize;
            OBSERVER.store(p, Ordering::Relaxed);
            call2(w40k + 0xd0ed50, lobby, p);
            log(&format!("join: observer registered {:x}", p));
        }
        if LIST_REQUESTED.load(Ordering::Relaxed) == 0 {
            LIST_REQUESTED.store(1, Ordering::Relaxed);
            let mut ev = [0usize; 8];
            let ctor: extern "system" fn(usize, u32, usize) = std::mem::transmute(w40k + 0xd28e00);
            ctor(ev.as_mut_ptr() as usize, 5, 0);
            send_input(lobby, &mut ev);
            log("join: sent ListGames");
        }
        let t = TICKS.fetch_add(1, Ordering::Relaxed) + 1;
        if t % 400 == 0 {
            let list = SESSIONS.lock().unwrap();
            log(&format!("join: t={} sessions={}", t, list.len()));
        }
        if JOIN_SENT.load(Ordering::Relaxed) == 0 {
            let filter = HOST_FILTER.lock().unwrap().clone();
            let chosen = {
                let list = SESSIONS.lock().unwrap();
                if list.is_empty() {
                    None
                } else if filter.is_empty() {
                    Some(list[0].clone())
                } else {
                    list.iter()
                        .find(|e| e.0.to_lowercase().contains(&filter.to_lowercase()))
                        .cloned()
                }
            };
            if let Some((name, pair)) = chosen {
                JOIN_SENT.store(1, Ordering::Relaxed);
                let pass = PASSWORD.lock().unwrap().clone();
                let pass_w: Vec<u16> = pass.encode_utf16().chain(std::iter::once(0)).collect();
                let pass_ptr = pass_w.as_ptr() as usize;
                let mut ev = [0usize; 8];
                let ctor: extern "system" fn(usize, u32, usize) = std::mem::transmute(w40k + 0xd28e00);
                ctor(ev.as_mut_ptr() as usize, 8, 0);
                ev[0] = w40k + 0x132dff8;
                let mut sess_pair: [usize; 2] = pair;
                call2(w40k + 0xd0fde0, ev.as_mut_ptr() as usize + 0x10, sess_pair.as_mut_ptr() as usize);
                ev[4] = pass_ptr;
                ev[5] = 0;
                send_input(lobby, &mut ev);
                log(&format!(
                    "join: sent JoinGame to [{}] pair={:x}:{:x} password_len={}",
                    name, pair[0], pair[1], pass.len()
                ));
                STAGE.store(8, Ordering::Relaxed);
            }
        }
        return;
    }
}
