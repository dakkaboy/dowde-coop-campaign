#![allow(non_snake_case)]

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};
use std::sync::Mutex;

type HModule = *mut c_void;

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleA(name: *const u8) -> HModule;
    fn GetModuleHandleExA(flags: u32, name: *const u8, out: *mut HModule) -> i32;
    fn GetModuleFileNameA(module: HModule, name: *mut u8, size: u32) -> u32;
    fn VirtualAlloc(addr: *mut c_void, size: usize, alloc_type: u32, protect: u32) -> *mut c_void;
    fn VirtualProtect(addr: *mut c_void, size: usize, protect: u32, old: *mut u32) -> i32;
    fn FlushInstructionCache(process: *mut c_void, addr: *const c_void, size: usize) -> i32;
    fn GetCurrentProcess() -> *mut c_void;
    fn GetLocalTime(st: *mut SystemTime);
}

#[repr(C)]
struct SystemTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

const RVA_SM_I: usize = 0x4b8d;
const RVA_SM_FIND_SCREEN: usize = 0x2955;
const RVA_SM_LOAD_SCREEN: usize = 0x48ef;
const RVA_SM_ACTIVATE_PTR: usize = 0x7004;
const RVA_SM_DEACTIVATE_PTR: usize = 0x12d5;
const RVA_SM_FLUSH: usize = 0x122b;
const RVA_SM_IS_ACTIVE_PTR: usize = 0x3f03;
const RVA_SCREEN_GET_ROOT: usize = 0x4b51;
const RVA_WIDGET_ADD_LISTENER: usize = 0x493f;
const RVA_EDITTEXT_GET_TEXT: usize = 0x6005;
const RVA_FIND_WIDGET: usize = 0x60720;
const RVA_SM_UPDATE: usize = 0x54630;

const PAGE_EXECUTE_READWRITE: u32 = 0x40;
const MEM_COMMIT_RESERVE: u32 = 0x3000;
const STUB_SIZE: usize = 0x200;

const BIT_OPEN: u32 = 1;
const BIT_BACK: u32 = 2;
const BIT_HOST: u32 = 4;
const BIT_JOIN: u32 = 8;
const BIT_ROOMS_REFRESH: u32 = 16;
const BIT_ROOMS_BACK: u32 = 32;
const BIT_ROOM_PICK: u32 = 64;

const L_MAIN: i32 = 1;
const L_HOST: i32 = 2;
const L_JOIN: i32 = 3;
const L_BACK: i32 = 4;
const L_ROOMS_REFRESH: i32 = 5;
const L_ROOMS_BACK: i32 = 6;
const L_ROOM_BASE: i32 = 100;
const ROOM_ROWS: usize = 8;
const RVA_BUTTON_SET_TEXT: usize = 0x4f20;
const RVA_LABEL_SET_TEXT: usize = 0x5321;
const RVA_LOCSTRING_CTOR: usize = 0x13ad0;

#[derive(Clone, Copy)]
struct Api {
    sm_i: extern "C" fn() -> *mut c_void,
    find_screen: extern "C" fn(*mut c_void, *const u8) -> *mut c_void,
    load_screen: extern "C" fn(*mut c_void, *const u8) -> *mut c_void,
    activate: extern "C" fn(*mut c_void, *mut c_void, u32),
    deactivate: extern "C" fn(*mut c_void, *mut c_void),
    flush: extern "C" fn(*mut c_void),
    is_active: extern "C" fn(*mut c_void, *mut c_void) -> u8,
    get_root: extern "C" fn(*mut c_void) -> *mut c_void,
    find_widget: extern "C" fn(*mut c_void, *const u8) -> *mut c_void,
    add_listener: extern "C" fn(*mut c_void, *mut c_void),
    get_text: extern "C" fn(*mut c_void) -> *const u16,
    button_set_text: extern "C" fn(*mut c_void, *const c_void),
    label_set_text: extern "C" fn(*mut c_void, *const c_void),
}

struct State {
    api: Api,
    coop_screen: *mut c_void,
    w_host: *mut c_void,
    w_join: *mut c_void,
    w_back: *mut c_void,
    w_edit_host: *mut c_void,
    w_edit_port: *mut c_void,
    w_edit_pass: *mut c_void,
    l_main: *mut Listener,
    l_host: *mut Listener,
    l_join: *mut Listener,
    l_back: *mut Listener,
    l_rooms_refresh: *mut Listener,
    l_rooms_back: *mut Listener,
    l_rooms: [*mut Listener; ROOM_ROWS],
    rooms_screen: *mut c_void,
    w_rooms_refresh: *mut c_void,
    w_rooms_back: *mut c_void,
    w_rooms_status: *mut c_void,
    w_room: [*mut c_void; ROOM_ROWS],
    room_names: Vec<String>,
    rooms_sig: String,
    main_wired: bool,
    coop_wired: bool,
    rooms_wired: bool,
    req_path: Vec<u8>,
}

static PENDING_ROOM: AtomicI32 = AtomicI32::new(-1);
static CAMPAIGN_ACTIVE: AtomicBool = AtomicBool::new(false);

static INIT_STATE: AtomicU32 = AtomicU32::new(0);
static PENDING: AtomicU32 = AtomicU32::new(0);
static PENDING_SCREEN: Mutex<Option<String>> = Mutex::new(None);
static BADGE_HOST: AtomicUsize = AtomicUsize::new(0);
static BADGE_GUEST: AtomicUsize = AtomicUsize::new(0);
static mut STATE: *mut State = ptr::null_mut();

#[repr(C)]
struct Listener {
    vtbl: *const usize,
    id: i32,
}

extern "C" fn listener_dtor(_self: *mut Listener, _flags: i32) {}

extern "C" fn listener_on_event(l: *mut Listener, evt: *const u8) {
    if l.is_null() || evt.is_null() {
        return;
    }
    unsafe {
        let id = (*l).id;
        let b = std::slice::from_raw_parts(evt, 24);
        let ty = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        if ty != 2 {
            return;
        }
        let state = u32::from_le_bytes([b[16], b[17], b[18], b[19]]);
        let value = b[20];
        if state != 1 || value != 0 {
            return;
        }
        let bit = match id {
            L_MAIN => BIT_OPEN,
            L_BACK => BIT_BACK,
            L_HOST => BIT_HOST,
            L_JOIN => BIT_JOIN,
            L_ROOMS_REFRESH => BIT_ROOMS_REFRESH,
            L_ROOMS_BACK => BIT_ROOMS_BACK,
            _ => 0,
        };
        if bit != 0 {
            PENDING.fetch_or(bit, Ordering::SeqCst);
        } else if id >= L_ROOM_BASE && id < L_ROOM_BASE + ROOM_ROWS as i32 {
            PENDING_ROOM.store(id - L_ROOM_BASE, Ordering::SeqCst);
            PENDING.fetch_or(BIT_ROOM_PICK, Ordering::SeqCst);
        }
    }
}

fn game_dir() -> Vec<u8> {
    let mut buf = vec![0u8; 1024];
    let n = unsafe { GetModuleFileNameA(ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    buf.truncate(n);
    if let Some(pos) = buf.iter().rposition(|&b| b == b'\\' || b == b'/') {
        buf.truncate(pos + 1);
    } else {
        buf.clear();
    }
    buf
}

fn log_line(msg: &str) {
    if msg.is_empty() {
        return;
    }
    let mut path = game_dir();
    path.extend_from_slice(b"KronusCoop\\coop_ui.log");
    let path = String::from_utf8_lossy(&path).into_owned();
    let _ = std::fs::create_dir_all(format!("{}KronusCoop", String::from_utf8_lossy(&game_dir())));
    let mut st = SystemTime { year: 0, month: 0, day_of_week: 0, day: 0, hour: 0, minute: 0, second: 0, milliseconds: 0 };
    unsafe { GetLocalTime(&mut st) };
    let line = format!(
        "{:02}:{:02}:{:02}.{:03} {}\r\n",
        st.hour, st.minute, st.second, st.milliseconds, msg
    );
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(line.as_bytes());
    }
}

unsafe fn resolve() -> bool {
    let ui = GetModuleHandleA(b"UserInterface.dll\0".as_ptr()) as usize;
    if ui == 0 {
        return false;
    }
    let api = Api {
        sm_i: std::mem::transmute::<usize, extern "C" fn() -> *mut c_void>(ui + RVA_SM_I),
        find_screen: std::mem::transmute::<usize, extern "C" fn(*mut c_void, *const u8) -> *mut c_void>(ui + RVA_SM_FIND_SCREEN),
        load_screen: std::mem::transmute::<usize, extern "C" fn(*mut c_void, *const u8) -> *mut c_void>(ui + RVA_SM_LOAD_SCREEN),
        activate: std::mem::transmute::<usize, extern "C" fn(*mut c_void, *mut c_void, u32)>(ui + RVA_SM_ACTIVATE_PTR),
        deactivate: std::mem::transmute::<usize, extern "C" fn(*mut c_void, *mut c_void)>(ui + RVA_SM_DEACTIVATE_PTR),
        flush: std::mem::transmute::<usize, extern "C" fn(*mut c_void)>(ui + RVA_SM_FLUSH),
        is_active: std::mem::transmute::<usize, extern "C" fn(*mut c_void, *mut c_void) -> u8>(ui + RVA_SM_IS_ACTIVE_PTR),
        get_root: std::mem::transmute::<usize, extern "C" fn(*mut c_void) -> *mut c_void>(ui + RVA_SCREEN_GET_ROOT),
        find_widget: std::mem::transmute::<usize, extern "C" fn(*mut c_void, *const u8) -> *mut c_void>(ui + RVA_FIND_WIDGET),
        add_listener: std::mem::transmute::<usize, extern "C" fn(*mut c_void, *mut c_void)>(ui + RVA_WIDGET_ADD_LISTENER),
        get_text: std::mem::transmute::<usize, extern "C" fn(*mut c_void) -> *const u16>(ui + RVA_EDITTEXT_GET_TEXT),
        button_set_text: std::mem::transmute::<usize, extern "C" fn(*mut c_void, *const c_void)>(ui + RVA_BUTTON_SET_TEXT),
        label_set_text: std::mem::transmute::<usize, extern "C" fn(*mut c_void, *const c_void)>(ui + RVA_LABEL_SET_TEXT),
    };
    let mut req_path = game_dir();
    req_path.extend_from_slice(b"KronusCoop\\coop_request.txt");
    let vt: &'static [usize; 2] = Box::leak(Box::new([listener_dtor as *const () as usize, listener_on_event as *const () as usize]));
    let mk = |id: i32| -> *mut Listener {
        Box::into_raw(Box::new(Listener { vtbl: vt.as_ptr(), id }))
    };
    let st = Box::new(State {
        api,
        coop_screen: ptr::null_mut(),
        w_host: ptr::null_mut(),
        w_join: ptr::null_mut(),
        w_back: ptr::null_mut(),
        w_edit_host: ptr::null_mut(),
        w_edit_port: ptr::null_mut(),
        w_edit_pass: ptr::null_mut(),
        l_main: mk(L_MAIN),
        l_host: mk(L_HOST),
        l_join: mk(L_JOIN),
        l_back: mk(L_BACK),
        l_rooms_refresh: mk(L_ROOMS_REFRESH),
        l_rooms_back: mk(L_ROOMS_BACK),
        l_rooms: [
            mk(L_ROOM_BASE), mk(L_ROOM_BASE + 1), mk(L_ROOM_BASE + 2), mk(L_ROOM_BASE + 3),
            mk(L_ROOM_BASE + 4), mk(L_ROOM_BASE + 5), mk(L_ROOM_BASE + 6), mk(L_ROOM_BASE + 7),
        ],
        rooms_screen: ptr::null_mut(),
        w_rooms_refresh: ptr::null_mut(),
        w_rooms_back: ptr::null_mut(),
        w_rooms_status: ptr::null_mut(),
        w_room: [ptr::null_mut(); ROOM_ROWS],
        room_names: Vec::new(),
        rooms_sig: String::new(),
        main_wired: false,
        coop_wired: false,
        rooms_wired: false,
        req_path,
    });
    STATE = Box::into_raw(st);
    true
}

unsafe fn wire_main(st: &mut State, mgr: *mut c_void) {
    if st.main_wired {
        return;
    }
    let scr = (st.api.find_screen)(mgr, b"MainMenu\0".as_ptr());
    if scr.is_null() {
        return;
    }
    if (st.api.is_active)(mgr, scr) == 0 {
        return;
    }
    let root = (st.api.get_root)(scr);
    if root.is_null() {
        return;
    }
    let w = (st.api.find_widget)(root, b"btnCoop\0".as_ptr());
    if w.is_null() {
        return;
    }
    (st.api.add_listener)(w, st.l_main as *mut c_void);
    st.main_wired = true;
    log_line(&format!("wired btnCoop {:p}", w));
}

unsafe fn wire_coop(st: &mut State) {
    if st.coop_wired || st.coop_screen.is_null() {
        return;
    }
    let root = (st.api.get_root)(st.coop_screen);
    if root.is_null() {
        return;
    }
    if st.w_host.is_null() {
        st.w_host = (st.api.find_widget)(root, b"btnCoopHost\0".as_ptr());
    }
    if st.w_join.is_null() {
        st.w_join = (st.api.find_widget)(root, b"btnCoopJoin\0".as_ptr());
    }
    if st.w_back.is_null() {
        st.w_back = (st.api.find_widget)(root, b"btnCoopBack\0".as_ptr());
    }
    if st.w_edit_host.is_null() {
        st.w_edit_host = (st.api.find_widget)(root, b"editCoopHost\0".as_ptr());
    }
    if st.w_edit_port.is_null() {
        st.w_edit_port = (st.api.find_widget)(root, b"editCoopPort\0".as_ptr());
    }
    if st.w_edit_pass.is_null() {
        st.w_edit_pass = (st.api.find_widget)(root, b"editCoopPassword\0".as_ptr());
    }
    if !st.w_host.is_null() && !st.w_join.is_null() && !st.w_back.is_null()
        && !st.w_edit_host.is_null() && !st.w_edit_port.is_null() && !st.w_edit_pass.is_null()
    {
        (st.api.add_listener)(st.w_host, st.l_host as *mut c_void);
        (st.api.add_listener)(st.w_join, st.l_join as *mut c_void);
        (st.api.add_listener)(st.w_back, st.l_back as *mut c_void);
        st.coop_wired = true;
        log_line("coop widgets wired");
    }
}

unsafe fn open_coop(st: &mut State, mgr: *mut c_void) {
    if st.coop_screen.is_null() {
        st.coop_screen = (st.api.load_screen)(mgr, b"CoopMenu\0".as_ptr());
        log_line(&format!("loaded CoopMenu {:p}", st.coop_screen));
        if st.coop_screen.is_null() {
            return;
        }
    }
    if (st.api.is_active)(mgr, st.coop_screen) != 0 {
        return;
    }
    (st.api.activate)(mgr, st.coop_screen, 0);
    (st.api.flush)(mgr);
    log_line("coop screen activated");
    wire_coop(st);
}

unsafe fn close_coop(st: &mut State, mgr: *mut c_void) {
    if st.coop_screen.is_null() {
        return;
    }
    if (st.api.is_active)(mgr, st.coop_screen) == 0 {
        return;
    }
    (st.api.deactivate)(mgr, st.coop_screen);
    (st.api.flush)(mgr);
    log_line("coop screen deactivated");
}

unsafe fn edit_text(st: &State, widget: *mut c_void) -> String {
    if widget.is_null() {
        return String::new();
    }
    let proxy: [*mut c_void; 3] = [ptr::null_mut(), ptr::null_mut(), widget];
    let p = (st.api.get_text)(proxy.as_ptr() as *mut c_void);
    if p.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *p.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
}

pub fn campaign_view_active() -> bool {
    CAMPAIGN_ACTIVE.load(Ordering::Relaxed)
}

unsafe fn update_campaign_active(st: &State, mgr: *mut c_void) {
    let names: [&[u8]; 10] = [
        b"MetaMapMapView\0",
        b"MetaMapCommanderScreen\0",
        b"MetaMapReinforcement_DC\0",
        b"MetaMapReinforcement_SS\0",
        b"MetaMapWarGearSelection\0",
        b"MetaMapPromotionScreen\0",
        b"MetaMapLoad\0",
        b"MetaMapSaveGame\0",
        b"CampaignMenu\0",
        b"WXPCampaignMenu\0",
    ];
    let mut active = std::env::var("KRONUS_CURSOR_FORCE").map(|v| v.trim() == "1").unwrap_or(false);
    if !active {
        for nm in names.iter() {
            let scr = (st.api.find_screen)(mgr, nm.as_ptr());
            if !scr.is_null() && (st.api.is_active)(mgr, scr) != 0 {
                active = true;
                break;
            }
        }
    }
    let prev = CAMPAIGN_ACTIVE.swap(active, Ordering::Relaxed);
    if prev != active {
        log_line(if active { "campaign view active" } else { "campaign view inactive" });
    }
}

unsafe fn set_widget_text(st: &State, widget: *mut c_void, text: &str, button: bool) {
    if widget.is_null() {
        return;
    }
    let loc = GetModuleHandleA(b"Localizer.dll\0".as_ptr());
    if loc.is_null() {
        return;
    }
    let ctor: extern "C" fn(*mut u8, *const u16) = std::mem::transmute(loc as usize + RVA_LOCSTRING_CTOR);
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let mut locbuf = [0u8; 16];
    ctor(locbuf.as_mut_ptr(), wide.as_ptr());
    let proxy: [*mut c_void; 3] = [ptr::null_mut(), ptr::null_mut(), widget];
    if button {
        (st.api.button_set_text)(proxy.as_ptr() as *mut c_void, locbuf.as_ptr() as *const c_void);
    } else {
        (st.api.label_set_text)(proxy.as_ptr() as *mut c_void, locbuf.as_ptr() as *const c_void);
    }
}

unsafe fn wire_rooms(st: &mut State) {
    if st.rooms_wired || st.rooms_screen.is_null() {
        return;
    }
    let root = (st.api.get_root)(st.rooms_screen);
    if root.is_null() {
        return;
    }
    for i in 0..ROOM_ROWS {
        if st.w_room[i].is_null() {
            let nm = format!("btnRoom{}\0", i + 1);
            st.w_room[i] = (st.api.find_widget)(root, nm.as_ptr());
        }
    }
    if st.w_rooms_refresh.is_null() {
        st.w_rooms_refresh = (st.api.find_widget)(root, b"btnRoomsRefresh\0".as_ptr());
    }
    if st.w_rooms_back.is_null() {
        st.w_rooms_back = (st.api.find_widget)(root, b"btnRoomsBack\0".as_ptr());
    }
    if st.w_rooms_status.is_null() {
        st.w_rooms_status = (st.api.find_widget)(root, b"txtRoomsStatus\0".as_ptr());
    }
    let mut ok = !st.w_rooms_refresh.is_null() && !st.w_rooms_back.is_null();
    for i in 0..ROOM_ROWS {
        if st.w_room[i].is_null() {
            ok = false;
        }
    }
    if ok {
        for i in 0..ROOM_ROWS {
            (st.api.add_listener)(st.w_room[i], st.l_rooms[i] as *mut c_void);
        }
        (st.api.add_listener)(st.w_rooms_refresh, st.l_rooms_refresh as *mut c_void);
        (st.api.add_listener)(st.w_rooms_back, st.l_rooms_back as *mut c_void);
        st.rooms_wired = true;
        log_line("rooms widgets wired");
    }
}

unsafe fn open_rooms(st: &mut State, mgr: *mut c_void) {
    if st.rooms_screen.is_null() {
        st.rooms_screen = (st.api.load_screen)(mgr, b"CoopRooms\0".as_ptr());
        log_line(&format!("loaded CoopRooms {:p}", st.rooms_screen));
        if st.rooms_screen.is_null() {
            return;
        }
    }
    if !st.coop_screen.is_null() && (st.api.is_active)(mgr, st.coop_screen) != 0 {
        (st.api.deactivate)(mgr, st.coop_screen);
        (st.api.flush)(mgr);
    }
    if (st.api.is_active)(mgr, st.rooms_screen) == 0 {
        (st.api.activate)(mgr, st.rooms_screen, 0);
        (st.api.flush)(mgr);
        log_line("rooms screen activated");
    }
    st.rooms_sig = "\u{1}".to_string();
    wire_rooms(st);
}

unsafe fn close_rooms(st: &mut State, mgr: *mut c_void, restore_coop: bool) {
    if !st.rooms_screen.is_null() && (st.api.is_active)(mgr, st.rooms_screen) != 0 {
        (st.api.deactivate)(mgr, st.rooms_screen);
        (st.api.flush)(mgr);
        log_line("rooms screen deactivated");
    }
    if restore_coop && !st.coop_screen.is_null() && (st.api.is_active)(mgr, st.coop_screen) == 0 {
        (st.api.activate)(mgr, st.coop_screen, 0);
        (st.api.flush)(mgr);
        log_line("coop screen reactivated");
    }
}

unsafe fn update_rooms_ui(st: &mut State, mgr: *mut c_void) {
    if st.rooms_screen.is_null() || (st.api.is_active)(mgr, st.rooms_screen) == 0 {
        return;
    }
    if !st.rooms_wired {
        wire_rooms(st);
        if !st.rooms_wired {
            return;
        }
    }
    let rooms = crate::net::sessions_snapshot();
    let sig = rooms.join("\u{1f}");
    if sig == st.rooms_sig {
        return;
    }
    st.rooms_sig = sig;
    st.room_names = rooms.clone();
    for i in 0..ROOM_ROWS {
        let txt = rooms.get(i).cloned().unwrap_or_default();
        set_widget_text(st, st.w_room[i], &txt, true);
    }
    let status = if rooms.is_empty() {
        "Поиск комнат...".to_string()
    } else {
        format!("Найдено комнат: {}. Выберите комнату.", rooms.len())
    };
    set_widget_text(st, st.w_rooms_status, &status, false);
    log_line(&format!("rooms list updated n={} names=[{}]", rooms.len(), rooms.join(", ")));
}

unsafe fn submit_action(st: &State, action: &str, room: Option<&str>) {
    let host = edit_text(st, st.w_edit_host).trim().to_string();
    let port: String = edit_text(st, st.w_edit_port)
        .chars()
        .filter(|c| c.is_ascii_digit())
        .collect();
    let pass = edit_text(st, st.w_edit_pass);
    log_line(&format!(
        "ACTION {} host=[{}] port=[{}] password=[{}] room=[{}]",
        action, host, port, pass, room.unwrap_or("")
    ));
    let mut body = format!(
        "ACTION={}\r\nHOST={}\r\nPORT={}\r\nPASSWORD={}\r\n",
        action, host, port, pass
    );
    if let Some(r) = room {
        body.push_str(&format!("ROOM={}\r\n", r));
    }
    let path = String::from_utf8_lossy(&st.req_path).into_owned();
    let _ = std::fs::write(&path, body.as_bytes());
}

unsafe fn sync_badge(st: &State, mgr: *mut c_void, slot: &AtomicUsize, name: &[u8], want: bool, label: &str) -> bool {
    let mut scr = slot.load(Ordering::SeqCst) as *mut c_void;
    if scr.is_null() {
        if !want {
            return false;
        }
        scr = (st.api.load_screen)(mgr, name.as_ptr());
        if scr.is_null() {
            return false;
        }
        slot.store(scr as usize, Ordering::SeqCst);
        log_line(&format!("badge {} loaded {:p}", label, scr));
    }
    let active = (st.api.is_active)(mgr, scr) != 0;
    if want && !active {
        (st.api.activate)(mgr, scr, 0);
        (st.api.flush)(mgr);
        log_line(&format!("badge {} activated", label));
        true
    } else if want && active {
        static TICK: AtomicU32 = AtomicU32::new(0);
        if TICK.fetch_add(1, Ordering::Relaxed) % 120 == 0 {
            (st.api.deactivate)(mgr, scr);
            (st.api.activate)(mgr, scr, 0);
            (st.api.flush)(mgr);
        }
        true
    } else if !want && active {
        (st.api.deactivate)(mgr, scr);
        (st.api.flush)(mgr);
        log_line(&format!("badge {} deactivated", label));
        false
    } else {
        false
    }
}

unsafe fn update_badges(st: &State, mgr: *mut c_void, bits: u32) {
    let want_host = bits & 1 != 0;
    let want_guest = bits & 2 != 0;
    if !want_host {
        sync_badge(st, mgr, &BADGE_HOST, b"coopbadgehost\0", false, "host");
    }
    if !want_guest {
        sync_badge(st, mgr, &BADGE_GUEST, b"coopbadgeguest\0", false, "guest");
    }
    if want_host {
        sync_badge(st, mgr, &BADGE_HOST, b"coopbadgehost\0", true, "host");
    }
    if want_guest {
        sync_badge(st, mgr, &BADGE_GUEST, b"coopbadgeguest\0", true, "guest");
    }
}

pub fn request_open(name: &str) {
    if let Ok(mut g) = PENDING_SCREEN.lock() {
        *g = Some(name.to_string());
    }
}

pub fn simulate_click(name: &str) {
    let n = name.trim();
    if n.eq_ignore_ascii_case("btnCoop") {
        request_open("CoopMenu");
        return;
    }
    if n.eq_ignore_ascii_case("btnCoopHost") {
        PENDING.fetch_or(BIT_HOST, Ordering::SeqCst);
    } else if n.eq_ignore_ascii_case("btnCoopJoin") {
        PENDING.fetch_or(BIT_JOIN, Ordering::SeqCst);
    } else if n.eq_ignore_ascii_case("btnCoopBack") {
        PENDING.fetch_or(BIT_BACK, Ordering::SeqCst);
    } else if n.eq_ignore_ascii_case("btnRoomsRefresh") {
        PENDING.fetch_or(BIT_ROOMS_REFRESH, Ordering::SeqCst);
    } else if n.eq_ignore_ascii_case("btnRoomsBack") {
        PENDING.fetch_or(BIT_ROOMS_BACK, Ordering::SeqCst);
    } else if n.len() == 8 && n.to_ascii_lowercase().starts_with("btnroom") {
        if let Ok(i) = n[7..].parse::<i32>() {
            if i >= 1 && i <= ROOM_ROWS as i32 {
                PENDING_ROOM.store(i - 1, Ordering::SeqCst);
                PENDING.fetch_or(BIT_ROOM_PICK, Ordering::SeqCst);
            }
        }
    }
}

unsafe fn open_named(st: &mut State, mgr: *mut c_void, name: &str) {
    let cname = format!("{}\0", name);
    let scr = (st.api.load_screen)(mgr, cname.as_ptr() as *const u8);
    log_line(&format!("open_named {} -> {:p}", name, scr));
    if scr.is_null() {
        return;
    }
    let active = (st.api.is_active)(mgr, scr);
    if active == 0 {
        (st.api.activate)(mgr, scr, 0);
        (st.api.flush)(mgr);
    }
    let root = (st.api.get_root)(scr);
    log_line(&format!("open_named root {:p} active={}", root, active));
    if name.eq_ignore_ascii_case("CoopMenu") {
        st.coop_screen = scr;
        wire_coop(st);
    } else if name.eq_ignore_ascii_case("CoopRooms") {
        st.rooms_screen = scr;
        wire_rooms(st);
    }
}

extern "C" fn hook_body(_sm: *mut c_void, _dt: f32) {
    unsafe {
        let stp = STATE;
        if stp.is_null() {
            return;
        }
        let st = &mut *stp;
        let mgr = (st.api.sm_i)();
        if mgr.is_null() {
            return;
        }
        if !st.main_wired {
            wire_main(st, mgr);
        }
        if !st.coop_screen.is_null() && !st.coop_wired {
            wire_coop(st);
        }
        let pend = PENDING.swap(0, Ordering::SeqCst);
        if pend & BIT_OPEN != 0 {
            open_coop(st, mgr);
        }
        if pend & BIT_BACK != 0 {
            close_coop(st, mgr);
        }
        if pend & BIT_HOST != 0 {
            submit_action(st, "host", None);
        }
        if pend & BIT_JOIN != 0 {
            submit_action(st, "scan", None);
            open_rooms(st, mgr);
        }
        if pend & BIT_ROOMS_REFRESH != 0 {
            submit_action(st, "scan", None);
        }
        if pend & BIT_ROOMS_BACK != 0 {
            submit_action(st, "scan_stop", None);
            close_rooms(st, mgr, true);
        }
        if pend & BIT_ROOM_PICK != 0 {
            let idx = PENDING_ROOM.swap(-1, Ordering::SeqCst);
            if idx >= 0 && (idx as usize) < st.room_names.len() {
                let name = st.room_names[idx as usize].clone();
                log_line(&format!("room picked [{}]", name));
                submit_action(st, "join", Some(&name));
                close_rooms(st, mgr, false);
                close_coop(st, mgr);
            }
        }
        let screen = PENDING_SCREEN.lock().ok().and_then(|mut g| g.take());
        if let Some(name) = screen {
            open_named(st, mgr, &name);
        }
        update_rooms_ui(st, mgr);
        update_campaign_active(st, mgr);
        crate::control::control_tick();
        crate::overlay::try_patch();
        let bits = crate::control::marker_bits();
        update_badges(st, mgr, bits);
        crate::syncnet::syncnet_tick();
        crate::syncnet::cursor_host_tick();
        crate::net::net_tick();
        crate::metamap::metamap_main_tick();
    }
}

unsafe fn install_hook() -> bool {
    const PROLOGUE: [u8; 15] = [
        0x48, 0x89, 0x5C, 0x24, 0x10, 0x48, 0x89, 0x74, 0x24, 0x18, 0x48, 0x89, 0x7C, 0x24, 0x20,
    ];
    let ui = GetModuleHandleA(b"UserInterface.dll\0".as_ptr()) as usize;
    if ui == 0 {
        return false;
    }
    let fnaddr = (ui + RVA_SM_UPDATE) as *mut u8;
    if std::slice::from_raw_parts(fnaddr, 15) != PROLOGUE {
        log_line("ui: update prologue mismatch");
        return false;
    }
    let mem = VirtualAlloc(ptr::null_mut(), STUB_SIZE, MEM_COMMIT_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
    if mem.is_null() {
        return false;
    }
    let tramp = mem;
    ptr::copy_nonoverlapping(fnaddr, tramp, 15);
    let put_abs = |at: *mut u8, target: usize| {
        *at = 0x48;
        *at.add(1) = 0xB8;
        ptr::write_unaligned(at.add(2) as *mut u64, target as u64);
        *at.add(10) = 0xFF;
        *at.add(11) = 0xE0;
    };
    put_abs(tramp.add(15), fnaddr as usize + 15);

    let stub = mem.add(0x100);
    let mut s = 0usize;
    let put = |bytes: &[u8], s: &mut usize| {
        ptr::copy_nonoverlapping(bytes.as_ptr(), stub.add(*s), bytes.len());
        *s += bytes.len();
    };
    put(&[0x48, 0x83, 0xEC, 0x48], &mut s);
    put(&[0x48, 0x89, 0x4C, 0x24, 0x20], &mut s);
    put(&[0xF3, 0x0F, 0x11, 0x4C, 0x24, 0x28], &mut s);
    put(&[0x48, 0xB8], &mut s);
    ptr::write_unaligned(stub.add(s) as *mut u64, hook_body as *const () as usize as u64);
    s += 8;
    put(&[0xFF, 0xD0], &mut s);
    put(&[0x48, 0x8B, 0x4C, 0x24, 0x20], &mut s);
    put(&[0xF3, 0x0F, 0x10, 0x4C, 0x24, 0x28], &mut s);
    put(&[0x48, 0x83, 0xC4, 0x48], &mut s);
    put(&[0x48, 0xB8], &mut s);
    ptr::write_unaligned(stub.add(s) as *mut u64, tramp as usize as u64);
    s += 8;
    put(&[0xFF, 0xE0], &mut s);

    FlushInstructionCache(GetCurrentProcess(), mem as *const c_void, STUB_SIZE);

    let mut old: u32 = 0;
    if VirtualProtect(fnaddr as *mut c_void, 15, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
        log_line("ui: VirtualProtect failed");
        return false;
    }
    let mut patch = [0u8; 15];
    put_abs(patch.as_mut_ptr(), stub as usize);
    patch[12] = 0x90;
    patch[13] = 0x90;
    patch[14] = 0x90;
    ptr::copy_nonoverlapping(patch.as_ptr(), fnaddr, 15);
    FlushInstructionCache(GetCurrentProcess(), fnaddr as *const c_void, 15);
    let mut dummy: u32 = 0;
    VirtualProtect(fnaddr as *mut c_void, 15, old, &mut dummy);
    log_line("ui: update hook installed");
    true
}

pub fn ensure_init() {
    if INIT_STATE.compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        return;
    }
    unsafe {
        let mut h: HModule = ptr::null_mut();
        GetModuleHandleExA(0x1 | 0x4, ensure_init as *const () as *const u8, &mut h);
        if !resolve() {
            INIT_STATE.store(0, Ordering::SeqCst);
            return;
        }
        install_hook();
    }
}
