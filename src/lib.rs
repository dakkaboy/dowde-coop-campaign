#![allow(non_snake_case)]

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

fn orig_module() -> usize {
    *ORIG_MODULE.get_or_init(|| unsafe {
        let mut path = orig_dir();
        path.extend_from_slice(b"DXP2Mod.dll\0");
        let mut handle = LoadLibraryA(path.as_ptr());
        if handle.is_null() {
            let mut path = orig_dir();
            path.extend_from_slice(b"DXP2Mod_orig.dll\0");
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

#[no_mangle]
pub extern "C" fn GetDllVersion() -> u32 {
    VERSION
}

#[no_mangle]
pub extern "C" fn GetDllInterface() -> usize {
    unsafe {
        let f = orig_fn(b"GetDllInterface\0");
        if f != 0 {
            let func: OrigFn0 = std::mem::transmute(f);
            return func();
        }
    }
    0
}
