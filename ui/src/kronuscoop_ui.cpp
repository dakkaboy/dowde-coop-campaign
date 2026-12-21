#include <windows.h>
#include <stdint.h>
#include <stdio.h>
#include <string>

namespace {

const uintptr_t RVA_SM_I = 0x4b8d;
const uintptr_t RVA_SM_FIND_SCREEN = 0x2955;
const uintptr_t RVA_SM_LOAD_SCREEN = 0x48ef;
const uintptr_t RVA_SM_ACTIVATE_PTR = 0x7004;
const uintptr_t RVA_SM_DEACTIVATE_PTR = 0x12d5;
const uintptr_t RVA_SM_FLUSH = 0x122b;
const uintptr_t RVA_SM_IS_ACTIVE_PTR = 0x3f03;
const uintptr_t RVA_SCREEN_GET_ROOT = 0x4b51;
const uintptr_t RVA_WIDGET_ADD_LISTENER = 0x493f;
const uintptr_t RVA_EDITTEXT_GET_TEXT = 0x6005;
const uintptr_t RVA_EDITTEXT_SET_TEXT = 0x541b;
const uintptr_t RVA_EDITTEXT_CTOR = 0x12b7;
const uintptr_t RVA_FIND_WIDGET = 0x60720;
const uintptr_t RVA_SM_UPDATE = 0x54630;

typedef void* (*SmI_t)();
typedef void* (*FindScreen_t)(void*, const char*);
typedef void* (*LoadScreen_t)(void*, const char*);
typedef void (*ActivatePtr_t)(void*, void*, uint32_t);
typedef void (*DeactivatePtr_t)(void*, void*);
typedef void (*Flush_t)(void*);
typedef uint8_t (*IsActivePtr_t)(void*, void*);
typedef void* (*GetRoot_t)(void*);
typedef void* (*FindWidget_t)(void*, const char*);
typedef void (*AddListener_t)(void*, void*);
typedef const wchar_t* (*GetText_t)(void*);
typedef void (*SetText_t)(void*, const wchar_t*);
typedef void (*EditCtor_t)(void*, const char*, const char*);

struct Api {
    SmI_t sm_i;
    FindScreen_t find_screen;
    LoadScreen_t load_screen;
    ActivatePtr_t activate;
    DeactivatePtr_t deactivate;
    Flush_t flush;
    IsActivePtr_t is_active;
    GetRoot_t get_root;
    FindWidget_t find_widget;
    AddListener_t add_listener;
    GetText_t get_text;
    SetText_t set_text;
    EditCtor_t edit_ctor;
};

Api g_api;
uint8_t* g_ui = nullptr;
bool g_api_ok = false;

void* g_edit_host_proxy = nullptr;
void* g_edit_port_proxy = nullptr;
void* g_edit_pass_proxy = nullptr;

void* make_edit_proxy(const char* screen, const char* widget) {
    void* mem = VirtualAlloc(nullptr, 0x800, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    if (!mem) return nullptr;
    memset(mem, 0, 0x800);
    g_api.edit_ctor(mem, screen, widget);
    return mem;
}


char g_dir[MAX_PATH];
char g_log_path[MAX_PATH];
char g_req_path[MAX_PATH];

struct Listener {
    void** vtbl;
    int id;
};

enum { L_MAIN = 1, L_HOST = 2, L_JOIN = 3, L_BACK = 4 };

void listener_dtor(void*, int) {}

volatile LONG g_pending = 0;
bool g_main_wired = false;
bool g_coop_wired = false;
void* g_coop_screen = nullptr;
void* g_w_host = nullptr;
void* g_w_join = nullptr;
void* g_w_back = nullptr;
void* g_w_edit_host = nullptr;
void* g_w_edit_port = nullptr;
void* g_w_edit_pass = nullptr;

void build_paths() {
    g_dir[0] = 0;
    DWORD n = GetModuleFileNameA(nullptr, g_dir, MAX_PATH);
    if (n == 0 || n >= MAX_PATH) return;
    char* slash = strrchr(g_dir, '\\');
    if (slash) *(slash + 1) = 0;
    wsprintfA(g_log_path, "%sKronusCoop\\coop_ui.log", g_dir);
    wsprintfA(g_req_path, "%sKronusCoop\\coop_request.txt", g_dir);
}

void log_line(const char* s) {
    if (!g_log_path[0]) return;
    HANDLE h = CreateFileA(g_log_path, FILE_APPEND_DATA, FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr, OPEN_ALWAYS, FILE_ATTRIBUTE_NORMAL, nullptr);
    if (h == INVALID_HANDLE_VALUE) return;
    SYSTEMTIME st;
    GetLocalTime(&st);
    char buf[2048];
    int m = wsprintfA(buf, "%02u:%02u:%02u.%03u ", st.wHour, st.wMinute, st.wSecond, st.wMilliseconds);
    DWORD len = (DWORD)strlen(s);
    if (m + (int)len + 2 > (int)sizeof(buf)) len = (DWORD)(sizeof(buf) - m - 2);
    memcpy(buf + m, s, len);
    buf[m + len] = '\r';
    buf[m + len + 1] = '\n';
    DWORD wr = 0;
    WriteFile(h, buf, (DWORD)(m + len + 2), &wr, nullptr);
    CloseHandle(h);
}

void log_ptr(const char* what, void* p) {
    char buf[256];
    wsprintfA(buf, "%s %p", what, p);
    log_line(buf);
}

template <typename T> T at(uintptr_t rva) { return (T)(g_ui + rva); }

bool resolve_api() {
    if (g_api_ok) return true;
    g_ui = (uint8_t*)GetModuleHandleA("UserInterface.dll");
    if (!g_ui) return false;
    g_api.sm_i = at<SmI_t>(RVA_SM_I);
    g_api.find_screen = at<FindScreen_t>(RVA_SM_FIND_SCREEN);
    g_api.load_screen = at<LoadScreen_t>(RVA_SM_LOAD_SCREEN);
    g_api.activate = at<ActivatePtr_t>(RVA_SM_ACTIVATE_PTR);
    g_api.deactivate = at<DeactivatePtr_t>(RVA_SM_DEACTIVATE_PTR);
    g_api.flush = at<Flush_t>(RVA_SM_FLUSH);
    g_api.is_active = at<IsActivePtr_t>(RVA_SM_IS_ACTIVE_PTR);
    g_api.get_root = at<GetRoot_t>(RVA_SCREEN_GET_ROOT);
    g_api.find_widget = at<FindWidget_t>(RVA_FIND_WIDGET);
    g_api.add_listener = at<AddListener_t>(RVA_WIDGET_ADD_LISTENER);
    g_api.get_text = at<GetText_t>(RVA_EDITTEXT_GET_TEXT);
    g_api.set_text = at<SetText_t>(RVA_EDITTEXT_SET_TEXT);
    g_api.edit_ctor = at<EditCtor_t>(RVA_EDITTEXT_CTOR);
    g_api_ok = true;
    return true;
}

std::string wide_to_utf8(const wchar_t* w) {
    if (!w) return std::string();
    int n = WideCharToMultiByte(CP_UTF8, 0, w, -1, nullptr, 0, nullptr, nullptr);
    if (n <= 1) return std::string();
    std::string out((size_t)n, '\0');
    WideCharToMultiByte(CP_UTF8, 0, w, -1, &out[0], n, nullptr, nullptr);
    out.resize((size_t)n - 1);
    return out;
}

void on_event(int id, const void* evt) {
    const uint8_t* b = (const uint8_t*)evt;
    uint32_t type = 0;
    uint32_t state = 0;
    uint8_t value = 0;
    uintptr_t widget = 0;
    if (!b) return;
    memcpy(&type, b, 4);
    if (type != 2) return;
    memcpy(&widget, b + 8, 8);
    memcpy(&state, b + 16, 4);
    memcpy(&value, b + 20, 1);
    char buf[256];
    wsprintfA(buf, "evt listener=%d type=%u state=%u value=%u widget=%p", id, type, state, (unsigned)value, (void*)widget);
    log_line(buf);
    if (type == 2 && state == 1 && value == 0 && widget != 0) {
        LONG bit = 0;
        if (id == L_MAIN) bit = 1;
        else if (id == L_BACK) bit = 2;
        else if (id == L_HOST) bit = 4;
        else if (id == L_JOIN) bit = 8;
        if (bit) InterlockedOr(&g_pending, bit);
    }
}

void __fastcall on_event_main(void*, const void* evt) { on_event(L_MAIN, evt); }
void __fastcall on_event_host(void*, const void* evt) { on_event(L_HOST, evt); }
void __fastcall on_event_join(void*, const void* evt) { on_event(L_JOIN, evt); }
void __fastcall on_event_back(void*, const void* evt) { on_event(L_BACK, evt); }

void* g_vt_main[2] = { (void*)&listener_dtor, (void*)&on_event_main };
void* g_vt_host[2] = { (void*)&listener_dtor, (void*)&on_event_host };
void* g_vt_join[2] = { (void*)&listener_dtor, (void*)&on_event_join };
void* g_vt_back[2] = { (void*)&listener_dtor, (void*)&on_event_back };
Listener g_l_main = { g_vt_main, L_MAIN };
Listener g_l_host = { g_vt_host, L_HOST };
Listener g_l_join = { g_vt_join, L_JOIN };
Listener g_l_back = { g_vt_back, L_BACK };

void wire_main(void* sm) {
    if (g_main_wired) return;
    void* scr = g_api.find_screen(sm, "MainMenu");
    if (!scr) return;
    if (!g_api.is_active(sm, scr)) return;
    void* root = g_api.get_root(scr);
    if (!root) return;
    void* w = g_api.find_widget(root, "btnCoop");
    if (!w) return;
    g_api.add_listener(w, &g_l_main);
    g_main_wired = true;
    log_ptr("wired btnCoop", w);
}

void wire_coop(void* sm) {
    if (g_coop_wired || !g_coop_screen) return;
    void* root = g_api.get_root(g_coop_screen);
    if (!root) return;
    if (!g_w_host) g_w_host = g_api.find_widget(root, "btnCoopHost");
    if (!g_w_join) g_w_join = g_api.find_widget(root, "btnCoopJoin");
    if (!g_w_back) g_w_back = g_api.find_widget(root, "btnCoopBack");
    if (!g_w_edit_host) g_w_edit_host = g_api.find_widget(root, "editCoopHost");
    if (!g_w_edit_port) g_w_edit_port = g_api.find_widget(root, "editCoopPort");
    if (!g_w_edit_pass) g_w_edit_pass = g_api.find_widget(root, "editCoopPassword");
    if (g_w_host && g_w_join && g_w_back && g_w_edit_host && g_w_edit_port && g_w_edit_pass) {
        g_api.add_listener(g_w_host, &g_l_host);
        g_api.add_listener(g_w_join, &g_l_join);
        g_api.add_listener(g_w_back, &g_l_back);
        g_coop_wired = true;
        log_line("coop widgets wired");
    } else {
        char buf[256];
        wsprintfA(buf, "coop widgets incomplete host=%p join=%p back=%p ehost=%p eport=%p epass=%p", g_w_host, g_w_join, g_w_back, g_w_edit_host, g_w_edit_port, g_w_edit_pass);
        log_line(buf);
    }
}

void open_coop(void* sm) {
    if (!g_coop_screen) {
        g_coop_screen = g_api.load_screen(sm, "CoopMenu");
        log_ptr("loaded CoopMenu", g_coop_screen);
        if (!g_coop_screen) return;
    }
    if (g_api.is_active(sm, g_coop_screen)) return;
    g_api.activate(sm, g_coop_screen, 0);
    g_api.flush(sm);
    log_line("coop screen activated");
    wire_coop(sm);
}

void close_coop(void* sm) {
    if (!g_coop_screen) return;
    if (!g_api.is_active(sm, g_coop_screen)) return;
    g_api.deactivate(sm, g_coop_screen);
    g_api.flush(sm);
    log_line("coop screen deactivated");
}

const wchar_t* edit_text(void* widget) {
    if (!widget) return nullptr;
    void* proxy[3] = { nullptr, nullptr, widget };
    return g_api.get_text(proxy);
}

std::string trim_ws(const std::string& s) {
    size_t a = 0, b = s.size();
    while (a < b && (unsigned char)s[a] <= ' ') a++;
    while (b > a && (unsigned char)s[b - 1] <= ' ') b--;
    return s.substr(a, b - a);
}

void submit(void* sm, const char* action) {
    (void)sm;
    std::string host = trim_ws(wide_to_utf8(edit_text(g_w_edit_host)));
    std::string port_raw = wide_to_utf8(edit_text(g_w_edit_port));
    std::string port;
    for (char c : port_raw) if (c >= '0' && c <= '9') port += c;
    std::string pass = wide_to_utf8(edit_text(g_w_edit_pass));
    std::string line = std::string("ACTION ") + action + " host=[" + host + "] port=[" + port + "] password=[" + pass + "]";
    log_line(line.c_str());
    std::string body = std::string("ACTION=") + action + "\r\nHOST=" + host + "\r\nPORT=" + port + "\r\nPASSWORD=" + pass + "\r\n";
    HANDLE h = CreateFileA(g_req_path, GENERIC_WRITE, FILE_SHARE_READ, nullptr, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, nullptr);
    if (h != INVALID_HANDLE_VALUE) {
        DWORD wr = 0;
        WriteFile(h, body.data(), (DWORD)body.size(), &wr, nullptr);
        CloseHandle(h);
    }
}

void hook_body(void* sm, float dt) {
    (void)dt;
    (void)sm;
    if (!g_api_ok) return;
    void* mgr = g_api.sm_i();
    if (!mgr) return;
    if (!g_main_wired) wire_main(mgr);
    if (g_coop_screen && !g_coop_wired) wire_coop(mgr);
    LONG pend = InterlockedExchange(&g_pending, 0);
    if (pend & 1) open_coop(mgr);
    if (pend & 2) close_coop(mgr);
    if (pend & 4) submit(mgr, "host");
    if (pend & 8) submit(mgr, "join");
}

uint8_t* g_trampoline = nullptr;

bool install_hook() {
    static const uint8_t kPrologue[15] = { 0x48, 0x89, 0x5C, 0x24, 0x10, 0x48, 0x89, 0x74, 0x24, 0x18, 0x48, 0x89, 0x7C, 0x24, 0x20 };
    uint8_t* fn = (uint8_t*)(g_ui + RVA_SM_UPDATE);
    if (memcmp(fn, kPrologue, 15) != 0) {
        log_line("update prologue mismatch");
        return false;
    }
    uint8_t* mem = (uint8_t*)VirtualAlloc(nullptr, 0x200, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
    if (!mem) return false;
    uint8_t* tramp = mem;
    memcpy(tramp, fn, 15);
    uint8_t* t = tramp + 15;
    *t++ = 0x48; *t++ = 0xB8; *(uint64_t*)t = (uint64_t)(fn + 15); t += 8;
    *t++ = 0xFF; *t++ = 0xE0;
    g_trampoline = tramp;

    uint8_t* stub = mem + 0x100;
    uint8_t* s = stub;
    const uint8_t head[] = { 0x48, 0x83, 0xEC, 0x48, 0x48, 0x89, 0x4C, 0x24, 0x20, 0xF3, 0x0F, 0x11, 0x4C, 0x24, 0x28 };
    memcpy(s, head, sizeof(head)); s += sizeof(head);
    *s++ = 0x48; *s++ = 0xB8; *(uint64_t*)s = (uint64_t)&hook_body; s += 8;
    *s++ = 0xFF; *s++ = 0xD0;
    const uint8_t mid[] = { 0x48, 0x8B, 0x4C, 0x24, 0x20, 0xF3, 0x0F, 0x10, 0x4C, 0x24, 0x28, 0x48, 0x83, 0xC4, 0x48 };
    memcpy(s, mid, sizeof(mid)); s += sizeof(mid);
    *s++ = 0x48; *s++ = 0xB8; *(uint64_t*)s = (uint64_t)tramp; s += 8;
    *s++ = 0xFF; *s++ = 0xE0;
    FlushInstructionCache(GetCurrentProcess(), mem, 0x200);

    DWORD old = 0;
    if (!VirtualProtect(fn, 15, PAGE_EXECUTE_READWRITE, &old)) {
        log_line("VirtualProtect failed");
        return false;
    }
    uint8_t patch[15];
    patch[0] = 0x48; patch[1] = 0xB8; *(uint64_t*)(patch + 2) = (uint64_t)stub; patch[10] = 0xFF; patch[11] = 0xE0;
    patch[12] = 0x90; patch[13] = 0x90; patch[14] = 0x90;
    memcpy(fn, patch, 15);
    FlushInstructionCache(GetCurrentProcess(), fn, 15);
    VirtualProtect(fn, 15, old, &old);
    log_line("update hook installed");
    return true;
}

HMODULE g_backend = nullptr;

HMODULE backend() {
    if (g_backend) return g_backend;
    g_backend = LoadLibraryA("DXP3Mod.dll");
    if (!g_backend) g_backend = LoadLibraryA("DXP2Mod.dll");
    return g_backend;
}

volatile LONG g_inited = 0;

void ensure_init() {
    if (InterlockedCompareExchange(&g_inited, 1, 0) != 0) return;
    HMODULE self = nullptr;
    GetModuleHandleExA(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN, (LPCSTR)&ensure_init, &self);
    if (resolve_api() && GetEnvironmentVariableA("KRONUS_UI_NOHOOK", nullptr, 0) == 0) install_hook();
}

}

extern "C" __declspec(dllexport) void* GetDllInterface() {
    ensure_init();
    HMODULE m = backend();
    if (!m) return nullptr;
    typedef void* (*F)();
    F f = (F)GetProcAddress(m, "GetDllInterface");
    return f ? f() : nullptr;
}

extern "C" __declspec(dllexport) uint32_t GetDllVersion() {
    ensure_init();
    HMODULE m = backend();
    if (!m) return 0;
    typedef uint32_t (*F)();
    F f = (F)GetProcAddress(m, "GetDllVersion");
    return f ? f() : 0;
}

#pragma comment(linker, "/export:?MemManagerOverloads@@3HA=DXP3Mod.?MemManagerOverloads@@3HA")

BOOL APIENTRY DllMain(HMODULE, DWORD reason, LPVOID) {
    if (reason == DLL_PROCESS_ATTACH) {
        build_paths();
        log_line("KronusCoopUI loaded");
    }
    return TRUE;
}
