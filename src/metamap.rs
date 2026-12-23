#![allow(non_snake_case)]

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

type HModule = *mut c_void;

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryA(name: *const u8) -> HModule;
    fn GetProcAddress(module: HModule, name: *const u8) -> *mut c_void;
    fn GetModuleHandleA(name: *const u8) -> HModule;
    fn GetModuleHandleExA(flags: u32, name: *const u8, out: *mut HModule) -> i32;
    fn GetModuleFileNameA(module: HModule, name: *mut u8, size: u32) -> u32;
    fn VirtualAlloc(addr: *mut c_void, size: usize, alloc_type: u32, protect: u32) -> *mut c_void;
    fn VirtualProtect(addr: *mut c_void, size: usize, protect: u32, old: *mut u32) -> i32;
    fn FlushInstructionCache(process: *mut c_void, addr: *const c_void, size: usize) -> i32;
    fn GetCurrentProcess() -> *mut c_void;
}

const W40K_MAPVIEW_UPDATE: usize = 0xC93820;
const W40K_LOAD_METAMAP: usize = 0x115EDF0;

const DXP2_GET_HOLDER: usize = 0x116B10;
const DXP2_SAVE_STATE: usize = 0x1170A0;
const DXP3_GET_HOLDER: usize = 0x12AAD0;
const DXP3_SAVE_STATE: usize = 0x12B1F0;

const CAPTURE_NAME: &str = "kronus_coop_capture.cmp";
const MIRROR_NAME: &str = "coop_mirror.cmp";
const MIRROR_VPATH: &[u8] = b"Player:Singleplayer/SaveGames/coop_mirror.cmp\0";
const CAPTURE_VPATH: &[u8] = b"Player:Singleplayer/SaveGames/kronus_coop_capture.cmp\0";

const STUB_SIZE: usize = 0x200;
const PAGE_EXECUTE_READWRITE: u32 = 0x40;

#[repr(align(16))]
struct A16<T>(T);

static PENDING_APPLY: Mutex<Option<Vec<u8>>> = Mutex::new(None);
static HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);
static IN_HOOK: AtomicBool = AtomicBool::new(false);
static POLL_TICK: AtomicU32 = AtomicU32::new(0);
static INIT_DONE: OnceLock<bool> = OnceLock::new();

const ROLE_OFF: u32 = 0;
const ROLE_HOST: u32 = 1;
const ROLE_CLIENT: u32 = 2;

static SYNC_ROLE: AtomicU32 = AtomicU32::new(ROLE_OFF);
static HOST_SEQ: AtomicU32 = AtomicU32::new(0);
static CLIENT_SEQ: AtomicU32 = AtomicU32::new(0);
static HOST_STABLE: AtomicU32 = AtomicU32::new(0);
static HOST_HASH: Mutex<u32> = Mutex::new(0);
static HOST_PUBLISHED: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static CLIENT_LAST: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static CLIENT_QUEUED: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static CLIENT_APPLIED_HASH: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static CLIENT_LAST_HASH: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static HOST_LAST_BYTES: Mutex<Option<Vec<u8>>> = Mutex::new(None);


fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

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

fn log_line(msg: &str) {
    use std::io::Write;
    let dir = game_dir().join("KronusCoop");
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("metamap.log")) {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        let _ = writeln!(f, "{} pid={} {}", t, std::process::id(), msg);
    }
}

fn now_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

fn fnv64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn hex_u64(v: u64) -> String {
    format!("{:016x}", v)
}

fn sync_dir() -> PathBuf {
    game_dir().join("KronusCoop").join("sync")
}

fn atomic_write(path: &Path, bytes: &[u8]) -> bool {
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, bytes).is_err() {
        return false;
    }
    std::fs::rename(&tmp, path).is_ok()
}

unsafe fn read_u64(p: usize) -> usize {
    if p == 0 {
        0
    } else {
        *(p as *const usize)
    }
}

unsafe fn hash_vec32(h: &mut u64, state: usize, off: usize, hash_content: bool) {
    let begin = read_u64(state + off);
    let end = read_u64(state + off + 8);
    if begin != 0 && end > begin {
        let n = ((end - begin) / 4).min(128) as usize;
        let nb = (n as u64).to_le_bytes();
        for &b in nb.iter() {
            *h ^= b as u64;
            *h = h.wrapping_mul(0x100000001b3);
        }
        if hash_content {
            let slice = std::slice::from_raw_parts(begin as *const u8, n * 4);
            for &b in slice {
                *h ^= b as u64;
                *h = h.wrapping_mul(0x100000001b3);
            }
        }
    }
}

unsafe fn state_hash(state: usize) -> u64 {
    fn fnv_feed(h: &mut u64, bytes: &[u8]) {
        for &b in bytes {
            *h ^= b as u64;
            *h = h.wrapping_mul(0x100000001b3);
        }
    }
    let mut h: u64 = 0xcbf29ce484222325;
    fnv_feed(&mut h, std::slice::from_raw_parts((state + 0xc) as *const u8, 12));
    fnv_feed(&mut h, std::slice::from_raw_parts((state + 0x40) as *const u8, 16));
    let infl = read_u64(state + 0x60);
    if infl != 0 {
        fnv_feed(&mut h, std::slice::from_raw_parts(infl as *const u8, 32));
    }
    hash_vec32(&mut h, state, 0x138, true);
    hash_vec32(&mut h, state, 0x150, true);
    for off in [0x178usize, 0x190, 0x1b0, 0x1d0, 0x250, 0x270] {
        hash_vec32(&mut h, state, off, false);
    }
    let begin = read_u64(state + 0x108);
    let end = read_u64(state + 0x110);
    if begin != 0 && end > begin {
        let n = ((end - begin) / 8).min(128) as usize;
        fnv_feed(&mut h, &(n as u32).to_le_bytes());
        for i in 0..n {
            let rec = read_u64(begin + i * 8);
            if rec == 0 {
                continue;
            }
            fnv_feed(&mut h, std::slice::from_raw_parts(rec as *const u8, 8));
            for off in [8usize, 0x20, 0x38, 0x50] {
                let vb = read_u64(rec + off);
                let ve = read_u64(rec + off + 8);
                let sz = if ve > vb { ve - vb } else { 0 };
                fnv_feed(&mut h, &(sz as u32).to_le_bytes());
            }
        }
    }
    let cmd = read_u64(state + 0xa8);
    if cmd != 0 {
        fnv_feed(&mut h, std::slice::from_raw_parts(cmd as *const u8, 32));
    }
    h
}

pub fn host_next_seq() -> u32 {
    HOST_SEQ.fetch_add(1, Ordering::SeqCst) + 1
}

fn host_tick() {
    let backend = match campaign_backend() {
        Some(b) => b,
        None => {
            if let Ok(mut h) = HOST_HASH.lock() {
                *h = 0;
            }
            HOST_STABLE.store(0, Ordering::Relaxed);
            return;
        }
    };
    let state = unsafe { *(backend.2 as *const usize).add(1) };
    if backend.0 != Backend::Dxp2 {
        return;
    }
    let h64 = unsafe { state_hash(state) };
    let h32 = (h64 ^ (h64 >> 32)) as u32;
    let prev = match HOST_HASH.lock() {
        Ok(mut g) => {
            let p = *g;
            if p != h32 {
                *g = h32;
                HOST_STABLE.store(0, Ordering::Relaxed);
            } else {
                HOST_STABLE.fetch_add(1, Ordering::Relaxed);
            }
            p
        }
        Err(_) => return,
    };
    let _ = prev;
    let stable = HOST_STABLE.load(Ordering::Relaxed);
    if stable < 2 {
        return;
    }
    let mut published = match HOST_PUBLISHED.lock() {
        Ok(g) => g.clone(),
        Err(_) => return,
    };
    if published.len() == 4 && published.iter().all(|&b| b == 0) {
        published.clear();
    }
    if !published.is_empty() && published == h32.to_le_bytes() {
        return;
    }
    let bytes = match metamap_capture() {
        Some(b) if b.len() > 16 => b,
        _ => return,
    };
    let dir = sync_dir();
    let _ = std::fs::create_dir_all(&dir);
    let snap = dir.join("host_snapshot.cmp");
    if !atomic_write(&snap, &bytes) {
        log_line("host: snapshot write failed");
        return;
    }
    let seq = host_next_seq();
    let turn = unsafe { *(state as *const u32).add(0xc / 4) };
    let filehash = fnv64(&bytes);
    let meta = format!(
        "seq={}\nturn={}\npublished_hash={}\nstate_hash={}\nfile_hash={}\nsize={}\ntime_ms={}\n",
        seq, turn, hex_u64(h64), h32, hex_u64(filehash), bytes.len(), now_ms()
    );
    let _ = atomic_write(&dir.join("host_snapshot.meta"), meta.as_bytes());
    if let Ok(mut g) = HOST_PUBLISHED.lock() {
        *g = h32.to_le_bytes().to_vec();
    }
    if let Ok(mut g) = HOST_LAST_BYTES.lock() {
        *g = Some(bytes.clone());
    }
    log_line(&format!("host: published seq={} turn={} state_hash={} file_hash={} size={}", seq, turn, hex_u64(h64), hex_u64(filehash), bytes.len()));
}

fn client_tick() {
    let path = sync_dir().join("incoming.cmp");
    let md = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(_) => return,
    };
    let len = md.len();
    if len < 16 {
        return;
    }
    let mtime = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0);
    let key = format!("{}:{}", len, mtime);
    {
        if let Ok(g) = CLIENT_LAST.lock() {
            if g.as_slice() == key.as_bytes() {
                return;
            }
        }
    }
    if campaign_backend().is_none() {
        if let Ok(mut q) = CLIENT_QUEUED.lock() {
            if q.as_slice() == key.as_bytes() {
                return;
            }
            *q = key.into_bytes();
        }
        log_line(&format!("client: backend not ready, snapshot queued ({} bytes)", len));
        return;
    }
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => {
            log_line(&format!("client: read incoming failed {}", e));
            return;
        }
    };
    {
        if let Ok(mut g) = CLIENT_LAST.lock() {
            *g = key.into_bytes();
        }
    }
    if bytes.len() < 16 || &bytes[..12] != b"Relic Chunky" {
        log_line(&format!("client: incoming invalid ({} bytes)", bytes.len()));
        return;
    }
    let fh = fnv64(&bytes);
    if let Ok(g) = CLIENT_APPLIED_HASH.lock() {
        if g.as_slice() == fh.to_le_bytes() {
            return;
        }
    }
    let ok = metamap_apply_now(&bytes);
    let seq = CLIENT_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    if ok {
        if let Ok(mut g) = CLIENT_APPLIED_HASH.lock() {
            *g = fh.to_le_bytes().to_vec();
        }
    }
    let mut verify_meta = String::new();
    let mut verify_ok = false;
    if ok {
        if let Some(c2) = metamap_capture() {
            if let (Some(vo), Some(ao), Some(vf), Some(af)) = (territory_owners(&c2), territory_owners(&bytes), territory_flags(&c2), territory_flags(&bytes)) {
                verify_ok = vo == ao && vf == af;
                let to = vo.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(",");
                let tf = vf.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(",");
                verify_meta = format!("verify_owners={}\nverify_flags={}\nverify_ok={}\n", to, tf, verify_ok as u8);
            }
        }
    }
    let dir = sync_dir();
    let _ = std::fs::create_dir_all(&dir);
    let meta = format!(
        "seq={}\nfile_hash={}\nsize={}\nok={}\n{}time_ms={}\n",
        seq,
        hex_u64(fh),
        bytes.len(),
        ok as u8,
        verify_meta,
        now_ms()
    );
    let _ = atomic_write(&dir.join("client_applied.meta"), meta.as_bytes());
    log_line(&format!(
        "client: applied seq={} file_hash={} size={} ok={} verify={}",
        seq,
        hex_u64(fh),
        bytes.len(),
        ok,
        verify_ok
    ));
}

pub fn metamap_log(msg: &str) {
    log_line(msg);
}

unsafe fn module_base(name: &[u8]) -> usize {
    GetModuleHandleA(name.as_ptr()) as usize
}

fn w40k_base() -> usize {
    unsafe { GetModuleHandleA(std::ptr::null()) as usize }
}

struct FsApi {
    open_stream: usize,
    adapter_ctor: usize,
    chunky_ctor: usize,
    chunky_dtor: usize,
    write_folder: usize,
    write_data: usize,
    pop_chunk: usize,
    get_adapter: usize,
    write_string_w: usize,
}

fn fs_api() -> Option<&'static FsApi> {
    static API: OnceLock<Option<FsApi>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let m = LoadLibraryA(b"Filesystem.dll\0".as_ptr());
        if m.is_null() {
            return None;
        }
        let g = |n: &[u8]| GetProcAddress(m, n.as_ptr()) as usize;
        let api = FsApi {
            open_stream: g(b"?OpenStream@FilePath@@SA?AVByteStreamProxy@@PEBDW4StreamMode@@@Z\0"),
            adapter_ctor: g(b"??0ByteStreamAdapter@@QEAA@PEAVByteStream@@PEAVByteStreamConverter@@@Z\0"),
            chunky_ctor: g(b"??0Chunky@@QEAA@AEAVByteStreamAdapter@@@Z\0"),
            chunky_dtor: g(b"??1Chunky@@QEAA@XZ\0"),
            write_folder: g(b"?WriteFolderChunk@Chunky@@QEAAXKKPEBD@Z\0"),
            write_data: g(b"?WriteDataChunk@Chunky@@QEAAXKKPEBD@Z\0"),
            pop_chunk: g(b"?PopChunk@Chunky@@QEAAXXZ\0"),
            get_adapter: g(b"?GetAdapter@Chunky@@QEAAAEAVByteStreamAdapter@@XZ\0"),
            write_string_w: g(b"?WriteString@ByteStreamAdapter@@QEAAXPEB_W@Z\0"),
        };
        if api.open_stream == 0
            || api.adapter_ctor == 0
            || api.chunky_ctor == 0
            || api.chunky_dtor == 0
            || api.write_folder == 0
            || api.write_data == 0
            || api.pop_chunk == 0
            || api.get_adapter == 0
            || api.write_string_w == 0
        {
            return None;
        }
        Some(api)
    })
    .as_ref()
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Backend {
    Dxp2,
    Dxp3,
}

fn marker_backend() -> Option<Backend> {
    if !crate::has_module_marker() {
        return None;
    }
    let name = crate::target_module_name();
    if name == b"DXP3Mod" {
        Some(Backend::Dxp3)
    } else if name == b"DXP2Mod" {
        Some(Backend::Dxp2)
    } else {
        None
    }
}

pub fn is_linear_campaign() -> bool {
    let name = crate::target_module_name();
    name == b"W40kMod" || name == b"WXPMod"
}

fn campaign_backend() -> Option<(Backend, usize, usize)> {
    unsafe {
        let order: [(Backend, &[u8], usize); 2] = match marker_backend() {
            Some(Backend::Dxp2) => [
                (Backend::Dxp2, &b"DXP2Mod.dll\0"[..], DXP2_GET_HOLDER),
                (Backend::Dxp3, &b"DXP3Mod.dll\0"[..], DXP3_GET_HOLDER),
            ],
            _ => [
                (Backend::Dxp3, &b"DXP3Mod.dll\0"[..], DXP3_GET_HOLDER),
                (Backend::Dxp2, &b"DXP2Mod.dll\0"[..], DXP2_GET_HOLDER),
            ],
        };
        for (kind, name, get_holder_rva) in order {
            let base = module_base(name);
            if base == 0 {
                continue;
            }
            let get: extern "system" fn() -> usize = std::mem::transmute(base + get_holder_rva);
            let holder = get();
            if holder == 0 {
                continue;
            }
            let state = *(holder as *const usize).add(1);
            if state != 0 {
                return Some((kind, base, holder));
            }
        }
    }
    None
}

pub fn sync_role_code() -> u32 {
    SYNC_ROLE.load(Ordering::SeqCst)
}

pub fn is_dxp3_mode() -> bool {
    if let Some(b) = marker_backend() {
        return b == Backend::Dxp3;
    }
    if let Some((b, _, _)) = campaign_backend() {
        return b == Backend::Dxp3;
    }
    crate::target_module_name() == b"DXP3Mod"
}

fn profiles_root() -> Option<PathBuf> {
    let appdata = std::env::var("APPDATA").ok()?;
    Some(Path::new(&appdata).join("Relic Entertainment").join("Dawn of War").join("Profiles"))
}

fn active_profile_name() -> Option<String> {
    let appdata = std::env::var("APPDATA").ok()?;
    let ini = Path::new(&appdata).join("Relic Entertainment").join("Dawn of War").join("Local.ini");
    let txt = std::fs::read_to_string(ini).ok()?;
    for line in txt.lines() {
        let l = line.trim();
        if let Some(rest) = l.strip_prefix("playerprofile") {
            let rest = rest.trim_start();
            if let Some(v) = rest.strip_prefix('=') {
                let v = v.trim();
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

fn find_file_recursive(dir: &Path, name: &str, depth: usize) -> Option<PathBuf> {
    if depth > 6 {
        return None;
    }
    let rd = std::fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            subdirs.push(p);
        } else if p.file_name().and_then(|s| s.to_str()) == Some(name) {
            return Some(p);
        }
    }
    for d in subdirs {
        if let Some(f) = find_file_recursive(&d, name, depth + 1) {
            return Some(f);
        }
    }
    None
}

fn find_capture_file() -> Option<PathBuf> {
    let root = profiles_root()?;
    find_file_recursive(&root, CAPTURE_NAME, 0)
}

fn resolve_saves_dir(backend: Backend) -> PathBuf {
    let root = match profiles_root() {
        Some(r) => r,
        None => return game_dir().join("KronusCoop").join("savegames"),
    };
    let profile = active_profile_name().unwrap_or_else(|| "Profile1".to_string());
    let pdir = root.join(&profile);
    let preferred = match backend {
        Backend::Dxp2 => ["DXP2", "DXP3", "KronusCoop", "DoWDE", "WXP"],
        Backend::Dxp3 => ["DXP3", "DXP2", "KronusCoop", "DoWDE", "WXP"],
    };
    for name in preferred {
        let d = pdir.join(name).join("Singleplayer").join("SaveGames");
        if d.is_dir() {
            return d;
        }
    }
    if let Ok(rd) = std::fs::read_dir(&pdir) {
        for e in rd.flatten() {
            let d = e.path().join("Singleplayer").join("SaveGames");
            if d.is_dir() {
                return d;
            }
        }
    }
    pdir.join("DXP2").join("Singleplayer").join("SaveGames")
}

pub fn metamap_capture() -> Option<Vec<u8>> {
    let (kind, _base, holder) = match campaign_backend() {
        Some(v) => v,
        None => {
            log_line("capture: no active campaign backend");
            return None;
        }
    };
    let fs = match fs_api() {
        Some(f) => f,
        None => {
            log_line("capture: no filesystem api");
            return None;
        }
    };
    if let Some(old) = find_capture_file() {
        let _ = std::fs::remove_file(old);
    }
    unsafe {
        let open_stream: extern "system" fn(*mut c_void, *const u8, u32) -> *mut c_void = std::mem::transmute(fs.open_stream);
        let adapter_ctor: extern "system" fn(*mut c_void, usize, usize) = std::mem::transmute(fs.adapter_ctor);
        let chunky_ctor: extern "system" fn(*mut c_void, *mut c_void) = std::mem::transmute(fs.chunky_ctor);
        let chunky_dtor: extern "system" fn(*mut c_void) = std::mem::transmute(fs.chunky_dtor);
        let write_folder: extern "system" fn(*mut c_void, u32, u32, *const u8) = std::mem::transmute(fs.write_folder);
        let write_data: extern "system" fn(*mut c_void, u32, u32, *const u8) = std::mem::transmute(fs.write_data);
        let pop_chunk: extern "system" fn(*mut c_void) = std::mem::transmute(fs.pop_chunk);
        let get_adapter: extern "system" fn(*mut c_void) -> *mut c_void = std::mem::transmute(fs.get_adapter);
        let write_string_w: extern "system" fn(*mut c_void, *const u16) = std::mem::transmute(fs.write_string_w);
        let save_rva = match kind {
            Backend::Dxp2 => DXP2_SAVE_STATE,
            Backend::Dxp3 => DXP3_SAVE_STATE,
        };
        let save_state: extern "system" fn(usize, *mut c_void) = std::mem::transmute(_base + save_rva);

        let mut proxy = A16([0u8; 32]);
        let mut adapter = A16([0u8; 64]);
        let mut chunky = A16([0u8; 0x400]);

        open_stream(proxy.0.as_mut_ptr() as *mut c_void, CAPTURE_VPATH.as_ptr(), 2);
        let stream = *(proxy.0.as_ptr() as *const usize);
        if stream == 0 {
            log_line("capture: open stream failed");
            return None;
        }
        adapter_ctor(adapter.0.as_mut_ptr() as *mut c_void, stream, 0);
        chunky_ctor(chunky.0.as_mut_ptr() as *mut c_void, adapter.0.as_mut_ptr() as *mut c_void);
        write_folder(chunky.0.as_mut_ptr() as *mut c_void, 0x53474d4d, 0x7d0, b"Meta Map Save Game\0".as_ptr());
        write_data(chunky.0.as_mut_ptr() as *mut c_void, 0x53474649, 0x7d0, std::ptr::null());
        let ad = get_adapter(chunky.0.as_mut_ptr() as *mut c_void);
        let wname = wide("coop");
        write_string_w(ad, wname.as_ptr());
        pop_chunk(chunky.0.as_mut_ptr() as *mut c_void);
        save_state(holder, chunky.0.as_mut_ptr() as *mut c_void);
        pop_chunk(chunky.0.as_mut_ptr() as *mut c_void);
        chunky_dtor(chunky.0.as_mut_ptr() as *mut c_void);
        let vt = *(stream as *const usize);
        if vt != 0 {
            let release: extern "system" fn(usize, u32) = std::mem::transmute(*(vt as *const usize));
            release(stream, 1);
        }
    }
    let path = match find_capture_file() {
        Some(p) => p,
        None => {
            log_line("capture: output file not found");
            return None;
        }
    };
    if let Ok(mut g) = CAPTURE_PATH.lock() {
        *g = Some(path.clone());
    }
    let data = std::fs::read(&path).ok();
    let _ = std::fs::remove_file(&path);
    match &data {
        Some(d) => log_line(&format!("capture: ok {} bytes via {} ({})", d.len(), path.display(), match kind { Backend::Dxp2 => "DXP2Mod", Backend::Dxp3 => "DXP3Mod" })),
        None => log_line("capture: read failed"),
    }
    data
}

pub fn metamap_apply_now(bytes: &[u8]) -> bool {
    let dir = active_saves_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        log_line(&format!("apply: mkdir failed {}", dir.display()));
        return false;
    }
    let file = dir.join(MIRROR_NAME);
    if std::fs::write(&file, bytes).is_err() {
        log_line(&format!("apply: write failed {}", file.display()));
        return false;
    }
    let mut extra = Vec::new();
    if let Some(root) = profiles_root() {
        let prof = root.join(active_profile_name().unwrap_or_else(|| "Profile1".to_string()));
        if let Ok(rd) = std::fs::read_dir(&prof) {
            for e in rd.flatten() {
                let d = e.path().join("Singleplayer").join("SaveGames");
                if d.is_dir() && d != dir {
                    let f = d.join(MIRROR_NAME);
                    if std::fs::write(&f, bytes).is_ok() {
                        extra.push(f);
                    }
                }
            }
        }
    }
    let base = w40k_base();
    if base == 0 {
        log_line("apply: no w40k base");
        return false;
    }
    let load: extern "system" fn(usize, *const u8, u8, *mut c_void) -> u8 = unsafe { std::mem::transmute(base + W40K_LOAD_METAMAP) };
    let mut out = A16([0u8; 32]);
    let r = load(0, MIRROR_VPATH.as_ptr(), 1, out.0.as_mut_ptr() as *mut c_void);
    log_line(&format!("apply: wrote {} bytes to {} -> loadMetamap={} state={:?}", bytes.len(), file.display(), r, campaign_backend().map(|(k, _, h)| (k == Backend::Dxp2, h))));
    r != 0
}

pub fn metamap_apply(bytes: &[u8]) {
    if let Ok(mut g) = PENDING_APPLY.lock() {
        *g = Some(bytes.to_vec());
    }
}

pub fn metamap_pending_apply() -> bool {
    PENDING_APPLY.lock().map(|g| g.is_some()).unwrap_or(false)
}

fn apply_pending() {
    if campaign_backend().is_none() {
        return;
    }
    let bytes = match PENDING_APPLY.lock() {
        Ok(mut g) => g.take(),
        Err(_) => None,
    };
    if let Some(b) = bytes {
        let ok = metamap_apply_now(&b);
        log_line(&format!("apply_pending: {}", ok));
    }
}

fn poll_command() {
    let dir = game_dir().join("KronusCoop");
    let cmd = dir.join("metamap_cmd.txt");
    let txt = match std::fs::read_to_string(&cmd) {
        Ok(t) => t,
        Err(_) => return,
    };
    let _ = std::fs::remove_file(&cmd);
    let line = txt.lines().next().unwrap_or("").trim().to_string();
    log_line(&format!("cmd: {}", line));
    let mut it = line.split_whitespace();
    match (it.next(), it.next()) {
        (Some("capture"), Some(path)) => match metamap_capture() {
            Some(b) => {
                let p = PathBuf::from(path);
                match std::fs::write(&p, &b) {
                    Ok(_) => log_line(&format!("cmd capture: wrote {} bytes to {}", b.len(), p.display())),
                    Err(e) => log_line(&format!("cmd capture: write error {}", e)),
                }
            }
            None => log_line("cmd capture: failed"),
        },
        (Some("apply"), Some(path)) => match std::fs::read(path) {
            Ok(b) => {
                let ok = metamap_apply_now(&b);
                log_line(&format!("cmd apply: {} bytes -> {}", b.len(), ok));
            }
            Err(e) => log_line(&format!("cmd apply: read error {}", e)),
        },
        (Some(cmd), _) if cmd == "win" || cmd == "lose" => {
            let win = cmd == "win";
            let ctx = ATTACK_CTX.lock().ok().and_then(|g| *g);
            match ctx {
                Some((terr, race)) => {
                    log_line(&format!("cmd result {}: ctx terr={} race={}", if win { "win" } else { "lose" }, terr, race));
                    apply_battle_result(win, terr, race);
                }
                None => log_line("cmd result: no attack ctx"),
            }
        }
        _ => log_line("cmd: unknown"),
    }
}

fn tick_body() {
    if IN_HOOK.swap(true, Ordering::SeqCst) {
        return;
    }
    process_pending_result();
    check_victory_auto();
    apply_pending();
    let n = POLL_TICK.fetch_add(1, Ordering::Relaxed);
    if n % 12 == 0 {
        poll_command();
    }
    if n % 6 == 0 {
        let role = SYNC_ROLE.load(Ordering::Relaxed);
        if role == ROLE_HOST {
            host_tick();
        } else if role == ROLE_CLIENT {
            client_tick();
        }
    }
    IN_HOOK.store(false, Ordering::SeqCst);
}

extern "C" fn hook_body() {
    tick_body();
}

pub fn metamap_main_tick() {
    tick_body();
}

fn install_hook() -> bool {
    const PROLOGUE: [u8; 15] = [0x48, 0x89, 0x5C, 0x24, 0x08, 0x48, 0x89, 0x74, 0x24, 0x10, 0x48, 0x89, 0x7C, 0x24, 0x18];
    let base = w40k_base();
    if base == 0 {
        return false;
    }
    unsafe {
        let fnaddr = (base + W40K_MAPVIEW_UPDATE) as *const u8;
        let cur = std::slice::from_raw_parts(fnaddr, 15);
        if cur != PROLOGUE {
            log_line("hook: prologue mismatch");
            return false;
        }
        let mem = VirtualAlloc(std::ptr::null_mut(), STUB_SIZE, 0x3000, PAGE_EXECUTE_READWRITE) as *mut u8;
        if mem.is_null() {
            return false;
        }
        let tramp = mem;
        std::ptr::copy_nonoverlapping(fnaddr, tramp, 15);
        let mut t = 15usize;
        *tramp.add(t) = 0x48;
        *tramp.add(t + 1) = 0xB8;
        std::ptr::write_unaligned(tramp.add(t + 2) as *mut u64, (fnaddr as usize + 15) as u64);
        t += 10;
        *tramp.add(t) = 0xFF;
        *tramp.add(t + 1) = 0xE0;

        let stub = mem.add(0x100);
        let mut s = 0usize;
        let put = |bytes: &[u8], s: &mut usize| {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), stub.add(*s), bytes.len());
            *s += bytes.len();
        };
        put(&[0x48, 0x81, 0xEC, 0x08, 0x01, 0x00, 0x00], &mut s);
        put(&[0x48, 0x89, 0x4C, 0x24, 0x20], &mut s);
        put(&[0x48, 0x89, 0x54, 0x24, 0x28], &mut s);
        put(&[0x4C, 0x89, 0x44, 0x24, 0x30], &mut s);
        put(&[0x4C, 0x89, 0x4C, 0x24, 0x38], &mut s);
        put(&[0x4C, 0x89, 0x54, 0x24, 0x40], &mut s);
        put(&[0x4C, 0x89, 0x5C, 0x24, 0x48], &mut s);
        put(&[0x48, 0x89, 0x44, 0x24, 0x50], &mut s);
        put(&[0xF3, 0x0F, 0x7F, 0x44, 0x24, 0x60], &mut s);
        put(&[0xF3, 0x0F, 0x7F, 0x4C, 0x24, 0x70], &mut s);
        put(&[0xF3, 0x0F, 0x7F, 0x54, 0x24, 0x80], &mut s);
        put(&[0xF3, 0x0F, 0x7F, 0x5C, 0x24, 0x90], &mut s);
        put(&[0xF3, 0x0F, 0x7F, 0x64, 0x24, 0xA0], &mut s);
        put(&[0xF3, 0x0F, 0x7F, 0x6C, 0x24, 0xB0], &mut s);
        put(&[0x48, 0xB8], &mut s);
        std::ptr::write_unaligned(stub.add(s) as *mut u64, hook_body as usize as u64);
        s += 8;
        put(&[0xFF, 0xD0], &mut s);
        put(&[0x48, 0x8B, 0x4C, 0x24, 0x20], &mut s);
        put(&[0x48, 0x8B, 0x54, 0x24, 0x28], &mut s);
        put(&[0x4C, 0x8B, 0x44, 0x24, 0x30], &mut s);
        put(&[0x4C, 0x8B, 0x4C, 0x24, 0x38], &mut s);
        put(&[0x4C, 0x8B, 0x54, 0x24, 0x40], &mut s);
        put(&[0x4C, 0x8B, 0x5C, 0x24, 0x48], &mut s);
        put(&[0x48, 0x8B, 0x44, 0x24, 0x50], &mut s);
        put(&[0xF3, 0x0F, 0x6F, 0x44, 0x24, 0x60], &mut s);
        put(&[0xF3, 0x0F, 0x6F, 0x4C, 0x24, 0x70], &mut s);
        put(&[0xF3, 0x0F, 0x6F, 0x54, 0x24, 0x80], &mut s);
        put(&[0xF3, 0x0F, 0x6F, 0x5C, 0x24, 0x90], &mut s);
        put(&[0xF3, 0x0F, 0x6F, 0x64, 0x24, 0xA0], &mut s);
        put(&[0xF3, 0x0F, 0x6F, 0x6C, 0x24, 0xB0], &mut s);
        put(&[0x48, 0x81, 0xC4, 0x08, 0x01, 0x00, 0x00], &mut s);
        put(&[0x48, 0xB8], &mut s);
        std::ptr::write_unaligned(stub.add(s) as *mut u64, tramp as usize as u64);
        s += 8;
        put(&[0xFF, 0xE0], &mut s);

        FlushInstructionCache(GetCurrentProcess(), mem as *const c_void, STUB_SIZE);

        let mut old: u32 = 0;
        if VirtualProtect(fnaddr as *mut c_void, 15, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            log_line("hook: VirtualProtect failed");
            return false;
        }
        let mut patch = [0u8; 15];
        patch[0] = 0x48;
        patch[1] = 0xB8;
        *(patch.as_mut_ptr().add(2) as *mut u64) = stub as usize as u64;
        patch[10] = 0xFF;
        patch[11] = 0xE0;
        patch[12] = 0x90;
        patch[13] = 0x90;
        patch[14] = 0x90;
        std::ptr::copy_nonoverlapping(patch.as_ptr(), fnaddr as *mut u8, 15);
        FlushInstructionCache(GetCurrentProcess(), fnaddr as *const c_void, 15);
        let mut dummy: u32 = 0;
        VirtualProtect(fnaddr as *mut c_void, 15, old, &mut dummy);
        log_line(&format!("hook: installed mapview update hook base={:x}", base));
        true
    }
}

pub fn ensure_init() -> bool {
    *INIT_DONE.get_or_init(|| unsafe {
        let mut h: HModule = std::ptr::null_mut();
        GetModuleHandleExA(0x4 | 0x1, ensure_init as usize as *const u8, &mut h);
        let role = match std::env::var("KRONUS_SYNC").map(|s| s.trim().to_ascii_lowercase()) {
            Ok(v) if v == "host" => ROLE_HOST,
            Ok(v) if v == "client" => ROLE_CLIENT,
            _ => ROLE_OFF,
        };
        SYNC_ROLE.store(role, Ordering::SeqCst);
        let ok = if HOOK_INSTALLED.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            install_hook()
        } else {
            true
        };
        let hooks = ensure_result_hooks();
        log_line(&format!("ensure_init hook={} result_hooks={}/{} role={} backend={}", ok, hooks.0, hooks.1, role, campaign_backend().map(|(k, b, _)| format!("{:?}@{:x}", k, b)).unwrap_or_else(|| "none".into())));
        ok
    })
}

#[no_mangle]
pub extern "C" fn metamap_sync_set_role(role: u32) -> i32 {
    if role > ROLE_CLIENT {
        return 0;
    }
    if role != SYNC_ROLE.load(Ordering::SeqCst) {
        if let Ok(mut g) = HOST_PUBLISHED.lock() {
            g.clear();
        }
        HOST_STABLE.store(0, Ordering::Relaxed);
        SYNC_ROLE.store(role, Ordering::SeqCst);
    }
    1
}

#[no_mangle]
pub extern "C" fn metamap_sync_role() -> u32 {
    SYNC_ROLE.load(Ordering::SeqCst)
}

#[no_mangle]
pub extern "C" fn metamap_host_seq() -> u32 {
    HOST_SEQ.load(Ordering::SeqCst)
}

#[no_mangle]
pub extern "C" fn metamap_client_seq() -> u32 {
    CLIENT_SEQ.load(Ordering::SeqCst)
}

#[no_mangle]
pub extern "C" fn metamap_host_publish_now() -> i32 {
    let backend = match campaign_backend() {
        Some(b) => b,
        None => return 0,
    };
    let state = unsafe { *(backend.2 as *const usize).add(1) };
    let h64 = if backend.0 == Backend::Dxp2 { unsafe { state_hash(state) } } else { 0 };
    let h32 = (h64 ^ (h64 >> 32)) as u32;
    let bytes = match metamap_capture() {
        Some(b) if b.len() > 16 => b,
        _ => return 0,
    };
    let dir = sync_dir();
    let _ = std::fs::create_dir_all(&dir);
    if !atomic_write(&dir.join("host_snapshot.cmp"), &bytes) {
        return 0;
    }
    let seq = host_next_seq();
    let turn = unsafe { *(state as *const u32).add(0xc / 4) };
    let filehash = fnv64(&bytes);
    let meta = format!(
        "seq={}\nturn={}\npublished_hash={}\nstate_hash={}\nfile_hash={}\nsize={}\ntime_ms={}\n",
        seq, turn, hex_u64(h64), h32, hex_u64(filehash), bytes.len(), now_ms()
    );
    let _ = atomic_write(&dir.join("host_snapshot.meta"), meta.as_bytes());
    if let Ok(mut g) = HOST_PUBLISHED.lock() {
        *g = h32.to_le_bytes().to_vec();
    }
    log_line(&format!("host: published(force) seq={} turn={} state_hash={} file_hash={} size={}", seq, turn, hex_u64(h64), hex_u64(filehash), bytes.len()));
    1
}

#[no_mangle]
pub extern "C" fn metamap_sync_info(buf: *mut u8, len: usize) -> i32 {
    if buf.is_null() || len == 0 {
        return -1;
    }
    let role = match SYNC_ROLE.load(Ordering::SeqCst) {
        ROLE_HOST => "host",
        ROLE_CLIENT => "client",
        _ => "off",
    };
    let (h64, h32) = match campaign_backend().map(|b| if b.0 == Backend::Dxp2 { unsafe { state_hash(*(b.2 as *const usize).add(1)) } } else { 0 }) {
        Some(v) => (v, (v ^ (v >> 32)) as u32),
        None => (0, 0),
    };
    let text = format!(
        "role={}\nhost_seq={}\nclient_seq={}\nstate_hash={}\nstate_hash32={}\nsync_dir={}\n",
        role,
        HOST_SEQ.load(Ordering::SeqCst),
        CLIENT_SEQ.load(Ordering::SeqCst),
        hex_u64(h64),
        h32,
        sync_dir().display()
    );
    let b = text.as_bytes();
    let n = b.len().min(len.saturating_sub(1));
    unsafe {
        std::ptr::copy_nonoverlapping(b.as_ptr(), buf, n);
        *buf.add(n) = 0;
    }
    n as i32
}

#[no_mangle]
pub extern "C" fn metamap_ensure_hook() -> i32 {
    if ensure_init() {
        1
    } else {
        0
    }
}

#[no_mangle]
pub extern "C" fn metamap_capture_export(path_utf8: *const u8) -> i32 {
    if path_utf8.is_null() {
        return 0;
    }
    let cstr = unsafe { std::ffi::CStr::from_ptr(path_utf8 as *const i8) };
    let path = match cstr.to_str() {
        Ok(s) => s,
        Err(_) => return 0,
    };
    match metamap_capture() {
        Some(b) => {
            let ok = std::fs::write(path, &b).is_ok();
            if ok {
                1
            } else {
                0
            }
        }
        None => 0,
    }
}

#[no_mangle]
pub extern "C" fn metamap_apply_export(data: *const u8, len: usize) -> i32 {
    if data.is_null() || len == 0 {
        return 0;
    }
    let bytes = unsafe { std::slice::from_raw_parts(data, len) };
    metamap_apply(bytes);
    1
}

#[no_mangle]
pub extern "C" fn metamap_apply_now_export(data: *const u8, len: usize) -> i32 {
    if data.is_null() || len == 0 {
        return 0;
    }
    let bytes = unsafe { std::slice::from_raw_parts(data, len) };
    if metamap_apply_now(bytes) {
        1
    } else {
        0
    }
}

fn rd_u32(b: &[u8], o: usize) -> Option<u32> {
    let s = b.get(o..o + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn search_chunk(cmp: &[u8], start: usize, end: usize, name: &[u8; 4]) -> Option<(u32, usize, usize)> {
    let mut o = start;
    while o + 20 <= end {
        let kind = cmp.get(o..o + 4)?;
        let nm = cmp.get(o + 4..o + 8)?;
        let ver = rd_u32(cmp, o + 8)?;
        let size = rd_u32(cmp, o + 12)? as usize;
        let nlen = rd_u32(cmp, o + 16)? as usize;
        let data = o.checked_add(20 + nlen)?;
        let cend = data.checked_add(size)?;
        if cend > end {
            return None;
        }
        if kind == b"DATA" && nm == name {
            return Some((ver, data, size));
        }
        if kind == b"FOLD" {
            if let Some(r) = search_chunk(cmp, data, cend, name) {
                return Some(r);
            }
        } else if kind != b"DATA" {
            return None;
        }
        o = cend;
    }
    None
}

pub fn find_chunk_payload(cmp: &[u8], name: &[u8; 4]) -> Option<(u32, usize, usize)> {
    if cmp.len() < 24 || &cmp[..12] != b"Relic Chunky" {
        return None;
    }
    search_chunk(cmp, 24, cmp.len(), name)
}

fn skip_vec_dc(b: &[u8], o: &mut usize, ver: u32) -> Option<()> {
    let n = rd_u32(b, *o)? as usize;
    *o += 4;
    if ver > 0x7d1 {
        for _ in 0..n {
            let l = rd_u32(b, *o)? as usize;
            *o += 4 + l;
            if *o > b.len() {
                return None;
            }
        }
    } else {
        *o += 4 * n;
        if *o > b.len() {
            return None;
        }
    }
    Some(())
}

fn skip_str_ss(b: &[u8], o: &mut usize) -> Option<()> {
    let n = rd_u32(b, *o)? as usize;
    *o += 4;
    if b.len().saturating_sub(*o) < n {
        return None;
    }
    *o += n;
    Some(())
}

fn skip_vec_ss(b: &[u8], o: &mut usize) -> Option<()> {
    let n = rd_u32(b, *o)? as usize;
    *o += 4;
    if n > b.len() {
        return None;
    }
    for _ in 0..n {
        skip_str_ss(b, o)?;
    }
    Some(())
}

fn territory_record_offsets(cmp: &[u8]) -> Option<Vec<usize>> {
    let (ver, base, size) = find_chunk_payload(cmp, b"MMTR")?;
    let b = cmp.get(base..base + size)?;
    let n = rd_u32(b, 0)? as usize;
    let mut o = 4usize;
    let mut offs = Vec::with_capacity(n);
    for _ in 0..n {
        offs.push(base + o);
        let _owner = rd_u32(b, o)?;
        let _flag = rd_u32(b, o + 4)?;
        o += 8;
        if ver == 0x7d1 || ver == 0x7d2 {
            skip_vec_dc(b, &mut o, ver)?;
            skip_vec_dc(b, &mut o, ver)?;
            let ne = rd_u32(b, o)? as usize;
            o += 4;
            for _ in 0..ne {
                if ver > 0x7d1 {
                    let l = rd_u32(b, o)? as usize;
                    o += 4 + l;
                } else {
                    o += 4;
                }
                o += 16;
                skip_vec_dc(b, &mut o, 0x7d2)?;
                skip_vec_dc(b, &mut o, 0x7d2)?;
                if o > b.len() {
                    return None;
                }
            }
            skip_vec_dc(b, &mut o, ver)?;
        } else if ver == 0x7d4 {
            skip_vec_ss(b, &mut o)?;
            skip_vec_ss(b, &mut o)?;
            let ne = rd_u32(b, o)? as usize;
            o += 4;
            for _ in 0..ne {
                skip_str_ss(b, &mut o)?;
                o += 16;
                skip_vec_ss(b, &mut o)?;
                skip_vec_ss(b, &mut o)?;
                if o > b.len() {
                    return None;
                }
            }
            skip_vec_ss(b, &mut o)?;
            o += 4;
            o += 1;
        } else {
            return None;
        }
        if o > b.len() {
            return None;
        }
    }
    Some(offs)
}

pub fn territory_owners(cmp: &[u8]) -> Option<Vec<u32>> {
    let offs = territory_record_offsets(cmp)?;
    let mut out = Vec::with_capacity(offs.len());
    for o in offs {
        out.push(rd_u32(cmp, o)?);
    }
    Some(out)
}

pub fn territory_flags(cmp: &[u8]) -> Option<Vec<u32>> {
    let offs = territory_record_offsets(cmp)?;
    let mut out = Vec::with_capacity(offs.len());
    for o in offs {
        out.push(rd_u32(cmp, o + 4)?);
    }
    Some(out)
}

pub fn territory_owner(cmp: &[u8], terr: usize) -> Option<u32> {
    let offs = territory_record_offsets(cmp)?;
    let o = *offs.get(terr)?;
    rd_u32(cmp, o)
}

pub fn territory_flag(cmp: &[u8], terr: usize) -> Option<u32> {
    let offs = territory_record_offsets(cmp)?;
    let o = *offs.get(terr)?;
    rd_u32(cmp, o + 4)
}

pub fn set_territory_owner(cmp: &mut [u8], terr: usize, race: u32) -> bool {
    let offs = match territory_record_offsets(cmp) {
        Some(v) => v,
        None => return false,
    };
    let o = match offs.get(terr) {
        Some(&o) => o,
        None => return false,
    };
    if o + 4 > cmp.len() {
        return false;
    }
    cmp[o..o + 4].copy_from_slice(&race.to_le_bytes());
    true
}

pub fn set_territory_flag(cmp: &mut [u8], terr: usize, flag: u32) -> bool {
    let offs = match territory_record_offsets(cmp) {
        Some(v) => v,
        None => return false,
    };
    let o = match offs.get(terr) {
        Some(&o) => o,
        None => return false,
    };
    if o + 8 > cmp.len() {
        return false;
    }
    cmp[o + 4..o + 8].copy_from_slice(&flag.to_le_bytes());
    true
}

pub fn has_backend() -> bool {
    campaign_backend().is_some()
}

fn mmra_commander_span(cmp: &[u8]) -> Option<(usize, usize)> {
    let (_, base, size) = find_chunk_payload(cmp, b"MMRA")?;
    let b = cmp.get(base..base + size)?;
    let mut o = 24usize;
    let mut span = None;
    for k in 0..4 {
        let n = rd_u32(b, o)? as usize;
        o += 4;
        if n > 16 || o.checked_add(n * 4)? > b.len() {
            return None;
        }
        if k == 3 {
            span = Some((base + o, n));
        }
        o += n * 4;
    }
    for _ in 0..2 {
        let n = rd_u32(b, o)? as usize;
        o += 4;
        if n > 16 || o.checked_add(n * 4)? > b.len() {
            return None;
        }
        o += n * 4;
    }
    o = o.checked_add(28)?;
    let n = rd_u32(b, o)? as usize;
    o += 4;
    if n > 16 || o.checked_add(n * 4)? != b.len() {
        return None;
    }
    span
}

pub fn commander_pos(cmp: &[u8], race: u32) -> Option<u32> {
    let (off, n) = mmra_commander_span(cmp)?;
    if race as usize >= n {
        return None;
    }
    rd_u32(cmp, off + race as usize * 4)
}

pub fn set_commander_pos(cmp: &mut [u8], race: u32, terr: u32) -> bool {
    let (off, n) = match mmra_commander_span(cmp) {
        Some(v) => v,
        None => return false,
    };
    if race as usize >= n {
        return false;
    }
    let o = off + race as usize * 4;
    if o + 4 > cmp.len() {
        return false;
    }
    cmp[o..o + 4].copy_from_slice(&terr.to_le_bytes());
    true
}

pub fn relocate_commander(cmp: &mut [u8], race: u32) -> Option<(u32, u32)> {
    let owners = territory_owners(cmp)?;
    let flags = territory_flags(cmp)?;
    let pos = commander_pos(cmp, race)?;
    let cur = pos as usize;
    if cur < owners.len() && owners[cur] == race {
        return None;
    }
    let mut target: Option<usize> = None;
    for t in 0..owners.len() {
        if owners[t] != race {
            continue;
        }
        if flags[t] == 10 {
            target = Some(t);
            break;
        }
        if target.is_none() {
            target = Some(t);
        }
    }
    let target = target?;
    if !set_commander_pos(cmp, race, target as u32) {
        return None;
    }
    Some((pos, target as u32))
}

pub fn local_race() -> Option<u32> {
    let (kind, _, holder) = campaign_backend()?;
    let off = match kind {
        Backend::Dxp2 => 0x14usize,
        Backend::Dxp3 => 0x20usize,
    };
    unsafe {
        let state = *(holder as *const usize).add(1);
        if state == 0 {
            return None;
        }
        let r = *(state as *const u32).add(off / 4);
        if r == 0 || r == u32::MAX || r > 0x40 {
            return None;
        }
        Some(r)
    }
}

#[no_mangle]
pub extern "C" fn metamap_local_race_export() -> i32 {
    match local_race() {
        Some(r) => r as i32,
        None => -1,
    }
}

#[no_mangle]
pub extern "C" fn cmp_owners_export(path: *const u8, out: *mut u8, out_len: usize) -> i32 {
    if path.is_null() || out.is_null() || out_len == 0 {
        return -1;
    }
    let p = unsafe { std::ffi::CStr::from_ptr(path as *const i8) };
    let path = match p.to_str() {
        Ok(s) => s,
        Err(_) => return -1,
    };
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(_) => return -1,
    };
    let text = match (territory_owners(&data), territory_flags(&data)) {
        (Some(o), Some(f)) => {
            let os: Vec<String> = o.iter().map(|x| x.to_string()).collect();
            let fs: Vec<String> = f.iter().map(|x| x.to_string()).collect();
            format!("n={}\nowners={}\nflags={}\n", o.len(), os.join(","), fs.join(","))
        }
        _ => "unsupported\n".to_string(),
    };
    let b = text.as_bytes();
    let n = b.len().min(out_len.saturating_sub(1));
    unsafe {
        std::ptr::copy_nonoverlapping(b.as_ptr(), out, n);
        *out.add(n) = 0;
    }
    n as i32
}

#[no_mangle]
pub extern "C" fn cmp_set_owner_export(path_in: *const u8, path_out: *const u8, terr: u32, race: u32) -> i32 {
    if path_in.is_null() || path_out.is_null() {
        return 0;
    }
    let pin = unsafe { std::ffi::CStr::from_ptr(path_in as *const i8) };
    let pout = unsafe { std::ffi::CStr::from_ptr(path_out as *const i8) };
    let (pin, pout) = match (pin.to_str(), pout.to_str()) {
        (Ok(a), Ok(b)) => (a, b),
        _ => return 0,
    };
    let mut data = match std::fs::read(pin) {
        Ok(d) => d,
        Err(_) => return 0,
    };
    if !set_territory_owner(&mut data, terr as usize, race) {
        return 0;
    }
    if std::fs::write(pout, &data).is_err() {
        return 0;
    }
    1
}

#[no_mangle]
pub extern "C" fn cmp_set_flag_export(path_in: *const u8, path_out: *const u8, terr: u32, flag: u32) -> i32 {
    if path_in.is_null() || path_out.is_null() {
        return 0;
    }
    let pin = unsafe { std::ffi::CStr::from_ptr(path_in as *const i8) };
    let pout = unsafe { std::ffi::CStr::from_ptr(path_out as *const i8) };
    let (pin, pout) = match (pin.to_str(), pout.to_str()) {
        (Ok(a), Ok(b)) => (a, b),
        _ => return 0,
    };
    let mut data = match std::fs::read(pin) {
        Ok(d) => d,
        Err(_) => return 0,
    };
    if !set_territory_flag(&mut data, terr as usize, flag) {
        return 0;
    }
    if std::fs::write(pout, &data).is_err() {
        return 0;
    }
    1
}

#[no_mangle]
pub extern "C" fn cmp_apply_delta_export(path_in: *const u8, path_out: *const u8, delta_text: *const u8) -> i32 {
    if path_in.is_null() || path_out.is_null() || delta_text.is_null() {
        return 0;
    }
    let pin = unsafe { std::ffi::CStr::from_ptr(path_in as *const i8) };
    let pout = unsafe { std::ffi::CStr::from_ptr(path_out as *const i8) };
    let pdel = unsafe { std::ffi::CStr::from_ptr(delta_text as *const i8) };
    let (pin, pout, text) = match (pin.to_str(), pout.to_str(), pdel.to_str()) {
        (Ok(a), Ok(b), Ok(c)) => (a, b, c),
        _ => return 0,
    };
    let mut data = match std::fs::read(pin) {
        Ok(d) => d,
        Err(_) => return 0,
    };
    let delta = match crate::world::parse_delta(text) {
        Some(d) => d,
        None => return 0,
    };
    if crate::world::apply_delta_to_cmp(&mut data, &delta).is_err() {
        return 0;
    }
    if std::fs::write(pout, &data).is_err() {
        return 0;
    }
    delta.changes.len() as i32
}

const DXP2_SET_TEAM_WIN: usize = 0x114CE0;
const DXP2_SET_PLAYER_LOSE: usize = 0x114C30;
const DXP2_PLAYER_TEAM: usize = 0x16F0D0;
const DXP3_SET_TEAM_WIN: usize = 0x128C00;
const DXP3_SET_PLAYER_LOSE: usize = 0x128B50;
const DXP3_PLAYER_TEAM: usize = 0x18E1A0;

static ATTACK_CTX: Mutex<Option<(i32, u32)>> = Mutex::new(None);
static ATTACK_DONE: AtomicBool = AtomicBool::new(false);
static PENDING_RESULT: Mutex<Option<(u32, bool)>> = Mutex::new(None);
static CAPTURE_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);
static VICTORY_ACTIVE: AtomicBool = AtomicBool::new(false);
static VICTORY_DONE: AtomicBool = AtomicBool::new(false);
static VICTORY_TICKS: AtomicU32 = AtomicU32::new(0);

extern "system" fn w40k_on_victory(_form: usize) {
    if VICTORY_DONE.load(Ordering::SeqCst) {
        return;
    }
    if ATTACK_CTX.lock().map(|g| g.is_some()).unwrap_or(false) {
        VICTORY_TICKS.store(0, Ordering::SeqCst);
        VICTORY_ACTIVE.store(true, Ordering::SeqCst);
    }
}

fn check_victory_auto() {
    if !VICTORY_ACTIVE.load(Ordering::SeqCst) {
        return;
    }
    let n = VICTORY_TICKS.fetch_add(1, Ordering::Relaxed) + 1;
    if n < 45 {
        return;
    }
    if !VICTORY_ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    let base = w40k_base();
    if base == 0 {
        return;
    }
    if !attack_pending() || VICTORY_DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    log_line("auto-continue: screen reached, invoking continue handler");
    let f: extern "system" fn(usize) = unsafe { std::mem::transmute(base + 0xca6b30) };
    unsafe { f(0) };
    log_line("auto-continue: continue handler returned");
}

fn active_mod_name() -> Option<String> {
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        if a.eq_ignore_ascii_case("-modname") {
            return it.next();
        }
    }
    None
}

fn active_saves_dir() -> PathBuf {
    if let (Some(root), Some(prof), Some(m)) = (profiles_root(), active_profile_name(), active_mod_name()) {
        let d = root.join(prof).join(m).join("Singleplayer").join("SaveGames");
        if d.is_dir() {
            return d;
        }
    }
    if let Some(d) = CAPTURE_PATH.lock().ok().and_then(|g| g.clone()).and_then(|p| p.parent().map(|x| x.to_path_buf())) {
        return d;
    }
    resolve_saves_dir(if is_dxp3_mode() { Backend::Dxp3 } else { Backend::Dxp2 })
}

fn process_pending_result() {
    let pend = match PENDING_RESULT.lock() {
        Ok(mut g) => g.take(),
        Err(_) => None,
    };
    let (team, lose) = match pend {
        Some((p, l)) => (p, l),
        None => return,
    };
    let ctx = match ATTACK_CTX.lock().ok().and_then(|g| *g) {
        Some(c) => c,
        None => {
            log_line(&format!("battle result: {}(team={}) ignored, no attack ctx", if lose { "World_SetPlayerLose" } else { "World_SetTeamWin" }, team));
            return;
        }
    };
    let win = if lose { team != 0 } else { team == 0 };
    if lose && team != 0 {
        log_line(&format!("battle result: World_SetPlayerLose team={} (non-human, ignored)", team));
        return;
    }
    if ATTACK_DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    log_line(&format!("battle result: {}(team={}) -> {}", if lose { "World_SetPlayerLose" } else { "World_SetTeamWin" }, team, if win { "WIN" } else { "LOSE" }));
    apply_battle_result(win, ctx.0, ctx.1);
    log_line("battle result: applied");
}

fn scenario_territory_dxp2(scenario: &str) -> i32 {
    match scenario.to_ascii_lowercase().as_str() {
        "4p_ariel_highlands" => 3,
        "4p_deimos_peninsula" | "4p_deimos_peninsula_attack_skirmish" => 23,
        "4p_eres_badlands" => 17,
        "4p_janus_savannah" => 15,
        "4p_murad_swamplands" => 24,
        "4p_north_vandea" | "4p_north_vandea_attack_skirmish" => 2,
        "4p_ores_tashn" | "4p_ores_tashn_attack_skirmish" => 6,
        "4p_panrea_lowlands" => 4,
        "4p_the_green_coast" | "4p_the_green_coast_attack_skirmish" => 18,
        "4p_tyrea" | "4p_tyrea_attack_skirmish" => 0,
        "4p_van_de_mar_mountains" => 12,
        "4p_victory_bay" | "4p_victory_bay_attack_skirmish" => 9,
        "5p_aceria_forests" => 19,
        "6p_agamar_desert" => 10,
        "6p_hyperion_peaks" => 14,
        "6p_orestan_plains" => 8,
        "6p_pavonian_heartland" => 13,
        "6p_pavonis" => 7,
        "6p_rhean_floodlands" => 21,
        "6p_vandea_coast" => 5,
        "6p_western_barrens" => 11,
        "8p_demes_northlands" => 1,
        "8p_morriah_coast" => 20,
        "8p_rhean_jungle" => 22,
        "8p_thurabis_plateau" => 16,
        "cl_eres_badlands" => 17,
        "cl_hyperion_peaks" => 14,
        "cl_pavonis" => 7,
        "cl_vandea_coast" => 5,
        "stronghold_chaos_marines" => 23,
        "stronghold_eldar" => 0,
        "stronghold_imperial_guard" => 9,
        "stronghold_necron" => 16,
        "stronghold_ork" => 18,
        "stronghold_space_marines" => 2,
        "stronghold_tau" => 6,
        _ => -1,
    }
}

fn scenario_territory_dxp3(scenario: &str) -> i32 {
    let s = scenario.trim().to_ascii_lowercase().replace(' ', "_");
    let direct = match s.as_str() {
        "4p_broken_lands" => 19,
        "4p_cape_of_despair" => 21,
        "4p_forgotten_isles" => 13,
        "4p_gurmuns_pass" => 25,
        "4p_marconia" => 27,
        "4p_rokclaw_foothills" => 12,
        "4p_skerries" => 9,
        "5p_vyasastan" => 4,
        "6p_irridene" => 15,
        "6p_kaurav_city" => 5,
        "6p_nirraein" => 16,
        "6p_parmenian_heath" => 29,
        "6p_parmenie" => 28,
        "6p_principian_badlands" => 17,
        "6p_shakun_coast" => 2,
        "6p_tristram_plains" => 26,
        "6p_trivian_groves" => 8,
        "8p_cerulea" => 7,
        "8p_clooth-na-bare" => 11,
        "8p_jalaganda_lowlands" => 3,
        "8p_kier_harrad" => 20,
        "8p_morholt_range" => 23,
        "8p_coastal_imossa" | "8p_coastal_imossa_attack_skirmish" => 22,
        "8p_dussala_precinct" | "8p_dussala_precinct_attack_skirmish" => 0,
        "8p_lacunae" | "8p_lacunae_attack_skirmish" => 30,
        "8p_lands_of_solitude" | "8p_lands_of_solitude_attack_skirmish" => 6,
        "8p_nan_yanoi" | "8p_nan_yanoi_attack_skirmish" => 14,
        "8p_peninsula_of_iseult" | "8p_peninsula_of_iseult_attack_skirmish" => 24,
        "8p_rokclaw_mountains" | "8p_rokclaw_mountains_attack_skirmish" => 10,
        "8p_sama_desert" | "8p_sama_desert_attack_skirmish" => 1,
        "8p_upper_wastes" | "8p_upper_wastes_attack_skirmish" => 18,
        "stronghold_chaos_marines" => 24,
        "stronghold_dark_eldar" => 30,
        "stronghold_eldar" => 18,
        "stronghold_imperial_guard" => 0,
        "stronghold_necron" => 22,
        "stronghold_ork" => 10,
        "stronghold_sisters" => 1,
        "stronghold_space_marines" => 6,
        "stronghold_tau" => 14,
        _ => -1,
    };
    if direct >= 0 {
        return direct;
    }
    if let Some(base) = s.strip_suffix("_attack_skirmish") {
        return match base {
            "8p_coastal_imossa" => 22,
            "8p_dussala_precinct" => 0,
            "8p_lacunae" => 30,
            "8p_lands_of_solitude" => 6,
            "8p_nan_yanoi" => 14,
            "8p_peninsula_of_iseult" => 24,
            "8p_rokclaw_mountains" => 10,
            "8p_sama_desert" => 1,
            "8p_upper_wastes" => 18,
            _ => -1,
        };
    }
    -1
}

fn scenario_territory(scenario: &str) -> i32 {
    if is_dxp3_mode() {
        scenario_territory_dxp3(scenario)
    } else {
        scenario_territory_dxp2(scenario)
    }
}

pub fn attack_pending() -> bool {
    ATTACK_CTX.lock().map(|g| g.is_some()).unwrap_or(false)
}

static ATTACK_RACES: Mutex<Option<(String, String)>> = Mutex::new(None);

pub fn race_name_dxp2(id: u32) -> Option<&'static str> {
    match id {
        0 => Some("chaos_marine_race"),
        1 => Some("eldar_race"),
        2 => Some("guard_race"),
        3 => Some("necron_race"),
        4 => Some("npc_race"),
        5 => Some("ork_race"),
        6 => Some("space_marine_race"),
        7 => Some("tau_race"),
        _ => None,
    }
}

pub fn race_name_dxp3(id: u32) -> Option<&'static str> {
    match id {
        0 => Some("chaos_marine_race"),
        1 => Some("dark_eldar_race"),
        2 => Some("eldar_race"),
        3 => Some("guard_race"),
        4 => Some("necron_race"),
        5 => Some("npc_race"),
        6 => Some("ork_race"),
        7 => Some("sisters_race"),
        8 => Some("space_marine_race"),
        9 => Some("tau_race"),
        _ => None,
    }
}

fn race_name_table(backend: Backend, id: u32) -> Option<&'static str> {
    match backend {
        Backend::Dxp2 => race_name_dxp2(id),
        Backend::Dxp3 => race_name_dxp3(id),
    }
}

unsafe fn cstr_ascii(p: *const u8) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let mut out = String::new();
    for i in 0..48usize {
        let c = *p.add(i);
        if c == 0 {
            break;
        }
        if !(0x20..0x7f).contains(&c) {
            return None;
        }
        out.push(c as char);
    }
    if out.is_empty() || out.len() > 40 {
        return None;
    }
    Some(out)
}

unsafe fn race_name_live(backend: Backend, state: usize, id: u32) -> Option<String> {
    let (dll, off, rva, max_id): (&[u8], usize, usize, u32) = match backend {
        Backend::Dxp2 => (&b"DXP2Mod.dll\0"[..], 0x14, 0xF8E70, 7),
        Backend::Dxp3 => (&b"DXP3Mod.dll\0"[..], 0x20, 0x10BC50, 9),
    };
    if state == 0 || id > max_id {
        return None;
    }
    let base = module_base(dll);
    if base == 0 {
        return None;
    }
    let slot = (state + off) as *mut u32;
    let saved = *slot;
    *slot = id;
    let f: extern "system" fn() -> *const u8 = std::mem::transmute(base + rva);
    let p = f();
    *slot = saved;
    cstr_ascii(p)
}

pub fn attack_races() -> (String, String) {
    ATTACK_RACES
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or((String::new(), String::new()))
}

pub fn campaign_attack_begin(scenario: &str) -> Option<(i32, u32, u32)> {
    ATTACK_DONE.store(false, Ordering::SeqCst);
    VICTORY_DONE.store(false, Ordering::SeqCst);
    VICTORY_ACTIVE.store(false, Ordering::SeqCst);
    let mut race: u32 = 0xFFFF_FFFF;
    let mut terr: i32 = -1;
    let mut state_ptr: usize = 0;
    let mut backend = Backend::Dxp2;
    let mut owner_race: u32 = 0xFFFF_FFFF;
    if let Some((kind, _base, holder)) = campaign_backend() {
        backend = kind;
        let race_off = match kind {
            Backend::Dxp2 => 0x14,
            Backend::Dxp3 => 0x20,
        };
        let (vec_off, terr_off) = match kind {
            Backend::Dxp2 => (0x108usize, 0x128usize),
            Backend::Dxp3 => (0xA0usize, 0xDCusize),
        };
        unsafe {
            let state = *(holder as *const usize).add(1);
            if state != 0 {
                state_ptr = state;
                race = *(state as *const u32).add(race_off / 4);
                let begin = read_u64(state + vec_off);
                let end = read_u64(state + vec_off + 8);
                let n = if end > begin { ((end - begin) / 8) as i32 } else { 0 };
                let t = *(state as *const i32).add(terr_off / 4);
                if t >= 0 && t < n {
                    terr = t;
                }
            }
        }
    }
    if terr < 0 {
        terr = scenario_territory(scenario);
    }
    if let Ok(v) = std::env::var("KRONUS_ATTACK_TERR") {
        if let Ok(x) = v.trim().parse::<i32>() {
            terr = x;
        }
    }
    if terr < 0 || race == 0xFFFF_FFFF {
        log_line(&format!("attack ctx: scenario=[{}] skipped (terr={} race={:x})", scenario, terr, race));
        if let Ok(mut g) = ATTACK_CTX.lock() {
            *g = None;
        }
        if let Ok(mut g) = ATTACK_RACES.lock() {
            *g = None;
        }
        return None;
    }
    if state_ptr != 0 {
        unsafe {
            let vec_off = match backend {
                Backend::Dxp2 => 0x108usize,
                Backend::Dxp3 => 0xA0usize,
            };
            let begin = read_u64(state_ptr + vec_off);
            let end = read_u64(state_ptr + vec_off + 8);
            let n = if end > begin { ((end - begin) / 8) as i32 } else { 0 };
            if terr < n {
                let rec = read_u64(begin + terr as usize * 8);
                if rec != 0 {
                    owner_race = *(rec as *const u32);
                }
            }
        }
    }
    let mut p_name = String::new();
    let mut o_name = String::new();
    unsafe {
        if state_ptr != 0 {
            p_name = race_name_live(backend, state_ptr, race).unwrap_or_default();
            if owner_race != 0xFFFF_FFFF {
                o_name = race_name_live(backend, state_ptr, owner_race).unwrap_or_default();
            }
            if std::env::var("KRONUS_LOG_RACES").is_ok() {
                let mut dbg = String::new();
                let max_id = match backend {
                    Backend::Dxp2 => 7u32,
                    Backend::Dxp3 => 9u32,
                };
                for id in 0..=max_id {
                    let n = race_name_live(backend, state_ptr, id).unwrap_or_else(|| "-".to_string());
                    dbg.push_str(&format!(" {}={}", id, n));
                }
                log_line(&format!("race map live ({:?}):{}", backend, dbg));
            }
        }
    }
    if p_name.is_empty() {
        p_name = race_name_table(backend, race).unwrap_or("").to_string();
    }
    if o_name.is_empty() && owner_race != 0xFFFF_FFFF {
        o_name = race_name_table(backend, owner_race).unwrap_or("").to_string();
    }
    log_line(&format!(
        "attack races: player_id={} name=[{}] owner_id={} name=[{}]",
        race,
        p_name,
        if owner_race == 0xFFFF_FFFF { -1 } else { owner_race as i32 },
        o_name
    ));
    if let Ok(mut g) = ATTACK_RACES.lock() {
        *g = Some((p_name, o_name));
    }
    if state_ptr != 0 {
        unsafe {
            match backend {
                Backend::Dxp2 => {
                    let begin = read_u64(state_ptr + 0x108);
                    let end = read_u64(state_ptr + 0x110);
                    let n = if end > begin { ((end - begin) / 8) as i32 } else { 0 };
                    if terr < n {
                        let rec = read_u64(begin + terr as usize * 8);
                        if rec != 0 {
                            let owner = *(rec as *const u32);
                            let flag = *(rec as *const u32).add(1);
                            *(state_ptr as *mut i32).add(0x128 / 4) = terr;
                            *(state_ptr as *mut i32).add(0x12c / 4) = -1;
                            *(state_ptr as *mut u32).add(0x130 / 4) = flag;
                            *(state_ptr as *mut u32).add(0x134 / 4) = 0;
                            *(state_ptr as *mut u32).add(0x50 / 4) = race;
                            *(state_ptr as *mut u32).add(0x54 / 4) = owner;
                            *(state_ptr as *mut i32).add(0x58 / 4) = -1;
                            log_line(&format!("attack ctx: state attack fields set terr={} owner={} flag={}", terr, owner, flag));
                        }
                    }
                }
                Backend::Dxp3 => {
                    let cur = *(state_ptr as *const i32).add(0xDC / 4);
                    let begin = read_u64(state_ptr + 0xA0);
                    let end = read_u64(state_ptr + 0xA8);
                    let n = if end > begin { ((end - begin) / 8) as i32 } else { 0 };
                    if cur != terr && terr < n {
                        let rec = read_u64(begin + terr as usize * 8);
                        if rec != 0 {
                            let owner = *(rec as *const u32);
                            let flag = *(rec as *const u32).add(1);
                            *(state_ptr as *mut i32).add(0xDC / 4) = terr;
                            *(state_ptr as *mut i32).add(0xE0 / 4) = -1;
                            *(state_ptr as *mut u32).add(0x7C / 4) = race;
                            *(state_ptr as *mut u32).add(0x80 / 4) = owner;
                            *(state_ptr as *mut i32).add(0x84 / 4) = -1;
                            *(state_ptr as *mut u32).add(0xE4 / 4) = flag;
                            *(state_ptr as *mut u32).add(0xE8 / 4) = 0;
                            let active = *(state_ptr as *const u32).add(0x70 / 4);
                            let active2 = *(state_ptr as *const u32).add(0x74 / 4);
                            let ctr = *(state_ptr as *const u32).add(0x78 / 4);
                            log_line(&format!("attack ctx: dxp3 attack fields set terr={} owner={} flag={} active={} active2={} ctr={}", terr, owner, flag, active, active2, ctr));
                        }
                    }
                }
            }
        }
    }
    if let Ok(mut g) = ATTACK_CTX.lock() {
        *g = Some((terr, race));
    }
    log_line(&format!("attack ctx: scenario=[{}] terr={} race={} owner={} backend={:?}", scenario, terr, race, owner_race, backend));
    Some((terr, race, owner_race))
}

unsafe fn player_team_from(dll: &[u8], rva: usize, player: usize) -> u32 {
    let base = module_base(dll);
    if base == 0 || player == 0 {
        return 0xFFFF_FFFF;
    }
    let f: extern "system" fn(usize) -> u32 = std::mem::transmute(base + rva);
    f(player)
}

unsafe fn dxp2_player_team(player: usize) -> u32 {
    player_team_from(&b"DXP2Mod.dll\0"[..], DXP2_PLAYER_TEAM, player)
}

unsafe fn dxp3_player_team(player: usize) -> u32 {
    player_team_from(&b"DXP3Mod.dll\0"[..], DXP3_PLAYER_TEAM, player)
}

fn newest_save(dir: &Path) -> Option<PathBuf> {
    let rd = std::fs::read_dir(dir).ok()?;
    let mut best: Option<(u128, PathBuf)> = None;
    for e in rd.flatten() {
        let p = e.path();
        let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if !name.starts_with("savegame") || !name.ends_with(".cmp") {
            continue;
        }
        let mt = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0);
        if best.as_ref().map(|b| mt >= b.0).unwrap_or(true) {
            best = Some((mt, p));
        }
    }
    best.map(|b| b.1)
}

fn persist_result(win: bool, terr: i32, race: u32, bytes: Option<Vec<u8>>) {
    if !win {
        log_line("battle result: defeat, no capture; save untouched");
        return;
    }
    let dir = active_saves_dir();
    let save = match newest_save(&dir) {
        Some(s) => s,
        None => {
            log_line(&format!("battle result: no savegame in {}", dir.display()));
            return;
        }
    };
    let data = match bytes {
        Some(b) => Some(b),
        None => std::fs::read(&save).ok().map(|mut d| {
            set_territory_owner(&mut d, terr as usize, race);
            d
        }),
    };
    let data = match data {
        Some(d) => d,
        None => {
            log_line("battle result: no bytes to write");
            return;
        }
    };
    let ok = atomic_write(&save, &data);
    let owners = territory_owners(&data);
    let now = owners.as_ref().and_then(|o| o.get(terr as usize).copied());
    log_line(&format!("battle result: win={} terr={} race={} wrote={} file={} owner_now={:?}", win, terr, race, ok, save.display(), now));
}

const CAPTURE_INFLUENCE_REWARD: i32 = 150;

pub fn capture_influence_reward() -> i32 {
    CAPTURE_INFLUENCE_REWARD
}

pub fn influence_in_cmp(cmp: &[u8], backend: Backend, race: usize) -> Option<u32> {
    let (_, data, _) = find_chunk_payload(cmp, b"MMRA")?;
    match backend {
        Backend::Dxp2 => {
            let count = rd_u32(cmp, data + 0x18)? as usize;
            if race >= count {
                return None;
            }
            rd_u32(cmp, data + 0x1c + race * 4)
        }
        Backend::Dxp3 => {
            let count = rd_u32(cmp, data)? as usize;
            if race >= count {
                return None;
            }
            rd_u32(cmp, data + 4 + race * 36)
        }
    }
}

unsafe fn add_capture_influence(backend: Backend, state: usize, race: u32) -> Option<(i32, i32)> {
    let reward = capture_influence_reward();
    match backend {
        Backend::Dxp2 => {
            let begin = read_u64(state + 0x60);
            let end = read_u64(state + 0x68);
            if begin == 0 || end <= begin || ((end - begin) / 4) <= race as usize {
                return None;
            }
            let p = (begin + race as usize * 4) as *mut i32;
            let old = *p;
            if old < 0 {
                return None;
            }
            let new = old.saturating_add(reward);
            *p = new;
            Some((old, new))
        }
        Backend::Dxp3 => {
            let begin = read_u64(state + 0x58);
            let end = read_u64(state + 0x60);
            if begin == 0 || end <= begin || ((end - begin) / 8) <= race as usize {
                return None;
            }
            let rec = read_u64(begin + race as usize * 8);
            if rec == 0 {
                return None;
            }
            let p = rec as *mut i32;
            let old = *p;
            if old < 0 {
                return None;
            }
            let new = old.saturating_add(reward);
            *p = new;
            Some((old, new))
        }
    }
}

fn apply_battle_result(win: bool, terr: i32, race: u32) {
    let mut bytes: Option<Vec<u8>> = None;
    let mut turn: u32 = 0;
    match campaign_backend() {
        Some((Backend::Dxp2, _base, holder)) => unsafe {
            let state = *(holder as *const usize).add(1);
            if state != 0 {
                let begin = read_u64(state + 0x108);
                let end = read_u64(state + 0x110);
                let n = if end > begin { ((end - begin) / 8) as i32 } else { 0 };
                if win && terr >= 0 && terr < n {
                    let rec = read_u64(begin + terr as usize * 8);
                    if rec != 0 {
                        *(rec as *mut u32) = race;
                        *(state as *mut u8).add(0x40) = 1;
                        log_line(&format!("battle result: in-memory capture terr={} -> race={}", terr, race));
                    }
                    match add_capture_influence(Backend::Dxp2, state, race) {
                        Some((old, new)) => log_line(&format!("battle result: influence race={} {} -> {} (+{})", race, old, new, new - old)),
                        None => log_line(&format!("battle result: influence race={} not updated (no state array)", race)),
                    }
                    turn = *(state as *const u32).add(0xc / 4);
                    let saved: [(usize, u32); 7] = [
                        (0x128, *(state as *const u32).add(0x128 / 4)),
                        (0x12c, *(state as *const u32).add(0x12c / 4)),
                        (0x130, *(state as *const u32).add(0x130 / 4)),
                        (0x134, *(state as *const u32).add(0x134 / 4)),
                        (0x58, *(state as *const u32).add(0x58 / 4)),
                        (0x50, *(state as *const u32).add(0x50 / 4)),
                        (0x54, *(state as *const u32).add(0x54 / 4)),
                    ];
                    *(state as *mut u32).add(0x128 / 4) = 0xFFFF_FFFF;
                    *(state as *mut u32).add(0x12c / 4) = 0xFFFF_FFFF;
                    *(state as *mut u32).add(0x130 / 4) = 0;
                    *(state as *mut u32).add(0x134 / 4) = 0;
                    *(state as *mut u32).add(0x58 / 4) = 0xFFFF_FFFF;
                    *(state as *mut u32).add(0x50 / 4) = 0xFFFF_FFFF;
                    *(state as *mut u32).add(0x54 / 4) = 0xFFFF_FFFF;
                    bytes = metamap_capture();
                    for (off, val) in saved {
                        *(state as *mut u32).add(off / 4) = val;
                    }
                }
            }
        },
        Some((Backend::Dxp3, _base, holder)) => unsafe {
            let state = *(holder as *const usize).add(1);
            if state != 0 {
                let begin = read_u64(state + 0xA0);
                let end = read_u64(state + 0xA8);
                let n = if end > begin { ((end - begin) / 8) as i32 } else { 0 };
                if win && terr >= 0 && terr < n {
                    let rec = read_u64(begin + terr as usize * 8);
                    if rec != 0 {
                        let old = *(rec as *const u32);
                        *(rec as *mut u32) = race;
                        *(rec as *mut u32).add(2) = 0;
                        *(state as *mut u8).add(0x50) = 1;
                        log_line(&format!("battle result: in-memory capture terr={} -> race={} (old={})", terr, race, old));
                    }
                    match add_capture_influence(Backend::Dxp3, state, race) {
                        Some((old, new)) => log_line(&format!("battle result: influence race={} {} -> {} (+{})", race, old, new, new - old)),
                        None => log_line(&format!("battle result: influence race={} not updated (no state record)", race)),
                    }
                    turn = *(state as *const u32).add(0xc / 4);
                    let saved: [(usize, u32); 7] = [
                        (0x7C, *(state as *const u32).add(0x7C / 4)),
                        (0x80, *(state as *const u32).add(0x80 / 4)),
                        (0x84, *(state as *const u32).add(0x84 / 4)),
                        (0xDC, *(state as *const u32).add(0xDC / 4)),
                        (0xE0, *(state as *const u32).add(0xE0 / 4)),
                        (0xE4, *(state as *const u32).add(0xE4 / 4)),
                        (0xE8, *(state as *const u32).add(0xE8 / 4)),
                    ];
                    let saved_f = *(state as *const f32).add(0x268 / 4);
                    let saved_b8 = *(state as *const u8).add(0x08);
                    *(state as *mut u32).add(0x7C / 4) = 0xFFFF_FFFF;
                    *(state as *mut u32).add(0x80 / 4) = 0xFFFF_FFFF;
                    *(state as *mut u32).add(0x84 / 4) = 0xFFFF_FFFF;
                    *(state as *mut u32).add(0xDC / 4) = 0xFFFF_FFFF;
                    *(state as *mut u32).add(0xE0 / 4) = 0xFFFF_FFFF;
                    *(state as *mut u32).add(0xE4 / 4) = 0;
                    *(state as *mut u32).add(0xE8 / 4) = 0;
                    *(state as *mut f32).add(0x268 / 4) = -1.0;
                    *(state as *mut u8).add(0x08) = 0;
                    bytes = metamap_capture();
                    for (off, val) in saved {
                        *(state as *mut u32).add(off / 4) = val;
                    }
                    *(state as *mut f32).add(0x268 / 4) = saved_f;
                    *(state as *mut u8).add(0x08) = saved_b8;
                }
            }
        },
        _ => {}
    }
    persist_result(win, terr, race, bytes.clone());
    if win {
        if let Some(ref b) = bytes {
            let ok = crate::syncnet::publish_snapshot(b, turn);
            log_line(&format!("battle result: snapshot publish={}", ok));
        }
    }
    log_line("battle result: applied");
}

extern "system" fn dxp2_on_win(player: usize) {
    let team = unsafe { dxp2_player_team(player) };
    if let Ok(mut g) = PENDING_RESULT.lock() {
        if g.is_none() {
            *g = Some((team, false));
        }
    }
}

extern "system" fn dxp2_on_lose(player: usize) {
    let team = unsafe { dxp2_player_team(player) };
    if let Ok(mut g) = PENDING_RESULT.lock() {
        if g.is_none() {
            *g = Some((team, true));
        }
    }
}

extern "system" fn dxp3_on_win(player: usize) {
    let team = unsafe { dxp3_player_team(player) };
    log_line(&format!("hook dxp3 win: player={:x} team={}", player, team));
    if let Ok(mut g) = PENDING_RESULT.lock() {
        if g.is_none() {
            *g = Some((team, false));
        }
    }
}

extern "system" fn dxp3_on_lose(player: usize) {
    let team = unsafe { dxp3_player_team(player) };
    log_line(&format!("hook dxp3 lose: player={:x} team={}", player, team));
    if let Ok(mut g) = PENDING_RESULT.lock() {
        if g.is_none() {
            *g = Some((team, true));
        }
    }
}

unsafe fn hook_dxp2(base: usize, rva: usize, replace_len: usize, rec: usize, tag: &str) -> bool {
    let fnaddr = base + rva;
    let mem = VirtualAlloc(std::ptr::null_mut(), 0x200, 0x3000, PAGE_EXECUTE_READWRITE) as *mut u8;
    if mem.is_null() {
        return false;
    }
    let tramp = mem;
    std::ptr::copy_nonoverlapping(fnaddr as *const u8, tramp, replace_len);
    let mut t = replace_len;
    *tramp.add(t) = 0x48;
    *tramp.add(t + 1) = 0xB8;
    std::ptr::write_unaligned(tramp.add(t + 2) as *mut u64, (fnaddr + replace_len) as u64);
    t += 10;
    *tramp.add(t) = 0xFF;
    *tramp.add(t + 1) = 0xE0;
    let stub = mem.add(0x100);
    let mut s = 0usize;
    let put = |bytes: &[u8], s: &mut usize| {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), stub.add(*s), bytes.len());
        *s += bytes.len();
    };
    put(&[0x51, 0x52, 0x41, 0x50], &mut s);
    put(&[0x48, 0x83, 0xEC, 0x20], &mut s);
    put(&[0x48, 0x8B, 0x4C, 0x24, 0x30], &mut s);
    put(&[0x48, 0xB8], &mut s);
    std::ptr::write_unaligned(stub.add(s) as *mut u64, rec as u64);
    s += 8;
    put(&[0xFF, 0xD0], &mut s);
    put(&[0x48, 0x83, 0xC4, 0x20], &mut s);
    put(&[0x41, 0x58, 0x5A, 0x59], &mut s);
    put(&[0x48, 0xB8], &mut s);
    std::ptr::write_unaligned(stub.add(s) as *mut u64, tramp as u64);
    s += 8;
    put(&[0xFF, 0xE0], &mut s);
    FlushInstructionCache(GetCurrentProcess(), mem as *const c_void, 0x200);
    let mut old: u32 = 0;
    if VirtualProtect(fnaddr as *mut c_void, replace_len, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
        return false;
    }
    let mut patch = [0u8; 32];
    patch[0] = 0x48;
    patch[1] = 0xB8;
    std::ptr::write_unaligned(patch.as_mut_ptr().add(2) as *mut u64, stub as u64);
    patch[10] = 0xFF;
    patch[11] = 0xE0;
    for i in 12..replace_len {
        patch[i] = 0x90;
    }
    std::ptr::copy_nonoverlapping(patch.as_ptr(), fnaddr as *mut u8, replace_len);
    FlushInstructionCache(GetCurrentProcess(), fnaddr as *const c_void, replace_len);
    let mut dummy: u32 = 0;
    VirtualProtect(fnaddr as *mut c_void, replace_len, old, &mut dummy);
    let _ = tag;
    true
}

static RESULT_HOOKS: AtomicBool = AtomicBool::new(false);

pub fn ensure_result_hooks() -> (bool, bool) {
    if RESULT_HOOKS.load(Ordering::SeqCst) {
        return (true, true);
    }
    if std::env::var("KRONUS_NO_RESULT_HOOKS").is_ok() {
        RESULT_HOOKS.store(true, Ordering::SeqCst);
        log_line("result hooks: disabled by env");
        return (false, false);
    }
    let (dll, win_rva, lose_rva, on_win, on_lose, tag): (&[u8], usize, usize, usize, usize, &str) = match marker_backend().or_else(|| campaign_backend().map(|(k, _, _)| k)).unwrap_or(Backend::Dxp3) {
        Backend::Dxp2 => (&b"DXP2Mod.dll\0"[..], DXP2_SET_TEAM_WIN, DXP2_SET_PLAYER_LOSE, dxp2_on_win as usize, dxp2_on_lose as usize, "dxp2"),
        Backend::Dxp3 => (&b"DXP3Mod.dll\0"[..], DXP3_SET_TEAM_WIN, DXP3_SET_PLAYER_LOSE, dxp3_on_win as usize, dxp3_on_lose as usize, "dxp3"),
    };
    let base = unsafe { module_base(dll) };
    if base == 0 {
        return (false, false);
    }
    let a = unsafe { hook_dxp2(base, win_rva, 15, on_win, "win") };
    let b = unsafe { hook_dxp2(base, lose_rva, 15, on_lose, "lose") };
    let w = w40k_base();
    let v = if w != 0 { unsafe { hook_dxp2(w, 0xca83e0, 15, w40k_on_victory as usize, "victory") } } else { false };
    if a && b {
        RESULT_HOOKS.store(true, Ordering::SeqCst);
        log_line(&format!("result hooks: installed backend={} win=1 lose=1 victory={} base={:x}", tag, v, base));
    } else if a || b {
        RESULT_HOOKS.store(true, Ordering::SeqCst);
        log_line(&format!("result hooks: partial backend={} win={} lose={} victory={} base={:x}", tag, a, b, v, base));
    }
    (a, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ss_str(out: &mut Vec<u8>, s: &str) {
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }

    fn ss_vec(out: &mut Vec<u8>, items: &[&str]) {
        out.extend_from_slice(&(items.len() as u32).to_le_bytes());
        for s in items {
            ss_str(out, s);
        }
    }

    fn chunky(name: &[u8; 4], ver: u32, data: &[u8]) -> Vec<u8> {
        let mut v = b"Relic Chunky\r\n\x1a\x00".to_vec();
        v.extend_from_slice(&[0u8; 8]);
        v.extend_from_slice(b"DATA");
        v.extend_from_slice(name);
        v.extend_from_slice(&ver.to_le_bytes());
        v.extend_from_slice(&(data.len() as u32).to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes());
        v.extend_from_slice(data);
        v
    }

    fn ss_v2004_payload() -> Vec<u8> {
        let mut p = Vec::new();
        p.extend_from_slice(&3u32.to_le_bytes());
        p.extend_from_slice(&1u32.to_le_bytes());
        p.extend_from_slice(&10u32.to_le_bytes());
        ss_vec(&mut p, &[]);
        ss_vec(&mut p, &[]);
        p.extend_from_slice(&0u32.to_le_bytes());
        ss_vec(&mut p, &[]);
        p.extend_from_slice(&0u32.to_le_bytes());
        p.push(1);

        p.extend_from_slice(&2u32.to_le_bytes());
        p.extend_from_slice(&4u32.to_le_bytes());
        ss_vec(&mut p, &["ork_hq_addon", "ork_boyz"]);
        ss_vec(&mut p, &[]);
        p.extend_from_slice(&1u32.to_le_bytes());
        ss_str(&mut p, "territory_building");
        p.extend_from_slice(&[1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
        ss_vec(&mut p, &["garrison_a", "garrison_b"]);
        ss_vec(&mut p, &["reinforce_x"]);
        ss_vec(&mut p, &["ork_hq", "big_shoota"]);
        p.extend_from_slice(&5u32.to_le_bytes());
        p.push(1);

        p.extend_from_slice(&3u32.to_le_bytes());
        p.extend_from_slice(&3u32.to_le_bytes());
        ss_vec(&mut p, &[]);
        ss_vec(&mut p, &["a"]);
        p.extend_from_slice(&0u32.to_le_bytes());
        ss_vec(&mut p, &[]);
        p.extend_from_slice(&7u32.to_le_bytes());
        p.push(0);
        p
    }

    #[test]
    fn ss_v2004_nonempty_records() {
        let payload = ss_v2004_payload();
        let mut cmp = chunky(b"MMTR", 0x7d4, &payload);
        assert_eq!(territory_owners(&cmp).unwrap(), vec![1, 2, 3]);
        assert_eq!(territory_flags(&cmp).unwrap(), vec![10, 4, 3]);
        assert_eq!(territory_owner(&cmp, 1), Some(2));
        assert_eq!(territory_flag(&cmp, 2), Some(3));
        assert_eq!(territory_owner(&cmp, 3), None);
        assert!(set_territory_owner(&mut cmp, 1, 8));
        assert!(set_territory_flag(&mut cmp, 1, 9));
        assert!(set_territory_flag(&mut cmp, 0, 2));
        let w = crate::world::World::from_cmp(&cmp, 0).unwrap();
        assert_eq!(w.owners, vec![1, 8, 3]);
        assert_eq!(w.flags, vec![2, 9, 3]);
        assert!(set_territory_owner(&mut cmp, 2, 5));
        assert_eq!(territory_owners(&cmp).unwrap(), vec![1, 8, 5]);
        let cut = chunky(b"MMTR", 0x7d4, &payload[..payload.len() - 3]);
        assert_eq!(territory_owners(&cut), None);
        let bad = chunky(b"MMTR", 0x7d4, &[3, 0, 0, 0, 1, 0, 0, 0, 10, 0, 0, 0, 0xff, 0xff, 0xff, 0x7f]);
        assert_eq!(territory_owners(&bad), None);
    }

    #[test]
    fn dc_commander_relocation() {
        let path = r"D:\Dev\AgentWork\scratch\dow-coop\A2_patched.cmp";
        let mut cmp = match std::fs::read(path) {
            Ok(b) => b,
            Err(_) => return,
        };
        let expected = [23u32, 1, 17, 16, 0, 10, 4, 6];
        for r in 0..8u32 {
            assert_eq!(commander_pos(&cmp, r), Some(expected[r as usize]), "race {}", r);
        }
        assert_eq!(commander_pos(&cmp, 8), None);
        assert!(relocate_commander(&mut cmp, 5).is_none());
        assert!(set_territory_owner(&mut cmp, 10, 8));
        assert_eq!(relocate_commander(&mut cmp, 5), Some((10, 18)));
        assert_eq!(commander_pos(&cmp, 5), Some(18));
        assert_eq!(commander_pos(&cmp, 2), Some(17));
        assert!(set_territory_owner(&mut cmp, 18, 8));
        assert_eq!(relocate_commander(&mut cmp, 5), Some((18, 23)));
        assert_eq!(commander_pos(&cmp, 5), Some(23));
        assert!(set_territory_owner(&mut cmp, 23, 8));
        assert!(set_territory_flag(&mut cmp, 3, 3));
        assert_eq!(relocate_commander(&mut cmp, 5), Some((23, 3)));
        assert_eq!(commander_pos(&cmp, 5), Some(3));
        assert!(relocate_commander(&mut cmp, 5).is_none());
        for t in 0..25usize {
            if territory_owner(&cmp, t) == Some(5) {
                assert!(set_territory_owner(&mut cmp, t, 8));
            }
        }
        assert_eq!(relocate_commander(&mut cmp, 5), None);
        assert_eq!(commander_pos(&cmp, 5), Some(3));
        assert!(set_commander_pos(&mut cmp, 7, 9));
        assert_eq!(commander_pos(&cmp, 7), Some(9));
        assert!(!set_commander_pos(&mut cmp, 8, 9));
        let ss = match std::fs::read(r"D:\Dev\AgentWork\scratch\dow-coop\A7_ss_new.cmp") {
            Ok(b) => b,
            Err(_) => return,
        };
        assert_eq!(commander_pos(&ss, 4), None);
        let mut ss2 = ss.clone();
        assert!(relocate_commander(&mut ss2, 4).is_none());
        assert_eq!(ss2, ss);
    }

    #[test]
    fn race_id_name_maps() {
        assert_eq!(race_name_dxp2(0), Some("chaos_marine_race"));
        assert_eq!(race_name_dxp2(2), Some("guard_race"));
        assert_eq!(race_name_dxp2(3), Some("necron_race"));
        assert_eq!(race_name_dxp2(4), Some("npc_race"));
        assert_eq!(race_name_dxp2(5), Some("ork_race"));
        assert_eq!(race_name_dxp2(6), Some("space_marine_race"));
        assert_eq!(race_name_dxp2(7), Some("tau_race"));
        assert_eq!(race_name_dxp2(8), None);
        assert_eq!(race_name_dxp3(0), Some("chaos_marine_race"));
        assert_eq!(race_name_dxp3(1), Some("dark_eldar_race"));
        assert_eq!(race_name_dxp3(2), Some("eldar_race"));
        assert_eq!(race_name_dxp3(3), Some("guard_race"));
        assert_eq!(race_name_dxp3(4), Some("necron_race"));
        assert_eq!(race_name_dxp3(5), Some("npc_race"));
        assert_eq!(race_name_dxp3(6), Some("ork_race"));
        assert_eq!(race_name_dxp3(7), Some("sisters_race"));
        assert_eq!(race_name_dxp3(8), Some("space_marine_race"));
        assert_eq!(race_name_dxp3(9), Some("tau_race"));
        assert_eq!(race_name_dxp3(10), None);
        let terr_owner = |owners: &[u32], t: usize, backend: Backend| -> Option<&'static str> {
            owners.get(t).and_then(|&id| race_name_table(backend, id))
        };
        let ss_owners = [3, 7, 3, 3, 3, 7, 8, 8, 6, 9, 6, 9, 9, 6, 9, 8, 2, 2, 2, 2, 2, 2, 4, 0, 0, 0, 1, 0, 1, 1, 1];
        assert_eq!(terr_owner(&ss_owners, 10, Backend::Dxp3), Some("ork_race"));
        assert_eq!(terr_owner(&ss_owners, 22, Backend::Dxp3), Some("necron_race"));
        assert_eq!(terr_owner(&ss_owners, 1, Backend::Dxp3), Some("sisters_race"));
        assert_eq!(terr_owner(&ss_owners, 19, Backend::Dxp3), Some("eldar_race"));
        let mut dc_owners = [0u32; 25];
        dc_owners[17] = 2;
        assert_eq!(terr_owner(&dc_owners, 17, Backend::Dxp2), Some("guard_race"));
        dc_owners[17] = 5;
        assert_eq!(terr_owner(&dc_owners, 17, Backend::Dxp2), Some("ork_race"));
        assert_eq!(terr_owner(&dc_owners, 25, Backend::Dxp2), None);
    }

    #[test]
    fn capture_influence_reward_and_save_values() {
        assert_eq!(capture_influence_reward(), 150);
        let ss = std::fs::read(r"D:\Dev\AgentWork\scratch\dow-coop\A7_ss_new.cmp").expect("ss save");
        assert_eq!(influence_in_cmp(&ss, Backend::Dxp3, 4), Some(800));
        assert_eq!(influence_in_cmp(&ss, Backend::Dxp3, 6), Some(0));
        assert_eq!(influence_in_cmp(&ss, Backend::Dxp3, 10), None);
        let dc = std::fs::read(r"D:\Dev\AgentWork\scratch\dow-coop\run50\s56_dc_base_backup.cmp").expect("dc save");
        assert_eq!(influence_in_cmp(&dc, Backend::Dxp2, 5), Some(655));
        assert_eq!(influence_in_cmp(&dc, Backend::Dxp2, 1), Some(215));
        assert_eq!(influence_in_cmp(&dc, Backend::Dxp2, 8), None);
        let mut ss2 = ss.clone();
        let (_, data, _) = find_chunk_payload(&ss2, b"MMRA").unwrap();
        let off = data + 4 + 4 * 36;
        let old = rd_u32(&ss2, off).unwrap();
        assert_eq!(old, 800);
        let newb = old + capture_influence_reward() as u32;
        ss2[off..off + 4].copy_from_slice(&newb.to_le_bytes());
        assert_eq!(influence_in_cmp(&ss2, Backend::Dxp3, 4), Some(950));
    }

    #[test]
    fn kaurava_scenario_table() {
        assert_eq!(scenario_territory_dxp3("4P_Broken_Lands"), 19);
        assert_eq!(scenario_territory_dxp3("6p_irridene"), 15);
        assert_eq!(scenario_territory_dxp3("8P_Upper_Wastes_Attack_Skirmish"), 18);
        assert_eq!(scenario_territory_dxp3("8p_peninsula of iseult_attack_skirmish"), 24);
        assert_eq!(scenario_territory_dxp3("8p_peninsula_of_iseult_attack_skirmish"), 24);
        assert_eq!(scenario_territory_dxp3("stronghold_ork"), 10);
        assert_eq!(scenario_territory_dxp3("stronghold_dark_eldar"), 30);
        assert_eq!(scenario_territory_dxp3("stronghold_sisters"), 1);
        assert_eq!(scenario_territory_dxp3("stronghold_necron"), 22);
        assert_eq!(scenario_territory_dxp3("4p_eres_badlands"), -1);
        assert_eq!(scenario_territory_dxp2("4P_Eres_Badlands"), 17);
        assert_eq!(scenario_territory_dxp2("4p_broken_lands"), -1);
    }

    #[test]
    fn dc_flags_real_cmp() {
        let path = r"D:\Dev\AgentWork\scratch\dow-coop\A2_patched.cmp";
        let orig = match std::fs::read(path) {
            Ok(b) => b,
            Err(_) => return,
        };
        let mut cmp = orig.clone();
        let flags = territory_flags(&cmp).unwrap();
        assert_eq!(flags.len(), 25);
        assert!(set_territory_flag(&mut cmp, 3, 12));
        assert_eq!(territory_flag(&cmp, 3), Some(12));
        assert_eq!(territory_owners(&cmp).unwrap().len(), 25);
        assert_eq!(territory_flags(&cmp).unwrap()[0], flags[0]);
        assert_eq!(territory_owners(&cmp).unwrap(), territory_owners(&orig).unwrap());
    }
}
