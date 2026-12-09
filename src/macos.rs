//! macOS: WKWebView in an NSWindow.
//!
//! WebKit.framework is loaded when the first webview opens; the rest is the
//! Objective-C runtime, called the way wisp's own macOS backend calls it
//! (`objc_msgSend` cast to each method's C signature). AppKit and WebKit
//! run on the main thread, which wisp's loop drives: it hands AppKit its
//! events, and the run loop serves WebKit while it waits. One object of a
//! class made here is the window's, the view's and the page's delegate.

use crate::{Event, Hooks, WebviewOptions, bridge_script, init_script};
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

/// The start of a block (the ABI's `Block_layout`): enough to call one.
#[repr(C)]
struct Block {
    isa: *const c_void,
    flags: c_int,
    reserved: c_int,
    invoke: unsafe extern "C" fn(*mut Block, isize),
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
            add(c"userContentController:didReceiveScriptMessage:", did_receive_message as *const c_void, "v@:@@");
            add(c"windowShouldClose:", window_should_close as *const c_void, &format!("{BOOL_ENC}@:@"));
            add(c"windowWillClose:", window_will_close as *const c_void, "v@:@");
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

/// What the delegate methods of one webview reach.
struct Shared {
    hooks: Hooks,
    /// Nil once the window has closed.
    window: Cell<Id>,
    view: Cell<Id>,
    delegate: Id,
}

thread_local! {
    /// The webviews of the main thread, by their delegate.
    static VIEWS: RefCell<Vec<(usize, Weak<Shared>)>> = const { RefCell::new(Vec::new()) };
}

fn shared_of(delegate: Id) -> Option<Rc<Shared>> {
    VIEWS.with_borrow(|v| v.iter().find(|(d, _)| *d == delegate as usize).and_then(|(_, s)| s.upgrade()))
}

impl Shared {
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

            let window: Id = send!(class(c"NSWindow"), c"alloc");
            let window: Id = send!(window, c"initWithContentRect:styleMask:backing:defer:", rect, WINDOW_STYLE, BACKING_BUFFERED, NO);
            call!(window, c"setReleasedWhenClosed:", NO);
            call!(window, c"setTitle:", ns_string(&options.title));
            call!(window, c"setContentView:", view);
            if let Some((w, h)) = options.min_size {
                call!(window, c"setContentMinSize:", NSSize { width: w, height: h });
            }

            let shared = Rc::new(Shared { hooks, window: Cell::new(window), view: Cell::new(view), delegate });
            VIEWS.with_borrow_mut(|v| v.push((delegate as usize, Rc::downgrade(&shared))));
            call!(window, c"setDelegate:", delegate);
            call!(window, c"center");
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
}

impl Drop for View {
    fn drop(&mut self) {
        self.close();
    }
}

// The delegate's methods. WebKit and AppKit call them on the main thread
// with live arguments.

extern "C" fn decide_policy(this: Id, _: Sel, _view: Id, action: Id, handler: *mut Block) {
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
