#![allow(non_snake_case)]

mod metamap;
mod net;
mod syncnet;
mod ui;
mod world;

use std::ffi::c_void;
use std::sync::OnceLock;

type OrigFn0 = unsafe extern "C" fn() -> usize;

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryA(name: *const u8) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    fn GetModuleFileNameA(module: *mut c_void, name: *mut u8, size: u32) -> u32;
}

const VERSION: u32 = 0x30000;

static ORIG_MODULE: OnceLock<usize> = OnceLock::new();

fn orig_dir() -> Vec<u8> {
    let mut buf = vec![0u8; 1024];
    let n = unsafe { GetModuleFileNameA(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    buf.truncate(n);
    if let Some(pos) = buf.iter().rposition(|&b| b == b'\\' || b == b'/') {
        buf.truncate(pos + 1);
    } else {
        buf.clear();
    }
    buf
}

fn marker_value() -> Option<String> {
    let mut dir = orig_dir();
    dir.extend_from_slice(b"KronusCoop\\campaign_module.txt");
    let path = String::from_utf8_lossy(&dir).into_owned();
    std::fs::read_to_string(path).ok()
}

fn target_module_name() -> &'static [u8] {
    let raw = marker_value().or_else(|| std::env::var("KRONUSCOOP_MODULE").ok());
    if let Some(s) = raw {
        let t = s.trim().to_ascii_lowercase();
        if t == "dc" || t == "dxp2" || t == "dxp2mod" || t == "kronus" {
            return b"DXP2Mod";
        }
        if t == "ss" || t == "dxp3" || t == "dxp3mod" || t == "soulstorm" {
            return b"DXP3Mod";
        }
    }
    b"DXP3Mod"
}

fn orig_module() -> usize {
    *ORIG_MODULE.get_or_init(|| unsafe {
        let name = target_module_name();
        let mut path = orig_dir();
        path.extend_from_slice(name);
        path.extend_from_slice(b".dll\0");
        let mut handle = LoadLibraryA(path.as_ptr());
        if handle.is_null() {
            let mut path = orig_dir();
            path.extend_from_slice(name);
            path.extend_from_slice(b"_orig.dll\0");
            handle = LoadLibraryA(path.as_ptr());
        }
        handle as usize
    })
}

unsafe fn orig_fn(name: &[u8]) -> usize {
    let module = orig_module() as *mut c_void;
    if module.is_null() {
        return 0;
    }
    GetProcAddress(module, name.as_ptr()) as usize
}

#[export_name = "?MemManagerOverloads@@3HA"]
pub static MemManagerOverloads: u32 = 0;

#[no_mangle]
pub extern "C" fn GetDllVersion() -> u32 {
    ui::ensure_init();
    VERSION
}

#[no_mangle]
pub extern "C" fn GetDllInterface() -> usize {
    ui::ensure_init();
    metamap::ensure_init();
    unsafe {
        let f = orig_fn(b"GetDllInterface\0");
        if f != 0 {
            let func: OrigFn0 = std::mem::transmute(f);
            return func();
        }
    }
    0
}
