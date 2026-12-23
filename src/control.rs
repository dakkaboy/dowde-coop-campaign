#![allow(non_snake_case)]

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::Mutex;

type HModule = *mut c_void;

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleA(name: *const u8) -> HModule;
    fn GetModuleFileNameA(module: HModule, name: *mut u8, size: u32) -> u32;
    fn VirtualAlloc(addr: *mut c_void, size: usize, alloc_type: u32, protect: u32) -> *mut c_void;
    fn VirtualProtect(addr: *mut c_void, size: usize, protect: u32, old: *mut u32) -> i32;
    fn FlushInstructionCache(process: *mut c_void, addr: *const c_void, size: usize) -> i32;
    fn GetCurrentProcess() -> *mut c_void;
    fn IsBadReadPtr(ptr: *const c_void, size: usize) -> i32;
}

#[link(name = "user32")]
extern "system" {
    fn GetAsyncKeyState(key: i32) -> i16;
}

const SIM_VALIDATE: usize = 0xa06e0;
const SIM_WORLD_GET_PLAYER_COUNT: usize = 0x12200;
const SIM_WORLD_GET_PLAYER_AT: usize = 0x121e0;
const SIM_DO_SQUAD_POINT: usize = 0xa3e50;
const SIM_DO_ENTITY_GROUP: usize = 0xa22a0;
const SIM_PLAYER_GET_NAME: usize = 0x64820;

const DXP2_REQUIRES_OWNER: usize = 0x194390;
const DXP2_CAN_ENTITY: usize = 0x177b60;
const DXP2_CAN_SQUAD: usize = 0x177b70;
const DXP2_WORLD_GLOBAL: usize = 0x40a420;
const DXP2_PLAYER_TEAM: usize = 0x16f0d0;

const DXP3_REQUIRES_OWNER: usize = 0x1b6220;
const DXP3_CAN_ENTITY: usize = 0x1972c0;
const DXP3_CAN_SQUAD: usize = 0x1972d0;
const DXP3_WORLD_GLOBAL: usize = 0x478e20;
const DXP3_PLAYER_TEAM: usize = 0x18e1a0;

const LINEAR_W40K_WORLD_GLOBAL: usize = 0x3247b0;
const LINEAR_WXP_WORLD_GLOBAL: usize = 0x339290;

const W40K_GET_APP: usize = 0xbd7820;
const W40K_GET_GAME: usize = 0xbd6c80;
const W40K_GET_SELECTION: usize = 0xcc2b30;
const W40K_GET_VIEW_PLAYER: usize = 0xcc27e0;
const W40K_GET_LOCAL_PLAYER: usize = 0xcc26b0;

const ROLE_CLIENT: u32 = 2;
const CMD_MOVE: u32 = 0x41;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Key {
    kind: u8,
    id: u32,
}

#[derive(Clone, Copy)]
struct Players {
    host: usize,
    remote: usize,
    local: usize,
    host_id: u32,
    remote_id: u32,
    local_id: u32,
}

static INITED: AtomicBool = AtomicBool::new(false);
static SIM: AtomicUsize = AtomicUsize::new(0);
static DXP2: AtomicUsize = AtomicUsize::new(0);
static DXP3: AtomicUsize = AtomicUsize::new(0);
static GAMEPLAY: AtomicUsize = AtomicUsize::new(0);
static IS_DXP3: AtomicBool = AtomicBool::new(false);
static ORIG_VALIDATE: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    static SKIP_OWNER: Cell<bool> = Cell::new(false);
}
static TABLE: Mutex<Option<HashMap<Key, u32>>> = Mutex::new(None);
static STATE_SEQ: AtomicU32 = AtomicU32::new(0);
static CLIENT_SEQ: AtomicU32 = AtomicU32::new(0);
static HOST_REQS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static FAKE_REMOTE_SEL: Mutex<Option<HashSet<Key>>> = Mutex::new(None);
static HELD_SEL: Mutex<Option<HashSet<Key>>> = Mutex::new(None);
static SUPPRESSED: Mutex<Option<HashSet<Key>>> = Mutex::new(None);
static END_PREV: AtomicBool = AtomicBool::new(false);
static MARKER_BITS: AtomicU32 = AtomicU32::new(0);
static DEV_LAST: Mutex<Option<u64>> = Mutex::new(None);
static LOG_LOCK: Mutex<()> = Mutex::new(());
static PENDING_OUT: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn game_dir() -> PathBuf {
    let mut buf = vec![0u8; 1024];
    let n = unsafe { GetModuleFileNameA(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    buf.truncate(n);
    let s = String::from_utf8_lossy(&buf).to_string();
    match s.rfind(|c| c == '\\' || c == '/') {
        Some(p) => PathBuf::from(&s[..p]),
        None => PathBuf::from("."),
    }
}

fn log(msg: &str) {
    let _g = LOG_LOCK.lock();
    use std::io::Write;
    let dir = game_dir().join("KronusCoop");
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("control.log")) {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        let _ = writeln!(f, "{} pid={} {}", t, std::process::id(), msg);
    }
}

unsafe fn readable(p: usize, n: usize) -> bool {
    p != 0 && IsBadReadPtr(p as *const c_void, n) == 0
}

unsafe fn read_u64(p: usize) -> usize {
    if p == 0 {
        0
    } else {
        *(p as *const usize)
    }
}

unsafe fn read_u32(p: usize) -> u32 {
    if p == 0 {
        0
    } else {
        *(p as *const u32)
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

unsafe fn write_abs_jmp(target: usize, dest: usize) -> bool {
    let mut old: u32 = 0;
    if VirtualProtect(target as *mut c_void, 14, 0x40, &mut old) == 0 {
        return false;
    }
    let mut patch = [0u8; 14];
    patch[0] = 0x48;
    patch[1] = 0xB8;
    std::ptr::write_unaligned(patch.as_mut_ptr().add(2) as *mut u64, dest as u64);
    patch[10] = 0xFF;
    patch[11] = 0xE0;
    std::ptr::copy_nonoverlapping(patch.as_ptr(), target as *mut u8, 14);
    FlushInstructionCache(GetCurrentProcess(), target as *const c_void, 14);
    let mut dummy: u32 = 0;
    VirtualProtect(target as *mut c_void, 14, old, &mut dummy);
    true
}

fn backend_dll_bytes() -> &'static [u8] {
    if crate::target_module_name() == b"DXP3Mod" {
        b"DXP3Mod.dll\0"
    } else {
        b"DXP2Mod.dll\0"
    }
}

unsafe fn install_validate_hook(sim: usize) -> bool {
    let fnaddr = sim + SIM_VALIDATE;
    let mem = VirtualAlloc(std::ptr::null_mut(), 0x100, 0x3000, 0x40) as *mut u8;
    if mem.is_null() {
        return false;
    }
    std::ptr::copy_nonoverlapping(fnaddr as *const u8, mem, 15);
    let mut tail = [0u8; 12];
    tail[0] = 0x48;
    tail[1] = 0xB8;
    std::ptr::write_unaligned(tail.as_mut_ptr().add(2) as *mut u64, (fnaddr + 15) as u64);
    tail[10] = 0xFF;
    tail[11] = 0xE0;
    std::ptr::copy_nonoverlapping(tail.as_ptr(), mem.add(15), 12);
    FlushInstructionCache(GetCurrentProcess(), mem as *const c_void, 0x40);
    ORIG_VALIDATE.store(mem as usize, Ordering::SeqCst);
    write_abs_jmp(fnaddr, validate_hook as usize)
}

pub fn ensure_init() {
    if INITED.swap(true, Ordering::SeqCst) {
        return;
    }
    unsafe {
        let sim = GetModuleHandleA(b"SimEngine.dll\0".as_ptr()) as usize;
        let d2 = GetModuleHandleA(b"DXP2Mod.dll\0".as_ptr()) as usize;
        let d3 = GetModuleHandleA(b"DXP3Mod.dll\0".as_ptr()) as usize;
        if sim == 0 {
            log("init: no SimEngine");
            INITED.store(false, Ordering::SeqCst);
            return;
        }
        SIM.store(sim, Ordering::SeqCst);
        DXP2.store(d2, Ordering::SeqCst);
        DXP3.store(d3, Ordering::SeqCst);
        let linear = crate::metamap::is_linear_campaign();
        let dxp3 = !linear && crate::target_module_name() == b"DXP3Mod" && d3 != 0;
        IS_DXP3.store(dxp3, Ordering::SeqCst);
        let mut gp = if dxp3 { d3 } else if d2 != 0 { d2 } else { d3 };
        if linear {
            gp = GetModuleHandleA(if crate::target_module_name() == b"WXPMod" { b"WXPMod.dll\0".as_ptr() } else { b"W40kMod.dll\0".as_ptr() }) as usize;
        }
        GAMEPLAY.store(gp, Ordering::SeqCst);
        let v = install_validate_hook(sim);
        let mut owner = false;
        let mut ce = false;
        let mut cs = false;
        if gp != 0 && !linear {
            if dxp3 {
                owner = write_abs_jmp(gp + DXP3_REQUIRES_OWNER, requires_dxp3_hook as usize);
                ce = write_abs_jmp(gp + DXP3_CAN_ENTITY, can_entity_hook as usize);
                cs = write_abs_jmp(gp + DXP3_CAN_SQUAD, can_squad_hook as usize);
            } else {
                owner = write_abs_jmp(gp + DXP2_REQUIRES_OWNER, requires_dxp2_hook as usize);
                ce = write_abs_jmp(gp + DXP2_CAN_ENTITY, can_entity_hook as usize);
                cs = write_abs_jmp(gp + DXP2_CAN_SQUAD, can_squad_hook as usize);
            }
        }
        log(&format!("init: sim={:x} gameplay={:x} dxp3={} validate={} owner={} can_entity={} can_squad={}", sim, gp, dxp3, v, owner, ce, cs));
    }
}

pub fn is_client_role() -> bool {
    crate::metamap::sync_role_code() == ROLE_CLIENT
}

fn table_snapshot() -> HashMap<Key, u32> {
    TABLE.lock().ok().and_then(|g| g.clone()).unwrap_or_default()
}

fn with_table<F: FnOnce(&mut HashMap<Key, u32>)>(f: F) {
    let mut g = TABLE.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    f(map);
}

fn key_text(k: Key) -> String {
    format!("{}:{}", k.kind, k.id)
}

fn parse_key(s: &str) -> Option<Key> {
    let mut it = s.split(':');
    let kind = it.next()?.parse::<u8>().ok()?;
    let id = it.next()?.parse::<u32>().ok()?;
    if kind != 2 && kind != 3 {
        return None;
    }
    Some(Key { kind, id })
}

fn parse_keys(s: &str) -> Vec<Key> {
    s.split(',').filter_map(parse_key).collect()
}

fn serialize_table(seq: u32, table: &HashMap<Key, u32>) -> String {
    let mut items: Vec<(u8, u32, u32)> = table.iter().map(|(k, v)| (k.kind, k.id, *v)).collect();
    items.sort();
    let mut out = format!("S|{}", seq);
    for (k, id, owner) in items {
        out.push_str(&format!("|{}:{}:{}", k, id, owner));
    }
    out
}

fn apply_wire_state(text: &str) {
    let mut it = text.split('|');
    if it.next() != Some("S") {
        return;
    }
    let seq = match it.next().and_then(|s| s.parse::<u32>().ok()) {
        Some(v) => v,
        None => return,
    };
    if seq < CLIENT_SEQ.load(Ordering::SeqCst) {
        return;
    }
    CLIENT_SEQ.store(seq, Ordering::SeqCst);
    let mut map = HashMap::new();
    for item in it {
        let parts: Vec<&str> = item.split(':').collect();
        if parts.len() != 3 {
            continue;
        }
        let kind = match parts[0].parse::<u8>() {
            Ok(v) if v == 2 || v == 3 => v,
            _ => continue,
        };
        let id = match parts[1].parse::<u32>() {
            Ok(v) => v,
            Err(_) => continue,
        };
        let owner = match parts[2].parse::<u32>() {
            Ok(v) => v,
            Err(_) => continue,
        };
        map.insert(Key { kind, id }, owner);
    }
    with_table(|t| {
        t.clear();
        t.extend(map.iter().map(|(k, v)| (*k, *v)));
    });
}

pub fn on_state_payload(payload: &[u8]) {
    let text = String::from_utf8_lossy(payload).trim().to_string();
    if text.is_empty() {
        return;
    }
    apply_wire_state(&text);
}

pub fn on_host_line(line: &str) {
    if let Ok(mut g) = HOST_REQS.lock() {
        g.push(line.trim().to_string());
    }
}

#[cfg(test)]
pub(crate) fn take_host_lines_for_test() -> Vec<String> {
    HOST_REQS.lock().map(|mut g| g.drain(..).collect()).unwrap_or_default()
}

#[cfg(test)]
pub(crate) fn apply_wire_state_for_test(text: &str) {
    apply_wire_state(text);
}

#[cfg(test)]
pub(crate) fn table_snapshot_for_test() -> Vec<(u8, u32, u32)> {
    table_snapshot().iter().map(|(k, v)| (k.kind, k.id, *v)).collect()
}

fn send_wire_state() {
    if is_client_role() {
        return;
    }
    let seq = STATE_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let snap = table_snapshot();
    let text = serialize_table(seq, &snap);
    let sent = crate::syncnet::broadcast_event(crate::syncnet::KIND_CONTROL, text.as_bytes());
    if !snap.is_empty() || sent > 0 {
        log(&format!("host state seq={} entries={} sent={} [{}]", seq, snap.len(), sent, text));
    }
}

fn queue_client_line(line: &str) {
    if let Ok(mut g) = PENDING_OUT.lock() {
        g.push(line.to_string());
    }
}

fn flush_client_lines() {
    if !is_client_role() {
        if let Ok(mut g) = PENDING_OUT.lock() {
            g.clear();
        }
        return;
    }
    let lines: Vec<String> = match PENDING_OUT.lock() {
        Ok(mut g) => g.drain(..).collect(),
        Err(_) => return,
    };
    for l in lines {
        let ok = crate::syncnet::send_client_ctrl(&l);
        if !ok {
            log(&format!("client send failed [{}]", l.trim()));
        }
    }
}

fn players_from(world: usize) -> Option<Players> {
    unsafe {
        let sim = SIM.load(Ordering::SeqCst);
        if sim == 0 || world == 0 {
            return None;
        }
        let count = call1(sim + SIM_WORLD_GET_PLAYER_COUNT, world);
        if count == 0 || count > 16 {
            return None;
        }
        let mut team0: Vec<usize> = Vec::new();
        for i in 0..count {
            let p = call2(sim + SIM_WORLD_GET_PLAYER_AT, world, i);
            if p == 0 || !readable(p, 0x20) {
                continue;
            }
            let ok_team = if crate::metamap::is_linear_campaign() { !player_is_ai(p) } else { player_team(p) == 0 };
            if ok_team {
                team0.push(p);
            }
        }
        if team0.is_empty() {
            return None;
        }
        let mut humans: Vec<usize> = team0.iter().copied().filter(|p| !player_is_ai(*p)).collect();
        if humans.is_empty() {
            humans = team0.clone();
        }
        let pool = humans;
        let w40k = GetModuleHandleA(std::ptr::null()) as usize;
        let mut local = 0usize;
        if w40k != 0 {
            let app = call1(w40k + W40K_GET_APP, 0);
            if app != 0 {
                let game = call1(w40k + W40K_GET_GAME, app);
                if game != 0 {
                    let p = call1(w40k + W40K_GET_VIEW_PLAYER, game);
                    if p != 0 && pool.contains(&p) {
                        local = p;
                    } else {
                        let q = call1(w40k + W40K_GET_LOCAL_PLAYER, game);
                        if q != 0 && pool.contains(&q) {
                            local = q;
                        }
                    }
                }
            }
        }
        if local == 0 {
            local = pool[0];
        }
        let host = if is_client_role() {
            pool.iter().copied().find(|p| *p != local).unwrap_or(local)
        } else {
            local
        };
        let remote = pool.iter().copied().find(|p| *p != host).unwrap_or(0);
        Some(Players {
            host,
            remote,
            local,
            host_id: read_u32(host + 8),
            remote_id: if remote != 0 { read_u32(remote + 8) } else { 0 },
            local_id: read_u32(local + 8),
        })
    }
}

unsafe fn player_name(player: usize) -> String {
    let sim = SIM.load(Ordering::SeqCst);
    if sim == 0 || player == 0 {
        return String::new();
    }
    let func: extern "system" fn(usize) -> usize = std::mem::transmute(sim + SIM_PLAYER_GET_NAME);
    let ptr = func(player);
    if ptr == 0 || !readable(ptr, 2) {
        return String::new();
    }
    let mut n = 0usize;
    while n < 64 {
        let c = *(ptr as *const u16).add(n);
        if c == 0 {
            break;
        }
        n += 1;
    }
    let slice = std::slice::from_raw_parts(ptr as *const u16, n);
    String::from_utf16_lossy(slice)
}

fn player_is_ai(player: usize) -> bool {
    let name = unsafe { player_name(player) };
    name.starts_with("AI ")
}

unsafe fn player_team(player: usize) -> u32 {
    let base = GAMEPLAY.load(Ordering::SeqCst);
    if base == 0 || player == 0 {
        return 0xffff_ffff;
    }
    let rva = if IS_DXP3.load(Ordering::SeqCst) { DXP3_PLAYER_TEAM } else { DXP2_PLAYER_TEAM };
    let func: extern "system" fn(usize) -> u32 = std::mem::transmute(base + rva);
    func(player)
}

unsafe fn world_global() -> usize {
    let base = GAMEPLAY.load(Ordering::SeqCst);
    if base == 0 {
        return 0;
    }
    let linear = crate::metamap::is_linear_campaign();
    let off = if linear {
        if crate::target_module_name() == b"WXPMod" { LINEAR_WXP_WORLD_GLOBAL } else { LINEAR_W40K_WORLD_GLOBAL }
    } else if IS_DXP3.load(Ordering::SeqCst) {
        DXP3_WORLD_GLOBAL
    } else {
        DXP2_WORLD_GLOBAL
    };
    let p = read_u64(base + off);
    if readable(p, 0x60) {
        p
    } else {
        0
    }
}

extern "C" fn requires_dxp2_hook(_this: usize, cmd_id: u32) -> bool {
    if SKIP_OWNER.with(|c| c.get()) {
        return false;
    }
    !matches!(cmd_id, 0x65 | 0x66 | 0x6b | 0x6c)
}

extern "C" fn requires_dxp3_hook(_this: usize, cmd_id: u32) -> bool {
    if SKIP_OWNER.with(|c| c.get()) {
        return false;
    }
    !matches!(cmd_id, 0x76 | 0x77 | 0x7c | 0x7d | 0x80 | 0x81)
}

fn ally_select_allowed(player: usize, owner: usize) -> bool {
    if player == 0 || owner == 0 || player == owner {
        return false;
    }
    unsafe { player_team(player) == 0 && player_team(owner) == 0 }
}

extern "C" fn can_entity_hook(player: usize, entity: usize) -> bool {
    unsafe {
        if entity == 0 || player == 0 || !readable(entity, 0x18) {
            return false;
        }
        let owner = read_u64(entity + 0x10);
        owner == player || ally_select_allowed(player, owner)
    }
}

extern "C" fn can_squad_hook(player: usize, squad: usize) -> bool {
    unsafe {
        if squad == 0 || player == 0 || !readable(squad, 0x28) {
            return false;
        }
        let owner = read_u64(squad + 0x20);
        owner == player || ally_select_allowed(player, owner)
    }
}

struct CmdInfo {
    sender: usize,
    sender_id: u32,
    keys: Vec<Key>,
}

unsafe fn inspect_command(cmd: usize, p: Players) -> Option<CmdInfo> {
    if cmd == 0 || !readable(cmd, 0x28) {
        return None;
    }
    let sender = read_u64(cmd + 0x10);
    if sender == 0 || (sender != p.host && sender != p.remote) {
        return None;
    }
    let count = read_u64(cmd + 0x20);
    let arr = read_u64(cmd + 0x18);
    if count == 0 || count > 64 || arr == 0 || !readable(arr, count * 8) {
        return None;
    }
    let mut keys = Vec::new();
    for i in 0..count {
        let recv = read_u64(arr + i * 8);
        if recv == 0 || !readable(recv, 0x18) {
            return None;
        }
        let vt = read_u64(recv);
        if vt == 0 || !readable(vt, 0x18) {
            return None;
        }
        let get_type: extern "system" fn(usize) -> u8 = std::mem::transmute(read_u64(vt + 8));
        let kind = get_type(recv);
        if kind != 2 && kind != 3 {
            continue;
        }
        let obj = read_u64(recv + 0x10);
        if obj == 0 || !readable(obj, 0x28) {
            return None;
        }
        let owner = if kind == 2 { read_u64(obj + 0x10) } else { read_u64(obj + 0x20) };
        if owner != p.host {
            return None;
        }
        let id = if kind == 2 { read_u32(obj + 4) } else { read_u32(obj + 8) };
        keys.push(Key { kind, id });
    }
    if keys.is_empty() {
        return None;
    }
    Some(CmdInfo { sender, sender_id: read_u32(sender + 8), keys })
}

fn auto_claim(keys: &[Key], owner_id: u32, source: &str) {
    let mut changed = Vec::new();
    with_table(|t| {
        for k in keys {
            if !t.contains_key(k) {
                t.insert(*k, owner_id);
                changed.push(*k);
            }
        }
    });
    if changed.is_empty() {
        return;
    }
    let text: Vec<String> = changed.iter().map(|k| key_text(*k)).collect();
    log(&format!("claim source={} owner={} units={}", source, owner_id, text.join(",")));
    if is_client_role() {
        queue_client_line(&format!("CTRL CLAIM {} {}\n", owner_id, text.join(",")));
    } else {
        send_wire_state();
    }
}

fn authorize_command(cmd: usize, world: usize) -> i32 {
    unsafe {
        if world == 0 || !readable(world, 0x60) {
            return 0;
        }
        let p = match players_from(world) {
            Some(v) => v,
            None => return 0,
        };
        if p.remote == 0 {
            return 0;
        }
        let info = match inspect_command(cmd, p) {
            Some(v) => v,
            None => return 0,
        };
        let snap = table_snapshot();
        let claim = match plan_order(&snap, info.sender_id, &info.keys) {
            Ok(v) => v,
            Err(owner) => {
                let sender_name = if info.sender == p.host { "host" } else { "remote" };
                log(&format!(
                    "deny source={} sender_id={} controller={} units={}",
                    sender_name,
                    info.sender_id,
                    owner,
                    info.keys.iter().map(|k| key_text(*k)).collect::<Vec<_>>().join(",")
                ));
                return 2;
            }
        };
        if !claim.is_empty() {
            auto_claim(&claim, info.sender_id, "order");
        }
        log(&format!(
            "allow sender_id={} units={}",
            info.sender_id,
            info.keys.iter().map(|k| key_text(*k)).collect::<Vec<_>>().join(",")
        ));
        1
    }
}

extern "C" fn validate_hook(cmd: usize, world: usize) -> bool {
    let orig = ORIG_VALIDATE.load(Ordering::SeqCst);
    if orig == 0 {
        return false;
    }
    let decision = authorize_command(cmd, world);
    if decision == 2 {
        return false;
    }
    let f: extern "C" fn(usize, usize) -> bool = unsafe { std::mem::transmute(orig) };
    if decision == 1 {
        if crate::metamap::is_linear_campaign() {
            unsafe {
                if readable(cmd, 0x18) && readable(world, 0x60) {
                    if let Some(p) = players_from(world) {
                        *((cmd + 0x10) as *mut usize) = p.host;
                    }
                }
            }
        }
        SKIP_OWNER.with(|c| c.set(true));
        let r = f(cmd, world);
        SKIP_OWNER.with(|c| c.set(false));
        r
    } else {
        f(cmd, world)
    }
}

unsafe fn selected_host_units(p: Players) -> Vec<Key> {
    let mut out = Vec::new();
    let w40k = GetModuleHandleA(std::ptr::null()) as usize;
    if w40k == 0 {
        return out;
    }
    let app = call1(w40k + W40K_GET_APP, 0);
    if app == 0 {
        return out;
    }
    let game = call1(w40k + W40K_GET_GAME, app);
    if game == 0 {
        return out;
    }
    let sel = call1(w40k + W40K_GET_SELECTION, game);
    if sel == 0 || !readable(sel, 0x90) {
        return out;
    }
    let begin = read_u64(sel + 0xa0);
    let n = read_u64(sel + 0xa8);
    if begin == 0 || n == 0 || n > 512 || !readable(begin, n * 8) {
        return out;
    }
    for i in 0..n {
        let ent = read_u64(begin + i * 8);
        if ent == 0 || !readable(ent, 0x28) {
            continue;
        }
        let squad = read_u64(ent + 0x20);
        if squad != 0 && readable(squad, 0x28) {
            if read_u64(squad + 0x20) == p.host {
                let id = read_u32(squad + 8);
                let k = Key { kind: 3, id };
                if !out.contains(&k) {
                    out.push(k);
                }
            }
            continue;
        }
        if read_u64(ent + 0x10) == p.host {
            let id = read_u32(ent + 4);
            let k = Key { kind: 2, id };
            if !out.contains(&k) {
                out.push(k);
            }
        }
    }
    out
}

fn request_claim(keys: &[Key], owner_id: u32, authority: bool) {
    if keys.is_empty() {
        return;
    }
    let mut changed = Vec::new();
    with_table(|t| {
        for k in keys {
            match t.get(k) {
                None => {
                    t.insert(*k, owner_id);
                    changed.push(*k);
                }
                Some(v) if *v == owner_id => {}
                _ => {}
            }
        }
    });
    if changed.is_empty() {
        return;
    }
    let text: Vec<String> = changed.iter().map(|k| key_text(*k)).collect();
    log(&format!("claim source={} owner={} units={}", if authority { "host_sel" } else { "client_sel" }, owner_id, text.join(",")));
    if authority {
        send_wire_state();
    } else {
        queue_client_line(&format!("CTRL CLAIM {} {}\n", owner_id, text.join(",")));
    }
}

fn request_release(keys: &[Key], owner_id: u32, authority: bool) {
    if keys.is_empty() {
        return;
    }
    {
        let mut h = HELD_SEL.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(set) = h.as_mut() {
            for k in keys {
                set.remove(k);
            }
        }
    }
    let mut changed = Vec::new();
    with_table(|t| {
        for k in keys {
            if t.get(k) == Some(&owner_id) {
                t.remove(k);
                changed.push(*k);
            }
        }
    });
    if changed.is_empty() {
        return;
    }
    let text: Vec<String> = changed.iter().map(|k| key_text(*k)).collect();
    log(&format!("release owner={} units={}", owner_id, text.join(",")));
    if authority {
        send_wire_state();
    } else {
        queue_client_line(&format!("CTRL RELEASE {} {}\n", owner_id, text.join(",")));
    }
}

fn plan_order(snap: &HashMap<Key, u32>, sender_id: u32, keys: &[Key]) -> Result<Vec<Key>, u32> {
    let mut claim = Vec::new();
    for k in keys {
        match snap.get(k) {
            Some(owner) if *owner != sender_id => return Err(*owner),
            None => claim.push(*k),
            _ => {}
        }
    }
    Ok(claim)
}

fn plan_selection(
    snap: &HashMap<Key, u32>,
    held: &HashSet<Key>,
    suppressed: &HashSet<Key>,
    selected: &HashSet<Key>,
    owner_id: u32,
) -> (Vec<Key>, Vec<Key>, Vec<Key>) {
    let mut claim = Vec::new();
    let mut release = Vec::new();
    let mut keep = Vec::new();
    for k in selected {
        match snap.get(k) {
            None => {
                if !suppressed.contains(k) {
                    claim.push(*k);
                }
            }
            Some(v) if *v == owner_id => keep.push(*k),
            _ => {}
        }
    }
    for (k, v) in snap.iter() {
        if *v == owner_id && !selected.contains(k) && held.contains(k) {
            release.push(*k);
        }
    }
    claim.sort_by_key(|k| (k.kind, k.id));
    release.sort_by_key(|k| (k.kind, k.id));
    keep.sort_by_key(|k| (k.kind, k.id));
    (claim, release, keep)
}

fn apply_selection_plan(selected: &HashSet<Key>, claim: &[Key], release: &[Key], keep: &[Key], owner_id: u32, authority: bool) {
    let _ = selected;
    if !claim.is_empty() {
        request_claim(claim, owner_id, authority);
    }
    if !keep.is_empty() {
        let mut h = HELD_SEL.lock().unwrap_or_else(|e| e.into_inner());
        let set = h.get_or_insert_with(HashSet::new);
        for k in keep {
            set.insert(*k);
        }
    }
    if !release.is_empty() {
        request_release(release, owner_id, authority);
    }
}

fn update_selection(keys: &[Key], owner_id: u32, authority: bool) {
    let before = table_snapshot();
    let selected: HashSet<Key> = keys.iter().copied().collect();
    let held = HELD_SEL.lock().ok().and_then(|g| g.clone()).unwrap_or_default();
    let suppressed = SUPPRESSED.lock().ok().and_then(|g| g.clone()).unwrap_or_default();
    let (claim, release, keep) = plan_selection(&before, &held, &suppressed, &selected, owner_id);
    apply_selection_plan(&selected, &claim, &release, &keep, owner_id, authority);
}

fn handle_host_requests(world: usize) {
    let lines: Vec<String> = match HOST_REQS.lock() {
        Ok(mut g) => g.drain(..).collect(),
        Err(_) => return,
    };
    if lines.is_empty() {
        return;
    }
    let p = match players_from(world) {
        Some(v) => v,
        None => {
            log("host req ignored: no players");
            return;
        }
    };
    let mut changed = false;
    for line in lines {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 3 || parts[0] != "CTRL" {
            continue;
        }
        let pid = match parts[2].parse::<u32>() {
            Ok(v) => v,
            Err(_) => continue,
        };
        if p.remote == 0 || pid != p.remote_id || pid == p.host_id {
            log(&format!("host req rejected pid={} [{}]", pid, line));
            continue;
        }
        match parts[1] {
            "CLAIM" => {
                if parts.len() < 4 {
                    continue;
                }
                let keys = parse_keys(parts[3]);
                let mut applied = Vec::new();
                with_table(|t| {
                    for k in keys {
                        match t.get(&k) {
                            None => {
                                t.insert(k, pid);
                                applied.push(k);
                            }
                            Some(v) if *v == pid => {}
                            _ => {}
                        }
                    }
                });
                if !applied.is_empty() {
                    changed = true;
                    log(&format!("host claim pid={} units={}", pid, applied.iter().map(|k| key_text(*k)).collect::<Vec<_>>().join(",")));
                }
            }
            "RELEASE" => {
                if parts.len() < 4 {
                    continue;
                }
                let keys = parse_keys(parts[3]);
                let mut applied = Vec::new();
                with_table(|t| {
                    for k in keys {
                        if t.get(&k) == Some(&pid) {
                            t.remove(&k);
                            applied.push(k);
                        }
                    }
                });
                if !applied.is_empty() {
                    changed = true;
                    log(&format!("host release pid={} units={}", pid, applied.iter().map(|k| key_text(*k)).collect::<Vec<_>>().join(",")));
                }
            }
            "RELEASEALL" => {
                let mut applied = Vec::new();
                with_table(|t| {
                    let keys: Vec<Key> = t.iter().filter(|(_, v)| **v == pid).map(|(k, _)| *k).collect();
                    for k in keys {
                        t.remove(&k);
                        applied.push(k);
                    }
                });
                if !applied.is_empty() {
                    changed = true;
                    log(&format!("host releaseall pid={} count={}", pid, applied.len()));
                }
            }
            "SYNC" => {
                send_wire_state();
            }
            _ => {}
        }
    }
    if changed {
        send_wire_state();
    }
}

fn handle_local_hotkey(p: Players, selected: &[Key]) {
    unsafe {
        let down = (GetAsyncKeyState(0x23) as u16 & 0x8000) != 0;
        let prev = END_PREV.swap(down, Ordering::SeqCst);
        if down && !prev {
            let snap = table_snapshot();
            let mine: Vec<Key> = snap.iter().filter(|(_, v)| **v == p.local_id).map(|(k, _)| *k).collect();
            if !mine.is_empty() {
                {
                    let mut sup = SUPPRESSED.lock().unwrap_or_else(|e| e.into_inner());
                    let set = sup.get_or_insert_with(HashSet::new);
                    for k in &mine {
                        if selected.contains(k) {
                            set.insert(*k);
                        }
                    }
                }
                request_release(&mine, p.local_id, !is_client_role());
            }
        }
    }
}

unsafe fn advance_units(world: usize, keys: &[Key], sender: usize, group_owner: usize, entity: bool, x: f32, y: f32, z: f32) {
    let sim = SIM.load(Ordering::SeqCst);
    if sim == 0 || keys.is_empty() || sender == 0 || group_owner == 0 || world == 0 {
        return;
    }
    let grp = read_u64(group_owner + if entity { 0x10 } else { 0x18 });
    if grp == 0 {
        return;
    }
    let mut pos = [x, y, z];
    let cmd = if entity {
        let f: extern "C" fn(u32, u32, u8, usize, usize) -> usize = std::mem::transmute(sim + SIM_DO_ENTITY_GROUP);
        f(CMD_MOVE, 0, 0, sender, grp)
    } else {
        let f: extern "C" fn(u32, u32, u8, usize, usize, *const f32) -> usize = std::mem::transmute(sim + SIM_DO_SQUAD_POINT);
        f(CMD_MOVE, 0, 0, sender, grp, pos.as_mut_ptr())
    };
    if cmd != 0 {
        let f: extern "C" fn(usize, usize) = std::mem::transmute(sim + 0x9be30);
        f(world, cmd);
    }
}

unsafe fn debug_sel_vec(p: Players) -> String {
    let w40k = GetModuleHandleA(std::ptr::null()) as usize;
    if w40k == 0 {
        return "no w40k".into();
    }
    let app = call1(w40k + W40K_GET_APP, 0);
    if app == 0 {
        return "no app".into();
    }
    let game = call1(w40k + W40K_GET_GAME, app);
    if game == 0 {
        return "no game".into();
    }
    let sel = call1(w40k + W40K_GET_SELECTION, game);
    if sel == 0 || !readable(sel, 0xb0) {
        return format!("bad sel={:x}", sel);
    }
    let b = read_u64(sel + 0xa0);
    let n = read_u64(sel + 0xa8);
    let mut s = format!("sel={:x} begin={:x} n={}", sel, b, n);
    if b != 0 && n > 0 && n <= 512 && readable(b, n * 8) {
        s.push_str(&format!(" readable={}", n));
        for i in 0..n.min(6) {
            let ent = read_u64(b + i * 8);
            if ent != 0 && readable(ent, 0x28) {
                s.push_str(&format!(" [ent={:x} id={} own={:x} sq={:x}]", ent, read_u32(ent + 4), read_u64(ent + 0x10), read_u64(ent + 0x20)));
            }
        }
    }
    let _ = p;
    s
}

fn process_dev_commands(world: usize, p: Players) {
    let path = game_dir().join("KronusCoop").join("control_cmd.txt");
    let meta = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(_) => return,
    };
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos() as u64).unwrap_or(0);
    {
        let mut g = DEV_LAST.lock().unwrap_or_else(|e| e.into_inner());
        if *g == Some(mtime) {
            return;
        }
        *g = Some(mtime);
    }
    let body = match std::fs::read_to_string(&path) {
        Ok(v) => v,
        Err(_) => return,
    };
    let _ = std::fs::remove_file(&path);
    for line in body.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.is_empty() {
            continue;
        }
        match parts[0] {
            "remote_select" => {
                let keys: Vec<Key> = parts[1..].iter().filter_map(|s| parse_key(s)).collect();
                log(&format!("dev remote_select units={}", keys.iter().map(|k| key_text(*k)).collect::<Vec<_>>().join(",")));
                let mut g = FAKE_REMOTE_SEL.lock().unwrap_or_else(|e| e.into_inner());
                *g = Some(keys.into_iter().collect());
            }
            "remote_clear" => {
                let mut g = FAKE_REMOTE_SEL.lock().unwrap_or_else(|e| e.into_inner());
                *g = Some(HashSet::new());
                log("dev remote_clear");
            }
            "remote_selected" => {}
            "order" => {
                if parts.len() >= 3 {
                    let who = if parts[1] == "remote" { p.remote } else { p.local };
                    let entity = parts[2] == "entity";
                    let (x, y, z) = if parts.len() >= 6 {
                        (parts[3].parse::<f32>().unwrap_or(0.0), parts[4].parse::<f32>().unwrap_or(0.0), parts[5].parse::<f32>().unwrap_or(0.0))
                    } else {
                        (0.0, 0.0, 0.0)
                    };
                    log(&format!("dev order who={} entity={} pos=({},{},{})", parts[1], entity, x, y, z));
                    unsafe {
                        advance_units(world, &[Key { kind: if entity { 2 } else { 3 }, id: 0 }], who, p.host, entity, x, y, z);
                    }
                }
            }
            "release_local" => {
                let snap = table_snapshot();
                let mine: Vec<Key> = snap.iter().filter(|(_, v)| **v == p.local_id).map(|(k, _)| *k).collect();
                request_release(&mine, p.local_id, !is_client_role());
                log(&format!("dev release_local count={}", mine.len()));
            }
            "release_remote" => {
                let snap = table_snapshot();
                let mine: Vec<Key> = snap.iter().filter(|(_, v)| **v == p.remote_id).map(|(k, _)| *k).collect();
                if !is_client_role() && !mine.is_empty() {
                    with_table(|t| {
                        for k in &mine {
                            t.remove(k);
                        }
                    });
                    send_wire_state();
                }
                log(&format!("dev release_remote count={}", mine.len()));
            }
            "dump" => {
                let sel = unsafe { selected_host_units(p) };
                let vec = unsafe { debug_sel_vec(p) };
                let snap = table_snapshot();
                log(&format!(
                    "dev dump host={:x}/{} remote={:x}/{} local={:x}/{} sel=[{}] vec=[{}] table=[{}]",
                    p.host,
                    p.host_id,
                    p.remote,
                    p.remote_id,
                    p.local,
                    p.local_id,
                    sel.iter().map(|k| key_text(*k)).collect::<Vec<_>>().join(","),
                    vec,
                    snap.iter().map(|(k, v)| format!("{}={}", key_text(*k), v)).collect::<Vec<_>>().join(",")
                ));
            }
            _ => {}
        }
    }
    let _ = world;
}

pub fn marker_bits() -> u32 {
    MARKER_BITS.load(Ordering::SeqCst)
}

pub fn world_marker_count() -> usize {
    world_marker_worlds().len()
}

unsafe fn marker_world_pos(k: Key) -> Option<(f32, f32, f32, bool)> {
    let world = world_global();
    let sim = SIM.load(Ordering::SeqCst);
    if world == 0 || sim == 0 {
        return None;
    }
    if k.kind == 3 {
        let factory = read_u64(world + 0x38);
        if factory == 0 || !readable(factory, 0x10) {
            return None;
        }
        let vt = read_u64(factory);
        if vt == 0 || !readable(vt, 0x10) {
            return None;
        }
        let get: extern "system" fn(usize, u32) -> usize = std::mem::transmute(read_u64(vt + 8));
        let sq = get(factory, k.id);
        if sq == 0 || !readable(sq, 0x28) {
            return None;
        }
        let getpos: extern "system" fn(usize, *mut [f32; 3]) = std::mem::transmute(sim + 0x8ef10);
        let mut p = [0f32; 3];
        getpos(sq, &mut p);
        Some((p[0], p[1], p[2], false))
    } else if k.kind == 2 {
        let factory = read_u64(world + 0x30);
        if factory == 0 || !readable(factory, 0x10) {
            return None;
        }
        let vt = read_u64(factory);
        if vt == 0 || !readable(vt, 0x18) {
            return None;
        }
        let get: extern "system" fn(usize, u32) -> usize = std::mem::transmute(read_u64(vt + 0x10));
        let ent = get(factory, k.id);
        if ent == 0 || !readable(ent, 0x80) {
            return None;
        }
        let p = ((ent + 0x70) as *const f32);
        Some((*p, *p.add(1), *p.add(2), true))
    } else {
        None
    }
}

pub fn world_marker_worlds() -> Vec<(f32, f32, f32, u32)> {
    let mut out = Vec::new();
    let snap = table_snapshot();
    if snap.is_empty() {
        return out;
    }
    unsafe {
        let world = world_global();
        if world == 0 {
            return out;
        }
        let p = match players_from(world) {
            Some(v) => v,
            None => return out,
        };
        for (k, owner) in snap.iter() {
            let color = if *owner == p.host_id {
                0xFF4D9BFFu32
            } else if *owner == p.remote_id {
                0xFFFF8C1Au32
            } else {
                continue;
            };
            if let Some((x, y, z, ent)) = marker_world_pos(*k) {
                let lift = if ent { 5.0 } else { 3.0 };
                out.push((x, y + lift, z, color));
            }
        }
    }
    out
}

pub fn world_marker_snapshot() -> Vec<(f32, f32, u32)> {
    Vec::new()
}

fn set_marker_bits(bits: u32) {
    let old = MARKER_BITS.swap(bits, Ordering::SeqCst);
    if old != bits {
        log(&format!("marker bits {} -> {}", old, bits));
    }
}

pub fn control_tick() {
    if !INITED.load(Ordering::SeqCst) {
        return;
    }
    unsafe {
        let world = world_global();
        let pending_dev = game_dir().join("KronusCoop").join("control_cmd.txt").exists();
        if world == 0 {
            if pending_dev {
                log("tick: world=0");
            }
            set_marker_bits(0);
            return;
        }
        let p = match players_from(world) {
            Some(v) => v,
            None => {
                if pending_dev {
                    log(&format!("tick: no players world={:x}", world));
                }
                set_marker_bits(0);
                return;
            }
        };
        if p.remote == 0 {
            if pending_dev {
                log(&format!("tick: no remote world={:x} local={:x}", world, p.local));
            }
            set_marker_bits(0);
            return;
        }
        handle_host_requests(world);
        process_dev_commands(world, p);
        let selected = selected_host_units(p);
        let authority = !is_client_role();
        if p.local == p.host || !authority {
            update_selection(&selected, p.local_id, authority);
            handle_local_hotkey(p, &selected);
        }
        let fake: Option<HashSet<Key>> = FAKE_REMOTE_SEL.lock().ok().and_then(|g| g.clone());
        if let Some(fset) = fake {
            let keys: Vec<Key> = fset.into_iter().collect();
            update_selection(&keys, p.remote_id, authority);
        }
        let snap = table_snapshot();
        let mut bits = 0u32;
        for k in &selected {
            match snap.get(k) {
                Some(v) if *v == p.host_id => bits |= 1,
                Some(v) if *v == p.remote_id => bits |= 2,
                _ => {}
            }
        }
        set_marker_bits(bits);
        flush_client_lines();
    }
}

#[cfg(test)]
pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    fn k(kind: u8, id: u32) -> Key {
        Key { kind, id }
    }

    #[test]
    fn wire_state_roundtrip_and_monotonic() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut src = HashMap::new();
        src.insert(k(3, 50000), 1000);
        src.insert(k(2, 2513), 1003);
        let wire = serialize_table(7, &src);
        apply_wire_state(&wire);
        let got = table_snapshot();
        assert_eq!(got.get(&k(3, 50000)), Some(&1000));
        assert_eq!(got.get(&k(2, 2513)), Some(&1003));
        assert_eq!(CLIENT_SEQ.load(Ordering::SeqCst), 7);
        apply_wire_state("S|3|3:50000:1003");
        let kept = table_snapshot();
        assert_eq!(kept.get(&k(3, 50000)), Some(&1000));
        assert_eq!(CLIENT_SEQ.load(Ordering::SeqCst), 7);
        apply_wire_state("S|9|3:50000:1003");
        assert_eq!(table_snapshot().get(&k(3, 50000)), Some(&1003));
        assert_eq!(CLIENT_SEQ.load(Ordering::SeqCst), 9);
    }

    #[test]
    fn order_plan_respects_first_controller() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut snap = HashMap::new();
        let keys = vec![k(3, 50000), k(3, 50001)];
        let plain = plan_order(&snap, 1000, &keys).unwrap();
        assert_eq!(plain, keys);
        snap.insert(k(3, 50000), 1000);
        assert_eq!(plan_order(&snap, 1000, &keys).unwrap(), vec![k(3, 50001)]);
        assert_eq!(plan_order(&snap, 1003, &keys).unwrap_err(), 1000);
        snap.insert(k(3, 50001), 1003);
        assert_eq!(plan_order(&snap, 1000, &keys).unwrap_err(), 1003);
        assert_eq!(plan_order(&snap, 1003, &keys).unwrap_err(), 1000);
    }

    #[test]
    fn selection_plan_claim_release_and_suppress() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let empty = HashMap::new();
        let sel: HashSet<Key> = [k(3, 50000), k(2, 2513)].into_iter().collect();
        let no = HashSet::new();
        let (claim, rel, keep) = plan_selection(&empty, &no, &no, &sel, 1000);
        assert_eq!(claim.len(), 2);
        assert!(rel.is_empty());
        assert!(keep.is_empty());
        let mut snap = HashMap::new();
        snap.insert(k(3, 50000), 1000);
        snap.insert(k(3, 50001), 1000);
        snap.insert(k(3, 60000), 1000);
        snap.insert(k(2, 2513), 1003);
        let held: HashSet<Key> = [k(3, 50000), k(3, 50001)].into_iter().collect();
        let only_one: HashSet<Key> = [k(3, 50000)].into_iter().collect();
        let (claim, rel, keep) = plan_selection(&snap, &held, &no, &only_one, 1000);
        assert!(claim.is_empty());
        assert_eq!(rel, vec![k(3, 50001)]);
        assert_eq!(keep, vec![k(3, 50000)]);
        let two_sel: HashSet<Key> = [k(3, 50000), k(2, 2513)].into_iter().collect();
        let (claim, rel, keep) = plan_selection(&snap, &held, &no, &two_sel, 1000);
        assert!(claim.is_empty());
        assert_eq!(rel, vec![k(3, 50001)]);
        assert_eq!(keep, vec![k(3, 50000)]);
        let unclaimed: HashSet<Key> = [k(3, 70000)].into_iter().collect();
        let sup: HashSet<Key> = [k(3, 70000)].into_iter().collect();
        let (claim, _, _) = plan_selection(&snap, &held, &sup, &unclaimed, 1000);
        assert!(claim.is_empty());
        let (claim, _, _) = plan_selection(&snap, &held, &no, &unclaimed, 1000);
        assert_eq!(claim, vec![k(3, 70000)]);
    }

    #[test]
    fn key_parse_roundtrip() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for key in [k(2, 2513), k(3, 50000)] {
            assert_eq!(parse_key(&key_text(key)), Some(key));
        }
        assert_eq!(parse_key("1:5"), None);
        assert_eq!(parse_key("3:x"), None);
        assert_eq!(parse_keys("3:1,2:2,bad"), vec![k(3, 1), k(2, 2)]);
    }
}
