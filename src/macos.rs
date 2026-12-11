//! macOS: WKWebView in an NSWindow.
//!
//! WebKit.framework is loaded when the first webview opens; the rest is the
//! Objective-C runtime, called the way wisp's own macOS backend calls it
//! (`objc_msgSend` cast to each method's C signature). AppKit and WebKit
//! run on the main thread, which wisp's loop drives: it hands AppKit its
//! events, and the run loop serves WebKit while it waits. One object of a
//! class made here is the window's, the view's and the page's delegate.

use crate::scheme::{Handler as SchemeHandler, Request, Response};
use crate::{Area, Event, Hooks, WebviewOptions, bridge_script, init_script};
use std::cell::{Cell, RefCell};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io;
use std::ptr::null_mut;
use std::rc::{Rc, Weak};
use std::sync::OnceLock;

type Id = *mut c_void;
type Sel = *const c_void;
const NIL: Id = null_mut();

/// `BOOL`: `bool` on arm64 and `signed char` on x86_64, one byte holding 0
/// or 1 on both, so carried as `i8`.
type Bool = i8;
const YES: Bool = 1;
const NO: Bool = 0;
#[cfg(target_arch = "aarch64")]
const BOOL_ENC: &str = "B";
#[cfg(not(target_arch = "aarch64"))]
const BOOL_ENC: &str = "c";

const UTF8_ENCODING: usize = 4;
const RTLD_NOW: c_int = 0x2;
// NSWindowStyleMask: titled, closable, miniaturizable, resizable.
const WINDOW_STYLE: usize = 1 | 2 | 4 | 8;
const BACKING_BUFFERED: usize = 2;
const INJECT_AT_DOCUMENT_START: isize = 0;
const POLICY_CANCEL: isize = 0;
const POLICY_ALLOW: isize = 1;
const MODAL_RESPONSE_OK: isize = 1;
const STYLE_FULLSCREEN: usize = 1 << 14;
const STYLE_FULL_SIZE_CONTENT: usize = 1 << 15;
const COLLECTION_FULLSCREEN_PRIMARY: usize = 1 << 7;
const TITLE_HIDDEN: isize = 1;
const FLOATING_LEVEL: isize = 3;
const NORMAL_LEVEL: isize = 0;
const EVENT_LEFT_UP: usize = 2;
const MASK_LEFT_UP_OR_DRAGGED: u64 = (1 << 2) | (1 << 6);

#[repr(C)]
#[derive(Clone, Copy)]
struct NSPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NSSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NSRect {
    origin: NSPoint,
    size: NSSize,
}

/// The start of a block (the ABI's `Block_layout`) that takes an `A`:
/// enough to call one.
#[repr(C)]
struct Block<A> {
    isa: *const c_void,
    flags: c_int,
    reserved: c_int,
    invoke: unsafe extern "C" fn(*mut Block<A>, A),
}

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn objc_getProtocol(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Sel;
    fn objc_msgSend();
    fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra: usize) -> Id;
    fn objc_registerClassPair(cls: Id);
    fn class_addMethod(cls: Id, name: Sel, imp: *const c_void, types: *const c_char) -> Bool;
    fn class_addProtocol(cls: Id, protocol: Id) -> Bool;
}

// An NSRect comes back through memory on x86_64, where the runtime's
// `objc_msgSend_stret` returns it; Rust's C ABI passes the hidden return
// pointer as that function expects.
#[cfg(target_arch = "x86_64")]
#[link(name = "objc")]
unsafe extern "C" {
    fn objc_msgSend_stret();
}

/// `[recv name]` for a method that returns an NSRect.
///
/// # Safety
/// `recv` is a live object whose method `name` takes nothing and returns an
/// NSRect.
unsafe fn rect(recv: Id, name: &CStr) -> NSRect {
    #[cfg(target_arch = "x86_64")]
    let imp = objc_msgSend_stret as unsafe extern "C" fn();
    #[cfg(not(target_arch = "x86_64"))]
    let imp = objc_msgSend as unsafe extern "C" fn();
    // SAFETY: as the caller vouches; see above for the entry point.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> NSRect = std::mem::transmute_copy(&imp);
        f(recv, sel(name))
    }
}

#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {}
#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

unsafe extern "C" {
    fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
}

fn class(name: &CStr) -> Id {
    // SAFETY: a NUL-terminated name the runtime only reads.
    unsafe { objc_getClass(name.as_ptr()) }
}

fn sel(name: &CStr) -> Sel {
    // SAFETY: a NUL-terminated name the runtime copies.
    unsafe { sel_registerName(name.as_ptr()) }
}

/// Arguments of a message, as a tuple.
trait Args {
    /// # Safety
    /// The method's real parameter and return types are these and `R`.
    unsafe fn send<R>(self, recv: Id, sel: Sel) -> R;
}

macro_rules! args {
    ($($t:ident $v:ident),*) => {
        impl<$($t),*> Args for ($($t,)*) {
            unsafe fn send<R>(self, recv: Id, sel: Sel) -> R {
                let ($($v,)*) = self;
                // SAFETY: as the caller vouches, the method takes these
                // arguments and returns `R` (never a structure, so plain
                // `objc_msgSend` serves on x86_64 too).
                unsafe {
                    let imp = objc_msgSend as unsafe extern "C" fn();
                    let f: unsafe extern "C" fn(Id, Sel $(, $t)*) -> R = std::mem::transmute_copy(&imp);
                    f(recv, sel $(, $v)*)
                }
            }
        }
    };
}
args!();
args!(A a);
args!(A a, B b);
args!(A a, B b, C c);
args!(A a, B b, C c, D d);

/// Send a message: `msg::<R>(obj, c"selector:", (args,))`.
///
/// # Safety
/// `recv` is nil or a live object that answers `name` with exactly these
/// argument types and return type `R`.
unsafe fn msg<A: Args, R>(recv: Id, name: &CStr, args: A) -> R {
    // SAFETY: as the caller vouches.
    unsafe { args.send(recv, sel(name)) }
}

macro_rules! send {
    ($obj:expr, $sel:literal $(, $arg:expr)* $(,)?) => {
        msg($obj, $sel, ($($arg,)*))
    };
}

macro_rules! call {
    ($obj:expr, $sel:literal $(, $arg:expr)* $(,)?) => {{
        let () = msg($obj, $sel, ($($arg,)*));
    }};
}

/// The height of the primary screen, which macOS's desktop coordinates
/// (origin at its bottom left, y up) turn on.
fn primary_height() -> f64 {
    // SAFETY: NSScreen's class methods; the first screen is the primary,
    // and an empty list answers nil, whose frame is zero.
    unsafe {
        let screens: Id = send!(class(c"NSScreen"), c"screens");
        let count: usize = send!(screens, c"count");
        if count == 0 {
            return 0.0;
        }
        let first: Id = send!(screens, c"objectAtIndex:", 0usize);
        rect(first, c"frame").size.height
    }
}

/// A rectangle in macOS's desktop coordinates as one from the top left.
fn top_left(r: NSRect) -> Area {
    Area { x: r.origin.x, y: primary_height() - (r.origin.y + r.size.height), width: r.size.width, height: r.size.height }
}

/// An autorelease pool for the time it lives.
struct Pool(Id);

impl Pool {
    fn new() -> Pool {
        // SAFETY: NSAutoreleasePool's alloc and init take nothing.
        Pool(unsafe { send!(send!(class(c"NSAutoreleasePool"), c"alloc"), c"init") })
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        // SAFETY: the pool made in `new`, drained once on its thread.
        unsafe { call!(self.0, c"drain") }
    }
}

/// An autoreleased `NSString` for `s`.
fn ns_string(s: &str) -> Id {
    // SAFETY: valid UTF-8 that lives for the call, which copies it;
    // autorelease balances alloc.
    unsafe {
        let o: Id = send!(class(c"NSString"), c"alloc");
        let o: Id = send!(o, c"initWithBytes:length:encoding:", s.as_ptr() as *const c_void, s.len(), UTF8_ENCODING);
        send!(o, c"autorelease")
    }
}

/// The text of an `NSString`; empty for nil.
fn rust_string(o: Id) -> String {
    if o.is_null() {
        return String::new();
    }
    // SAFETY: a live string; `UTF8String` lives as long as the current
    // pool, and is copied at once.
    unsafe {
        let p: *const c_char = send!(o, c"UTF8String");
        if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
    }
}

/// `[[url absoluteString]]` as text, for an `NSURL` or nil.
fn url_string(url: Id) -> String {
    // SAFETY: nil answers nil; an NSURL answers absoluteString.
    rust_string(unsafe { send!(url, c"absoluteString") })
}

/// WebKit.framework, loaded once.
fn load_webkit() -> io::Result<()> {
    static LOADED: OnceLock<bool> = OnceLock::new();
    // SAFETY: a NUL-terminated path; loading registers WebKit's classes.
    let ok = *LOADED.get_or_init(|| !unsafe { dlopen(c"/System/Library/Frameworks/WebKit.framework/WebKit".as_ptr(), RTLD_NOW) }.is_null());
    if ok { Ok(()) } else { Err(io::Error::new(io::ErrorKind::NotFound, "could not load WebKit.framework")) }
}

/// The delegate class, made once per process.
fn delegate_class() -> Id {
    static CLASS: OnceLock<usize> = OnceLock::new();
    *CLASS.get_or_init(|| {
        // SAFETY: a new class under NSObject, built and registered here;
        // every method's function has the signature its selector is called
        // with, which `types` spells.
        unsafe {
            let cls = objc_allocateClassPair(class(c"NSObject"), c"WispWebviewDelegate".as_ptr(), 0);
            let add = |name: &CStr, imp: *const c_void, types: &str| {
                let types: &'static CStr = Box::leak(CString::new(types).expect("no NUL").into_boxed_c_str());
                class_addMethod(cls, sel(name), imp, types.as_ptr());
            };
            add(c"webView:decidePolicyForNavigationAction:decisionHandler:", decide_policy as *const c_void, "v@:@@@?");
            add(c"webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:", create_web_view as *const c_void, "@@:@@@@");
            add(c"webView:didFinishNavigation:", did_finish as *const c_void, "v@:@@");
            add(c"webViewWebContentProcessDidTerminate:", process_terminated as *const c_void, "v@:@");
            add(c"webViewDidClose:", view_did_close as *const c_void, "v@:@");
            add(c"userContentController:didReceiveScriptMessage:", did_receive_message as *const c_void, "v@:@@");
            add(c"windowShouldClose:", window_should_close as *const c_void, &format!("{BOOL_ENC}@:@"));
            add(c"windowWillClose:", window_will_close as *const c_void, "v@:@");
            add(c"windowDidMove:", window_did_move as *const c_void, "v@:@");
            add(c"windowDidResize:", window_did_resize as *const c_void, "v@:@");
            add(c"webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:", run_open_panel as *const c_void, "v@:@@@@?");
            for name in [c"WKNavigationDelegate", c"WKUIDelegate", c"WKScriptMessageHandler", c"NSWindowDelegate"] {
                let p = objc_getProtocol(name.as_ptr());
                if !p.is_null() {
                    class_addProtocol(cls, p);
                }
            }
            objc_registerClassPair(cls);
            cls as usize
        }
    }) as Id
}

/// The class of the objects that answer the app's schemes, made once per
/// process.
fn scheme_class() -> Id {
    static CLASS: OnceLock<usize> = OnceLock::new();
    *CLASS.get_or_init(|| {
        // SAFETY: as for the delegate class.
        unsafe {
            let cls = objc_allocateClassPair(class(c"NSObject"), c"WispWebviewSchemeHandler".as_ptr(), 0);
            class_addMethod(cls, sel(c"webView:startURLSchemeTask:"), start_scheme_task as *const c_void, c"v@:@@".as_ptr());
            class_addMethod(cls, sel(c"webView:stopURLSchemeTask:"), stop_scheme_task as *const c_void, c"v@:@@".as_ptr());
            let p = objc_getProtocol(c"WKURLSchemeHandler".as_ptr());
            if !p.is_null() {
                class_addProtocol(cls, p);
            }
            objc_registerClassPair(cls);
            cls as usize
        }
    }) as Id
}

thread_local! {
    /// The app's scheme handlers, by the object that answers for each.
    static SCHEMES: RefCell<Vec<(usize, SchemeHandler)>> = const { RefCell::new(Vec::new()) };
}

/// What the delegate methods of one webview reach.
struct Shared {
    hooks: Hooks,
    /// Nil once the window has closed.
    window: Cell<Id>,
    view: Cell<Id>,
    delegate: Id,
    /// The objects answering the app's schemes, forgotten on close.
    schemes: Vec<usize>,
}

thread_local! {
    /// The webviews of the main thread, by their delegate.
    static VIEWS: RefCell<Vec<(usize, Weak<Shared>)>> = const { RefCell::new(Vec::new()) };
}

fn shared_of(delegate: Id) -> Option<Rc<Shared>> {
    VIEWS.with_borrow(|v| v.iter().find(|(d, _)| *d == delegate as usize).and_then(|(_, s)| s.upgrade()))
}

impl Shared {
    /// The page area's size.
    fn size(&self) -> Option<(f64, f64)> {
        let window = self.window.get();
        if window.is_null() {
            return None;
        }
        let _pool = Pool::new();
        // SAFETY: a live window's content view.
        let r = unsafe { rect(send!(window, c"contentView"), c"frame") };
        Some((r.size.width, r.size.height))
    }

    /// The window's top left corner.
    fn position(&self) -> Option<(f64, f64)> {
        let window = self.window.get();
        if window.is_null() {
            return None;
        }
        let _pool = Pool::new();
        // SAFETY: a live window.
        let a = top_left(unsafe { rect(window, c"frame") });
        Some((a.x, a.y))
    }

    /// The window has closed: let go of everything and tell the app.
    fn closed(&self) {
        let window = self.window.replace(NIL);
        if window.is_null() {
            return;
        }
        let view = self.view.replace(NIL);
        // SAFETY: the window, view and delegate made in `open`, each owned
        // (+1) until here and autoreleased once; the delegates are cleared
        // first so nothing calls into an object on its way out.
        unsafe {
            call!(window, c"setDelegate:", NIL);
            call!(view, c"setNavigationDelegate:", NIL);
            call!(view, c"setUIDelegate:", NIL);
            let configuration: Id = send!(view, c"configuration");
            let content: Id = send!(configuration, c"userContentController");
            call!(content, c"removeScriptMessageHandlerForName:", ns_string("wisp"));
            let _: Id = send!(view, c"autorelease");
            let _: Id = send!(window, c"autorelease");
            VIEWS.with_borrow_mut(|v| v.retain(|(d, s)| *d != self.delegate as usize && s.strong_count() > 0));
            SCHEMES.with_borrow_mut(|s| s.retain(|(o, _)| !self.schemes.contains(o)));
            let _: Id = send!(self.delegate, c"autorelease");
        }
        self.hooks.emit(Event::Closed);
    }
}

pub(crate) struct View {
    shared: Rc<Shared>,
}

impl View {
    pub(crate) fn open(options: &WebviewOptions, hooks: Hooks) -> io::Result<View> {
        let _pool = Pool::new();
        // SAFETY: isMainThread is a class method returning BOOL.
        let main: Bool = unsafe { send!(class(c"NSThread"), c"isMainThread") };
        if main == NO {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "a webview opens on the main thread"));
        }
        load_webkit()?;
        // SAFETY: on the main thread, with a pool. Every method is sent
        // with its own signature. The window, view and delegate are owned
        // (+1) until `Shared::closed`; everything else is autoreleased or
        // released once it has been handed on.
        unsafe {
            let url: Id = send!(class(c"NSURL"), c"URLWithString:", ns_string(&options.url));
            if url.is_null() {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "not an address"));
            }
            let delegate: Id = send!(delegate_class(), c"new");
            let configuration: Id = send!(class(c"WKWebViewConfiguration"), c"new");
            if options.incognito {
                let store: Id = send!(class(c"WKWebsiteDataStore"), c"nonPersistentDataStore");
                call!(configuration, c"setWebsiteDataStore:", store);
            }
            // The app's schemes: the configuration keeps each answering
            // object, and the view keeps the configuration.
            let mut schemes = Vec::new();
            for scheme in &options.schemes {
                let answer: Id = send!(scheme_class(), c"new");
                SCHEMES.with_borrow_mut(|s| s.push((answer as usize, scheme.handler.clone())));
                schemes.push(answer as usize);
                call!(configuration, c"setURLSchemeHandler:forURLScheme:", answer, ns_string(&scheme.name));
                call!(answer, c"release");
            }
            let content: Id = send!(configuration, c"userContentController");
            call!(content, c"addScriptMessageHandler:name:", delegate, ns_string("wisp"));
            let mut scripts = vec![bridge_script("window.webkit.messageHandlers.wisp.postMessage(text)")];
            scripts.extend(options.init_script.as_deref().map(init_script));
            for source in &scripts {
                let script: Id = send!(class(c"WKUserScript"), c"alloc");
                let script: Id = send!(script, c"initWithSource:injectionTime:forMainFrameOnly:", ns_string(source), INJECT_AT_DOCUMENT_START, YES);
                call!(content, c"addUserScript:", script);
                call!(script, c"release");
            }

            let rect = NSRect { origin: NSPoint { x: 0.0, y: 0.0 }, size: NSSize { width: options.size.0, height: options.size.1 } };
            let view: Id = send!(class(c"WKWebView"), c"alloc");
            let view: Id = send!(view, c"initWithFrame:configuration:", rect, configuration);
            call!(configuration, c"release");
            if options.devtools {
                // Public from macOS 13.3; earlier, the tools stay off.
                let can: Bool = send!(view, c"respondsToSelector:", sel(c"setInspectable:"));
                if can != NO {
                    call!(view, c"setInspectable:", YES);
                }
            }
            call!(view, c"setNavigationDelegate:", delegate);
            call!(view, c"setUIDelegate:", delegate);

            let style = if options.decorations { WINDOW_STYLE } else { WINDOW_STYLE | STYLE_FULL_SIZE_CONTENT };
            let window: Id = send!(class(c"NSWindow"), c"alloc");
            let window: Id = send!(window, c"initWithContentRect:styleMask:backing:defer:", rect, style, BACKING_BUFFERED, NO);
            call!(window, c"setReleasedWhenClosed:", NO);
            call!(window, c"setTitle:", ns_string(&options.title));
            call!(window, c"setContentView:", view);
            call!(window, c"setCollectionBehavior:", COLLECTION_FULLSCREEN_PRIMARY);
            if !options.decorations {
                // Still titled, so it can take the keyboard, but the page
                // fills it and no title bar or buttons show.
                call!(window, c"setTitlebarAppearsTransparent:", YES);
                call!(window, c"setTitleVisibility:", TITLE_HIDDEN);
                for button in 0usize..3 {
                    let b: Id = send!(window, c"standardWindowButton:", button);
                    call!(b, c"setHidden:", YES);
                }
            }
            if options.always_on_top {
                call!(window, c"setLevel:", FLOATING_LEVEL);
            }
            if let Some([r, g, b, a]) = options.background {
                let c = |v: u8| f64::from(v) / 255.0;
                let colour: Id = send!(class(c"NSColor"), c"colorWithSRGBRed:green:blue:alpha:", c(r), c(g), c(b), c(a));
                call!(window, c"setBackgroundColor:", colour);
                // The page is see-through until it paints, so the colour shows.
                let no: Id = send!(class(c"NSNumber"), c"numberWithBool:", NO);
                call!(view, c"setValue:forKey:", no, ns_string("drawsBackground"));
                let can: Bool = send!(view, c"respondsToSelector:", sel(c"setUnderPageBackgroundColor:"));
                if can != NO {
                    call!(view, c"setUnderPageBackgroundColor:", colour);
                }
            }
            if let Some((w, h)) = options.min_size {
                call!(window, c"setContentMinSize:", NSSize { width: w, height: h });
            }

            let shared = Rc::new(Shared { hooks, window: Cell::new(window), view: Cell::new(view), delegate, schemes });
            VIEWS.with_borrow_mut(|v| v.push((delegate as usize, Rc::downgrade(&shared))));
            call!(window, c"setDelegate:", delegate);
            match options.position {
                Some((x, y)) => call!(window, c"setFrameTopLeftPoint:", NSPoint { x, y: primary_height() - y }),
                None => call!(window, c"center"),
            }
            call!(window, c"makeKeyAndOrderFront:", NIL);
            let request: Id = send!(class(c"NSURLRequest"), c"requestWithURL:", url);
            let _: Id = send!(view, c"loadRequest:", request);
            Ok(View { shared })
        }
    }

    pub(crate) fn eval(&self, script: &str) {
        let view = self.shared.view.get();
        if view.is_null() {
            return;
        }
        let _pool = Pool::new();
        // SAFETY: a live view and a string it copies; with no completion
        // handler the result is dropped.
        unsafe { call!(view, c"evaluateJavaScript:completionHandler:", ns_string(script), NIL) };
    }

    pub(crate) fn request_close(&self) {
        let window = self.shared.window.get();
        if !window.is_null() {
            let _pool = Pool::new();
            // SAFETY: a live window; this asks its delegate, as the close
            // button does.
            unsafe { call!(window, c"performClose:", NIL) };
        }
    }

    pub(crate) fn close(&mut self) {
        let window = self.shared.window.get();
        if !window.is_null() {
            let _pool = Pool::new();
            // SAFETY: a live window; closing calls windowWillClose:, which
            // lets everything go.
            unsafe { call!(window, c"close") };
        }
    }

    pub(crate) fn set_title(&self, title: &str) {
        let window = self.shared.window.get();
        if !window.is_null() {
            let _pool = Pool::new();
            // SAFETY: a live window and a string it copies.
            unsafe { call!(window, c"setTitle:", ns_string(title)) };
        }
    }

    /// Run `f` with the live window in a pool, if it is still open.
    fn with_window<R>(&self, f: impl FnOnce(Id) -> R) -> Option<R> {
        let window = self.shared.window.get();
        if window.is_null() {
            return None;
        }
        let _pool = Pool::new();
        Some(f(window))
    }

    pub(crate) fn size(&self) -> Option<(f64, f64)> {
        self.shared.size()
    }

    pub(crate) fn set_size(&self, width: f64, height: f64) {
        // SAFETY: a live window; setContentSize: takes an NSSize.
        self.with_window(|w| unsafe { call!(w, c"setContentSize:", NSSize { width, height }) });
    }

    pub(crate) fn position(&self) -> Option<(f64, f64)> {
        self.shared.position()
    }

    pub(crate) fn set_position(&self, x: f64, y: f64) {
        let top = primary_height() - y;
        // SAFETY: a live window; the point is in desktop coordinates.
        self.with_window(|w| unsafe { call!(w, c"setFrameTopLeftPoint:", NSPoint { x, y: top }) });
    }

    pub(crate) fn set_min_size(&self, width: f64, height: f64) {
        // SAFETY: a live window and an NSSize.
        self.with_window(|w| unsafe { call!(w, c"setContentMinSize:", NSSize { width, height }) });
    }

    pub(crate) fn set_fullscreen(&self, on: bool) {
        if self.is_fullscreen() != on {
            // SAFETY: a live window; this toggles, so it is sent only to change.
            self.with_window(|w| unsafe { call!(w, c"toggleFullScreen:", NIL) });
        }
    }

    pub(crate) fn is_fullscreen(&self) -> bool {
        // SAFETY: a live window's style mask.
        self.with_window(|w| unsafe { send!(w, c"styleMask") }).is_some_and(|mask: usize| mask & STYLE_FULLSCREEN != 0)
    }

    pub(crate) fn set_maximized(&self, on: bool) {
        if self.is_maximized() != on {
            // SAFETY: a live window; zoom: toggles, so it is sent only to change.
            self.with_window(|w| unsafe { call!(w, c"zoom:", NIL) });
        }
    }

    pub(crate) fn is_maximized(&self) -> bool {
        // SAFETY: a live window.
        self.with_window(|w| unsafe { send!(w, c"isZoomed") }).is_some_and(|z: Bool| z != NO)
    }

    pub(crate) fn minimize(&self) {
        // SAFETY: a live window.
        self.with_window(|w| unsafe { call!(w, c"miniaturize:", NIL) });
    }

    pub(crate) fn is_minimized(&self) -> bool {
        // SAFETY: a live window.
        self.with_window(|w| unsafe { send!(w, c"isMiniaturized") }).is_some_and(|m: Bool| m != NO)
    }

    pub(crate) fn snapshot(&self, id: u64) {
        self.shared.hooks.emit(Event::Snapshot { id, png: Err(crate::NOT_YET.into()) });
    }

    pub(crate) fn print_to_pdf(&self, id: u64, _path: &std::path::Path, _margins: [f64; 4]) {
        self.shared.hooks.emit(Event::Printed { id, result: Err(crate::NOT_YET.into()) });
    }

    pub(crate) fn set_always_on_top(&self, on: bool) {
        // SAFETY: a live window and a window level.
        self.with_window(|w| unsafe { call!(w, c"setLevel:", if on { FLOATING_LEVEL } else { NORMAL_LEVEL }) });
    }

    pub(crate) fn focus(&self) {
        // SAFETY: a live window and the shared application.
        self.with_window(|w| unsafe {
            call!(w, c"deminiaturize:", NIL);
            call!(w, c"makeKeyAndOrderFront:", NIL);
            let app: Id = send!(class(c"NSApplication"), c"sharedApplication");
            call!(app, c"activateIgnoringOtherApps:", YES);
        });
    }

    /// The page's mouse-down has already gone to WebKit, so there is no
    /// event to start AppKit's own drag from: follow the pointer here until
    /// the button comes up, as a title bar would.
    pub(crate) fn start_drag(&self) {
        // SAFETY: on the main thread with a live window. The events taken
        // are the drag's own, from the app's queue; every object is
        // autoreleased into the pool.
        self.with_window(|w| unsafe {
            let buttons: usize = send!(class(c"NSEvent"), c"pressedMouseButtons");
            if buttons & 1 == 0 {
                return;
            }
            let start: NSPoint = send!(class(c"NSEvent"), c"mouseLocation");
            let origin = rect(w, c"frame").origin;
            let app: Id = send!(class(c"NSApplication"), c"sharedApplication");
            let until: Id = send!(class(c"NSDate"), c"distantFuture");
            let mode = ns_string("NSEventTrackingRunLoopMode");
            loop {
                let event: Id = send!(app, c"nextEventMatchingMask:untilDate:inMode:dequeue:", MASK_LEFT_UP_OR_DRAGGED, until, mode, YES);
                if event.is_null() {
                    break;
                }
                let at: NSPoint = send!(class(c"NSEvent"), c"mouseLocation");
                call!(w, c"setFrameOrigin:", NSPoint { x: origin.x + at.x - start.x, y: origin.y + at.y - start.y });
                let kind: usize = send!(event, c"type");
                if kind == EVENT_LEFT_UP {
                    break;
                }
            }
        });
    }

    pub(crate) fn scale_factor(&self) -> f64 {
        // SAFETY: a live window.
        self.with_window(|w| unsafe { send!(w, c"backingScaleFactor") }).unwrap_or(1.0)
    }

    pub(crate) fn work_area(&self) -> Option<Area> {
        // SAFETY: a live window's screen, nil when off every screen.
        self.with_window(|w| unsafe {
            let screen: Id = send!(w, c"screen");
            (!screen.is_null()).then(|| top_left(rect(screen, c"visibleFrame")))
        })
        .flatten()
    }
}

impl Drop for View {
    fn drop(&mut self) {
        self.close();
    }
}

// The delegate's methods. WebKit and AppKit call them on the main thread
// with live arguments.

extern "C" fn decide_policy(this: Id, _: Sel, _view: Id, action: Id, handler: *mut Block<isize>) {
    let mut policy = POLICY_CANCEL;
    if let Some(shared) = shared_of(this) {
        // SAFETY: a WKNavigationAction; nil answers nil throughout.
        let (url, target) = unsafe {
            let request: Id = send!(action, c"request");
            let target: Id = send!(action, c"targetFrame");
            (url_string(send!(request, c"URL")), target)
        };
        if target.is_null() {
            // For a new window: refused, as every one is.
            shared.hooks.new_window(&url);
        } else if shared.hooks.navigate(&url) {
            policy = POLICY_ALLOW;
        }
    }
    // SAFETY: WebKit's decision handler, a block taking the policy, called
    // once.
    unsafe { ((*handler).invoke)(handler, policy) };
}

extern "C" fn create_web_view(this: Id, _: Sel, _view: Id, _configuration: Id, action: Id, _features: Id) -> Id {
    if let Some(shared) = shared_of(this) {
        // SAFETY: a WKNavigationAction.
        let url = unsafe {
            let request: Id = send!(action, c"request");
            url_string(send!(request, c"URL"))
        };
        shared.hooks.new_window(&url);
    }
    NIL
}

extern "C" fn did_finish(this: Id, _: Sel, view: Id, _navigation: Id) {
    if let Some(shared) = shared_of(this) {
        // SAFETY: the WKWebView whose load finished.
        let url = url_string(unsafe { send!(view, c"URL") });
        shared.hooks.emit(Event::Loaded { url });
    }
}

extern "C" fn process_terminated(this: Id, _: Sel, _view: Id) {
    if let Some(shared) = shared_of(this) {
        shared.hooks.emit(Event::Failed("the page's process exited".into()));
    }
}

extern "C" fn did_receive_message(this: Id, _: Sel, _content: Id, message: Id) {
    let Some(shared) = shared_of(this) else { return };
    let view = shared.view.get();
    // SAFETY: a WKScriptMessage; its body is whatever the page sent, so its
    // class is checked before it is read as a string.
    let (main, text) = unsafe {
        let frame: Id = send!(message, c"frameInfo");
        let main: Bool = send!(frame, c"isMainFrame");
        let body: Id = send!(message, c"body");
        let is_string: Bool = send!(body, c"isKindOfClass:", class(c"NSString"));
        (main != NO, (is_string != NO).then(|| rust_string(body)))
    };
    if let (true, Some(text), false) = (main, text, view.is_null()) {
        // SAFETY: the live view.
        let page = url_string(unsafe { send!(view, c"URL") });
        shared.hooks.message(&page, &text);
    }
}

extern "C" fn window_should_close(this: Id, _: Sel, _window: Id) -> Bool {
    if let Some(shared) = shared_of(this) {
        shared.hooks.emit(Event::CloseRequested);
    }
    NO
}

extern "C" fn window_will_close(this: Id, _: Sel, _notification: Id) {
    if let Some(shared) = shared_of(this) {
        shared.closed();
    }
}

/// A file input asked for files: WebKit shows no panel itself, so this
/// shows the open panel, modal, as the page's input asks (several files,
/// folders), and gives WebKit what was chosen, or nil when cancelled.
extern "C" fn run_open_panel(_this: Id, _: Sel, view: Id, parameters: Id, _frame: Id, handler: *mut Block<Id>) {
    let _pool = Pool::new();
    // SAFETY: WKOpenPanelParameters answers both properties (folders from
    // macOS 10.13.4, so asked first); NSOpenPanel's methods take and return
    // these types; the URLs are autoreleased into the pool, which outlives
    // the handler's call.
    let urls: Id = unsafe {
        let panel: Id = send!(class(c"NSOpenPanel"), c"openPanel");
        call!(panel, c"setCanChooseFiles:", YES);
        let multiple: Bool = send!(parameters, c"allowsMultipleSelection");
        call!(panel, c"setAllowsMultipleSelection:", multiple);
        let can: Bool = send!(parameters, c"respondsToSelector:", sel(c"allowsDirectories"));
        let folders: Bool = if can != NO { send!(parameters, c"allowsDirectories") } else { NO };
        call!(panel, c"setCanChooseDirectories:", folders);
        let answer: isize = send!(panel, c"runModal");
        // Give the page's window the keyboard back, so the next click is
        // the page's and not spent on making the window key again.
        let window: Id = send!(view, c"window");
        call!(window, c"makeKeyAndOrderFront:", NIL);
        if answer == MODAL_RESPONSE_OK { send!(panel, c"URLs") } else { NIL }
    };
    // SAFETY: WebKit's completion handler, a block taking an NSArray of
    // NSURL or nil, called once.
    unsafe { ((*handler).invoke)(handler, urls) };
}

extern "C" fn start_scheme_task(this: Id, _: Sel, _view: Id, task: Id) {
    let Some(handler) = SCHEMES.with_borrow(|s| s.iter().find(|(o, _)| *o == this as usize).map(|(_, h)| h.clone())) else { return };
    let _pool = Pool::new();
    // SAFETY: a live WKURLSchemeTask, answered once here: a response, its
    // data, then the end. Every object made is autoreleased into the pool
    // or released after use.
    unsafe {
        let request: Id = send!(task, c"request");
        let url: Id = send!(request, c"URL");
        let method = rust_string(send!(request, c"HTTPMethod"));
        let call = std::panic::AssertUnwindSafe(|| handler(&Request::new(&method, &url_string(url))));
        let response = std::panic::catch_unwind(call).unwrap_or_else(|_| Response::new(500, "text/plain; charset=utf-8", "the app's handler panicked"));
        let fields: Id = send!(class(c"NSMutableDictionary"), c"dictionary");
        call!(fields, c"setObject:forKey:", ns_string(&response.content_type), ns_string("Content-Type"));
        call!(fields, c"setObject:forKey:", ns_string(&response.body.len().to_string()), ns_string("Content-Length"));
        for (name, value) in &response.headers {
            call!(fields, c"setObject:forKey:", ns_string(value), ns_string(name));
        }
        let reply: Id = send!(class(c"NSHTTPURLResponse"), c"alloc");
        let reply: Id = send!(reply, c"initWithURL:statusCode:HTTPVersion:headerFields:", url, response.status as isize, ns_string("HTTP/1.1"), fields);
        call!(task, c"didReceiveResponse:", reply);
        call!(reply, c"release");
        let data: Id = send!(class(c"NSData"), c"dataWithBytes:length:", response.body.as_ptr() as *const c_void, response.body.len());
        call!(task, c"didReceiveData:", data);
        call!(task, c"didFinish");
    }
}

/// Every task is finished when it starts, so there is nothing to stop.
extern "C" fn stop_scheme_task(_this: Id, _: Sel, _view: Id, _task: Id) {}

extern "C" fn window_did_move(this: Id, _: Sel, _notification: Id) {
    if let Some(shared) = shared_of(this)
        && let Some((x, y)) = shared.position()
    {
        shared.hooks.emit(Event::Moved { x, y });
    }
}

extern "C" fn window_did_resize(this: Id, _: Sel, _notification: Id) {
    if let Some(shared) = shared_of(this)
        && let Some((width, height)) = shared.size()
    {
        shared.hooks.emit(Event::Resized { width, height });
    }
}

/// The page called window.close().
extern "C" fn view_did_close(this: Id, _: Sel, _view: Id) {
    if let Some(shared) = shared_of(this) {
        shared.hooks.emit(Event::CloseRequested);
    }
}
