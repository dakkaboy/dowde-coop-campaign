#![allow(non_snake_case)]

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::Mutex;

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleA(name: *const u8) -> *mut c_void;
    fn GetModuleFileNameA(module: *mut c_void, name: *mut u8, size: u32) -> u32;
    fn VirtualProtect(addr: *mut c_void, size: usize, protect: u32, old: *mut u32) -> i32;
    fn FlushInstructionCache(process: *mut c_void, addr: *const c_void, size: usize) -> i32;
    fn GetCurrentProcess() -> *mut c_void;
    fn VirtualQuery(addr: *const c_void, buf: *mut Mbi, size: usize) -> usize;
}

#[repr(C)]
struct Mbi {
    base: usize,
    alloc_base: usize,
    alloc_protect: u32,
    partition_id: u16,
    region_size: usize,
    state: u32,
    protect: u32,
    typ: u32,
}

static DEVICE_VT: AtomicUsize = AtomicUsize::new(0);
static ORIG_PRESENT: AtomicUsize = AtomicUsize::new(0);
static ORIG_ENDSCENE: AtomicUsize = AtomicUsize::new(0);
static SCAN_DONE: AtomicU32 = AtomicU32::new(0);
static LOG_LOCK: Mutex<()> = Mutex::new(());
static FRAMES: AtomicU32 = AtomicU32::new(0);
static LOGGED: AtomicU32 = AtomicU32::new(0);

const DEVVT_PRESENT: usize = 17;
const DEVVT_ENDSCENE: usize = 42;
const DEVVT_SETRENDERSTATE: usize = 57;
const DEVVT_SETTEXTURE: usize = 65;
const DEVVT_GETTEXTURESTAGESTATE: usize = 66;
const DEVVT_SETTEXTURESTAGESTATE: usize = 67;
const DEVVT_GETVIEWPORT: usize = 48;
const DEVVT_GETRENDERSTATE: usize = 58;
const DEVVT_DRAWPRIMITIVEUP: usize = 83;
const DEVVT_SETFVF: usize = 89;
const DEVVT_SETVERTEXSHADER: usize = 92;
const DEVVT_SETSTREAMSOURCE: usize = 100;
const DEVVT_SETPIXELSHADER: usize = 107;

const SIG17: u32 = 0x61c40;
const SIG18: u32 = 0x13e60;
const SIG41: u32 = 0x2bdf0;
const SIG42: u32 = 0x2bc70;
const SIG43: u32 = 0x19a50;
const SIG44: u32 = 0x4c920;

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
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("overlay.log")) {
        let _ = writeln!(f, "pid={} {}", std::process::id(), msg);
    }
}

pub fn early_init() {}

pub fn ensure_init() {}

pub fn try_patch() {
    if SCAN_DONE.load(Ordering::SeqCst) != 0 {
        return;
    }
    unsafe {
        let d3d = GetModuleHandleA(b"d3d9.dll\0".as_ptr()) as usize;
        if d3d == 0 {
            return;
        }
        let target = d3d + SIG17 as usize;
        let mut addr = 0x10000usize;
        while addr < 0x7fff_ffff_0000usize {
            let mut mbi = std::mem::zeroed::<Mbi>();
            let r = VirtualQuery(addr as *const c_void, &mut mbi, std::mem::size_of::<Mbi>());
            if r == 0 {
                break;
            }
            let next = if mbi.region_size == 0 { addr + 0x1000 } else { mbi.base.wrapping_add(mbi.region_size) };
            if mbi.state == 0x1000 && (mbi.protect & 0x100) == 0 && matches!(mbi.protect & 0xff, 0x02 | 0x04 | 0x08 | 0x20 | 0x40 | 0x80 | 0x10) && mbi.region_size >= 0x400 && mbi.region_size <= 32 * 1024 * 1024 && mbi.typ == 0x20000 {
                let ptr = mbi.base as *const usize;
                let n = mbi.region_size / 8;
                for i in 17..n.saturating_sub(28) {
                    if *ptr.add(i) == target {
                        let vt = mbi.base + (i - 17) * 8;
                        let q = |idx: usize| -> u32 { (*((vt + idx * 8) as *const usize)).wrapping_sub(d3d) as u32 };
                        if q(18) == SIG18 && q(41) == SIG41 && q(42) == SIG42 && q(43) == SIG43 && q(44) == SIG44 {
                            if patch_device_vtable(vt, i) {
                                SCAN_DONE.store(1, Ordering::SeqCst);
                                return;
                            }
                        }
                    }
                }
            }
            if next <= addr {
                break;
            }
            addr = next;
        }
        SCAN_DONE.store(1, Ordering::SeqCst);
        log("device vtable not found");
    }
}

unsafe fn patch_device_vtable(vt: usize, idx17: usize) -> bool {
    let base = vt as *mut usize;
    let old_present = *base.add(DEVVT_PRESENT);
    let old_end = *base.add(DEVVT_ENDSCENE);
    let mut prot: u32 = 0;
    if VirtualProtect(base as *mut c_void, 120 * 8, 0x40, &mut prot) == 0 {
        return false;
    }
    *base.add(DEVVT_PRESENT) = present_hook as *const () as usize;
    *base.add(DEVVT_ENDSCENE) = endscene_hook as *const () as usize;
    let mut dummy: u32 = 0;
    VirtualProtect(base as *mut c_void, 120 * 8, prot, &mut dummy);
    FlushInstructionCache(GetCurrentProcess(), base as *const c_void, 120 * 8);
    ORIG_PRESENT.store(old_present, Ordering::SeqCst);
    ORIG_ENDSCENE.store(old_end, Ordering::SeqCst);
    DEVICE_VT.store(vt, Ordering::SeqCst);
    log(&format!("patched device vt={:x} slot17addr={:x} idx17={} present={:x} endscene={:x}", vt, base.add(DEVVT_PRESENT) as usize, idx17, old_present, old_end));
    true
}

unsafe fn draw_markers(device: usize) {
    let worlds = crate::control::world_marker_worlds();
    if worlds.is_empty() {
        return;
    }
    let cam = match camera_state() {
        Some(v) => v,
        None => return,
    };
    let vt = *(device as *const usize);
    let get_viewport: extern "system" fn(usize, *mut Vp) = std::mem::transmute(*((vt + DEVVT_GETVIEWPORT * 8) as *const usize));
    let mut vp = Vp { x: 0, y: 0, w: 0, h: 0, minz: 0.0, maxz: 1.0 };
    get_viewport(device, &mut vp);
    if vp.w == 0 || vp.h == 0 {
        return;
    }
    let aspect = vp.w as f32 / vp.h as f32;
    let mut verts: Vec<Vtx> = Vec::new();
    let mut screen: Vec<(f32, f32, u32)> = Vec::new();
    for (wx, wy, wz, color) in worlds {
        let (sx, sy) = match project_point(cam.pos, cam.tgt, cam.fov, aspect, vp.w, vp.h, [wx, wy, wz]) {
            Some(v) => v,
            None => continue,
        };
        if sx < -40.0 || sy < -40.0 || sx > vp.w as f32 + 40.0 || sy > vp.h as f32 + 40.0 {
            continue;
        }
        screen.push((sx, sy, color));
    }
    if screen.is_empty() {
        return;
    }
    for (sx, sy, color) in &screen {
        diamond(&mut verts, *sx, *sy, 26.0, 0xE0000000);
        diamond(&mut verts, *sx, *sy, 20.0, *color | 0xFF000000);
        diamond(&mut verts, *sx, *sy, 8.0, 0xFFFFFFFF);
    }
    submit_verts(device, vt, &verts);
    if LOGGED.fetch_add(1, Ordering::Relaxed) < 10 {
        log(&format!("draw markers n={} pos={:?} tgt={:?} fov={} aspect={} vp={}x{} first=({:.1},{:.1})", screen.len(), cam.pos, cam.tgt, cam.fov, aspect, vp.w, vp.h, screen[0].0, screen[0].1));
    }
}

unsafe fn submit_verts(device: usize, vt: usize, verts: &Vec<Vtx>) {
    if verts.is_empty() {
        return;
    }
    let states: [(u32, u32); 13] = [
        (7, 0),
        (14, 0),
        (15, 0),
        (19, 5),
        (20, 6),
        (22, 1),
        (27, 1),
        (28, 0),
        (34, 0),
        (52, 0),
        (100, 0),
        (168, 0xF),
        (171, 1),
    ];
    let mut saved = [(0u32, 0u32); 13];
    let get_rs: extern "system" fn(usize, u32, *mut u32) = std::mem::transmute(*((vt + DEVVT_GETRENDERSTATE * 8) as *const usize));
    let set_rs: extern "system" fn(usize, u32, u32) = std::mem::transmute(*((vt + DEVVT_SETRENDERSTATE * 8) as *const usize));
    for i in 0..states.len() {
        let mut old = 0u32;
        get_rs(device, states[i].0, &mut old);
        saved[i] = (states[i].0, old);
        set_rs(device, states[i].0, states[i].1);
    }
    let get_tss: extern "system" fn(usize, u32, u32, *mut u32) = std::mem::transmute(*((vt + DEVVT_GETTEXTURESTAGESTATE * 8) as *const usize));
    let set_tss: extern "system" fn(usize, u32, u32, u32) = std::mem::transmute(*((vt + DEVVT_SETTEXTURESTAGESTATE * 8) as *const usize));
    let mut old_colorop = 0u32;
    let mut old_alphaop = 0u32;
    get_tss(device, 0, 1, &mut old_colorop);
    get_tss(device, 0, 4, &mut old_alphaop);
    set_tss(device, 0, 1, 1);
    set_tss(device, 0, 4, 1);
    let set_texture: extern "system" fn(usize, u32, usize) = std::mem::transmute(*((vt + DEVVT_SETTEXTURE * 8) as *const usize));
    set_texture(device, 0, 0);
    let set_vs: extern "system" fn(usize, usize) = std::mem::transmute(*((vt + DEVVT_SETVERTEXSHADER * 8) as *const usize));
    let set_ps: extern "system" fn(usize, usize) = std::mem::transmute(*((vt + DEVVT_SETPIXELSHADER * 8) as *const usize));
    let set_fvf: extern "system" fn(usize, u32) = std::mem::transmute(*((vt + DEVVT_SETFVF * 8) as *const usize));
    let set_stream: extern "system" fn(usize, u32, usize, u32, u32) = std::mem::transmute(*((vt + DEVVT_SETSTREAMSOURCE * 8) as *const usize));
    set_vs(device, 0);
    set_ps(device, 0);
    set_stream(device, 0, 0, 0, 0);
    set_fvf(device, 0x44);
    let draw_up: extern "system" fn(usize, u32, u32, *const Vtx, u32) = std::mem::transmute(*((vt + DEVVT_DRAWPRIMITIVEUP * 8) as *const usize));
    draw_up(device, 4, (verts.len() / 3) as u32, verts.as_ptr(), std::mem::size_of::<Vtx>() as u32);
    set_tss(device, 0, 1, old_colorop);
    set_tss(device, 0, 4, old_alphaop);
    for (state, old) in saved.iter() {
        set_rs(device, *state, *old);
    }
}

fn cursor_arrow(out: &mut Vec<Vtx>, x: f32, y: f32, s: f32, color: u32, scale: f32) {
    let pts: [(f32, f32); 7] = [
        (0.0, 0.0),
        (0.82, 0.70),
        (0.48, 0.70),
        (0.74, 1.16),
        (0.50, 1.28),
        (0.32, 0.78),
        (0.0, 1.0),
    ];
    let v = |i: usize| -> Vtx {
        Vtx { x: x + pts[i].0 * s * scale, y: y + pts[i].1 * s * scale, z: 0.0, rhw: 1.0, color }
    };
    let tris: [(usize, usize, usize); 5] = [(0, 1, 2), (0, 2, 3), (0, 3, 4), (0, 4, 5), (0, 5, 6)];
    for (i0, i1, i2) in tris.iter() {
        out.push(v(*i0));
        out.push(v(*i1));
        out.push(v(*i2));
    }
}

unsafe fn draw_remote_cursor(device: usize) {
    if !crate::ui::campaign_view_active() {
        return;
    }
    let (nx, ny) = match crate::syncnet::remote_cursor() {
        Some(v) => v,
        None => return,
    };
    let vt = *(device as *const usize);
    let get_viewport: extern "system" fn(usize, *mut Vp) = std::mem::transmute(*((vt + DEVVT_GETVIEWPORT * 8) as *const usize));
    let mut vp = Vp { x: 0, y: 0, w: 0, h: 0, minz: 0.0, maxz: 1.0 };
    get_viewport(device, &mut vp);
    if vp.w == 0 || vp.h == 0 {
        return;
    }
    let x = vp.x as f32 + nx * vp.w as f32;
    let y = vp.y as f32 + ny * vp.h as f32;
    let s = (vp.h as f32 * 0.034).max(18.0);
    let mut verts: Vec<Vtx> = Vec::new();
    diamond(&mut verts, x, y, s * 0.95, 0xD0000000);
    diamond(&mut verts, x, y, s * 0.62, 0xFFFF3CC8);
    diamond(&mut verts, x, y, s * 0.24, 0xFFFFFFFF);
    cursor_arrow(&mut verts, x, y, s, 0xC0000000, 1.25);
    cursor_arrow(&mut verts, x, y, s, 0xFFFF3CC8, 1.0);
    cursor_arrow(&mut verts, x, y, s * 0.55, 0xFFFFFFFF, 1.0);
    submit_verts(device, vt, &verts);
}

#[repr(C)]
struct Vtx {
    x: f32,
    y: f32,
    z: f32,
    rhw: f32,
    color: u32,
}

#[repr(C)]
struct Vp {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    minz: f32,
    maxz: f32,
}

fn project_point(pos: [f32; 3], tgt: [f32; 3], fov: f32, aspect: f32, w: u32, h: u32, p: [f32; 3]) -> Option<(f32, f32)> {
    let fx = tgt[0] - pos[0];
    let fy = tgt[1] - pos[1];
    let fz = tgt[2] - pos[2];
    let flen = (fx * fx + fy * fy + fz * fz).sqrt();
    if !flen.is_finite() || flen < 0.01 {
        return None;
    }
    let fx = fx / flen;
    let fy = fy / flen;
    let fz = fz / flen;
    let rx0 = fz;
    let rz0 = -fx;
    let rlen = (rx0 * rx0 + rz0 * rz0).sqrt();
    if rlen < 0.0001 {
        return None;
    }
    let rx = rx0 / rlen;
    let ry = 0.0f32;
    let rz = rz0 / rlen;
    let ux = fy * rz - fz * ry;
    let uy = fz * rx - fx * rz;
    let uz = fx * ry - fy * rx;
    let tan = (fov * 0.5).tan();
    if !tan.is_finite() || tan <= 0.01 {
        return None;
    }
    let dx = p[0] - pos[0];
    let dy = p[1] - pos[1];
    let dz = p[2] - pos[2];
    let vx = dx * rx + dy * ry + dz * rz;
    let vy = dx * ux + dy * uy + dz * uz;
    let vz = dx * fx + dy * fy + dz * fz;
    if vz <= 0.2 {
        return None;
    }
    let nx = vx / (vz * tan * aspect);
    let ny = vy / (vz * tan);
    let sx = (nx * 0.5 + 0.5) * w as f32;
    let sy = (0.5 - ny * 0.5) * h as f32;
    Some((sx, sy))
}

fn diamond(out: &mut Vec<Vtx>, cx: f32, cy: f32, r: f32, color: u32) {
    let top = Vtx { x: cx, y: cy - r, z: 0.0, rhw: 1.0, color };
    let right = Vtx { x: cx + r * 0.85, y: cy, z: 0.0, rhw: 1.0, color };
    let bottom = Vtx { x: cx, y: cy + r, z: 0.0, rhw: 1.0, color };
    let left = Vtx { x: cx - r * 0.85, y: cy, z: 0.0, rhw: 1.0, color };
    out.push(Vtx { x: top.x, y: top.y, z: 0.0, rhw: 1.0, color });
    out.push(Vtx { x: right.x, y: right.y, z: 0.0, rhw: 1.0, color });
    out.push(Vtx { x: bottom.x, y: bottom.y, z: 0.0, rhw: 1.0, color });
    out.push(Vtx { x: top.x, y: top.y, z: 0.0, rhw: 1.0, color });
    out.push(Vtx { x: bottom.x, y: bottom.y, z: 0.0, rhw: 1.0, color });
    out.push(Vtx { x: left.x, y: left.y, z: 0.0, rhw: 1.0, color });
}

const CAM_VT_RVA: usize = 0x144c1d0;
static CAM_STATE: AtomicUsize = AtomicUsize::new(0);
static CAM_TRIES: AtomicU32 = AtomicU32::new(0);

struct Cam {
    pos: [f32; 3],
    tgt: [f32; 3],
    fov: f32,
}

unsafe fn camera_state() -> Option<Cam> {
    let mut st = CAM_STATE.load(Ordering::SeqCst);
    if st == 0 {
        let tries = CAM_TRIES.fetch_add(1, Ordering::Relaxed);
        if tries > 300 {
            return None;
        }
        let w40k = GetModuleHandleA(std::ptr::null()) as usize;
        if w40k == 0 {
            return None;
        }
        let target = w40k + CAM_VT_RVA;
        let mut addr = 0x10000usize;
        while addr < 0x7fff_ffff_0000usize {
            let mut mbi = std::mem::zeroed::<Mbi>();
            let r = VirtualQuery(addr as *const c_void, &mut mbi, std::mem::size_of::<Mbi>());
            if r == 0 {
                break;
            }
            let next = if mbi.region_size == 0 { addr + 0x1000 } else { mbi.base.wrapping_add(mbi.region_size) };
            if mbi.state == 0x1000 && (mbi.protect & 0x100) == 0 && matches!(mbi.protect & 0xff, 0x02 | 0x04 | 0x08 | 0x20 | 0x40 | 0x80 | 0x10) && mbi.region_size >= 0x100 && mbi.region_size <= 32 * 1024 * 1024 && mbi.typ == 0x20000 {
                let ptr = mbi.base as *const usize;
                let n = mbi.region_size / 8;
                for i in 0..n {
                    if *ptr.add(i) == target {
                        let obj = mbi.base + i * 8;
                        let cand = *((obj + 0x18) as *const usize);
                        if cand != 0 && (cand as *const usize).is_aligned() {
                            CAM_STATE.store(cand, Ordering::SeqCst);
                            log(&format!("camera found obj={:x} state={:x}", obj, cand));
                            st = cand;
                            break;
                        }
                    }
                }
                if st != 0 {
                    break;
                }
            }
            if next <= addr {
                break;
            }
            addr = next;
        }
        if st == 0 {
            return None;
        }
    }
    let pos = [*((st + 0xf0) as *const f32), *((st + 0xf4) as *const f32), *((st + 0xf8) as *const f32)];
    let tgt = [*((st + 0xd4) as *const f32), *((st + 0xd8) as *const f32), *((st + 0xdc) as *const f32)];
    let fov = *((st + 0x104) as *const f32);
    if !pos.iter().all(|v| v.is_finite()) || !tgt.iter().all(|v| v.is_finite()) || !fov.is_finite() || fov < 0.1 || fov > 3.0 {
        return None;
    }
    if (pos[0] == 0.0 && pos[1] == 0.0 && pos[2] == 0.0) || (tgt[0] == pos[0] && tgt[1] == pos[1] && tgt[2] == pos[2]) {
        return None;
    }
    Some(Cam { pos, tgt, fov })
}

extern "C" fn present_hook(device: usize, src: usize, dst: usize, hwnd: usize, dirty: usize) -> i32 {
    unsafe {
        let orig = ORIG_PRESENT.load(Ordering::SeqCst);
        if orig == 0 {
            return 0;
        }
        let call: extern "system" fn(usize, usize, usize, usize, usize) -> i32 = std::mem::transmute(orig);
        call(device, src, dst, hwnd, dirty)
    }
}

extern "C" fn endscene_hook(device: usize) -> i32 {
    unsafe {
        FRAMES.fetch_add(1, Ordering::Relaxed);
        draw_markers(device);
        draw_remote_cursor(device);
        let orig = ORIG_ENDSCENE.load(Ordering::SeqCst);
        if orig == 0 {
            return 0;
        }
        let call: extern "system" fn(usize) -> i32 = std::mem::transmute(orig);
        call(device)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_point_center_and_behind() {
        let pos = [169.5f32, 52.81981, -157.49998];
        let tgt = [147.0f32, 21.0, -135.0];
        let c = project_point(pos, tgt, 0.7853982, 16.0 / 9.0, 2560, 1440, tgt).unwrap();
        assert!((c.0 - 1280.0).abs() < 0.01);
        assert!((c.1 - 720.0).abs() < 0.01);
        assert!(project_point(pos, tgt, 0.7853982, 16.0 / 9.0, 2560, 1440, pos).is_none());
        let up = [tgt[0], tgt[1] + 5.0, tgt[2]];
        let u = project_point(pos, tgt, 0.7853982, 16.0 / 9.0, 2560, 1440, up).unwrap();
        assert!(u.1 < c.1);
        assert!((u.0 - 1280.0).abs() < 1.0);
    }
}
