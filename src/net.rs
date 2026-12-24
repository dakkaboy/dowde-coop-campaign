use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleA(name: *const u8) -> *mut c_void;
    fn GetModuleHandleExA(flags: u32, name: *const c_void, out: *mut *mut c_void) -> i32;
    fn VirtualProtect(addr: *mut c_void, size: usize, prot: u32, old: *mut u32) -> i32;
    fn FlushInstructionCache(h: *mut c_void, addr: *const c_void, size: usize) -> i32;
    fn GetCurrentProcess() -> *mut c_void;
    fn IsBadReadPtr(ptr: *const c_void, size: usize) -> i32;
}

unsafe fn readable(p: usize, n: usize) -> bool {
    p != 0 && IsBadReadPtr(p as *const c_void, n) == 0
}

const SCENARIO: &str = "coop_kronus_deimos_peninsula";

const MODE_NONE: u32 = 0;
const MODE_HOST: u32 = 1;
const MODE_JOIN: u32 = 2;
const MODE_START: u32 = 3;
const MODE_CAMPAIGN_TEST: u32 = 4;
const MODE_SCAN: u32 = 5;

static MODE: AtomicU32 = AtomicU32::new(MODE_NONE);
static STAGE: AtomicU32 = AtomicU32::new(0);
static TICKS: AtomicU32 = AtomicU32::new(0);
static MAXP: AtomicU32 = AtomicU32::new(2);
static INITED: AtomicU32 = AtomicU32::new(0);
static W40K: AtomicUsize = AtomicUsize::new(0);
static HOST_FILTER: Mutex<String> = Mutex::new(String::new());
static HOST_SCEN: Mutex<String> = Mutex::new(String::new());
static PASSWORD: Mutex<String> = Mutex::new(String::new());
static OBSERVER: AtomicUsize = AtomicUsize::new(0);
static LIST_REQUESTED: AtomicU32 = AtomicU32::new(0);
static JOIN_SENT: AtomicU32 = AtomicU32::new(0);
static START_SENT: AtomicU32 = AtomicU32::new(0);
static PENDING_START: AtomicU32 = AtomicU32::new(0);
static READY_DONE: AtomicU32 = AtomicU32::new(0);
static SIM_REMOTE: AtomicU32 = AtomicU32::new(0);
static FAKE_LOADED: AtomicU32 = AtomicU32::new(0);
static CAMP_HOOKED: AtomicU32 = AtomicU32::new(0);
static PENDING_CAMPAIGN: Mutex<Option<String>> = Mutex::new(None);
static PENDING_NATIVE: Mutex<Option<(String, usize)>> = Mutex::new(None);
static AUTO_JOIN: Mutex<Option<String>> = Mutex::new(None);
static SESSIONS: Mutex<Vec<(String, [usize; 2])>> = Mutex::new(Vec::new());
static SELECTED_ROOM: Mutex<String> = Mutex::new(String::new());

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

fn join_filter(raw: &str) -> String {
    if let Some(pos) = raw.rfind('@') {
        return raw[..pos].trim().to_string();
    }
    if raw.trim().parse::<std::net::IpAddr>().is_ok() {
        return String::new();
    }
    raw.trim().to_string()
}

struct ClientRequest {
    action: String,
    host: String,
    port: String,
    pass: String,
    room: String,
}

fn parse_request(body: &str) -> Option<ClientRequest> {
    let mut action = String::new();
    let mut host = String::new();
    let mut port = String::new();
    let mut pass = String::new();
    let mut room = String::new();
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
        } else if let Some(v) = line.strip_prefix("ROOM=") {
            room = v.trim().to_string();
        }
    }
    if action.is_empty() {
        None
    } else {
        Some(ClientRequest { action, host, port, pass, room })
    }
}

pub fn sessions_snapshot() -> Vec<String> {
    SESSIONS.lock().map(|g| g.iter().map(|e| e.0.clone()).collect()).unwrap_or_default()
}

fn choose_room(list: &[(String, [usize; 2])], filter: &str) -> Option<(String, [usize; 2])> {
    if list.is_empty() {
        return None;
    }
    let f = filter.trim().to_lowercase();
    if f.is_empty() {
        return Some(list[0].clone());
    }
    if let Some(e) = list.iter().find(|e| e.0.trim().to_lowercase() == f) {
        return Some(e.clone());
    }
    list.iter().find(|e| e.0.to_lowercase().contains(&f)).cloned()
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

fn fake_checksum_override() -> Option<u32> {
    static OVERRIDE: OnceLock<Option<u32>> = OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        std::env::var("KRONUS_FAKE_CHECK").ok().and_then(|s| {
            let t = s.trim();
            let t = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
            u32::from_str_radix(t, 16).ok()
        })
    })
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

fn coop_map_prefix() -> &'static str {
    if crate::metamap::is_dxp3_mode() { "coop_ss_" } else { "coop_" }
}

fn sanitize_scen(scen: &str) -> String {
    scen.trim().to_ascii_lowercase().replace(' ', "_")
}

fn linear_mission_table(k: &str) -> Option<(&'static str, &'static [&'static str])> {
    match k {
        "ms01" => Some(("space_marine_race", &["ork_race", "npc_race"])),
        "ms02" => Some(("space_marine_race", &["space_marine_race", "npc_race", "ork_race", "ork_race"])),
        "ms03" => Some(("space_marine_race", &["npc_race", "ork_race", "ork_race"])),
        "ms04" => Some(("space_marine_race", &["ork_race", "ork_race", "ork_race", "ork_race"])),
        "ms05" => Some(("space_marine_race", &["eldar_race", "ork_race", "eldar_race"])),
        "ms06" => Some(("space_marine_race", &["eldar_race", "npc_race", "eldar_race", "ork_race"])),
        "ms07" => Some(("space_marine_race", &["eldar_race", "eldar_race"])),
        "ms08" => Some(("space_marine_race", &["npc_race", "chaos_marine_race", "chaos_marine_race"])),
        "ms09" => Some(("space_marine_race", &["chaos_marine_race", "chaos_marine_race"])),
        "ms10" => Some(("space_marine_race", &["chaos_marine_race", "chaos_marine_race"])),
        "ms11" => Some(("space_marine_race", &["chaos_marine_race", "chaos_marine_race", "chaos_marine_race"])),
        "mso1" => Some(("guard_race", &["chaos_marine_race", "eldar_race", "guard_race", "guard_race"])),
        "mso2" => Some(("guard_race", &["npc_race", "eldar_race", "space_marine_race", "chaos_marine_race", "ork_race"])),
        "mso3" => Some(("eldar_race", &["guard_race", "ork_race", "ork_race", "guard_race"])),
        "mso4" => Some(("guard_race", &["eldar_race", "space_marine_race", "guard_race", "ork_race", "chaos_marine_race", "chaos_marine_race"])),
        "mso5e" => Some(("eldar_race", &["guard_race", "chaos_marine_race", "ork_race", "npc_race", "npc_race"])),
        "mso5i" => Some(("guard_race", &["ork_race", "chaos_marine_race", "npc_race", "guard_race", "space_marine_race"])),
        "msd2" => Some(("ork_race", &["ork_race", "ork_race", "ork_race", "ork_race", "ork_race", "chaos_marine_race"])),
        "msd1" => Some(("chaos_marine_race", &["chaos_marine_race", "guard_race", "npc_race", "ork_race"])),
        "msd3" => Some(("ork_race", &["guard_race", "eldar_race", "npc_race", "npc_race"])),
        "msd4" => Some(("chaos_marine_race", &["space_marine_race", "guard_race", "eldar_race", "npc_race", "npc_race"])),
        "msd5c" => Some(("chaos_marine_race", &["guard_race", "npc_race"])),
        "msd5o" => Some(("ork_race", &["guard_race", "chaos_marine_race", "npc_race", "guard_race"])),
        _ => None,
    }
}

fn linear_mission_cfg(scen_key: &str) -> Option<(&'static str, &'static [&'static str])> {
    if !crate::metamap::is_linear_campaign() {
        return None;
    }
    linear_mission_table(scen_key.strip_prefix("coop_").unwrap_or(scen_key))
}

extern "system" fn campaign_start_hook(app: usize) {
    unsafe {
        let w40k = GetModuleHandleA(std::ptr::null()) as usize;
        W40K.store(w40k, Ordering::Relaxed);
        let gs = call1(w40k + 0xbd6c70, app);
        let mut scen = String::new();
        if gs != 0 {
            let p = (gs + 0x1514) as *const u8;
            let mut len = 0usize;
            while len < 128 && *p.add(len) != 0 {
                len += 1;
            }
            scen = String::from_utf8_lossy(std::slice::from_raw_parts(p, len)).into_owned();
        }
        let mut norm = scen.clone();
        let mpname = if crate::metamap::is_linear_campaign() {
            let base = scen.rsplit(|c| c == '\\' || c == '/').next().unwrap_or(&scen);
            let base = base.rsplit('.').next().unwrap_or(base);
            norm = sanitize_scen(base);
            format!("coop_{}", norm)
        } else {
            format!("{}{}", coop_map_prefix(), sanitize_scen(&scen))
        };
        let datadir = if crate::metamap::is_linear_campaign() { "KronusCoopLin" } else { "KronusCoop" };
        let mpdir = format!("{}\\{}\\Data\\scenarios\\mp", game_dir(), datadir);
        let exists = std::path::Path::new(&format!("{}\\{}.sgb", mpdir, mpname)).exists();
        if crate::metamap::is_linear_campaign() {
            log(&format!("linear campaign start: scenario=[{}] norm=[{}] coop=[{}] exists={}", scen, norm, mpname, exists));
        }
        if !scen.is_empty() && !scen.to_ascii_lowercase().starts_with("coop_") && exists {
            log(&format!(
                "campaign attack: scenario=[{}] -> request host room [{}]",
                scen, mpname
            ));
            let ctx = crate::metamap::campaign_attack_begin(&scen);
            log(&format!("campaign attack ctx: {:?}", ctx));
            *((gs + 0x1e12) as *mut u8) = 1;
            if let Ok(mut s) = HOST_SCEN.lock() {
                *s = mpname.clone();
            }
            if let Ok(mut p) = PENDING_CAMPAIGN.lock() {
                *p = Some(mpname);
            }
            return;
        }
        let appimpl = read_u64(app + 8);
        if appimpl != 0 {
            *((appimpl + 0x2180) as *mut u32) = 1;
        }
    }
}

unsafe fn install_campaign_hook() {
    if CAMP_HOOKED.swap(1, Ordering::SeqCst) != 0 {
        return;
    }
    let w40k = GetModuleHandleA(std::ptr::null()) as usize;
    if w40k == 0 {
        CAMP_HOOKED.store(0, Ordering::SeqCst);
        return;
    }
    W40K.store(w40k, Ordering::Relaxed);
    let fn_addr = w40k + 0xbd6be0;
    let mut patch: Vec<u8> = vec![0x48, 0xb8];
    patch.extend_from_slice(&(campaign_start_hook as usize as u64).to_le_bytes());
    patch.extend_from_slice(&[0xff, 0xe0, 0x90, 0x90, 0x90]);
    let mut old = 0u32;
    VirtualProtect(fn_addr as *mut c_void, 16, 0x40, &mut old);
    std::ptr::copy_nonoverlapping(patch.as_ptr(), fn_addr as *mut u8, 15);
    VirtualProtect(fn_addr as *mut c_void, 16, old, &mut old);
    FlushInstructionCache(GetCurrentProcess(), fn_addr as *const c_void, 16);
    log(&format!("campaign hook installed at {:x}", fn_addr));
}

unsafe fn cpp_string(p: usize) -> String {
    if p == 0 || !readable(p, 1) {
        return String::new();
    }
    let mut out = Vec::new();
    for i in 0..96usize {
        let c = *(p as *const u8).add(i);
        if c == 0 {
            break;
        }
        out.push(c);
    }
    String::from_utf8_lossy(&out).into_owned()
}

unsafe fn campaign_native_tick() {
    let (campaign, mission) = match PENDING_NATIVE.lock() {
        Ok(mut g) => match g.take() {
            Some(v) => v,
            None => return,
        },
        Err(_) => return,
    };
    let w40k = GetModuleHandleA(std::ptr::null()) as usize;
    if w40k == 0 {
        log("campaign native: no module");
        return;
    }
    let busy_fn: extern "system" fn() -> u8 = std::mem::transmute(w40k + 0xd3d230);
    if busy_fn() != 0 {
        if let Ok(mut g) = PENDING_NATIVE.lock() {
            *g = Some((campaign, mission));
        }
        return;
    }
    let mgr_get: extern "system" fn() -> usize = std::mem::transmute(w40k + 0xd54080);
    let mgr = mgr_get();
    if mgr == 0 {
        log("campaign native: manager null");
        return;
    }
    let begin = read_u64(mgr + 0x28);
    let end = read_u64(mgr + 0x30);
    let n = if end > begin { (end - begin) / 0x228 } else { 0 };
    let mut found: Option<usize> = None;
    for i in 0..n {
        let name = cpp_string(begin + i * 0x228 + 0x20);
        log(&format!("campaign native: entry {} name=[{}]", i, name));
        if name.eq_ignore_ascii_case(&campaign) {
            found = Some(i);
        }
    }
    let idx = match found {
        Some(v) => v,
        None => {
            log(&format!("campaign native: campaign [{}] not found", campaign));
            return;
        }
    };
    let f: extern "system" fn(usize, usize, usize) = std::mem::transmute(w40k + 0xc489c0);
    log(&format!("campaign native: start campaign_idx={} mission={}", idx, mission));
    f(idx, mission, 0);
    log("campaign native: returned");
}

unsafe fn campaign_tick() {
    campaign_native_tick();
    let pending = match PENDING_CAMPAIGN.lock() {
        Ok(p) => p.clone(),
        Err(_) => None,
    };
    let mpname = match pending {
        Some(n) => n,
        None => return,
    };
    let w40k = GetModuleHandleA(std::ptr::null()) as usize;
    if w40k == 0 {
        return;
    }
    let nm = read_u64(w40k + 0x17de818);
    let acct = read_u64(nm + 0x16a0);
    let profile = read_u64(acct + 0x198);
    if nm == 0 || acct == 0 || profile == usize::MAX || profile == 0 {
        return;
    }
    let app = call1(w40k + 0xbd7820, 0);
    let appimpl = read_u64(app + 8);
    let mut lobby = read_u64(appimpl + 0x22f8);
    if lobby == 0 {
        call2(w40k + 0xbd66a0, app, 1);
        lobby = read_u64(appimpl + 0x22f8);
        return;
    }
    let busy_fn: extern "system" fn() -> u8 = std::mem::transmute(w40k + 0xd3d230);
    if busy_fn() != 0 {
        return;
    }
    let holder: [usize; 2] = [0, lobby];
    let scenw: Vec<u16> = mpname.encode_utf16().chain(std::iter::once(0)).collect();
    let len = mpname.chars().count();
    let wstr: [usize; 4] = [scenw.as_ptr() as usize, 0, len, len];
    let r = call4(
        w40k + 0xd13fb0,
        holder.as_ptr() as usize,
        wstr.as_ptr() as usize,
        2,
        0,
    );
    log(&format!(
        "campaign host: sub_140d13fb0({}) scenario=[{}] lobby={:x}",
        r, mpname, lobby
    ));
    if r != 0 {
        let sent = crate::syncnet::broadcast_battle_start(&mpname);
        log(&format!("campaign host: battle start event sent={}", sent));
    }
    if crate::metamap::is_linear_campaign() && MODE.load(Ordering::Relaxed) == MODE_NONE {
        MODE.store(MODE_HOST, Ordering::Relaxed);
        STAGE.store(2, Ordering::Relaxed);
        TICKS.store(0, Ordering::Relaxed);
        log("campaign host: linear mode armed");
    }
    if let Ok(mut p) = PENDING_CAMPAIGN.lock() {
        *p = None;
    }
}

pub fn net_tick() {
    pin();
    unsafe {
        crate::metamap::ensure_result_hooks();
        install_campaign_hook();
        campaign_tick();
        tick();
    }
}

unsafe fn send_input(lobby: usize, ev: &mut [usize; 8]) {
    let lvt = read_u64(lobby);
    let slot6 = read_u64(lvt + 0x30);
    call2(slot6, lobby, ev.as_mut_ptr() as usize);
}

unsafe fn set_slot_race(w40k: usize, app: usize, idx: usize, race: &str) {
    let gs = call1(w40k + 0xbd6c70, app);
    if gs == 0 {
        return;
    }
    let slot = call2(w40k + 0xbf7cf0, gs, idx);
    if slot == 0 {
        return;
    }
    let b = race.as_bytes();
    let func: extern "system" fn(usize, *const u8, usize) = std::mem::transmute(w40k + 0x347150);
    func(slot + 0x28, b.as_ptr(), b.len());
    let early = std::env::var("KRONUS_FAKE_EARLY").map(|v| v.trim() == "1" || v.eq_ignore_ascii_case("true")).unwrap_or(false);
    *((slot + 0xa0) as *mut u64) = 0;
    *((slot + 0xc4) as *mut u8) = 1;
    *((slot + 0xa8) as *mut u64) = if early { 1 } else { 0 };
}

unsafe fn set_slot_remote(w40k: usize, app: usize, idx: usize, name: &str, race: &str) {
    let gs = call1(w40k + 0xbd6c70, app);
    if gs == 0 {
        return;
    }
    let slot = call2(w40k + 0xbf7cf0, gs, idx);
    if slot == 0 {
        return;
    }
    *(slot as *mut u32) = 2;
    let np = (slot + 8) as *mut u8;
    std::ptr::write_bytes(np, 0, 32);
    let nw: Vec<u16> = name.encode_utf16().collect();
    let nlen = nw.len().min(7);
    std::ptr::copy_nonoverlapping(nw.as_ptr(), np as *mut u16, nlen);
    *((slot + 0x18) as *mut u64) = nlen as u64;
    *((slot + 0x20) as *mut u64) = 7;
    let b = race.as_bytes();
    let func: extern "system" fn(usize, *const u8, usize) = std::mem::transmute(w40k + 0x347150);
    func(slot + 0x28, b.as_ptr(), b.len());
    *((slot + 0xa0) as *mut u64) = 0;
    *((slot + 0xc4) as *mut u8) = 1;
    *((slot + 0xa8) as *mut u64) = 0xA71A01;
    *((slot + 0xb8) as *mut u64) = 0xA71A02;
    SIM_REMOTE.store(1, Ordering::Relaxed);
}

unsafe fn set_slot_ai(w40k: usize, app: usize, idx: usize, name: &str, race: &str) {
    let gs = call1(w40k + 0xbd6c70, app);
    if gs == 0 {
        return;
    }
    let slot = call2(w40k + 0xbf7cf0, gs, idx);
    if slot == 0 {
        return;
    }
    *(slot as *mut u32) = 1;
    let np = (slot + 8) as *mut u8;
    std::ptr::write_bytes(np, 0, 32);
    let nw: Vec<u16> = name.encode_utf16().collect();
    let nlen = nw.len().min(7);
    std::ptr::copy_nonoverlapping(nw.as_ptr(), np as *mut u16, nlen);
    *((slot + 0x18) as *mut u64) = nlen as u64;
    *((slot + 0x20) as *mut u64) = 7;
    let b = race.as_bytes();
    let func: extern "system" fn(usize, *const u8, usize) = std::mem::transmute(w40k + 0x347150);
    func(slot + 0x28, b.as_ptr(), b.len());
    *((slot + 0xa0) as *mut u64) = 0;
    *((slot + 0x48) as *mut u8) = 1;
    *((slot + 0xc4) as *mut u8) = 1;
    *((slot + 0xa8) as *mut u64) = 0;
    *((slot + 0xb8) as *mut u64) = 0;
}

unsafe fn fake_peer_tick(w40k: usize, ctrl: usize, tag: &str) {
    static FOUND: AtomicU32 = AtomicU32::new(0);
    static REPORTED: AtomicU32 = AtomicU32::new(0);
    let state = read_u64(ctrl + 0x20);
    if state == 0 || !readable(state, 8) {
        return;
    }
    let wrapper = read_u64(state + 0xa8);
    if wrapper == 0 || !readable(wrapper, 8) {
        return;
    }
    let mut p2p = 0usize;
    let mut off = 0usize;
    while off < 0xe0 {
        let p = read_u64(wrapper + off);
        if p != 0 && readable(p, 8) && read_u64(p) == w40k + 0x1340250 {
            p2p = p;
            break;
        }
        off += 8;
    }
    if p2p == 0 {
        return;
    }
    let head = read_u64(p2p + 0xb0);
    if head == 0 || !readable(head, 8) {
        return;
    }
    let mut node = read_u64(head);
    let mut guard = 0;
    let mut desc = String::new();
    while node != head && node != 0 && readable(node, 0x20) && guard < 16 {
        let id = *(node.wrapping_add(0x10) as *const u32);
        let fp = node.wrapping_add(0x18) as *mut u32;
        let fr = *fp;
        desc.push_str(&format!("[{}:{:x}]", id, fr));
        *fp = 0x3fff_ffff;
        node = read_u64(node);
        guard += 1;
    }
    if !desc.is_empty() && REPORTED.swap(1, Ordering::Relaxed) == 0 {
        log(&format!("fake peer keepalive nodes={}", desc));
    }
    let _ = FOUND.load(Ordering::Relaxed);
    let _ = tag;
}

fn defender_race(scen: &str) -> &'static str {
    if scen.contains("stronghold_eldar") {
        "eldar_race"
    } else if scen.contains("stronghold_imperial_guard") {
        "guard_race"
    } else if scen.contains("stronghold_ork") {
        "ork_race"
    } else if scen.contains("stronghold_necron") {
        "necron_race"
    } else if scen.contains("stronghold_space_marines") {
        "space_marine_race"
    } else if scen.contains("stronghold_tau") {
        "tau_race"
    } else if scen.contains("stronghold_dark_eldar") {
        "dark_eldar_race"
    } else if scen.contains("stronghold_sisters") {
        "sisters_race"
    } else {
        "chaos_marine_race"
    }
}

fn room_layout(n: usize, strong: bool) -> (usize, usize) {
    let max_ai = if strong { 7 } else { 3 };
    let n_ai = if n >= 2 { (n - 2).min(max_ai) } else { 0 };
    (n_ai, n.saturating_sub(2 + n_ai))
}

fn is_stronghold_scen(scen: &str) -> bool {
    scen.contains("stronghold")
}

fn campaign_room_races(scen_key: &str) -> (String, String) {
    if let Some((pr, ai)) = linear_mission_cfg(scen_key) {
        return (pr.to_string(), ai.first().copied().unwrap_or("ork_race").to_string());
    }
    let (p, o) = crate::metamap::attack_races();
    let pr = if p.is_empty() { "space_marine_race".to_string() } else { p };
    let dr = if !o.is_empty() { o } else { defender_race(scen_key).to_string() };
    (pr, dr)
}

unsafe fn add_ai_slots(w40k: usize, app: usize, race: &str, max_ai: usize) {
    let gs = call1(w40k + 0xbd6c70, app);
    if gs == 0 {
        return;
    }
    let n = call1(w40k + 0xbf69f0, gs);
    let mut added = 0;
    let mut skipped = 0;
    for i in 2..n.min(8) {
        let slot = call2(w40k + 0xbf7cf0, gs, i);
        if slot == 0 {
            continue;
        }
        let t = *(slot as *const u32);
        if t == 6 || t == 5 || t == 7 || t == 1 {
            if added < max_ai {
                set_slot_ai(w40k, app, i, "AI Defender", race);
                added += 1;
            } else {
                skipped += 1;
            }
        }
    }
    log(&format!("added {} AI slots (race={}) left_open={} of {}", added, race, skipped, n));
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
            if t == 0 || t == 2 {
                humans += 1;
            }
        }
    }
    (humans, types)
}

pub fn request_auto_join(scen: &str) {
    let s = scen.trim().to_string();
    if s.is_empty() {
        return;
    }
    log(&format!("auto-join: event received scen=[{}]", s));
    if let Ok(mut g) = AUTO_JOIN.lock() {
        *g = Some(s);
    }
}

fn start_auto_join(scen: &str) {
    let pass = crate::syncnet::password_of_last_request();
    let pref = SELECTED_ROOM.lock().map(|g| g.clone()).unwrap_or_default();
    if let Ok(mut h) = HOST_FILTER.lock() {
        *h = pref;
    }
    if let Ok(mut s) = HOST_SCEN.lock() {
        *s = SCENARIO.to_string();
    }
    if let Ok(mut p) = PASSWORD.lock() {
        *p = pass.clone();
    }
    MODE.store(MODE_JOIN, Ordering::Relaxed);
    TICKS.store(0, Ordering::Relaxed);
    STAGE.store(1, Ordering::Relaxed);
    log(&format!("auto-join: start join scen=[{}] password_len={}", scen, pass.len()));
}

unsafe fn reset_join_state() {
    MODE.store(MODE_NONE, Ordering::Relaxed);
    STAGE.store(0, Ordering::Relaxed);
    TICKS.store(0, Ordering::Relaxed);
    JOIN_SENT.store(0, Ordering::Relaxed);
    LIST_REQUESTED.store(0, Ordering::Relaxed);
    START_SENT.store(0, Ordering::Relaxed);
    PENDING_START.store(0, Ordering::Relaxed);
    READY_DONE.store(0, Ordering::Relaxed);
    FAKE_LOADED.store(0, Ordering::Relaxed);
    SIM_REMOTE.store(0, Ordering::Relaxed);
    OBSERVER.store(0, Ordering::Relaxed);
    if let Ok(mut l) = SESSIONS.lock() {
        l.clear();
    }
}

unsafe fn handle_auto_join(stage: u32) {
    let scen = match AUTO_JOIN.lock() {
        Ok(mut g) => g.take(),
        Err(_) => None,
    };
    let scen = match scen {
        Some(s) => s,
        None => return,
    };
    if stage == 0 {
        start_auto_join(&scen);
        return;
    }
    let mode = MODE.load(Ordering::Relaxed);
    if stage >= 8 {
        let w40k = GetModuleHandleA(std::ptr::null()) as usize;
        let mut in_game = true;
        if w40k != 0 {
            let app = call1(w40k + 0xbd7820, 0);
            if app != 0 {
                let appimpl = read_u64(app + 8);
                let started = if appimpl != 0 { read_u64(appimpl + 0x2180) } else { 0 };
                if started == 0 {
                    in_game = false;
                }
            }
        }
        if in_game {
            log(&format!("auto-join: ignored scen=[{}] (in battle)", scen));
            return;
        }
        reset_join_state();
        log("auto-join: previous battle finished, join state reset");
        start_auto_join(&scen);
        return;
    }
    if mode == MODE_JOIN && stage == 3 && JOIN_SENT.load(Ordering::Relaxed) == 0 {
        let pass = crate::syncnet::password_of_last_request();
        let pref = SELECTED_ROOM.lock().map(|g| g.clone()).unwrap_or_default();
        if let Ok(mut h) = HOST_FILTER.lock() {
            *h = pref;
        }
        if let Ok(mut p) = PASSWORD.lock() {
            *p = pass.clone();
        }
        LIST_REQUESTED.store(0, Ordering::Relaxed);
        log(&format!("auto-join: join filter updated scen=[{}] password_len={}", scen, pass.len()));
        return;
    }
    log(&format!("auto-join: ignored scen=[{}] (busy mode={} stage={})", scen, mode, stage));
}

fn clear_sessions() {
    if let Ok(mut l) = SESSIONS.lock() {
        l.clear();
    }
}

unsafe fn begin_scan(pass: &str) {
    clear_sessions();
    if let Ok(mut h) = HOST_FILTER.lock() {
        *h = String::new();
    }
    if let Ok(mut p) = PASSWORD.lock() {
        *p = pass.to_string();
    }
    JOIN_SENT.store(0, Ordering::Relaxed);
    LIST_REQUESTED.store(0, Ordering::Relaxed);
    START_SENT.store(0, Ordering::Relaxed);
    TICKS.store(0, Ordering::Relaxed);
    MODE.store(MODE_SCAN, Ordering::Relaxed);
    STAGE.store(1, Ordering::Relaxed);
    log("scan: requested ListGames");
}

unsafe fn begin_join(host: &str, pass: &str, room: &str) {
    clear_sessions();
    let filter = if room.trim().is_empty() { join_filter(host) } else { room.trim().to_string() };
    if let Ok(mut h) = HOST_FILTER.lock() {
        *h = filter.clone();
    }
    if let Ok(mut r) = SELECTED_ROOM.lock() {
        *r = room.trim().to_string();
    }
    if let Ok(mut s) = HOST_SCEN.lock() {
        if host.to_ascii_lowercase().starts_with("coop_") {
            *s = host.to_ascii_lowercase();
        } else {
            *s = SCENARIO.to_string();
        }
    }
    if let Ok(mut p) = PASSWORD.lock() {
        *p = pass.to_string();
    }
    JOIN_SENT.store(0, Ordering::Relaxed);
    LIST_REQUESTED.store(0, Ordering::Relaxed);
    TICKS.store(0, Ordering::Relaxed);
    MODE.store(MODE_JOIN, Ordering::Relaxed);
    STAGE.store(1, Ordering::Relaxed);
    log(&format!("join: requested host=[{}] room=[{}] filter=[{}]", host, room, filter));
}

unsafe fn begin_host(host: &str, pass: &str) {
    if let Ok(mut h) = HOST_FILTER.lock() {
        *h = host.to_string();
    }
    if let Ok(mut s) = HOST_SCEN.lock() {
        if host.to_ascii_lowercase().starts_with("coop_") {
            *s = host.to_ascii_lowercase();
        } else {
            *s = SCENARIO.to_string();
        }
    }
    if let Ok(mut p) = PASSWORD.lock() {
        *p = pass.to_string();
    }
    START_SENT.store(0, Ordering::Relaxed);
    READY_DONE.store(0, Ordering::Relaxed);
    TICKS.store(0, Ordering::Relaxed);
    MODE.store(MODE_HOST, Ordering::Relaxed);
    STAGE.store(1, Ordering::Relaxed);
}

unsafe fn tick() {
    let stage = STAGE.load(Ordering::Relaxed);
    if stage == 0 || stage >= 8 || (MODE.load(Ordering::Relaxed) == MODE_JOIN && stage == 3) {
        handle_auto_join(stage);
    }
    let stage = STAGE.load(Ordering::Relaxed);
    if stage == 0 {
        let dir = game_dir();
        let req = format!("{}\\KronusCoop\\coop_request.txt", dir);
        let body = match std::fs::read_to_string(&req) {
            Ok(b) => b,
            Err(_) => return,
        };
        let _ = std::fs::remove_file(&req);
        let rq = match parse_request(&body) {
            Some(v) => v,
            None => return,
        };
        let action = rq.action;
        if action.eq_ignore_ascii_case("ui") {
            crate::ui::request_open(&rq.host);
            return;
        }
        if action.eq_ignore_ascii_case("ui_click") {
            crate::ui::simulate_click(&rq.host);
            return;
        }
        if action.eq_ignore_ascii_case("campaign_native") {
            let mut it = rq.host.splitn(2, ':');
            let camp = it.next().unwrap_or("").trim().to_string();
            let mission = it.next().and_then(|s| s.trim().parse::<usize>().ok()).unwrap_or(0);
            if let Ok(mut g) = PENDING_NATIVE.lock() {
                *g = Some((camp, mission));
            }
            log(&format!("request campaign_native campaign=[{}] mission={}", rq.host, mission));
            return;
        }
        if action.eq_ignore_ascii_case("scan") {
            begin_scan(&rq.pass);
            return;
        }
        if action.eq_ignore_ascii_case("scan_stop") {
            return;
        }
        if action.eq_ignore_ascii_case("join") {
            begin_join(&rq.host, &rq.pass, &rq.room);
            return;
        }
        if action.eq_ignore_ascii_case("start") || action.eq_ignore_ascii_case("campaign_test") || action.eq_ignore_ascii_case("campaigntest") {
            let mode = if action.eq_ignore_ascii_case("start") { MODE_START } else { MODE_CAMPAIGN_TEST };
            if let Ok(mut h) = HOST_FILTER.lock() {
                *h = rq.host.clone();
            }
            if let Ok(mut s) = HOST_SCEN.lock() {
                if rq.host.to_ascii_lowercase().starts_with("coop_") {
                    *s = rq.host.to_ascii_lowercase();
                } else {
                    *s = SCENARIO.to_string();
                }
            }
            if let Ok(mut p) = PASSWORD.lock() {
                *p = rq.pass.clone();
            }
            TICKS.store(0, Ordering::Relaxed);
            MODE.store(mode, Ordering::Relaxed);
            STAGE.store(1, Ordering::Relaxed);
            log(&format!("request action={} host=[{}] port=[{}] password=[{}]", action, rq.host, rq.port, rq.pass));
            return;
        }
        begin_host(&rq.host, &rq.pass);
        log(&format!("request action={} host=[{}] port=[{}] password=[{}]", action, rq.host, rq.port, rq.pass));
        return;
    }
    if stage >= 1 {
        let req = format!("{}\\KronusCoop\\coop_request.txt", game_dir());
        if let Ok(body) = std::fs::read_to_string(&req) {
            let _ = std::fs::remove_file(&req);
            if let Some(rq) = parse_request(&body) {
                let action = rq.action.clone();
                log(&format!("request action={} (while running)", action));
                if action.eq_ignore_ascii_case("ui") {
                    crate::ui::request_open(&rq.host);
                } else if action.eq_ignore_ascii_case("ui_click") {
                    crate::ui::simulate_click(&rq.host);
                } else if action.eq_ignore_ascii_case("start") || action.eq_ignore_ascii_case("startgame") {
                    PENDING_START.store(1, Ordering::Relaxed);
                } else if action.eq_ignore_ascii_case("scan") {
                    if MODE.load(Ordering::Relaxed) == MODE_SCAN {
                        clear_sessions();
                        LIST_REQUESTED.store(0, Ordering::Relaxed);
                        TICKS.store(0, Ordering::Relaxed);
                        log("scan: refresh ListGames");
                    } else {
                        if stage >= 8 {
                            reset_join_state();
                        }
                        begin_scan(&rq.pass);
                    }
                } else if action.eq_ignore_ascii_case("scan_stop") {
                    if MODE.load(Ordering::Relaxed) == MODE_SCAN {
                        reset_join_state();
                        log("scan: stopped");
                    }
                } else if action.eq_ignore_ascii_case("join") {
                    let m = MODE.load(Ordering::Relaxed);
                    let st = STAGE.load(Ordering::Relaxed);
                    if m == MODE_JOIN && st == 3 && JOIN_SENT.load(Ordering::Relaxed) == 0 {
                        let filter = if rq.room.trim().is_empty() { join_filter(&rq.host) } else { rq.room.trim().to_string() };
                        if let Ok(mut h) = HOST_FILTER.lock() {
                            *h = filter;
                        }
                        if let Ok(mut r) = SELECTED_ROOM.lock() {
                            *r = rq.room.trim().to_string();
                        }
                        if let Ok(mut p) = PASSWORD.lock() {
                            *p = rq.pass.clone();
                        }
                        clear_sessions();
                        LIST_REQUESTED.store(0, Ordering::Relaxed);
                        TICKS.store(0, Ordering::Relaxed);
                        log("join: manual retry, ListGames will be resent");
                    } else {
                        if stage >= 8 {
                            reset_join_state();
                        }
                        begin_join(&rq.host, &rq.pass, &rq.room);
                    }
                } else if action.eq_ignore_ascii_case("host") {
                    if MODE.load(Ordering::Relaxed) != MODE_NONE || STAGE.load(Ordering::Relaxed) != 0 {
                        reset_join_state();
                    }
                    begin_host(&rq.host, &rq.pass);
                }
            }
        }
    }
    if stage >= 8 {
        return;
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
        let scen_pre = HOST_SCEN.lock().map(|s| s.clone()).unwrap_or_else(|_| SCENARIO.to_string());
        if linear_mission_cfg(&scen_pre).is_none() {
        let gs = call1(w40k + 0xbd6c70, app);
        let n = if gs != 0 { call1(w40k + 0xbf69f0, gs) } else { 0 };
        let scen_key = HOST_SCEN.lock().map(|s| s.clone()).unwrap_or_else(|_| SCENARIO.to_string());
        let (player_race, def_race) = campaign_room_races(&scen_key);
        let (_, types_before) = human_slots(w40k, app);
        let strong = is_stronghold_scen(&scen_key);
        let (n_ai, left_open) = room_layout(n, strong);
        set_slot_race(w40k, app, 0, &player_race);
        if n >= 2 {
            for i in 1..n {
                if i == n - 1 {
                    set_slot_remote(w40k, app, i, "Aria", &player_race);
                } else if i <= n_ai {
                    set_slot_ai(w40k, app, i, "AI Defender", &def_race);
                } else {
                    log(&format!("slot{} left open (no start position, not activated)", i));
                }
            }
        }
        let (_, types_after) = human_slots(w40k, app);
        log(&format!(
            "setup: scen={} n={} player_race={} defender={} ai_slots={} left_open={} types_before={:?} types_after={:?}",
            scen_key, n, player_race, def_race, n_ai, left_open, &types_before[..n.min(8)], &types_after[..n.min(8)]
        ));
        let mut ev = [0usize; 8];
        let ctor: extern "system" fn(usize, u32, usize) = std::mem::transmute(w40k + 0xd28e00);
        ctor(ev.as_mut_ptr() as usize, 0xc, 0);
        send_input(lobby, &mut ev);
        START_SENT.store(1, Ordering::Relaxed);
        log(&format!("sent StartGame input event lobby={:x}", lobby));
        let sent = crate::syncnet::broadcast_battle_start(&scen_key);
        log(&format!("setup: battle start event sent={}", sent));
        }
    }
    let mode = MODE.load(Ordering::Relaxed);
    if stage == 1 && mode == MODE_CAMPAIGN_TEST {
        let busy_fn: extern "system" fn() -> u8 = std::mem::transmute(w40k + 0xd3d230);
        if busy_fn() != 0 {
            return;
        }
        let t = TICKS.fetch_add(1, Ordering::Relaxed) + 1;
        if t < 60 {
            return;
        }
        let gs = call1(w40k + 0xbd6c70, app);
        let test_scen = HOST_FILTER.lock().unwrap().clone();
        let scen = if test_scen.is_empty() { "4P_Eres_Badlands".to_string() } else { test_scen };
        unsafe {
            let p = (gs + 0x1514) as *mut u8;
            std::ptr::write_bytes(p, 0, 96);
            std::ptr::copy_nonoverlapping(scen.as_ptr(), p, scen.len().min(90));
        }
        log(&format!("campaign test: gs scenario set to [{}], calling sub_140bd6be0(app)", scen));
        call1(w40k + 0xbd6be0, app);
        MODE.store(MODE_HOST, Ordering::Relaxed);
        STAGE.store(2, Ordering::Relaxed);
        TICKS.store(0, Ordering::Relaxed);
        return;
    }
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
            let scen_name = HOST_SCEN.lock().map(|s| s.clone()).unwrap_or_else(|_| SCENARIO.to_string());
            let holder: [usize; 2] = [0, lobby];
            let scen: Vec<u16> = scen_name.encode_utf16().chain(std::iter::once(0)).collect();
            let len = scen_name.chars().count();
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
                "host: sub_140d13fb0({}) scenario=[{}] lobby={:x} profile={:x}",
                r, scen_name, lobby, profile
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
        let scen_key = HOST_SCEN.lock().map(|s| s.clone()).unwrap_or_else(|_| SCENARIO.to_string());
        if let Some((player_race, ai_races)) = linear_mission_cfg(&scen_key) {
            if START_SENT.load(Ordering::Relaxed) == 0 && t >= 60 {
                START_SENT.store(1, Ordering::Relaxed);
                let gs3 = call1(w40k + 0xbd6c70, app);
                let n3 = if gs3 != 0 { call1(w40k + 0xbf69f0, gs3) } else { 0 };
                set_slot_race(w40k, app, 0, player_race);
                for i in 1..n3.min(8) {
                    if i == n3 - 1 {
                        set_slot_remote(w40k, app, i, "Aria", player_race);
                    } else {
                        let r = ai_races.get(i - 1).copied().unwrap_or_else(|| ai_races.last().copied().unwrap_or("ork_race"));
                        set_slot_ai(w40k, app, i, "AI Defender", r);
                    }
                }
                let (_, types_after) = human_slots(w40k, app);
                log(&format!(
                    "linear setup: scen={} n={} player_race={} ai_races={:?} types_after={:?}",
                    scen_key, n3, player_race, ai_races, &types_after[..n3.min(8)]
                ));
                let mut ev = [0usize; 8];
                let ctor: extern "system" fn(usize, u32, usize) = std::mem::transmute(w40k + 0xd28e00);
                ctor(ev.as_mut_ptr() as usize, 0xc, 0);
                send_input(lobby, &mut ev);
                log(&format!("linear setup: sent StartGame lobby={:x}", lobby));
                let sent = crate::syncnet::broadcast_battle_start(&scen_key);
                log(&format!("linear setup: battle start event sent={}", sent));
            }
        } else if humans >= 2 && t >= 60 && START_SENT.load(Ordering::Relaxed) == 0 && (scen_key != SCENARIO || crate::metamap::attack_pending()) {
            START_SENT.store(1, Ordering::Relaxed);
            let (player_race, def_race) = campaign_room_races(&scen_key);
            let gs3 = call1(w40k + 0xbd6c70, app);
            let n3 = if gs3 != 0 { call1(w40k + 0xbf69f0, gs3) } else { 0 };
            for i in 0..n3.min(8) {
                let slot = call2(w40k + 0xbf7cf0, gs3, i);
                if slot != 0 {
                    let t = *(slot as *const u32);
                    if t == 0 || t == 2 {
                        set_slot_race(w40k, app, i, &player_race);
                    }
                }
            }
            let (max_ai, _) = room_layout(8, is_stronghold_scen(&scen_key));
            add_ai_slots(w40k, app, &def_race, max_ai);
            let mut ev = [0usize; 8];
            let ctor: extern "system" fn(usize, u32, usize) = std::mem::transmute(w40k + 0xd28e00);
            ctor(ev.as_mut_ptr() as usize, 0xc, 0);
            send_input(lobby, &mut ev);
            log(&format!("host: humans={} -> sent StartGame (player_race={} defender={})", humans, player_race, def_race));
            let sent = crate::syncnet::broadcast_battle_start(&scen_key);
            log(&format!("host: battle start event sent={}", sent));
        }
        if START_SENT.load(Ordering::Relaxed) == 1 && READY_DONE.load(Ordering::Relaxed) == 0 {
            let b = read_u64(lobby + 0x28);
            let e = read_u64(lobby + 0x30);
            let cnt = if e >= b { (e - b) / 8 } else { 0 };
            let mut handler = 0usize;
            for i in 0..cnt.min(32) {
                let h = read_u64(b + i * 8);
                if h != 0 && read_u64(h) == w40k + 0x13440e0 {
                    handler = h;
                    break;
                }
            }
            if handler != 0 {
                let state = *(handler.wrapping_add(0x228) as *const u32);
                if t % 100 == 0 {
                    log(&format!("host: handler={:x} state={} pending={}", handler, state, *((handler + 0x238) as *const usize)));
                }
                if state == 3 {
                    *((handler + 0x238) as *mut usize) = 0;
                    let f: extern "system" fn(usize, usize, usize, usize) = std::mem::transmute(w40k + 0xd46120);
                    f(handler, 0, 0, 0);
                    log(&format!("host: called ReadyToStartGame handler={:x} state_now={}", handler, *(handler.wrapping_add(0x228) as *const u32)));
                    READY_DONE.store(1, Ordering::Relaxed);
                    let gs2 = call1(w40k + 0xbd6c70, app);
                    let nslots = if gs2 != 0 { call1(w40k + 0xbf69f0, gs2) } else { 0 };
                    let scen_key = HOST_SCEN.lock().map(|s| s.clone()).unwrap_or_else(|_| SCENARIO.to_string());
                    let keep_remote = std::env::var("KRONUS_KEEP_REMOTE").map(|v| v.trim() == "1").unwrap_or(false);
                    if nslots >= 2 && is_stronghold_scen(&scen_key) && SIM_REMOTE.load(Ordering::Relaxed) == 1 && !keep_remote {
                        let (_, def_race) = campaign_room_races(&scen_key);
                        set_slot_ai(w40k, app, nslots - 1, "AI Defender", &def_race);
                        log(&format!("host: stronghold map, slot{} converted from remote human to AI ({})", nslots - 1, def_race));
                    }
                    if crate::metamap::attack_pending() && gs2 != 0 {
                        *((gs2 + 0x1e12) as *mut u8) = 1;
                    }
                    call1(w40k + 0xbd6be0, app);
                    log("host: called sub_140bd6be0(app) to start app");
                    STAGE.store(5, Ordering::Relaxed);
                }
            }
        }
        return;
    }
    if mode == MODE_HOST && stage == 5 {
        let t = TICKS.fetch_add(1, Ordering::Relaxed) + 1;
        let appimpl = read_u64(app + 8);
        let started = read_u64(appimpl + 0x2180);
        if SIM_REMOTE.load(Ordering::Relaxed) == 0 {
            if t % 400 == 0 {
                log(&format!("host stage5: t={} app_game_start={} (real peers)", t, started));
            }
            return;
        }
        let ctrl = if *((appimpl + 0x280) as *const u32) == 1 { read_u64(appimpl + 0x278) } else { 0 };
        if ctrl != 0 {
            unsafe { fake_peer_tick(w40k, ctrl, "stage5"); }
        }
        let early = std::env::var("KRONUS_FAKE_EARLY").map(|v| v.trim() == "1" || v.eq_ignore_ascii_case("true")).unwrap_or(false);
        let trigger_t = if early { 10 } else { 200 };
        if FAKE_LOADED.load(Ordering::Relaxed) == 0 && started != 0 && t >= trigger_t {
            if ctrl != 0 {
                let state = read_u64(ctrl + 0x20);
                let mut checksum: u32 = 0;
                if early {
                    checksum = fake_checksum_override().unwrap_or(0);
                } else if state != 0 {
                    let head = read_u64(state + 0xe0);
                    let mut node = read_u64(head);
                    let mut guard = 0;
                    while node != 0 && node != head && guard < 16 {
                        if *((node + 0x19) as *const u8) == 0 {
                            let key = *((node + 0x1c) as *const u32);
                            let val = *((node + 0x20) as *const u32);
                            log(&format!("host stage5: local load map node={:x} key={:x} val={:08x}", node, key, val));
                            checksum = val;
                            break;
                        }
                        let left = read_u64(node);
                        let right = read_u64(node + 0x10);
                        node = if left != 0 && left != head { left } else if right != 0 && right != head { right } else { head };
                        guard += 1;
                    }
                }
                if !early {
                    if fake_checksum_override().is_some() {
                        checksum = fake_checksum_override().unwrap();
                    }
                }
                let remote_checksum: u32 = if early { 0 } else { checksum };
                let local_checksum: u32 = if early { fake_checksum_override().unwrap_or(0) } else { checksum };
                {
                let mut msg = [0usize; 8];
                *((msg.as_mut_ptr() as usize + 8) as *mut u32) = remote_checksum;
                let f: extern "system" fn(usize, usize, usize) = std::mem::transmute(w40k + 0xcc4d10);
                f(ctrl, msg.as_ptr() as usize, 0xA71A01);
                *((msg.as_mut_ptr() as usize + 8) as *mut u32) = local_checksum;
                let gs = call1(w40k + 0xbd6c70, app);
                let n = if gs != 0 { call1(w40k + 0xbf69f0, gs) } else { 0 };
                let mut zero_ai = false;
                for i in 0..n.min(8) {
                    let slot = call2(w40k + 0xbf7cf0, gs, i);
                    if slot != 0 && *(slot as *const u32) == 1 {
                        let pid = *((slot + 0xa8) as *const usize);
                        if pid != 0 {
                            f(ctrl, msg.as_ptr() as usize, pid);
                            log(&format!("host stage5: fake AI load sent slot={} pid={:x}", i, pid));
                        } else {
                            zero_ai = true;
                        }
                    }
                }
                if zero_ai {
                    f(ctrl, msg.as_ptr() as usize, 0);
                    log("host stage5: fake AI load sent pid=0");
                }
                FAKE_LOADED.store(1, Ordering::Relaxed);
                log(&format!("host stage5: fake remote peer finished loading sent t={} checksum={:08x} local_checksum={:08x} early={}", t, remote_checksum, local_checksum, early));
                }
            }
        }
        if t % 400 == 0 {
            log(&format!("host stage5: t={} app_game_start={} fake_sent={}", t, started, FAKE_LOADED.load(Ordering::Relaxed)));
        }
        return;
    }
    if (mode == MODE_JOIN || mode == MODE_SCAN) && stage == 3 {
        if OBSERVER.load(Ordering::Relaxed) == 0 {
            let vt = OBS_VTABLE.get_or_init(|| [0, obs_cb as usize]);
            let obs = Box::leak(Box::new([vt.as_ptr() as usize, 0usize]));
            let p = obs.as_mut_ptr() as usize;
            OBSERVER.store(p, Ordering::Relaxed);
            call2(w40k + 0xd0ed50, lobby, p);
            log(&format!("join: observer registered {:x}", p));
        }
        if let Ok(v) = std::env::var("KRONUS_TEST_ROOMS") {
            let mut l = SESSIONS.lock().unwrap();
            l.clear();
            for n in v.split(';') {
                let n = n.trim();
                if !n.is_empty() {
                    l.push((n.to_string(), [0, 0]));
                }
            }
        }
        let t = TICKS.fetch_add(1, Ordering::Relaxed) + 1;
        let retry_list = JOIN_SENT.load(Ordering::Relaxed) == 0 && t > 1 && t % 400 == 0;
        if LIST_REQUESTED.load(Ordering::Relaxed) == 0 || retry_list {
            LIST_REQUESTED.store(1, Ordering::Relaxed);
            let mut ev = [0usize; 8];
            let ctor: extern "system" fn(usize, u32, usize) = std::mem::transmute(w40k + 0xd28e00);
            ctor(ev.as_mut_ptr() as usize, 5, 0);
            send_input(lobby, &mut ev);
            log(if mode == MODE_SCAN {
                if retry_list { "scan: retry ListGames" } else { "scan: sent ListGames" }
            } else if retry_list {
                "join: retry ListGames"
            } else {
                "join: sent ListGames"
            });
        }
        if t % 400 == 0 {
            let list = SESSIONS.lock().unwrap();
            log(&format!("{}: t={} sessions={}", if mode == MODE_SCAN { "scan" } else { "join" }, t, list.len()));
        }
        if mode == MODE_JOIN && JOIN_SENT.load(Ordering::Relaxed) == 0 {
            let filter = HOST_FILTER.lock().map(|g| g.clone()).unwrap_or_default();
            let chosen = {
                let list = SESSIONS.lock().unwrap();
                choose_room(&list, &filter)
            };
            if let Some((name, pair)) = chosen {
                JOIN_SENT.store(1, Ordering::Relaxed);
                if pair[0] == 0 && pair[1] == 0 {
                    log(&format!("join: test room selected [{}]", name));
                    STAGE.store(8, Ordering::Relaxed);
                } else {
                    let pass = PASSWORD.lock().map(|g| g.clone()).unwrap_or_default();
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
        }
        return;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_layout_limits_ai_to_start_positions() {
        assert_eq!(room_layout(4, false), (2, 0));
        assert_eq!(room_layout(5, false), (3, 0));
        assert_eq!(room_layout(6, false), (3, 1));
        assert_eq!(room_layout(8, false), (3, 3));
        assert_eq!(room_layout(2, false), (0, 0));
        assert_eq!(room_layout(8, true), (6, 0));
        assert_eq!(room_layout(2, true), (0, 0));
    }

    #[test]
    fn parse_request_reads_room_and_choose_room_prefers_exact() {
        let r = parse_request("ACTION=join\r\nHOST=1.2.3.4\r\nPORT=25565\r\nPASSWORD=pw\r\nROOM=Dakkaboy\r\n").unwrap();
        assert_eq!(r.action, "join");
        assert_eq!(r.host, "1.2.3.4");
        assert_eq!(r.port, "25565");
        assert_eq!(r.pass, "pw");
        assert_eq!(r.room, "Dakkaboy");
        let list = vec![("Other".to_string(), [1usize, 2usize]), ("Dakkaboy".to_string(), [3usize, 4usize])];
        assert_eq!(choose_room(&list, "Dakkaboy").unwrap().0, "Dakkaboy");
        assert_eq!(choose_room(&list, "dakka").unwrap().0, "Dakkaboy");
        assert_eq!(choose_room(&list, "").unwrap().0, "Other");
        assert!(choose_room(&list, "missing").is_none());
        assert!(choose_room(&[], "x").is_none());
    }

    #[test]
    fn linear_mission_table_has_dow_and_wa_first_missions() {
        let (race, ai) = linear_mission_table("ms01").unwrap();
        assert_eq!(race, "space_marine_race");
        assert_eq!(ai, &["ork_race", "npc_race"]);
        let (race, ai) = linear_mission_table("mso1").unwrap();
        assert_eq!(race, "guard_race");
        assert_eq!(ai.len(), 4);
        assert_eq!(ai[0], "chaos_marine_race");
        let mut count = 0;
        for k in ["ms01", "ms02", "ms03", "ms04", "ms05", "ms06", "ms07", "ms08", "ms09", "ms10", "ms11",
                  "mso1", "mso2", "mso3", "mso4", "mso5e", "mso5i", "msd2", "msd1", "msd3", "msd4", "msd5c", "msd5o"] {
            assert!(linear_mission_table(k).is_some(), "missing mission {}", k);
            count += 1;
        }
        assert_eq!(count, 23);
        assert!(linear_mission_table("ms99").is_none());
    }

    #[test]
    fn join_host_parsing() {
        assert_eq!(join_filter("Dakkaboy@192.168.1.5"), "Dakkaboy");
        assert_eq!(join_filter("192.168.1.5"), "");
        assert_eq!(join_filter("Dakkaboy"), "Dakkaboy");
    }

    #[test]
    fn defender_race_fallback_names() {
        assert_eq!(defender_race("coop_ss_stronghold_sisters"), "sisters_race");
        assert_eq!(defender_race("coop_ss_stronghold_dark_eldar"), "dark_eldar_race");
        assert_eq!(defender_race("coop_ss_stronghold_imperial_guard"), "guard_race");
        assert_eq!(defender_race("coop_stronghold_ork"), "ork_race");
        assert_eq!(defender_race("coop_ss_4p_broken_lands"), "chaos_marine_race");
        assert!(is_stronghold_scen("coop_ss_stronghold_ork"));
        assert!(!is_stronghold_scen("coop_ss_8p_cerulea"));
    }
}
