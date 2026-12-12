//! Windows: WebView2 in a window of the add-on's own.
//!
//! The engine is the Evergreen WebView2 Runtime, which Windows 11 includes
//! and Windows 10 gets with Edge. No loader DLL ships with the app: the
//! runtime is found as Microsoft's loader finds it (OpenWebView2Loader, an
//! open reimplementation, shows how): the registry names the folder of the
//! installed version, and its `EmbeddedBrowserWebView.dll` creates the
//! environment. The rest is WebView2's COM interfaces, declared below as
//! far as they are used, in the order of the SDK's `WebView2.h`
//! (1.0.4370.26).
//!
//! WebView2 needs a single-threaded apartment and a message pump on its
//! thread. wisp's loop is that pump, since it serves every window of its
//! thread, and wisp starts OLE there. WebView2 answers through callbacks on
//! that thread, which pass events on to the app through its proxy, so the
//! app's code never runs inside one.

use crate::scheme::{Handler as SchemeHandler, Request, Response};
use crate::{Area, Event, Hooks, WebviewOptions, bridge_script, init_script, same_origin};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU32, Ordering};

type Ptr = *mut c_void;
type Hwnd = isize;
type Hresult = i32;
type Bool = i32;
type Pcwstr = *const u16;
type Pwstr = *mut u16;
type WndProc = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;

const S_OK: Hresult = 0;
const E_NOINTERFACE: Hresult = 0x8000_4002_u32 as i32;
const RPC_E_CHANGED_MODE: Hresult = 0x8001_0106_u32 as i32;
const COINIT_APARTMENTTHREADED: u32 = 0x2;
const TRUE: Bool = 1;
const FALSE: Bool = 0;

const WM_DESTROY: u32 = 0x0002;
const WM_MOVE: u32 = 0x0003;
const WM_SIZE: u32 = 0x0005;
const WM_SETFOCUS: u32 = 0x0007;
const WM_CLOSE: u32 = 0x0010;
const WM_GETMINMAXINFO: u32 = 0x0024;
const WM_DPICHANGED: u32 = 0x02E0;
const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
/// No title bar, but a frame to resize by and the minimize and maximize
/// commands: a window whose page draws its own title bar.
const WS_UNDECORATED: u32 = 0x8000_0000 | 0x0004_0000 | 0x0008_0000 | 0x0002_0000 | 0x0001_0000;
const WS_POPUP: u32 = 0x8000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const GWL_STYLE: i32 = -16;
const SW_MAXIMIZE: i32 = 3;
const SW_MINIMIZE: i32 = 6;
const SW_RESTORE: i32 = 9;
const SIZE_MINIMIZED: usize = 1;
const SWP_NOSIZE: u32 = 0x0001;
const SWP_FRAMECHANGED: u32 = 0x0020;
const SWP_NOOWNERZORDER: u32 = 0x0200;
const HWND_TOPMOST: Hwnd = -1;
const HWND_NOTOPMOST: Hwnd = -2;
const MONITOR_DEFAULTTONEAREST: u32 = 2;
const WM_NCLBUTTONDOWN: u32 = 0x00A1;
const HTCAPTION: usize = 2;
const CW_USEDEFAULT: i32 = 0x8000_0000_u32 as i32;
const SW_SHOWNORMAL: i32 = 1;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOZORDER: u32 = 0x0004;
const SWP_NOACTIVATE: u32 = 0x0010;
const COLOR_WINDOW: isize = 5;
const IDC_ARROW: usize = 32512;
const IDI_APPLICATION: usize = 32512;
const ERROR_CLASS_ALREADY_EXISTS: i32 = 1410;
const INVALID_FILE_ATTRIBUTES: u32 = u32::MAX;
const HKEY_CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
const HKEY_LOCAL_MACHINE: isize = 0x8000_0002_u32 as i32 as isize;
const RRF_RT_REG_SZ: u32 = 0x0000_0002;
const RRF_SUBKEY_WOW6432KEY: u32 = 0x0002_0000;

// WebView2's values.
const MOVE_FOCUS_PROGRAMMATIC: i32 = 0;
const BROWSER_PROCESS_EXITED: i32 = 0;
const RENDER_PROCESS_EXITED: i32 = 1;
const RUNTIME_INSTALLED: i32 = 0;
const WEB_RESOURCE_CONTEXT_ALL: i32 = 0;
/// The stable channel's client in EdgeUpdate's registry keys.
const STABLE_CLIENT_STATE: &str = r"Software\Microsoft\EdgeUpdate\ClientState\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Guid(u32, u16, u16, [u8; 8]);

const IID_IUNKNOWN: Guid = Guid(0x0000_0000, 0x0000, 0x0000, [0xc0, 0, 0, 0, 0, 0, 0, 0x46]);
const IID_ENVIRONMENT_COMPLETED: Guid = Guid(0x4e8a_3389, 0xc9d8, 0x4bd2, [0xb6, 0xb5, 0x12, 0x4f, 0xee, 0x6c, 0xc1, 0x4d]);
const IID_ENVIRONMENT10: Guid = Guid(0xee0e_b9df, 0x6f12, 0x46ce, [0xb5, 0x3f, 0x3f, 0x47, 0xb9, 0xc9, 0x28, 0xe0]);
const IID_CONTROLLER_COMPLETED: Guid = Guid(0x6c48_19f3, 0xc9b7, 0x4260, [0x81, 0x27, 0xc9, 0xf5, 0xbd, 0xe7, 0xf6, 0x8c]);
const IID_WEB_MESSAGE_RECEIVED: Guid = Guid(0x5721_3f19, 0x00e6, 0x49fa, [0x8e, 0x07, 0x89, 0x8e, 0xa0, 0x1e, 0xcb, 0xd2]);
const IID_NAVIGATION_STARTING: Guid = Guid(0x9adb_e429, 0xf36d, 0x432b, [0x9d, 0xdc, 0xf8, 0x88, 0x1f, 0xbd, 0x76, 0xe3]);
const IID_NEW_WINDOW_REQUESTED: Guid = Guid(0xd4c1_85fe, 0xc81c, 0x4989, [0x97, 0xaf, 0x2d, 0x3f, 0xa7, 0xab, 0x56, 0x51]);
const IID_NAVIGATION_COMPLETED: Guid = Guid(0xd33a_35bf, 0x1c49, 0x4f98, [0x93, 0xab, 0x00, 0x6e, 0x05, 0x33, 0xfe, 0x1c]);
const IID_PROCESS_FAILED: Guid = Guid(0x79e0_aea4, 0x990b, 0x42d9, [0xaa, 0x1d, 0x0f, 0xcc, 0x2e, 0x5b, 0xc7, 0xf1]);
const IID_ADD_SCRIPT_COMPLETED: Guid = Guid(0xb993_69f3, 0x9b11, 0x47b5, [0xbc, 0x6f, 0x8e, 0x78, 0x95, 0xfc, 0xea, 0x17]);
const IID_WINDOW_CLOSE_REQUESTED: Guid = Guid(0x5c19_e9e0, 0x092f, 0x486b, [0xaf, 0xfa, 0xca, 0x82, 0x31, 0x91, 0x30, 0x39]);
const IID_CONTROLLER2: Guid = Guid(0xc979_903e, 0xd4ca, 0x4228, [0x92, 0xeb, 0x47, 0xee, 0x3f, 0xa9, 0x6e, 0xab]);
const IID_WEB_RESOURCE_REQUESTED: Guid = Guid(0xab00_b74c, 0x15f1, 0x4646, [0x80, 0xe8, 0xe7, 0x63, 0x41, 0xd2, 0x5d, 0x71]);
const IID_EXECUTE_SCRIPT_COMPLETED: Guid = Guid(0x4951_1172, 0xcc67, 0x4bca, [0x99, 0x23, 0x13, 0x71, 0x12, 0xf4, 0xc4, 0xcc]);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Default)]
struct MonitorInfo {
    size: u32,
    monitor: Rect,
    work: Rect,
    flags: u32,
}

#[repr(C)]
struct MinMaxInfo {
    reserved: Point,
    max_size: Point,
    max_position: Point,
    min_track_size: Point,
    max_track_size: Point,
}

#[repr(C)]
struct WndClassExW {
    size: u32,
    style: u32,
    wnd_proc: WndProc,
    cls_extra: i32,
    wnd_extra: i32,
    instance: isize,
    icon: isize,
    cursor: isize,
    background: isize,
    menu_name: Pcwstr,
    class_name: Pcwstr,
    icon_small: isize,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterClassExW(class: *const WndClassExW) -> u16;
    fn CreateWindowExW(ex: u32, class: Pcwstr, title: Pcwstr, style: u32, x: i32, y: i32, w: i32, h: i32, parent: Hwnd, menu: isize, instance: isize, param: Ptr) -> Hwnd;
    fn DefWindowProcW(hwnd: Hwnd, msg: u32, wp: usize, lp: isize) -> isize;
    fn DestroyWindow(hwnd: Hwnd) -> Bool;
    fn ShowWindow(hwnd: Hwnd, cmd: i32) -> Bool;
    fn SetWindowTextW(hwnd: Hwnd, text: Pcwstr) -> Bool;
    fn GetClientRect(hwnd: Hwnd, rect: *mut Rect) -> Bool;
    fn PostMessageW(hwnd: Hwnd, msg: u32, wp: usize, lp: isize) -> Bool;
    fn SetWindowPos(hwnd: Hwnd, after: Hwnd, x: i32, y: i32, w: i32, h: i32, flags: u32) -> Bool;
    fn GetDpiForWindow(hwnd: Hwnd) -> u32;
    fn AdjustWindowRectExForDpi(rect: *mut Rect, style: u32, menu: Bool, ex: u32, dpi: u32) -> Bool;
    fn LoadCursorW(instance: isize, name: Pcwstr) -> isize;
    fn LoadIconW(instance: isize, name: Pcwstr) -> isize;
    fn GetWindowRect(hwnd: Hwnd, rect: *mut Rect) -> Bool;
    fn IsZoomed(hwnd: Hwnd) -> Bool;
    fn IsIconic(hwnd: Hwnd) -> Bool;
    fn GetWindowLongPtrW(hwnd: Hwnd, index: i32) -> isize;
    fn SetWindowLongPtrW(hwnd: Hwnd, index: i32, value: isize) -> isize;
    fn MonitorFromWindow(hwnd: Hwnd, flags: u32) -> isize;
    fn GetMonitorInfoW(monitor: isize, info: *mut MonitorInfo) -> Bool;
    fn ReleaseCapture() -> Bool;
    fn GetCursorPos(point: *mut Point) -> Bool;
    fn SetForegroundWindow(hwnd: Hwnd) -> Bool;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: Pcwstr) -> isize;
    fn LoadLibraryW(name: Pcwstr) -> isize;
    fn GetProcAddress(module: isize, name: *const u8) -> Ptr;
    fn GetFileAttributesW(name: Pcwstr) -> u32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegGetValueW(key: isize, subkey: Pcwstr, value: Pcwstr, flags: u32, kind: *mut u32, data: Ptr, size: *mut u32) -> i32;
}

#[link(name = "shlwapi")]
unsafe extern "system" {
    fn SHCreateMemStream(init: *const u8, len: u32) -> Ptr;
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: Ptr, flags: u32) -> Hresult;
    fn CoTaskMemFree(p: Ptr);
}

/// `EmbeddedBrowserWebView.dll`'s entry point, as OpenWebView2Loader
/// declares it: (whether to look for a running instance, the runtime's
/// kind, the user data folder, the environment options, the handler).
type CreateEnvironment = unsafe extern "system" fn(bool, i32, Pcwstr, Ptr, Ptr) -> Hresult;

// The interfaces' tables, as far as they are used; `_n` fields stand for
// methods not called.

#[repr(C)]
struct Unknown {
    query_interface: unsafe extern "system" fn(Ptr, *const Guid, *mut Ptr) -> Hresult,
    add_ref: unsafe extern "system" fn(Ptr) -> u32,
    release: unsafe extern "system" fn(Ptr) -> u32,
}

/// `ICoreWebView2Environment`.
#[repr(C)]
struct Environment {
    unknown: Unknown,
    create_controller: unsafe extern "system" fn(Ptr, Hwnd, Ptr) -> Hresult,
    create_web_resource_response: unsafe extern "system" fn(Ptr, Ptr, i32, Pcwstr, Pcwstr, *mut Ptr) -> Hresult,
}

/// `ICoreWebView2Environment10`, which carries 2 to 9 before its own.
#[repr(C)]
struct Environment10 {
    unknown: Unknown,
    _3: [usize; 17],
    create_controller_options: unsafe extern "system" fn(Ptr, *mut Ptr) -> Hresult,
    create_controller_with_options: unsafe extern "system" fn(Ptr, Hwnd, Ptr, Ptr) -> Hresult,
}

/// `ICoreWebView2Controller2`, which carries the first's 23 methods.
#[repr(C)]
struct Controller2 {
    unknown: Unknown,
    _3: [usize; 23],
    _get_default_background_color: usize,
    put_default_background_color: unsafe extern "system" fn(Ptr, [u8; 4]) -> Hresult,
}

/// `ICoreWebView2ControllerOptions`.
#[repr(C)]
struct ControllerOptions {
    unknown: Unknown,
    _3: [usize; 3],
    put_is_in_private_mode_enabled: unsafe extern "system" fn(Ptr, Bool) -> Hresult,
}

/// `ICoreWebView2Controller`.
#[repr(C)]
struct Controller {
    unknown: Unknown,
    _3: [usize; 3],
    put_bounds: unsafe extern "system" fn(Ptr, Rect) -> Hresult,
    _7: [usize; 5],
    move_focus: unsafe extern "system" fn(Ptr, i32) -> Hresult,
    _13: [usize; 10],
    notify_parent_window_position_changed: unsafe extern "system" fn(Ptr) -> Hresult,
    close: unsafe extern "system" fn(Ptr) -> Hresult,
    get_core_webview2: unsafe extern "system" fn(Ptr, *mut Ptr) -> Hresult,
}

type AddHandler = unsafe extern "system" fn(Ptr, Ptr, *mut i64) -> Hresult;

/// `ICoreWebView2`.
#[repr(C)]
struct WebView {
    unknown: Unknown,
    get_settings: unsafe extern "system" fn(Ptr, *mut Ptr) -> Hresult,
    get_source: unsafe extern "system" fn(Ptr, *mut Pwstr) -> Hresult,
    navigate: unsafe extern "system" fn(Ptr, Pcwstr) -> Hresult,
    _6: [usize; 1],
    add_navigation_starting: AddHandler,
    _8: [usize; 7],
    add_navigation_completed: AddHandler,
    _16: [usize; 1],
    add_frame_navigation_starting: AddHandler,
    _18: [usize; 7],
    add_process_failed: AddHandler,
    _26: [usize; 1],
    add_script_to_execute_on_document_created: unsafe extern "system" fn(Ptr, Pcwstr, Ptr) -> Hresult,
    _28: [usize; 1],
    execute_script: unsafe extern "system" fn(Ptr, Pcwstr, Ptr) -> Hresult,
    _30: [usize; 4],
    add_web_message_received: AddHandler,
    _35: [usize; 9],
    add_new_window_requested: AddHandler,
    _45: [usize; 10],
    add_web_resource_requested: AddHandler,
    _56: [usize; 1],
    add_web_resource_requested_filter: unsafe extern "system" fn(Ptr, Pcwstr, i32) -> Hresult,
    _58: [usize; 1],
    add_window_close_requested: AddHandler,
}

/// `ICoreWebView2Settings`.
#[repr(C)]
struct Settings {
    unknown: Unknown,
    _3: [usize; 9],
    put_are_dev_tools_enabled: unsafe extern "system" fn(Ptr, Bool) -> Hresult,
}

/// `ICoreWebView2WebMessageReceivedEventArgs`.
#[repr(C)]
struct WebMessageArgs {
    unknown: Unknown,
    get_source: unsafe extern "system" fn(Ptr, *mut Pwstr) -> Hresult,
    _4: [usize; 1],
    try_get_web_message_as_string: unsafe extern "system" fn(Ptr, *mut Pwstr) -> Hresult,
}

/// `ICoreWebView2NavigationStartingEventArgs`.
#[repr(C)]
struct NavigationStartingArgs {
    unknown: Unknown,
    get_uri: unsafe extern "system" fn(Ptr, *mut Pwstr) -> Hresult,
    _4: [usize; 4],
    put_cancel: unsafe extern "system" fn(Ptr, Bool) -> Hresult,
}

/// `ICoreWebView2NewWindowRequestedEventArgs`.
#[repr(C)]
struct NewWindowArgs {
    unknown: Unknown,
    get_uri: unsafe extern "system" fn(Ptr, *mut Pwstr) -> Hresult,
    _4: [usize; 2],
    put_handled: unsafe extern "system" fn(Ptr, Bool) -> Hresult,
}

/// `ICoreWebView2WebResourceRequestedEventArgs`.
#[repr(C)]
struct WebResourceRequestedArgs {
    unknown: Unknown,
    get_request: unsafe extern "system" fn(Ptr, *mut Ptr) -> Hresult,
    _4: [usize; 1],
    put_response: unsafe extern "system" fn(Ptr, Ptr) -> Hresult,
}

/// `ICoreWebView2WebResourceRequest`.
#[repr(C)]
struct WebResourceRequest {
    unknown: Unknown,
    get_uri: unsafe extern "system" fn(Ptr, *mut Pwstr) -> Hresult,
    _4: [usize; 1],
    get_method: unsafe extern "system" fn(Ptr, *mut Pwstr) -> Hresult,
}

/// `ICoreWebView2NavigationCompletedEventArgs`.
#[repr(C)]
struct NavigationCompletedArgs {
    unknown: Unknown,
    get_is_success: unsafe extern "system" fn(Ptr, *mut Bool) -> Hresult,
}

/// `ICoreWebView2ProcessFailedEventArgs`.
#[repr(C)]
struct ProcessFailedArgs {
    unknown: Unknown,
    get_process_failed_kind: unsafe extern "system" fn(Ptr, *mut i32) -> Hresult,
}

/// The table of the COM object `p`.
///
/// # Safety
/// `p` is a live COM object whose interface begins with the table `T`.
unsafe fn table<'a, T>(p: Ptr) -> &'a T {
    // SAFETY: a COM object begins with a pointer to its table.
    unsafe { &**p.cast::<*const T>() }
}

/// One reference to a COM object, released on drop.
struct Com(Ptr);

impl Com {
    /// Take over the reference `p` carries, if `p` is not null.
    ///
    /// # Safety
    /// `p` is null or a COM object with a reference for this to own.
    unsafe fn own(p: Ptr) -> Option<Com> {
        // A null result owns no reference. Even a temporary Com would call Release.
        if p.is_null() { None } else { Some(Com(p)) }
    }

    /// Take a reference of this code's own to `p`, which a callback lends.
    ///
    /// # Safety
    /// `p` is a live COM object.
    unsafe fn add_ref(p: Ptr) -> Com {
        // SAFETY: as the caller vouches.
        unsafe { (table::<Unknown>(p).add_ref)(p) };
        Com(p)
    }

    /// The object's table, as interface `T`.
    ///
    /// # Safety
    /// The object implements an interface whose table begins with `T`.
    unsafe fn get<T>(&self) -> &T {
        // SAFETY: as the caller vouches; `self.0` is live while `self` is.
        unsafe { table(self.0) }
    }

    /// The object as interface `iid`, if it has it.
    fn query(&self, iid: &Guid) -> Option<Com> {
        let mut out = null_mut();
        // SAFETY: every COM object has IUnknown's table; `out` receives a
        // reference of its own, or null.
        unsafe {
            (table::<Unknown>(self.0).query_interface)(self.0, iid, &mut out);
            Com::own(out)
        }
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: this holds one reference, given back here.
        unsafe { (table::<Unknown>(self.0).release)(self.0) };
    }
}

/// A COM object of this code's own: a handler WebView2 calls with `(A, B)`.
/// Every WebView2 handler interface is IUnknown and `Invoke` with two
/// arguments, so one shape serves them all.
#[repr(C)]
struct Handler<A, B> {
    vtbl: *const HandlerTable<A, B>,
    table: HandlerTable<A, B>,
    refs: AtomicU32,
    iid: Guid,
    call: Box<dyn Fn(A, B)>,
}

#[repr(C)]
struct HandlerTable<A, B> {
    unknown: Unknown,
    invoke: unsafe extern "system" fn(Ptr, A, B) -> Hresult,
}

/// A handler for interface `iid` that runs `call`.
fn handler<A: 'static, B: 'static>(iid: Guid, call: impl Fn(A, B) + 'static) -> Com {
    let table = HandlerTable {
        unknown: Unknown { query_interface: handler_query::<A, B>, add_ref: handler_add_ref::<A, B>, release: handler_release::<A, B> },
        invoke: handler_invoke::<A, B>,
    };
    let h = Box::into_raw(Box::new(Handler { vtbl: null(), table, refs: AtomicU32::new(1), iid, call: Box::new(call) }));
    // SAFETY: `h` is the live allocation just made, which never moves; its
    // table pointer points into itself.
    unsafe { (*h).vtbl = &raw const (*h).table };
    Com(h.cast())
}

unsafe extern "system" fn handler_query<A, B>(this: Ptr, iid: *const Guid, out: *mut Ptr) -> Hresult {
    // SAFETY: COM passes a live handler of this shape, an IID and a slot.
    unsafe {
        let iid = *iid;
        if iid == IID_IUNKNOWN || iid == (*this.cast::<Handler<A, B>>()).iid {
            handler_add_ref::<A, B>(this);
            *out = this;
            S_OK
        } else {
            *out = null_mut();
            E_NOINTERFACE
        }
    }
}

unsafe extern "system" fn handler_add_ref<A, B>(this: Ptr) -> u32 {
    // SAFETY: COM passes a live handler of this shape.
    unsafe { (*this.cast::<Handler<A, B>>()).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn handler_release<A, B>(this: Ptr) -> u32 {
    let h = this.cast::<Handler<A, B>>();
    // SAFETY: COM passes a live handler of this shape, made by `handler`
    // with Box; the last reference frees it.
    unsafe {
        let left = (*h).refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            drop(Box::from_raw(h));
        }
        left
    }
}

unsafe extern "system" fn handler_invoke<A, B>(this: Ptr, a: A, b: B) -> Hresult {
    // SAFETY: COM passes a live handler of this shape.
    unsafe { ((*this.cast::<Handler<A, B>>()).call)(a, b) };
    S_OK
}

/// A string WebView2 hands back through `get`, which this frees.
fn take_string(get: impl FnOnce(*mut Pwstr) -> Hresult) -> Option<String> {
    let mut p = null_mut();
    if get(&mut p) < 0 || p.is_null() {
        return None;
    }
    // SAFETY: WebView2 returned a NUL-terminated string from
    // CoTaskMemAlloc, which is read and then freed.
    unsafe {
        let len = (0..).take_while(|&i| *p.add(i) != 0).count();
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
        CoTaskMemFree(p.cast());
        Some(s)
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn hresult_error(what: &str, hr: Hresult) -> String {
    format!("{what} (HRESULT 0x{:08X})", hr as u32)
}

/// Make this thread a single-threaded apartment, if wisp has not already.
fn start_com() -> io::Result<()> {
    // SAFETY: the reserved argument is null. A second call on the thread
    // only counts up, which is harmless for a thread that keeps COM.
    match unsafe { CoInitializeEx(null_mut(), COINIT_APARTMENTTHREADED) } {
        RPC_E_CHANGED_MODE => Err(io::Error::other("WebView2 needs a single-threaded apartment, and this thread is multithreaded")),
        _ => Ok(()),
    }
}

/// A string value from the 32-bit view of the registry.
fn registry_string(root: isize, key: &str, value: &str) -> Option<Vec<u16>> {
    let (key, value) = (wide(key), wide(value));
    let flags = RRF_RT_REG_SZ | RRF_SUBKEY_WOW6432KEY;
    let mut bytes = 0u32;
    // SAFETY: NUL-terminated names; with no buffer, only the size is written.
    if unsafe { RegGetValueW(root, key.as_ptr(), value.as_ptr(), flags, null_mut(), null_mut(), &mut bytes) } != 0 {
        return None;
    }
    let mut buf = vec![0u16; bytes as usize / 2 + 1];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: `buf` holds `bytes` bytes, and the call writes no more.
    if unsafe { RegGetValueW(root, key.as_ptr(), value.as_ptr(), flags, null_mut(), buf.as_mut_ptr().cast(), &mut bytes) } != 0 {
        return None;
    }
    buf.truncate(buf.iter().position(|&c| c == 0).unwrap_or(buf.len()));
    Some(buf)
}

/// The installed runtime's entry point: EdgeUpdate records the folder of
/// the installed version, per user or per machine.
fn runtime() -> io::Result<CreateEnvironment> {
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else if cfg!(target_arch = "x86") {
        "x86"
    } else {
        "x64"
    };
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let Some(mut path) = registry_string(root, STABLE_CLIENT_STATE, "EBWebView") else { continue };
        path.extend(format!(r"\EBWebView\{arch}\EmbeddedBrowserWebView.dll").encode_utf16().chain(Some(0)));
        // SAFETY: a NUL-terminated path.
        if unsafe { GetFileAttributesW(path.as_ptr()) } == INVALID_FILE_ATTRIBUTES {
            continue;
        }
        // SAFETY: the runtime's own DLL, loaded to be used.
        let module = unsafe { LoadLibraryW(path.as_ptr()) };
        if module == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a loaded module and a NUL-terminated name.
        let create = unsafe { GetProcAddress(module, c"CreateWebViewEnvironmentWithOptionsInternal".as_ptr().cast()) };
        if create.is_null() {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "the installed WebView2 Runtime lacks its entry point"));
        }
        // SAFETY: the entry point has this signature (see `CreateEnvironment`).
        return Ok(unsafe { std::mem::transmute::<Ptr, CreateEnvironment>(create) });
    }
    Err(io::Error::new(io::ErrorKind::NotFound, "the WebView2 Runtime is not installed: https://developer.microsoft.com/microsoft-edge/webview2/"))
}

fn register_class(class: &[u16]) -> io::Result<()> {
    // SAFETY: a null name asks for the program's own module.
    let instance = unsafe { GetModuleHandleW(null()) };
    let wc = WndClassExW {
        size: size_of::<WndClassExW>() as u32,
        style: 0,
        wnd_proc: window_proc,
        cls_extra: 0,
        wnd_extra: 0,
        instance,
        // SAFETY: system resources, named by number.
        icon: unsafe { LoadIconW(0, IDI_APPLICATION as Pcwstr) },
        // SAFETY: as above.
        cursor: unsafe { LoadCursorW(0, IDC_ARROW as Pcwstr) },
        background: COLOR_WINDOW + 1,
        menu_name: null(),
        class_name: class.as_ptr(),
        icon_small: 0,
    };
    // SAFETY: `wc` and the name it points to are live for the call, and
    // Windows copies them. A second webview finds the class registered.
    if unsafe { RegisterClassExW(&wc) } == 0 && io::Error::last_os_error().raw_os_error() != Some(ERROR_CLASS_ALREADY_EXISTS) {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The size of a window with `style` whose client area is `size` logical
/// pixels at `dpi`.
fn outer_size(size: (f64, f64), dpi: u32, style: u32) -> (i32, i32) {
    let px = |v: f64| (v * f64::from(dpi) / 96.0).round().clamp(1.0, f64::from(i32::MAX / 2)) as i32;
    let mut r = Rect { left: 0, top: 0, right: px(size.0), bottom: px(size.1) };
    // SAFETY: `r` is live for the call to update.
    unsafe { AdjustWindowRectExForDpi(&mut r, style, FALSE, 0, dpi) };
    (r.right - r.left, r.bottom - r.top)
}

/// The window's style.
fn style_of(hwnd: Hwnd) -> u32 {
    // SAFETY: a value call; a stale handle answers 0.
    unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 }
}

/// The window's dots per inch.
fn dpi_of(hwnd: Hwnd) -> u32 {
    // SAFETY: a value call; a stale handle answers 0.
    unsafe { GetDpiForWindow(hwnd) }.max(1)
}

/// What the window procedure and WebView2's callbacks of one webview reach.
struct Shared {
    hooks: Hooks,
    /// 0 once the window is destroyed.
    hwnd: Cell<Hwnd>,
    min_size: Cell<Option<(f64, f64)>>,
    /// While fullscreen, the style and place to go back to.
    restore: Cell<Option<(isize, Rect)>>,
    background: Option<[u8; 4]>,
    controller: RefCell<Option<Com>>,
    webview: RefCell<Option<Com>>,
    /// Kept for making responses to the app's schemes.
    environment: RefCell<Option<Com>>,
    /// The app's schemes, by the origin each is served on.
    schemes: Vec<(String, SchemeHandler)>,
}

impl Shared {
    /// Run `f` with the controller, once there is one.
    fn with_controller(&self, f: impl FnOnce(&Com, &Controller)) {
        if let Some(c) = self.controller.borrow().as_ref() {
            // SAFETY: an ICoreWebView2Controller.
            f(c, unsafe { c.get::<Controller>() });
        }
    }

    /// Run `f` with the webview, once there is one.
    fn with_webview(&self, f: impl FnOnce(&Com, &WebView)) {
        if let Some(w) = self.webview.borrow().as_ref() {
            // SAFETY: an ICoreWebView2.
            f(w, unsafe { w.get::<WebView>() });
        }
    }

    /// Fit the webview to the window's client area.
    fn fit(&self) {
        let mut r = Rect::default();
        // SAFETY: `r` is live for the call to fill; a stale handle fails.
        unsafe { GetClientRect(self.hwnd.get(), &mut r) };
        // SAFETY: a controller and a rectangle by value.
        self.with_controller(|c, t| unsafe {
            (t.put_bounds)(c.0, r);
        });
    }

    fn fail(&self, why: String) {
        self.hooks.emit(Event::Failed(why));
    }

    /// The window is gone: close the engine and tell the app.
    fn destroyed(&self) {
        self.hwnd.set(0);
        drop(self.webview.borrow_mut().take());
        drop(self.environment.borrow_mut().take());
        let controller = self.controller.borrow_mut().take();
        if let Some(c) = controller {
            // SAFETY: an ICoreWebView2Controller, closed once.
            unsafe { (c.get::<Controller>().close)(c.0) };
        }
        self.hooks.emit(Event::Closed);
    }
}

thread_local! {
    /// The webview windows of this thread, for the window procedure.
    static WINDOWS: RefCell<Vec<(Hwnd, Weak<Shared>)>> = const { RefCell::new(Vec::new()) };
}

fn shared_of(hwnd: Hwnd) -> Option<Rc<Shared>> {
    WINDOWS.with_borrow(|w| w.iter().find(|(h, _)| *h == hwnd).and_then(|(_, s)| s.upgrade()))
}

fn forget_window(hwnd: Hwnd) {
    WINDOWS.with_borrow_mut(|w| w.retain(|(h, s)| *h != hwnd && s.strong_count() > 0));
}

unsafe extern "system" fn window_proc(hwnd: Hwnd, msg: u32, wp: usize, lp: isize) -> isize {
    if let Some(shared) = shared_of(hwnd) {
        match msg {
            WM_SIZE => {
                shared.fit();
                if wp != SIZE_MINIMIZED
                    && let Some((width, height)) = client_size(hwnd)
                {
                    shared.hooks.emit(Event::Resized { width, height });
                }
                return 0;
            }
            WM_MOVE => {
                // SAFETY: a controller.
                shared.with_controller(|c, t| unsafe {
                    (t.notify_parent_window_position_changed)(c.0);
                });
                // SAFETY: a value call.
                if unsafe { IsIconic(hwnd) } == FALSE
                    && let Some((x, y)) = window_position(hwnd)
                {
                    shared.hooks.emit(Event::Moved { x, y });
                }
            }
            WM_SETFOCUS => {
                // SAFETY: a controller.
                shared.with_controller(|c, t| unsafe {
                    (t.move_focus)(c.0, MOVE_FOCUS_PROGRAMMATIC);
                });
                return 0;
            }
            WM_GETMINMAXINFO => {
                if let Some(min) = shared.min_size.get() {
                    let (x, y) = outer_size(min, dpi_of(hwnd), style_of(hwnd));
                    // SAFETY: for WM_GETMINMAXINFO, `lp` points to a MINMAXINFO.
                    unsafe { (*(lp as *mut MinMaxInfo)).min_track_size = Point { x, y } };
                    return 0;
                }
            }
            WM_DPICHANGED => {
                // SAFETY: for WM_DPICHANGED, `lp` points to the RECT Windows
                // suggests, which keeps the window's logical size.
                let r = unsafe { *(lp as *const Rect) };
                // SAFETY: value arguments.
                unsafe { SetWindowPos(hwnd, 0, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE) };
                return 0;
            }
            WM_CLOSE => {
                shared.hooks.emit(Event::CloseRequested);
                return 0;
            }
            WM_DESTROY => {
                forget_window(hwnd);
                shared.destroyed();
                return 0;
            }
            _ => {}
        }
    }
    // SAFETY: the message as Windows gave it.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// What starting the engine needs, kept until the page is loading.
struct Start {
    url: Vec<u16>,
    scripts: Vec<Vec<u16>>,
    devtools: bool,
    incognito: bool,
}

pub(crate) struct View {
    shared: Rc<Shared>,
}

impl View {
    pub(crate) fn open(options: &WebviewOptions, hooks: Hooks) -> io::Result<View> {
        start_com()?;
        let create = runtime()?;
        let class = wide("wisp-webview");
        register_class(&class)?;
        let title = wide(&options.title);
        let style = if options.decorations { WS_OVERLAPPEDWINDOW } else { WS_UNDECORATED };
        // SAFETY: NUL-terminated class and title that outlive the call; no
        // parent, menu or creation data.
        let hwnd = unsafe { CreateWindowExW(0, class.as_ptr(), title.as_ptr(), style, CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT, 0, 0, GetModuleHandleW(null()), null_mut()) };
        if hwnd == 0 {
            return Err(io::Error::last_os_error());
        }
        let dpi = dpi_of(hwnd);
        let (w, h) = outer_size(options.size, dpi, style);
        // SAFETY: value calls on the window just made.
        unsafe {
            match options.position {
                Some((x, y)) => SetWindowPos(hwnd, 0, physical(x, dpi), physical(y, dpi), w, h, SWP_NOZORDER | SWP_NOACTIVATE),
                None => SetWindowPos(hwnd, 0, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE),
            };
            if options.always_on_top {
                SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
        let schemes = options.schemes.iter().map(|s| (crate::scheme::origin(&s.name), s.handler.clone())).collect();
        let shared = Rc::new(Shared {
            hooks,
            hwnd: Cell::new(hwnd),
            min_size: Cell::new(options.min_size),
            restore: Cell::new(None),
            background: options.background,
            controller: RefCell::new(None),
            webview: RefCell::new(None),
            environment: RefCell::new(None),
            schemes,
        });
        WINDOWS.with_borrow_mut(|w| w.push((hwnd, Rc::downgrade(&shared))));

        let mut scripts = vec![wide(&bridge_script("window.chrome.webview.postMessage(text)"))];
        scripts.extend(options.init_script.as_deref().map(|s| wide(&init_script(s))));
        let start = Rc::new(Start { url: wide(&options.url), scripts, devtools: options.devtools, incognito: options.incognito });
        let weak = Rc::downgrade(&shared);
        let ready = handler::<Hresult, Ptr>(IID_ENVIRONMENT_COMPLETED, move |hr, environment| environment_ready(&weak, &start, hr, environment));
        let data_dir: Option<Vec<u16>> = options.data_dir.as_ref().map(|d| d.as_os_str().encode_wide().chain(Some(0)).collect());
        // SAFETY: the runtime's entry point, with a NUL-terminated folder
        // or null (WebView2's default), no options, and a live handler that
        // WebView2 keeps a reference to.
        let hr = unsafe { create(true, RUNTIME_INSTALLED, data_dir.as_ref().map_or(null(), |d| d.as_ptr()), null_mut(), ready.0) };
        if hr < 0 {
            forget_window(hwnd);
            // SAFETY: the window made above, on its thread.
            unsafe { DestroyWindow(hwnd) };
            return Err(io::Error::other(hresult_error("WebView2 could not start", hr)));
        }
        // SAFETY: the window made above.
        unsafe { ShowWindow(hwnd, SW_SHOWNORMAL) };
        Ok(View { shared })
    }

    pub(crate) fn eval(&self, script: &str) {
        let script = wide(script);
        let done = handler::<Hresult, Pcwstr>(IID_EXECUTE_SCRIPT_COMPLETED, |_, _| {});
        // SAFETY: a webview, a NUL-terminated script WebView2 copies, and a
        // live handler.
        self.shared.with_webview(|w, t| unsafe {
            (t.execute_script)(w.0, script.as_ptr(), done.0);
        });
    }

    pub(crate) fn request_close(&self) {
        let hwnd = self.shared.hwnd.get();
        if hwnd != 0 {
            // SAFETY: value arguments; the window handles it as its close
            // button's.
            unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
        }
    }

    pub(crate) fn close(&mut self) {
        let hwnd = self.shared.hwnd.get();
        if hwnd != 0 {
            // SAFETY: a live window on its own thread; WM_DESTROY clears the
            // handle and closes the engine.
            unsafe { DestroyWindow(hwnd) };
        }
    }

    pub(crate) fn set_title(&self, title: &str) {
        let hwnd = self.shared.hwnd.get();
        if hwnd != 0 {
            let title = wide(title);
            // SAFETY: a live window and a NUL-terminated title Windows copies.
            unsafe { SetWindowTextW(hwnd, title.as_ptr()) };
        }
    }

    /// The live window, if it is still open.
    fn hwnd(&self) -> Option<Hwnd> {
        let hwnd = self.shared.hwnd.get();
        (hwnd != 0).then_some(hwnd)
    }

    pub(crate) fn size(&self) -> Option<(f64, f64)> {
        self.hwnd().and_then(client_size)
    }

    pub(crate) fn set_size(&self, width: f64, height: f64) {
        let Some(hwnd) = self.hwnd() else { return };
        let (w, h) = outer_size((width, height), dpi_of(hwnd), style_of(hwnd));
        // SAFETY: value arguments on a live window.
        unsafe { SetWindowPos(hwnd, 0, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE) };
    }

    pub(crate) fn position(&self) -> Option<(f64, f64)> {
        self.hwnd().and_then(window_position)
    }

    pub(crate) fn set_position(&self, x: f64, y: f64) {
        let Some(hwnd) = self.hwnd() else { return };
        let dpi = dpi_of(hwnd);
        // SAFETY: value arguments on a live window.
        unsafe { SetWindowPos(hwnd, 0, physical(x, dpi), physical(y, dpi), 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
    }

    pub(crate) fn set_min_size(&self, width: f64, height: f64) {
        self.shared.min_size.set(Some((width, height)));
        if let Some((w, h)) = self.size()
            && (w < width || h < height)
        {
            self.set_size(w.max(width), h.max(height));
        }
    }

    pub(crate) fn set_fullscreen(&self, on: bool) {
        let Some(hwnd) = self.hwnd() else { return };
        match (on, self.shared.restore.get()) {
            (true, None) => {
                let mut place = Rect::default();
                let mut info = MonitorInfo { size: size_of::<MonitorInfo>() as u32, ..MonitorInfo::default() };
                // SAFETY: a live window and slots for its place and its
                // monitor's; the style changes and the frame is redrawn.
                unsafe {
                    GetWindowRect(hwnd, &mut place);
                    let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
                    if GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info) == FALSE {
                        return;
                    }
                    self.shared.restore.set(Some((style, place)));
                    SetWindowLongPtrW(hwnd, GWL_STYLE, (style as u32 & !WS_OVERLAPPEDWINDOW & !WS_UNDECORATED | WS_POPUP | WS_VISIBLE) as isize);
                    let m = info.monitor;
                    SetWindowPos(hwnd, 0, m.left, m.top, m.right - m.left, m.bottom - m.top, SWP_FRAMECHANGED | SWP_NOOWNERZORDER | SWP_NOZORDER);
                }
            }
            (false, Some((style, r))) => {
                self.shared.restore.set(None);
                // SAFETY: a live window, given back its style and place.
                unsafe {
                    SetWindowLongPtrW(hwnd, GWL_STYLE, style);
                    SetWindowPos(hwnd, 0, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_FRAMECHANGED | SWP_NOOWNERZORDER | SWP_NOZORDER);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn is_fullscreen(&self) -> bool {
        self.hwnd().is_some() && self.shared.restore.get().is_some()
    }

    pub(crate) fn set_maximized(&self, on: bool) {
        if let Some(hwnd) = self.hwnd() {
            // SAFETY: a value call on a live window.
            unsafe { ShowWindow(hwnd, if on { SW_MAXIMIZE } else { SW_RESTORE }) };
        }
    }

    pub(crate) fn is_maximized(&self) -> bool {
        // SAFETY: a value call on a live window.
        self.hwnd().is_some_and(|h| unsafe { IsZoomed(h) } != FALSE)
    }

    pub(crate) fn minimize(&self) {
        if let Some(hwnd) = self.hwnd() {
            // SAFETY: a value call on a live window.
            unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
        }
    }

    pub(crate) fn is_minimized(&self) -> bool {
        // SAFETY: a value call on a live window.
        self.hwnd().is_some_and(|h| unsafe { IsIconic(h) } != FALSE)
    }

    pub(crate) fn snapshot(&self, id: u64) {
        self.shared.hooks.emit(Event::Snapshot { id, png: Err(crate::NOT_YET.into()) });
    }

    pub(crate) fn print_to_pdf(&self, id: u64, _path: &std::path::Path, _margins: [f64; 4]) {
        self.shared.hooks.emit(Event::Printed { id, result: Err(crate::NOT_YET.into()) });
    }

    pub(crate) fn set_always_on_top(&self, on: bool) {
        if let Some(hwnd) = self.hwnd() {
            // SAFETY: value arguments on a live window.
            unsafe { SetWindowPos(hwnd, if on { HWND_TOPMOST } else { HWND_NOTOPMOST }, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
        }
    }

    pub(crate) fn focus(&self) {
        if let Some(hwnd) = self.hwnd() {
            // SAFETY: value calls on a live window.
            unsafe {
                if IsIconic(hwnd) != FALSE {
                    ShowWindow(hwnd, SW_RESTORE);
                }
                SetForegroundWindow(hwnd);
            }
        }
    }

    pub(crate) fn start_drag(&self) {
        let Some(hwnd) = self.hwnd() else { return };
        let mut at = Point::default();
        // SAFETY: a slot for the cursor; then the page's capture is let go
        // and the window is told its title bar was pressed there, which
        // starts Windows' own move loop.
        unsafe {
            GetCursorPos(&mut at);
            ReleaseCapture();
            let lp = ((at.y as u32 & 0xFFFF) << 16 | (at.x as u32 & 0xFFFF)) as isize;
            PostMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION, lp);
        }
    }

    pub(crate) fn scale_factor(&self) -> f64 {
        self.hwnd().map_or(1.0, |h| f64::from(dpi_of(h)) / 96.0)
    }

    pub(crate) fn work_area(&self) -> Option<Area> {
        let hwnd = self.hwnd()?;
        let mut info = MonitorInfo { size: size_of::<MonitorInfo>() as u32, ..MonitorInfo::default() };
        // SAFETY: a live window's monitor and a sized slot for its details.
        if unsafe { GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info) } == FALSE {
            return None;
        }
        let dpi = dpi_of(hwnd);
        let r = info.work;
        Some(Area { x: logical(r.left, dpi), y: logical(r.top, dpi), width: logical(r.right - r.left, dpi), height: logical(r.bottom - r.top, dpi) })
    }
}

fn physical(v: f64, dpi: u32) -> i32 {
    (v * f64::from(dpi) / 96.0).round() as i32
}

fn logical(v: i32, dpi: u32) -> f64 {
    f64::from(v) * 96.0 / f64::from(dpi)
}

/// The client area's size in logical pixels.
fn client_size(hwnd: Hwnd) -> Option<(f64, f64)> {
    let mut r = Rect::default();
    // SAFETY: a slot for the rectangle; a stale handle fails.
    (unsafe { GetClientRect(hwnd, &mut r) } != FALSE).then(|| {
        let dpi = dpi_of(hwnd);
        (logical(r.right - r.left, dpi), logical(r.bottom - r.top, dpi))
    })
}

/// The window's top left corner in logical pixels.
fn window_position(hwnd: Hwnd) -> Option<(f64, f64)> {
    let mut r = Rect::default();
    // SAFETY: a slot for the rectangle; a stale handle fails.
    (unsafe { GetWindowRect(hwnd, &mut r) } != FALSE).then(|| {
        let dpi = dpi_of(hwnd);
        (logical(r.left, dpi), logical(r.top, dpi))
    })
}

impl Drop for View {
    fn drop(&mut self) {
        self.close();
    }
}

/// The environment exists: make the controller, which hosts the page in
/// the window.
fn environment_ready(weak: &Weak<Shared>, start: &Rc<Start>, hr: Hresult, environment: Ptr) {
    let Some(shared) = weak.upgrade() else { return };
    let hwnd = shared.hwnd.get();
    if hwnd == 0 {
        return;
    }
    if hr < 0 || environment.is_null() {
        return shared.fail(hresult_error("WebView2 could not start", hr));
    }
    // SAFETY: WebView2 lends the environment for the call.
    let environment = unsafe { Com::add_ref(environment) };
    // SAFETY: the same live environment, with a reference for the scheme
    // handler.
    *shared.environment.borrow_mut() = Some(unsafe { Com::add_ref(environment.0) });
    let (weak, start) = (weak.clone(), start.clone());
    let incognito = start.incognito;
    let ready = handler::<Hresult, Ptr>(IID_CONTROLLER_COMPLETED, move |hr, controller| controller_ready(&weak, &start, hr, controller));
    let hr = if incognito {
        let Some(environment) = environment.query(&IID_ENVIRONMENT10) else {
            return shared.fail("this WebView2 Runtime cannot browse privately; update it".into());
        };
        // SAFETY: an ICoreWebView2Environment10, a slot for the options,
        // the live window and handler.
        unsafe {
            let t = environment.get::<Environment10>();
            let mut options = null_mut();
            (t.create_controller_options)(environment.0, &mut options);
            let Some(options) = Com::own(options) else {
                return shared.fail("WebView2 could not make controller options".into());
            };
            (options.get::<ControllerOptions>().put_is_in_private_mode_enabled)(options.0, TRUE);
            (t.create_controller_with_options)(environment.0, hwnd, options.0, ready.0)
        }
    } else {
        // SAFETY: an ICoreWebView2Environment, the live window and handler.
        unsafe { (environment.get::<Environment>().create_controller)(environment.0, hwnd, ready.0) }
    };
    if hr < 0 {
        shared.fail(hresult_error("WebView2 could not make its view", hr));
    }
}

/// The controller exists: set the page up, add the scripts, then load.
fn controller_ready(weak: &Weak<Shared>, start: &Rc<Start>, hr: Hresult, controller: Ptr) {
    let Some(shared) = weak.upgrade() else { return };
    if shared.hwnd.get() == 0 {
        // The window closed first; the controller goes with WebView2's
        // reference.
        return;
    }
    if hr < 0 || controller.is_null() {
        return shared.fail(hresult_error("WebView2 could not make its view", hr));
    }
    // SAFETY: WebView2 lends the controller for the call; this keeps it.
    let controller = unsafe { Com::add_ref(controller) };
    if let (Some([r, g, b, a]), Some(c2)) = (shared.background, controller.query(&IID_CONTROLLER2)) {
        // SAFETY: an ICoreWebView2Controller2 and a colour by value, in
        // COREWEBVIEW2_COLOR's order.
        unsafe { (c2.get::<Controller2>().put_default_background_color)(c2.0, [a, r, g, b]) };
    }
    let mut webview = null_mut();
    // SAFETY: an ICoreWebView2Controller and a slot for the webview.
    unsafe { (controller.get::<Controller>().get_core_webview2)(controller.0, &mut webview) };
    // SAFETY: the slot holds a reference of its own, or null.
    let Some(webview) = (unsafe { Com::own(webview) }) else {
        return shared.fail("WebView2 gave no view".into());
    };
    // SAFETY: an ICoreWebView2; every handler is live for its call, and
    // WebView2 keeps its own reference.
    unsafe {
        let t = webview.get::<WebView>();
        let mut settings = null_mut();
        (t.get_settings)(webview.0, &mut settings);
        if let Some(settings) = Com::own(settings) {
            (settings.get::<Settings>().put_are_dev_tools_enabled)(settings.0, Bool::from(start.devtools));
        }
        let mut token = 0i64;
        let navigation = on_navigation(weak.clone());
        (t.add_navigation_starting)(webview.0, navigation.0, &mut token);
        (t.add_frame_navigation_starting)(webview.0, navigation.0, &mut token);
        (t.add_new_window_requested)(webview.0, on_new_window(weak.clone()).0, &mut token);
        (t.add_navigation_completed)(webview.0, on_navigation_completed(weak.clone()).0, &mut token);
        (t.add_process_failed)(webview.0, on_process_failed(weak.clone()).0, &mut token);
        (t.add_web_message_received)(webview.0, on_message(weak.clone()).0, &mut token);
        // The page called window.close().
        let closing = weak.clone();
        let close = handler::<Ptr, Ptr>(IID_WINDOW_CLOSE_REQUESTED, move |_, _| {
            if let Some(shared) = closing.upgrade() {
                shared.hooks.emit(Event::CloseRequested);
            }
        });
        (t.add_window_close_requested)(webview.0, close.0, &mut token);
        // The app's schemes, before anything loads.
        for (origin, _) in &shared.schemes {
            let filter = wide(&format!("{origin}/*"));
            (t.add_web_resource_requested_filter)(webview.0, filter.as_ptr(), WEB_RESOURCE_CONTEXT_ALL);
        }
        if !shared.schemes.is_empty() {
            (t.add_web_resource_requested)(webview.0, on_resource(weak.clone()).0, &mut token);
        }
    }
    *shared.controller.borrow_mut() = Some(controller);
    *shared.webview.borrow_mut() = Some(webview);
    shared.fit();
    // SAFETY: a controller.
    shared.with_controller(|c, t| unsafe {
        (t.move_focus)(c.0, MOVE_FOCUS_PROGRAMMATIC);
    });
    add_scripts_then_load(weak, start, 0);
}

/// Add the scripts one at a time (each is ready only once WebView2 says
/// so), then load the page.
fn add_scripts_then_load(weak: &Weak<Shared>, start: &Rc<Start>, next: usize) {
    let Some(shared) = weak.upgrade() else { return };
    let mut hr = S_OK;
    match start.scripts.get(next) {
        Some(script) => {
            let (weak, start) = (weak.clone(), start.clone());
            let done = handler::<Hresult, Pcwstr>(IID_ADD_SCRIPT_COMPLETED, move |hr, _id| match weak.upgrade() {
                Some(shared) if hr < 0 => shared.fail(hresult_error("WebView2 refused a script", hr)),
                _ => add_scripts_then_load(&weak, &start, next + 1),
            });
            // SAFETY: a webview, a NUL-terminated script WebView2 copies,
            // and a live handler.
            shared.with_webview(|w, t| unsafe {
                hr = (t.add_script_to_execute_on_document_created)(w.0, script.as_ptr(), done.0);
            });
        }
        None => {
            // SAFETY: a webview and a NUL-terminated address.
            shared.with_webview(|w, t| unsafe {
                hr = (t.navigate)(w.0, start.url.as_ptr());
            });
        }
    }
    if hr < 0 {
        shared.fail(hresult_error("WebView2 could not load the page", hr));
    }
}

fn on_navigation(weak: Weak<Shared>) -> Com {
    handler::<Ptr, Ptr>(IID_NAVIGATION_STARTING, move |_sender, args| {
        let Some(shared) = weak.upgrade() else { return };
        // SAFETY: WebView2 lends the event's arguments for the call.
        let t = unsafe { table::<NavigationStartingArgs>(args) };
        // SAFETY: a slot for the address.
        let url = take_string(|out| unsafe { (t.get_uri)(args, out) }).unwrap_or_default();
        if !shared.hooks.navigate(&url) {
            // SAFETY: the same arguments.
            unsafe { (t.put_cancel)(args, TRUE) };
        }
    })
}

fn on_new_window(weak: Weak<Shared>) -> Com {
    handler::<Ptr, Ptr>(IID_NEW_WINDOW_REQUESTED, move |_sender, args| {
        // SAFETY: WebView2 lends the event's arguments for the call.
        let t = unsafe { table::<NewWindowArgs>(args) };
        // Handled, with no window given: window.open returns null.
        // SAFETY: the same arguments.
        unsafe { (t.put_handled)(args, TRUE) };
        if let Some(shared) = weak.upgrade() {
            // SAFETY: a slot for the address.
            let url = take_string(|out| unsafe { (t.get_uri)(args, out) }).unwrap_or_default();
            shared.hooks.new_window(&url);
        }
    })
}

fn on_navigation_completed(weak: Weak<Shared>) -> Com {
    handler::<Ptr, Ptr>(IID_NAVIGATION_COMPLETED, move |sender, args| {
        let Some(shared) = weak.upgrade() else { return };
        let mut success = FALSE;
        // SAFETY: WebView2 lends the event's arguments for the call.
        unsafe { (table::<NavigationCompletedArgs>(args).get_is_success)(args, &mut success) };
        if success != FALSE {
            // SAFETY: the sender is the ICoreWebView2 the event is about.
            let url = take_string(|out| unsafe { (table::<WebView>(sender).get_source)(sender, out) }).unwrap_or_default();
            shared.hooks.emit(Event::Loaded { url });
        }
    })
}

fn on_process_failed(weak: Weak<Shared>) -> Com {
    handler::<Ptr, Ptr>(IID_PROCESS_FAILED, move |_sender, args| {
        let Some(shared) = weak.upgrade() else { return };
        let mut kind = -1;
        // SAFETY: WebView2 lends the event's arguments for the call.
        unsafe { (table::<ProcessFailedArgs>(args).get_process_failed_kind)(args, &mut kind) };
        match kind {
            BROWSER_PROCESS_EXITED => shared.fail("WebView2's browser process exited".into()),
            RENDER_PROCESS_EXITED => shared.fail("the page's process exited".into()),
            // Others (the GPU's, a frame's, a hang) WebView2 recovers from.
            _ => {}
        }
    })
}

fn on_message(weak: Weak<Shared>) -> Com {
    handler::<Ptr, Ptr>(IID_WEB_MESSAGE_RECEIVED, move |_sender, args| {
        let Some(shared) = weak.upgrade() else { return };
        // SAFETY: WebView2 lends the event's arguments for the call.
        let t = unsafe { table::<WebMessageArgs>(args) };
        // SAFETY: slots for the page's address and the message.
        let page = take_string(|out| unsafe { (t.get_source)(args, out) });
        // SAFETY: as above; a message that is not a string fails.
        let text = take_string(|out| unsafe { (t.try_get_web_message_as_string)(args, out) });
        if let (Some(page), Some(text)) = (page, text) {
            shared.hooks.message(&page, &text);
        }
    })
}

fn on_resource(weak: Weak<Shared>) -> Com {
    handler::<Ptr, Ptr>(IID_WEB_RESOURCE_REQUESTED, move |_sender, args| {
        let Some(shared) = weak.upgrade() else { return };
        // SAFETY: WebView2 lends the event's arguments for the call; the
        // request comes with a reference of its own.
        let request = unsafe {
            let mut request = null_mut();
            (table::<WebResourceRequestedArgs>(args).get_request)(args, &mut request);
            Com::own(request)
        };
        let Some(request) = request else { return };
        // SAFETY: an ICoreWebView2WebResourceRequest and slots for strings.
        let (url, method) = unsafe {
            let t = request.get::<WebResourceRequest>();
            (take_string(|out| (t.get_uri)(request.0, out)).unwrap_or_default(), take_string(|out| (t.get_method)(request.0, out)).unwrap_or_default())
        };
        let Some((_, handler)) = shared.schemes.iter().find(|(origin, _)| same_origin(&url, origin)) else { return };
        let call = std::panic::AssertUnwindSafe(|| handler(&Request::new(&method, &url)));
        let response = std::panic::catch_unwind(call).unwrap_or_else(|_| Response::new(500, "text/plain; charset=utf-8", "the app's handler panicked"));
        let mut headers = format!("Content-Type: {}", response.content_type);
        for (name, value) in &response.headers {
            headers.push_str(&format!("\r\n{name}: {value}"));
        }
        let (headers, reason) = (wide(&headers), wide(response.reason()));
        let environment = shared.environment.borrow();
        let Some(environment) = environment.as_ref() else { return };
        let Ok(len) = u32::try_from(response.body.len()) else { return };
        // SAFETY: the bytes are live for the call, which copies them; the
        // stream comes with a reference of its own.
        let Some(stream) = (unsafe { Com::own(SHCreateMemStream(response.body.as_ptr(), len)) }) else { return };
        // SAFETY: an ICoreWebView2Environment, the stream, NUL-terminated
        // strings it copies, and a slot for the response, which comes with a
        // reference of its own; the arguments take theirs.
        unsafe {
            let mut out = null_mut();
            (environment.get::<Environment>().create_web_resource_response)(environment.0, stream.0, i32::from(response.status), reason.as_ptr(), headers.as_ptr(), &mut out);
            if let Some(out) = Com::own(out) {
                (table::<WebResourceRequestedArgs>(args).put_response)(args, out.0);
            }
        }
    })
}

#[test]
fn querying_an_unsupported_interface_keeps_the_handler_live() {
    let handler = handler::<Ptr, Ptr>(IID_WEB_MESSAGE_RECEIVED, |_, _| {});
    assert!(handler.query(&IID_ENVIRONMENT10).is_none());
    let supported = handler.query(&IID_WEB_MESSAGE_RECEIVED).expect("handler interface");
    drop(handler);
    assert!(supported.query(&IID_IUNKNOWN).is_some());
}
