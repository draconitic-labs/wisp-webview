//! Linux: WebKitGTK 4.1 in a GTK 3 window.
//!
//! The libraries are opened with `dlopen` when the first webview opens, so
//! building needs no development packages and an app that never opens a
//! webview never loads them. GTK runs on wisp's thread: its main context
//! (GLib's) joins wisp's `poll` through `wisp::ext::add_loop_source`, so one
//! loop serves both.
//!
//! Signatures are those of the headers of WebKitGTK 2.54 (API 4.1), GTK
//! 3.24 and GLib 2.86.

use crate::scheme::{Handler, Request};
use crate::{Area, Event, Hooks, WebviewOptions, bridge_script, init_script};
use std::cell::Cell;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_ulong, c_void};
use std::io;
use std::rc::Rc;
use std::sync::OnceLock;
use std::thread::ThreadId;
use std::time::Duration;
use wisp::ext::{LoopSource, PollFd, add_loop_source};

type Ptr = *mut c_void;
type GBool = c_int;
type Notify = unsafe extern "C" fn(Ptr, Ptr);
type DestroyNotify = unsafe extern "C" fn(Ptr);
type SchemeRequest = unsafe extern "C" fn(Ptr, Ptr);
type AsyncReady = unsafe extern "C" fn(Ptr, Ptr, Ptr);

const FALSE: GBool = 0;
const TRUE: GBool = 1;
const RTLD_NOW: c_int = 2;
const RTLD_GLOBAL: c_int = 0x100;
const GTK_WINDOW_TOPLEVEL: c_int = 0;
const INJECT_TOP_FRAME: c_int = 1;
const INJECT_AT_DOCUMENT_START: c_int = 0;
const POLICY_NAVIGATION: c_int = 0;
const POLICY_NEW_WINDOW: c_int = 1;
const LOAD_FINISHED: c_int = 3;
const SOUP_MESSAGE_HEADERS_RESPONSE: c_int = 1;
const GDK_WINDOW_STATE_FULLSCREEN: c_uint = 1 << 4;

/// `GdkRectangle`.
#[repr(C)]
#[derive(Default)]
struct GdkRect {
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
}

/// `GdkRGBA`.
#[repr(C)]
struct GdkRgba {
    red: f64,
    green: f64,
    blue: f64,
    alpha: f64,
}

unsafe extern "C" {
    fn dlopen(file: *const c_char, mode: c_int) -> Ptr;
    fn dlsym(handle: Ptr, name: *const c_char) -> Ptr;
    fn dlerror() -> *const c_char;
}

/// `dlopen` a library by its soname.
fn open_library(name: &CStr) -> io::Result<Ptr> {
    // SAFETY: a NUL-terminated name; loading runs the library's constructors,
    // which is what using it means.
    let handle = unsafe { dlopen(name.as_ptr(), RTLD_NOW | RTLD_GLOBAL) };
    if handle.is_null() {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("could not load {}: {}", name.to_string_lossy(), last_error())));
    }
    Ok(handle)
}

fn symbol(handle: Ptr, name: &CStr) -> Ptr {
    // SAFETY: a handle from dlopen and a NUL-terminated name.
    unsafe { dlsym(handle, name.as_ptr()) }
}

fn last_error() -> String {
    // SAFETY: dlerror returns null or a NUL-terminated message.
    let e = unsafe { dlerror() };
    if e.is_null() {
        return "unknown error".into();
    }
    // SAFETY: not null, so a NUL-terminated message.
    unsafe { CStr::from_ptr(e) }.to_string_lossy().into_owned()
}

macro_rules! api {
    ($($lib:literal { $($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)* })*) => {
        /// The C functions used, from the libraries' exported symbols.
        struct Api {
            $($($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*)*
            /// `webkit_web_view_evaluate_javascript`, WebKitGTK 2.40 and later.
            evaluate: Option<unsafe extern "C" fn(Ptr, *const c_char, isize, *const c_char, *const c_char, Ptr, Option<AsyncReady>, Ptr)>,
            /// `webkit_web_view_run_javascript`, for older WebKitGTK.
            run_javascript: Option<unsafe extern "C" fn(Ptr, *const c_char, Ptr, Option<AsyncReady>, Ptr)>,
        }

        impl Api {
            fn load() -> io::Result<Api> {
                let mut missing = Vec::new();
                $(let lib = open_library($lib)?;
                $(let $name = symbol(lib, &CString::new(stringify!($name)).unwrap());
                if $name.is_null() { missing.push(stringify!($name)); })*)*
                let webkit = open_library(c"libwebkit2gtk-4.1.so.0")?;
                let evaluate = symbol(webkit, c"webkit_web_view_evaluate_javascript");
                let run_javascript = symbol(webkit, c"webkit_web_view_run_javascript");
                if evaluate.is_null() && run_javascript.is_null() {
                    missing.push("webkit_web_view_evaluate_javascript");
                }
                if !missing.is_empty() {
                    return Err(io::Error::new(io::ErrorKind::Unsupported, format!("the installed GTK or WebKitGTK lacks {}", missing.join(", "))));
                }
                // SAFETY: each symbol is the function of that name, whose C
                // signature the field's type spells out; null ones became
                // errors above or are None below.
                unsafe {
                    Ok(Api {
                        $($($name: std::mem::transmute::<Ptr, unsafe extern "C" fn($($arg),*) $(-> $ret)?>($name),)*)*
                        evaluate: (!evaluate.is_null()).then(|| std::mem::transmute(evaluate)),
                        run_javascript: (!run_javascript.is_null()).then(|| std::mem::transmute(run_javascript)),
                    })
                }
            }
        }
    };
}

api! {
    c"libglib-2.0.so.0" {
        g_main_context_default: fn() -> Ptr;
        g_main_context_acquire: fn(Ptr) -> GBool;
        g_main_context_prepare: fn(Ptr, *mut c_int) -> GBool;
        g_main_context_query: fn(Ptr, c_int, *mut c_int, *mut PollFd, c_int) -> c_int;
        g_main_context_check: fn(Ptr, c_int, *mut PollFd, c_int) -> GBool;
        g_main_context_dispatch: fn(Ptr);
        g_set_prgname: fn(*const c_char);
        g_malloc: fn(usize) -> Ptr;
        g_free: fn(Ptr);
    }
    c"libgio-2.0.so.0" {
        g_memory_input_stream_new_from_data: fn(Ptr, isize, Option<DestroyNotify>) -> Ptr;
    }
    c"libsoup-3.0.so.0" {
        soup_message_headers_new: fn(c_int) -> Ptr;
        soup_message_headers_append: fn(Ptr, *const c_char, *const c_char);
    }
    c"libgobject-2.0.so.0" {
        g_signal_connect_data: fn(Ptr, *const c_char, Ptr, Ptr, Option<Notify>, c_uint) -> c_ulong;
        g_object_unref: fn(Ptr);
        g_type_name_from_instance: fn(Ptr) -> *const c_char;
    }
    c"libgdk-3.so.0" {
        gdk_set_program_class: fn(*const c_char);
        gdk_window_get_state: fn(Ptr) -> c_uint;
        gdk_display_get_default: fn() -> Ptr;
        gdk_display_get_default_seat: fn(Ptr) -> Ptr;
        gdk_seat_get_pointer: fn(Ptr) -> Ptr;
        gdk_device_get_position: fn(Ptr, *mut Ptr, *mut c_int, *mut c_int);
        gdk_display_get_monitor_at_window: fn(Ptr, Ptr) -> Ptr;
        gdk_monitor_get_workarea: fn(Ptr, *mut GdkRect);
    }
    c"libgtk-3.so.0" {
        gtk_init_check: fn(*mut c_int, *mut Ptr) -> GBool;
        gtk_window_new: fn(c_int) -> Ptr;
        gtk_window_set_title: fn(Ptr, *const c_char);
        gtk_window_set_default_size: fn(Ptr, c_int, c_int);
        gtk_window_close: fn(Ptr);
        gtk_widget_set_size_request: fn(Ptr, c_int, c_int);
        gtk_container_add: fn(Ptr, Ptr);
        gtk_widget_show_all: fn(Ptr);
        gtk_widget_grab_focus: fn(Ptr);
        gtk_widget_destroy: fn(Ptr);
        gtk_widget_get_window: fn(Ptr) -> Ptr;
        gtk_widget_get_scale_factor: fn(Ptr) -> c_int;
        gtk_window_resize: fn(Ptr, c_int, c_int);
        gtk_window_get_size: fn(Ptr, *mut c_int, *mut c_int);
        gtk_window_move: fn(Ptr, c_int, c_int);
        gtk_window_get_position: fn(Ptr, *mut c_int, *mut c_int);
        gtk_window_fullscreen: fn(Ptr);
        gtk_window_unfullscreen: fn(Ptr);
        gtk_window_maximize: fn(Ptr);
        gtk_window_unmaximize: fn(Ptr);
        gtk_window_is_maximized: fn(Ptr) -> GBool;
        gtk_window_iconify: fn(Ptr);
        gtk_window_set_keep_above: fn(Ptr, GBool);
        gtk_window_set_decorated: fn(Ptr, GBool);
        gtk_window_present: fn(Ptr);
        gtk_window_begin_move_drag: fn(Ptr, c_int, c_int, c_int, u32);
    }
    c"libjavascriptcoregtk-4.1.so.0" {
        jsc_value_is_string: fn(Ptr) -> GBool;
        jsc_value_to_string: fn(Ptr) -> *mut c_char;
    }
    c"libwebkit2gtk-4.1.so.0" {
        webkit_web_context_new: fn() -> Ptr;
        webkit_web_context_new_ephemeral: fn() -> Ptr;
        webkit_web_context_new_with_website_data_manager: fn(Ptr) -> Ptr;
        webkit_web_view_new_with_context: fn(Ptr) -> Ptr;
        webkit_web_view_get_user_content_manager: fn(Ptr) -> Ptr;
        webkit_web_view_get_settings: fn(Ptr) -> Ptr;
        webkit_web_view_get_context: fn(Ptr) -> Ptr;
        webkit_web_view_load_uri: fn(Ptr, *const c_char);
        webkit_web_view_get_uri: fn(Ptr) -> *const c_char;
        webkit_settings_set_enable_developer_extras: fn(Ptr, GBool);
        webkit_user_script_new: fn(*const c_char, c_int, c_int, *const *const c_char, *const *const c_char) -> Ptr;
        webkit_user_script_unref: fn(Ptr);
        webkit_user_content_manager_add_script: fn(Ptr, Ptr);
        webkit_user_content_manager_register_script_message_handler: fn(Ptr, *const c_char) -> GBool;
        webkit_javascript_result_get_js_value: fn(Ptr) -> Ptr;
        webkit_navigation_policy_decision_get_navigation_action: fn(Ptr) -> Ptr;
        webkit_navigation_action_get_request: fn(Ptr) -> Ptr;
        webkit_uri_request_get_uri: fn(Ptr) -> *const c_char;
        webkit_policy_decision_ignore: fn(Ptr);
        webkit_web_context_register_uri_scheme: fn(Ptr, *const c_char, SchemeRequest, Ptr, Option<DestroyNotify>);
        webkit_web_context_get_security_manager: fn(Ptr) -> Ptr;
        webkit_security_manager_register_uri_scheme_as_secure: fn(Ptr, *const c_char);
        webkit_security_manager_register_uri_scheme_as_cors_enabled: fn(Ptr, *const c_char);
        webkit_uri_scheme_request_get_uri: fn(Ptr) -> *const c_char;
        webkit_uri_scheme_request_get_http_method: fn(Ptr) -> *const c_char;
        webkit_uri_scheme_request_finish_with_response: fn(Ptr, Ptr);
        webkit_uri_scheme_response_new: fn(Ptr, i64) -> Ptr;
        webkit_uri_scheme_response_set_status: fn(Ptr, c_uint, *const c_char);
        webkit_uri_scheme_response_set_content_type: fn(Ptr, *const c_char);
        webkit_uri_scheme_response_set_http_headers: fn(Ptr, Ptr);
        webkit_web_view_set_background_color: fn(Ptr, *const GdkRgba);
        webkit_web_view_get_type: fn() -> usize;
        webkit_web_context_set_automation_allowed: fn(Ptr, GBool);
        webkit_automation_session_set_application_info: fn(Ptr, Ptr);
        webkit_application_info_new: fn() -> Ptr;
        webkit_application_info_set_name: fn(Ptr, *const c_char);
        webkit_application_info_set_version: fn(Ptr, u64, u64, u64);
        webkit_application_info_unref: fn(Ptr);
    }
}

/// `webkit_website_data_manager_new`, which takes property names and values
/// and a terminating null.
type DataManagerNew = unsafe extern "C" fn(*const c_char, ...) -> Ptr;

/// `g_object_new`: a type, then property names and values, then a null.
type ObjectNew = unsafe extern "C" fn(usize, *const c_char, ...) -> Ptr;

/// Whether this run lets a WebDriver client drive the page: set
/// `WISP_WEBVIEW_AUTOMATION=1` and start the app from WebKitWebDriver.
fn automation() -> bool {
    std::env::var_os("WISP_WEBVIEW_AUTOMATION").is_some_and(|v| v == "1")
}

/// The loaded libraries, or why they could not be loaded.
fn api() -> io::Result<&'static Api> {
    static API: OnceLock<Result<Api, (io::ErrorKind, String)>> = OnceLock::new();
    API.get_or_init(|| Api::load().map_err(|e| (e.kind(), e.to_string()))).as_ref().map_err(|(kind, message)| io::Error::new(*kind, message.clone()))
}

/// Start GTK on this thread, once, and have wisp's loop run GLib's.
fn start_gtk(api: &'static Api, app_id: Option<&str>) -> io::Result<()> {
    static STARTED: OnceLock<Result<ThreadId, String>> = OnceLock::new();
    let here = std::thread::current().id();
    let started = STARTED.get_or_init(|| {
        if let Some(id) = app_id.and_then(|id| CString::new(id).ok()) {
            // SAFETY: NUL-terminated strings, copied by GLib and GDK; before
            // GTK starts, as both require.
            unsafe {
                (api.g_set_prgname)(id.as_ptr());
                (api.gdk_set_program_class)(id.as_ptr());
            }
        }
        // SAFETY: no arguments to parse; called once, on the thread that
        // will run GTK.
        if unsafe { (api.gtk_init_check)(std::ptr::null_mut(), std::ptr::null_mut()) } == FALSE {
            return Err("GTK could not open the display".to_string());
        }
        // SAFETY: the default context exists for the life of the process;
        // acquiring it makes this thread its owner, which iterating needs.
        let context = unsafe {
            let context = (api.g_main_context_default)();
            (api.g_main_context_acquire)(context);
            context
        };
        add_loop_source(Glib { api, context, priority: 0, fds: Vec::new(), count: 0 });
        Ok(here)
    });
    match started {
        Ok(thread) if *thread == here => Ok(()),
        Ok(_) => Err(io::Error::other("every webview must be opened on the thread that runs the app")),
        Err(message) => Err(io::Error::other(message.clone())),
    }
}

/// GLib's main context, iterated by wisp's loop: the steps of
/// `g_main_context_iterate`, with wisp doing the `poll`.
struct Glib {
    api: &'static Api,
    context: Ptr,
    priority: c_int,
    /// GLib's `GPollFD`s, which have `struct pollfd`'s layout on Linux.
    fds: Vec<PollFd>,
    count: usize,
}

impl LoopSource for Glib {
    fn prepare(&mut self, out: &mut Vec<PollFd>) -> Option<Duration> {
        let api = self.api;
        // SAFETY: this thread owns the context (start_gtk acquired it), and
        // `fds` has room for the number passed.
        let (ready, timeout) = unsafe {
            let ready = (api.g_main_context_prepare)(self.context, &mut self.priority) != FALSE;
            let mut timeout: c_int = -1;
            loop {
                let wanted = (api.g_main_context_query)(self.context, self.priority, &mut timeout, self.fds.as_mut_ptr(), self.fds.len() as c_int) as usize;
                if wanted <= self.fds.len() {
                    self.count = wanted;
                    break;
                }
                self.fds.resize(wanted, PollFd::default());
            }
            (ready, timeout)
        };
        out.extend_from_slice(&self.fds[..self.count]);
        if ready {
            Some(Duration::ZERO)
        } else {
            u64::try_from(timeout).ok().map(Duration::from_millis)
        }
    }

    fn dispatch(&mut self, fds: &[PollFd]) {
        self.fds[..self.count].copy_from_slice(fds);
        let api = self.api;
        // SAFETY: the descriptors `query` gave, with what poll saw, on the
        // owning thread, right after the `prepare` they belong to.
        unsafe {
            if (api.g_main_context_check)(self.context, self.priority, self.fds.as_mut_ptr(), self.count as c_int) != FALSE {
                (api.g_main_context_dispatch)(self.context);
            }
        }
    }
}

/// What every signal handler of one webview reaches through its user data.
struct Shared {
    api: &'static Api,
    hooks: Hooks,
    /// Null once the window is destroyed.
    window: Cell<Ptr>,
    view: Cell<Ptr>,
    /// What the last Moved and Resized said, so each says only a change.
    position: Cell<Option<(c_int, c_int)>>,
    size: Cell<(c_int, c_int)>,
}

impl Shared {
    /// The window, if it is still open.
    fn window(&self) -> Option<Ptr> {
        let window = self.window.get();
        (!window.is_null()).then_some(window)
    }

    /// The window's GdkWindow, once it is shown.
    fn gdk_window(&self) -> Option<Ptr> {
        // SAFETY: a live GtkWindow.
        self.window().map(|w| unsafe { (self.api.gtk_widget_get_window)(w) }).filter(|g| !g.is_null())
    }

    /// Where the window is, unless the display is Wayland's, which does not
    /// say.
    fn position(&self) -> Option<(c_int, c_int)> {
        let window = self.window()?;
        if wayland(self.api) {
            return None;
        }
        let (mut x, mut y) = (0, 0);
        // SAFETY: a live window and two slots.
        unsafe { (self.api.gtk_window_get_position)(window, &mut x, &mut y) };
        Some((x, y))
    }

    fn size(&self) -> Option<(c_int, c_int)> {
        let window = self.window()?;
        let (mut w, mut h) = (0, 0);
        // SAFETY: a live window and two slots.
        unsafe { (self.api.gtk_window_get_size)(window, &mut w, &mut h) };
        Some((w, h))
    }
}

/// Whether GDK is on Wayland.
fn wayland(api: &Api) -> bool {
    // SAFETY: GTK has started, so there is a default display, whose type
    // name is a static string.
    unsafe {
        let display = (api.gdk_display_get_default)();
        !display.is_null() && copy((api.g_type_name_from_instance)(display)).contains("Wayland")
    }
}

pub(crate) struct View {
    shared: Rc<Shared>,
}

impl View {
    pub(crate) fn open(options: &WebviewOptions, hooks: Hooks) -> io::Result<View> {
        let api = api()?;
        start_gtk(api, options.app_id.as_deref())?;
        let text = |s: &str| CString::new(s).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "text with a NUL character"));
        let title = text(&options.title)?;
        let url = text(&options.url)?;
        let bridge = text(&bridge_script("window.webkit.messageHandlers.wisp.postMessage(text)"))?;
        let init = options.init_script.as_deref().map(|s| text(&init_script(s))).transpose()?;
        let data = match (&options.incognito, &options.data_dir) {
            (false, Some(dir)) => Some((text(&dir.join("data").to_string_lossy())?, text(&dir.join("cache").to_string_lossy())?)),
            _ => None,
        };
        let schemes = options.schemes.iter().map(|s| Ok((text(&s.name)?, s.handler.clone()))).collect::<io::Result<Vec<_>>>()?;

        // SAFETY: GTK was started on this thread. Every pointer passed is
        // either one GTK or WebKit just returned or a NUL-terminated string
        // that outlives the call; WebKit copies the strings it keeps.
        unsafe {
            let context = if options.incognito {
                (api.webkit_web_context_new_ephemeral)()
            } else if let Some((data_dir, cache_dir)) = &data {
                let webkit = open_library(c"libwebkit2gtk-4.1.so.0")?;
                let new = symbol(webkit, c"webkit_website_data_manager_new");
                if new.is_null() {
                    return Err(io::Error::new(io::ErrorKind::Unsupported, "the installed WebKitGTK lacks webkit_website_data_manager_new"));
                }
                let new: DataManagerNew = std::mem::transmute(new);
                let manager = new(c"base-data-directory".as_ptr(), data_dir.as_ptr(), c"base-cache-directory".as_ptr(), cache_dir.as_ptr(), std::ptr::null::<c_char>());
                let context = (api.webkit_web_context_new_with_website_data_manager)(manager);
                (api.g_object_unref)(manager);
                context
            } else {
                // A context of its own, with WebKit's default folders.
                (api.webkit_web_context_new)()
            };
            // Before anything loads: the app's schemes, each a secure origin
            // whose pages may fetch from it.
            let security = (api.webkit_web_context_get_security_manager)(context);
            for (name, handler) in schemes {
                let data = Box::into_raw(Box::new(handler)) as Ptr;
                (api.webkit_web_context_register_uri_scheme)(context, name.as_ptr(), on_scheme_request, data, Some(drop_handler));
                (api.webkit_security_manager_register_uri_scheme_as_secure)(security, name.as_ptr());
                (api.webkit_security_manager_register_uri_scheme_as_cors_enabled)(security, name.as_ptr());
            }
            let automated = automation();
            let view = if automated {
                // Automation drives only a view made as one it controls.
                (api.webkit_web_context_set_automation_allowed)(context, TRUE);
                let gobject = open_library(c"libgobject-2.0.so.0")?;
                let new = symbol(gobject, c"g_object_new");
                if new.is_null() {
                    return Err(io::Error::new(io::ErrorKind::Unsupported, "GObject lacks g_object_new"));
                }
                let new: ObjectNew = std::mem::transmute(new);
                new((api.webkit_web_view_get_type)(), c"web-context".as_ptr(), context, c"is-controlled-by-automation".as_ptr(), TRUE, std::ptr::null::<c_char>())
            } else {
                (api.webkit_web_view_new_with_context)(context)
            };
            let settings = (api.webkit_web_view_get_settings)(view);
            (api.webkit_settings_set_enable_developer_extras)(settings, GBool::from(options.devtools));

            let content = (api.webkit_web_view_get_user_content_manager)(view);
            for source in std::iter::once(&bridge).chain(init.as_ref()) {
                let script = (api.webkit_user_script_new)(source.as_ptr(), INJECT_TOP_FRAME, INJECT_AT_DOCUMENT_START, std::ptr::null(), std::ptr::null());
                (api.webkit_user_content_manager_add_script)(content, script);
                (api.webkit_user_script_unref)(script);
            }
            (api.webkit_user_content_manager_register_script_message_handler)(content, c"wisp".as_ptr());

            let window = (api.gtk_window_new)(GTK_WINDOW_TOPLEVEL);
            (api.gtk_window_set_title)(window, title.as_ptr());
            (api.gtk_window_set_default_size)(window, px(options.size.0), px(options.size.1));
            if let Some((w, h)) = options.min_size {
                (api.gtk_widget_set_size_request)(view, px(w), px(h));
            }
            (api.gtk_container_add)(window, view);
            if !options.decorations {
                (api.gtk_window_set_decorated)(window, FALSE);
            }
            if options.always_on_top {
                (api.gtk_window_set_keep_above)(window, TRUE);
            }
            if let Some((x, y)) = options.position {
                (api.gtk_window_move)(window, x.round() as c_int, y.round() as c_int);
            }
            if let Some([r, g, b, a]) = options.background {
                let c = |v: u8| f64::from(v) / 255.0;
                (api.webkit_web_view_set_background_color)(view, &GdkRgba { red: c(r), green: c(g), blue: c(b), alpha: c(a) });
            }

            let shared = Rc::new(Shared { api, hooks, window: Cell::new(window), view: Cell::new(view), position: Cell::new(None), size: Cell::new((0, 0)) });
            connect(&shared, window, c"delete-event", on_delete as *const ());
            connect(&shared, window, c"destroy", on_destroy as *const ());
            connect(&shared, window, c"configure-event", on_configure as *const ());
            if automated {
                connect(&shared, (api.webkit_web_view_get_context)(view), c"automation-started", on_automation_started as *const ());
            }
            connect(&shared, view, c"decide-policy", on_decide_policy as *const ());
            connect(&shared, view, c"load-changed", on_load_changed as *const ());
            connect(&shared, view, c"web-process-terminated", on_terminated as *const ());
            // The page called window.close(), or an automation session ended.
            connect(&shared, view, c"close", on_view_close as *const ());
            connect(&shared, content, c"script-message-received::wisp", on_message as *const ());

            (api.gtk_widget_show_all)(window);
            (api.gtk_widget_grab_focus)(view);
            (api.webkit_web_view_load_uri)(view, url.as_ptr());
            Ok(View { shared })
        }
    }

    pub(crate) fn eval(&self, script: &str) {
        let view = self.shared.view.get();
        let Ok(script) = CString::new(script) else { return };
        if view.is_null() {
            return;
        }
        let api = self.shared.api;
        // SAFETY: a live view and a NUL-terminated script, which WebKit
        // copies; with no callback the result is dropped.
        unsafe {
            if let Some(evaluate) = api.evaluate {
                evaluate(view, script.as_ptr(), -1, std::ptr::null(), std::ptr::null(), std::ptr::null_mut(), None, std::ptr::null_mut());
            } else if let Some(run) = api.run_javascript {
                run(view, script.as_ptr(), std::ptr::null_mut(), None, std::ptr::null_mut());
            }
        }
    }

    pub(crate) fn request_close(&self) {
        let window = self.shared.window.get();
        if !window.is_null() {
            // SAFETY: a live window; this emits delete-event, as the close
            // button does.
            unsafe { (self.shared.api.gtk_window_close)(window) };
        }
    }

    pub(crate) fn close(&mut self) {
        let window = self.shared.window.get();
        if !window.is_null() {
            // SAFETY: a live window. Destroying it emits destroy, whose
            // handler clears the pointers.
            unsafe { (self.shared.api.gtk_widget_destroy)(window) };
        }
    }

    pub(crate) fn set_title(&self, title: &str) {
        let window = self.shared.window.get();
        if let (false, Ok(title)) = (window.is_null(), CString::new(title)) {
            // SAFETY: a live window and a NUL-terminated title GTK copies.
            unsafe { (self.shared.api.gtk_window_set_title)(window, title.as_ptr()) };
        }
    }

    /// Run `f` with the live window, if it is still open.
    fn with_window(&self, f: impl FnOnce(&Api, Ptr)) {
        if let Some(window) = self.shared.window() {
            f(self.shared.api, window);
        }
    }

    pub(crate) fn size(&self) -> Option<(f64, f64)> {
        self.shared.size().map(|(w, h)| (f64::from(w), f64::from(h)))
    }

    pub(crate) fn set_size(&self, width: f64, height: f64) {
        // SAFETY: a live window.
        self.with_window(|api, w| unsafe { (api.gtk_window_resize)(w, px(width), px(height)) });
    }

    pub(crate) fn position(&self) -> Option<(f64, f64)> {
        self.shared.position().map(|(x, y)| (f64::from(x), f64::from(y)))
    }

    pub(crate) fn set_position(&self, x: f64, y: f64) {
        // SAFETY: a live window.
        self.with_window(|api, w| unsafe { (api.gtk_window_move)(w, x.round() as c_int, y.round() as c_int) });
    }

    pub(crate) fn set_min_size(&self, width: f64, height: f64) {
        let view = self.shared.view.get();
        if !view.is_null() {
            // SAFETY: a live view.
            unsafe { (self.shared.api.gtk_widget_set_size_request)(view, px(width), px(height)) };
        }
    }

    pub(crate) fn set_fullscreen(&self, on: bool) {
        // SAFETY: a live window.
        self.with_window(|api, w| unsafe { if on { (api.gtk_window_fullscreen)(w) } else { (api.gtk_window_unfullscreen)(w) } });
    }

    pub(crate) fn is_fullscreen(&self) -> bool {
        // SAFETY: a live GdkWindow.
        self.shared.gdk_window().is_some_and(|g| unsafe { (self.shared.api.gdk_window_get_state)(g) } & GDK_WINDOW_STATE_FULLSCREEN != 0)
    }

    pub(crate) fn set_maximized(&self, on: bool) {
        // SAFETY: a live window.
        self.with_window(|api, w| unsafe { if on { (api.gtk_window_maximize)(w) } else { (api.gtk_window_unmaximize)(w) } });
    }

    pub(crate) fn is_maximized(&self) -> bool {
        // SAFETY: a live window.
        self.shared.window().is_some_and(|w| unsafe { (self.shared.api.gtk_window_is_maximized)(w) } != FALSE)
    }

    pub(crate) fn minimize(&self) {
        // SAFETY: a live window.
        self.with_window(|api, w| unsafe { (api.gtk_window_iconify)(w) });
    }

    pub(crate) fn set_always_on_top(&self, on: bool) {
        // SAFETY: a live window.
        self.with_window(|api, w| unsafe { (api.gtk_window_set_keep_above)(w, GBool::from(on)) });
    }

    pub(crate) fn focus(&self) {
        // SAFETY: a live window.
        self.with_window(|api, w| unsafe { (api.gtk_window_present)(w) });
    }

    pub(crate) fn start_drag(&self) {
        // SAFETY: GTK has started, so there is a display with a seat; the
        // pointer's position is read into the slots, then the drag starts
        // from it with the first button, as a title bar's would.
        self.with_window(|api, w| unsafe {
            let seat = (api.gdk_display_get_default_seat)((api.gdk_display_get_default)());
            let pointer = if seat.is_null() { std::ptr::null_mut() } else { (api.gdk_seat_get_pointer)(seat) };
            if pointer.is_null() {
                return;
            }
            let (mut x, mut y) = (0, 0);
            (api.gdk_device_get_position)(pointer, std::ptr::null_mut(), &mut x, &mut y);
            (api.gtk_window_begin_move_drag)(w, 1, x, y, 0);
        });
    }

    pub(crate) fn scale_factor(&self) -> f64 {
        // SAFETY: a live window.
        self.shared.window().map_or(1.0, |w| f64::from(unsafe { (self.shared.api.gtk_widget_get_scale_factor)(w) }.max(1)))
    }

    pub(crate) fn work_area(&self) -> Option<Area> {
        let api = self.shared.api;
        let window = self.shared.gdk_window()?;
        // SAFETY: GTK has started; a shown window's monitor, and a slot for
        // its work area.
        unsafe {
            let monitor = (api.gdk_display_get_monitor_at_window)((api.gdk_display_get_default)(), window);
            if monitor.is_null() {
                return None;
            }
            let mut r = GdkRect::default();
            (api.gdk_monitor_get_workarea)(monitor, &mut r);
            Some(Area { x: f64::from(r.x), y: f64::from(r.y), width: f64::from(r.width), height: f64::from(r.height) })
        }
    }
}

/// Logical pixels as GTK's whole ones, at least 1.
fn px(v: f64) -> c_int {
    v.round().clamp(1.0, f64::from(c_int::MAX)) as c_int
}

impl Drop for View {
    fn drop(&mut self) {
        self.close();
    }
}

/// Connect `handler` to `signal` of `object`, with a reference to `shared`
/// as its data, released when the handler goes with the object.
///
/// # Safety
/// `object` is a live GObject with that signal, and `handler` is an `extern
/// "C"` function with the signal's signature and `Shared` data.
unsafe fn connect(shared: &Rc<Shared>, object: Ptr, signal: &CStr, handler: *const ()) {
    unsafe extern "C" fn release(data: Ptr, _closure: Ptr) {
        // SAFETY: the reference `connect` leaked for this handler, released
        // once, when GLib drops the handler.
        drop(unsafe { Rc::from_raw(data as *const Shared) });
    }
    let data = Rc::into_raw(Rc::clone(shared)) as Ptr;
    // SAFETY: as the caller vouches; GLib calls `release` exactly once.
    unsafe { (shared.api.g_signal_connect_data)(object, signal.as_ptr(), handler as Ptr, data, Some(release), 0) };
}

/// `connect`, from a handler that has only the `Shared` it was given.
///
/// # Safety
/// As for `connect`; `shared` is held by an `Rc` (every `Shared` is).
unsafe fn connect_raw(shared: &Shared, object: Ptr, signal: &CStr, handler: *const ()) {
    // SAFETY: `shared` came from an `Rc`, so taking a further reference to
    // it from its pointer is sound.
    let shared = unsafe {
        let p = shared as *const Shared;
        Rc::increment_strong_count(p);
        Rc::from_raw(p)
    };
    // SAFETY: as the caller vouches.
    unsafe { connect(&shared, object, signal, handler) };
}

/// The `Shared` a handler was connected with.
///
/// # Safety
/// `data` is the user data `connect` passed, still held by the handler.
unsafe fn shared<'a>(data: Ptr) -> &'a Shared {
    // SAFETY: as the caller vouches.
    unsafe { &*(data as *const Shared) }
}

/// A string WebKit owns, copied.
///
/// # Safety
/// `s` is null or NUL-terminated.
unsafe fn copy(s: *const c_char) -> String {
    if s.is_null() {
        return String::new();
    }
    // SAFETY: as the caller vouches, and not null.
    unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
}

unsafe extern "C" fn on_delete(_window: Ptr, _event: Ptr, data: Ptr) -> GBool {
    // SAFETY: connected with Shared data.
    unsafe { shared(data) }.hooks.emit(Event::CloseRequested);
    // Handled: nothing closes until the app calls close.
    TRUE
}

unsafe extern "C" fn on_view_close(_view: Ptr, data: Ptr) {
    // SAFETY: connected with Shared data.
    unsafe { shared(data) }.hooks.emit(Event::CloseRequested);
}

unsafe extern "C" fn on_destroy(_window: Ptr, data: Ptr) {
    // SAFETY: connected with Shared data.
    let shared = unsafe { shared(data) };
    shared.window.set(std::ptr::null_mut());
    shared.view.set(std::ptr::null_mut());
    shared.hooks.emit(Event::Closed);
}

unsafe extern "C" fn on_automation_started(_context: Ptr, session: Ptr, data: Ptr) {
    // SAFETY: connected with Shared data; `session` is the new automation
    // session. It is told the browser's name and version, which WebDriver
    // clients match as `browserName`, and given this window's view.
    unsafe {
        let shared = shared(data);
        let api = shared.api;
        let info = (api.webkit_application_info_new)();
        (api.webkit_application_info_set_name)(info, c"wisp-webview".as_ptr());
        let v = |s: &str| s.parse::<u64>().unwrap_or(0);
        (api.webkit_application_info_set_version)(info, v(env!("CARGO_PKG_VERSION_MAJOR")), v(env!("CARGO_PKG_VERSION_MINOR")), v(env!("CARGO_PKG_VERSION_PATCH")));
        (api.webkit_automation_session_set_application_info)(session, info);
        (api.webkit_application_info_unref)(info);
        connect_raw(shared, session, c"create-web-view", on_create_web_view as *const ());
    }
}

/// The automation session wants a view to drive: this window's.
unsafe extern "C" fn on_create_web_view(_session: Ptr, data: Ptr) -> Ptr {
    // SAFETY: connected with Shared data.
    unsafe { shared(data) }.view.get()
}

unsafe extern "C" fn on_configure(_window: Ptr, _event: Ptr, data: Ptr) -> GBool {
    // SAFETY: connected with Shared data.
    let shared = unsafe { shared(data) };
    let position = shared.position();
    if position.is_some() && position != shared.position.get() {
        shared.position.set(position);
        if let Some((x, y)) = position {
            shared.hooks.emit(Event::Moved { x: f64::from(x), y: f64::from(y) });
        }
    }
    if let Some(size) = shared.size().filter(|&s| s != shared.size.get()) {
        shared.size.set(size);
        shared.hooks.emit(Event::Resized { width: f64::from(size.0), height: f64::from(size.1) });
    }
    // Not handled: GTK goes on to lay the window out.
    FALSE
}

unsafe extern "C" fn on_decide_policy(_view: Ptr, decision: Ptr, kind: c_int, data: Ptr) -> GBool {
    // SAFETY: connected with Shared data; for the navigation and new-window
    // kinds, `decision` is a navigation policy decision.
    unsafe {
        let shared = shared(data);
        if kind != POLICY_NAVIGATION && kind != POLICY_NEW_WINDOW {
            return FALSE;
        }
        let api = shared.api;
        let action = (api.webkit_navigation_policy_decision_get_navigation_action)(decision);
        let request = (api.webkit_navigation_action_get_request)(action);
        let url = copy((api.webkit_uri_request_get_uri)(request));
        if kind == POLICY_NAVIGATION && shared.hooks.navigate(&url) {
            return FALSE;
        }
        if kind == POLICY_NEW_WINDOW {
            shared.hooks.new_window(&url);
        }
        (api.webkit_policy_decision_ignore)(decision);
        TRUE
    }
}

unsafe extern "C" fn on_load_changed(view: Ptr, event: c_int, data: Ptr) {
    if event == LOAD_FINISHED {
        // SAFETY: connected with Shared data, on a live view.
        unsafe {
            let shared = shared(data);
            let url = copy((shared.api.webkit_web_view_get_uri)(view));
            shared.hooks.emit(Event::Loaded { url });
        }
    }
}

unsafe extern "C" fn on_terminated(_view: Ptr, reason: c_int, data: Ptr) {
    let why = match reason {
        0 => "the web content process crashed",
        1 => "the web content process ran out of memory",
        _ => "the web content process was ended",
    };
    // SAFETY: connected with Shared data.
    unsafe { shared(data) }.hooks.emit(Event::Failed(why.into()));
}

unsafe extern "C" fn on_message(_content: Ptr, result: Ptr, data: Ptr) {
    // SAFETY: connected with Shared data; `result` is the message's
    // WebKitJavascriptResult, valid for the call. The page's address is read
    // now, when the message arrives.
    unsafe {
        let shared = shared(data);
        let api = shared.api;
        let view = shared.view.get();
        if view.is_null() {
            return;
        }
        let value = (api.webkit_javascript_result_get_js_value)(result);
        if (api.jsc_value_is_string)(value) == FALSE {
            return;
        }
        let raw = (api.jsc_value_to_string)(value);
        let text = copy(raw);
        (api.g_free)(raw as Ptr);
        let page = copy((api.webkit_web_view_get_uri)(view));
        shared.hooks.message(&page, &text);
    }
}

unsafe extern "C" fn drop_handler(data: Ptr) {
    // SAFETY: the box `open` leaked for one scheme, dropped once, when the
    // context lets the scheme go.
    drop(unsafe { Box::from_raw(data as *mut Handler) });
}

unsafe extern "C" fn on_scheme_request(request: Ptr, data: Ptr) {
    let Ok(api) = api() else { return };
    // SAFETY: the handler box registered with the scheme, alive while the
    // context is; `request` is WebKit's live request, answered once below.
    unsafe {
        let handler = &*(data as *const Handler);
        let url = copy((api.webkit_uri_scheme_request_get_uri)(request));
        let method = copy((api.webkit_uri_scheme_request_get_http_method)(request));
        let call = std::panic::AssertUnwindSafe(|| handler(&Request::new(&method, &url)));
        let response = std::panic::catch_unwind(call).unwrap_or_else(|_| crate::scheme::Response::new(500, "text/plain; charset=utf-8", "the app's handler panicked"));
        let len = response.body.len();
        // GLib owns the copy and frees it with the stream.
        let buffer = (api.g_malloc)(len.max(1));
        std::ptr::copy_nonoverlapping(response.body.as_ptr(), buffer as *mut u8, len);
        let stream = (api.g_memory_input_stream_new_from_data)(buffer, len as isize, Some(api.g_free));
        let reply = (api.webkit_uri_scheme_response_new)(stream, len as i64);
        (api.g_object_unref)(stream);
        let reason = CString::new(response.reason()).unwrap_or_default();
        (api.webkit_uri_scheme_response_set_status)(reply, c_uint::from(response.status), reason.as_ptr());
        if let Ok(kind) = CString::new(response.content_type.as_str()) {
            (api.webkit_uri_scheme_response_set_content_type)(reply, kind.as_ptr());
        }
        if !response.headers.is_empty() {
            let headers = (api.soup_message_headers_new)(SOUP_MESSAGE_HEADERS_RESPONSE);
            for (name, value) in &response.headers {
                if let (Ok(name), Ok(value)) = (CString::new(name.as_str()), CString::new(value.as_str())) {
                    (api.soup_message_headers_append)(headers, name.as_ptr(), value.as_ptr());
                }
            }
            // The response takes the headers.
            (api.webkit_uri_scheme_response_set_http_headers)(reply, headers);
        }
        (api.webkit_uri_scheme_request_finish_with_response)(request, reply);
        (api.g_object_unref)(reply);
    }
}
