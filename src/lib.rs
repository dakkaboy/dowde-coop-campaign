#![allow(non_snake_case)]

mod control;
mod metamap;
mod net;
mod overlay;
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
    fn GetModuleHandleA(name: *const u8) -> *mut c_void;
}

const VERSION: u32 = 0x30000;

static ORIG_MODULE: OnceLock<usize> = OnceLock::new();

#[used]
#[link_section = ".CRT$XCU"]
static EARLY_ORIG_LOAD: fn() = early_orig_load;

fn early_orig_load() {
    let _ = orig_module();
    overlay::early_init();
}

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

fn launch_module() -> Option<&'static [u8]> {
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        if a.eq_ignore_ascii_case("-modname") {
            if let Some(m) = it.next() {
                let t = m.trim().to_ascii_lowercase();
                if t == "kronuscoopdc" {
                    return Some(b"DXP2Mod");
                }
                if t == "kronuscoop" {
                    return Some(b"DXP3Mod");
                }
                if t == "kronuscoopdow" {
                    return Some(b"W40kMod");
                }
                if t == "kronuscoopwa" {
                    return Some(b"WXPMod");
                }
            }
            break;
        }
    }
    None
}

pub(crate) fn has_module_marker() -> bool {
    if launch_module().is_some() {
        return true;
    }
    marker_value()
        .or_else(|| std::env::var("KRONUSCOOP_MODULE").ok())
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
}

pub(crate) fn target_module_name() -> &'static [u8] {
    if let Some(m) = launch_module() {
        return m;
    }
    let raw = marker_value().or_else(|| std::env::var("KRONUSCOOP_MODULE").ok());
    if let Some(s) = raw {
        let t = s.trim().to_ascii_lowercase();
        if t == "dc" || t == "dxp2" || t == "dxp2mod" || t == "kronus" {
            return b"DXP2Mod";
        }
        if t == "ss" || t == "dxp3" || t == "dxp3mod" || t == "soulstorm" {
            return b"DXP3Mod";
        }
        if t == "dow" || t == "w40k" || t == "w40kmod" || t == "tartarus" || t == "original" {
            return b"W40kMod";
        }
        if t == "wa" || t == "wxp" || t == "wxpmod" || t == "winter_assault" {
            return b"WXPMod";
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

fn register_orig_libs() {
    let name = target_module_name();
    let (dll, offs): (&[u8], &[usize]) = if name == b"DXP3Mod" {
        (
            b"DXP3Mod.dll\0",
            &[0x10a0, 0x10f0, 0x95d0, 0x9620, 0x9670, 0x96c0, 0x9710, 0x9760, 0x97b0, 0x9800, 0x9890, 0x98e0, 0x9960, 0x99b0, 0x9a00],
        )
    } else if name == b"DXP2Mod" {
        (
            b"DXP2Mod.dll\0",
            &[0x10a0, 0x10f0, 0x7cb0, 0x7d00, 0x7d50, 0x7da0, 0x7df0, 0x7e40, 0x7e90, 0x7ee0, 0x7f70, 0x7fc0, 0x8040, 0x8090, 0x80e0],
        )
    } else if name == b"W40kMod" {
        (
            b"W40kMod.dll\0",
            &[0x10a0, 0x10f0, 0x12f0, 0x1340, 0x1390, 0x13e0, 0x1430, 0x1480, 0x14d0, 0x1560, 0x15b0, 0x1630, 0x1680, 0x16d0],
        )
    } else if name == b"WXPMod" {
        (
            b"WXPMod.dll\0",
            &[0x10a0, 0x10f0, 0x12f0, 0x1340, 0x1390, 0x13e0, 0x1430, 0x1480, 0x14d0, 0x1560, 0x15b0, 0x1630, 0x1680, 0x16d0],
        )
    } else {
        return;
    };
    let h = unsafe { GetModuleHandleA(dll.as_ptr()) } as usize;
    if h == 0 {
        return;
    }
    for o in offs {
        let f: extern "system" fn() = unsafe { std::mem::transmute(h + o) };
        f();
    }
}

#[export_name = "?MemManagerOverloads@@3HA"]
pub static MemManagerOverloads: u32 = 0;

#[no_mangle]
pub extern "C" fn GetDllVersion() -> u32 {
    register_orig_libs();
    ui::ensure_init();
    VERSION
}

#[no_mangle]
pub extern "C" fn GetDllInterface() -> usize {
    register_orig_libs();
    ui::ensure_init();
    metamap::ensure_init();
    control::ensure_init();
    overlay::ensure_init();
    unsafe {
        let f = orig_fn(b"GetDllInterface\0");
        if f != 0 {
            let func: OrigFn0 = std::mem::transmute(f);
            return func();
        }
    }
    0
}
