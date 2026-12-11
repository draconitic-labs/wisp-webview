//! Web content in a window of a [wisp](https://github.com/draconitic-labs/wisp) app.
//!
//! wisp draws everything itself and depends on nothing. This add-on is for
//! the app that also needs to show a web page: it opens a window holding the
//! operating system's own web engine, WebKitGTK on Linux, WebView2 on
//! Windows and WKWebView on macOS, and runs it on wisp's event loop. The
//! engine is the system's, so the add-on ships no browser; on Linux it is
//! loaded when the first webview opens, so building needs nothing installed.
//!
//! The page and the app talk through one function the page gets,
//! `wisp.invoke(command, args)`, which returns a promise. The app receives
//! [`Event::Invoke`] as one of its own messages and settles the promise with
//! [`Webview::resolve`] or [`Webview::reject`]:
//!
//! ```no_run
//! use wisp::prelude::*;
//! use wisp_webview::{Event, Webview, WebviewOptions};
//!
//! enum Msg { Web(Event) }
//!
//! struct Hello { web: Option<Webview> }
//!
//! impl App for Hello {
//!     type Message = Msg;
//!     fn init(&mut self, cx: &mut Ctx<Msg>) {
//!         let options = WebviewOptions::new("Hello", "https://example.com/");
//!         let allow = |url: &str| wisp_webview::same_origin(url, "https://example.com");
//!         self.web = Some(Webview::open(options, allow, cx.proxy(), Msg::Web).expect("a web engine"));
//!     }
//!     fn update(&mut self, Msg::Web(event): Msg, cx: &mut Ctx<Msg>) {
//!         let Some(web) = &mut self.web else { return };
//!         match event {
//!             Event::Invoke(call) if call.command == "add" => web.resolve(call.id, "3"),
//!             Event::Invoke(call) => web.reject(call.id, r#""no such command""#),
//!             Event::CloseRequested => web.close(),
//!             Event::Closed => cx.quit(),
//!             _ => {}
//!         }
//!     }
//!     fn view(&self, _: WindowId) -> Element<Msg> { text("").into() }
//! }
//!
//! wisp::run_until_quit(Hello { web: None }).unwrap();
//! ```
//!
//! # The page's boundary
//!
//! Every navigation, in the top frame and in frames inside it, is put to
//! the app's policy first; a refused one does not happen and is reported as
//! [`Event::Blocked`]. A page never opens another window. `wisp.invoke` is
//! answered only while the window shows a page the policy allows, so a page
//! the app did not choose cannot reach it.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

pub mod scheme;

use scheme::Scheme;

/// What snapshot and print_to_pdf report where they are not built yet.
#[cfg(not(target_os = "linux"))]
pub(crate) const NOT_YET: &str = "wisp-webview does not do this on this platform yet";
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use wisp::Proxy;

/// How to open a webview window.
#[derive(Clone, Debug)]
pub struct WebviewOptions {
    pub(crate) title: String,
    pub(crate) url: String,
    pub(crate) size: (f64, f64),
    pub(crate) min_size: Option<(f64, f64)>,
    pub(crate) app_id: Option<String>,
    pub(crate) init_script: Option<String>,
    pub(crate) incognito: bool,
    pub(crate) data_dir: Option<PathBuf>,
    pub(crate) devtools: bool,
    pub(crate) schemes: Vec<Scheme>,
    pub(crate) decorations: bool,
    pub(crate) position: Option<(f64, f64)>,
    pub(crate) always_on_top: bool,
    pub(crate) background: Option<[u8; 4]>,
}

impl WebviewOptions {
    /// A window titled `title` that loads `url`.
    pub fn new(title: impl Into<String>, url: impl Into<String>) -> Self {
        WebviewOptions {
            title: title.into(),
            url: url.into(),
            size: (1024.0, 768.0),
            min_size: None,
            app_id: None,
            init_script: None,
            incognito: false,
            data_dir: None,
            devtools: false,
            schemes: Vec::new(),
            decorations: true,
            position: None,
            always_on_top: false,
            background: None,
        }
    }
    /// The size of the page area, in logical pixels.
    pub fn size(mut self, width: f64, height: f64) -> Self {
        self.size = (width, height);
        self
    }
    /// The smallest size the user can make the page area.
    pub fn min_size(mut self, width: f64, height: f64) -> Self {
        self.min_size = Some((width, height));
        self
    }
    /// The app's id, which desktops use to match a window to its launcher
    /// and icon. On Linux it becomes the program name, Wayland's app id and
    /// X11's window class, for every webview of the process: the first
    /// webview's id is the one used. Ignored on Windows and macOS.
    pub fn app_id(mut self, id: impl Into<String>) -> Self {
        self.app_id = Some(id.into());
        self
    }
    /// JavaScript that runs in the top frame before the page's own scripts,
    /// on every load, reloads included. It runs as the body of a function,
    /// so its declarations are its own: set properties of `window` to give
    /// the page values.
    pub fn init_script(mut self, script: impl Into<String>) -> Self {
        self.init_script = Some(script.into());
        self
    }
    /// Keep no cookies, cache or storage between runs.
    pub fn incognito(mut self, on: bool) -> Self {
        self.incognito = on;
        self
    }
    /// Where the engine may keep its files. WebView2 always keeps a few, even
    /// when incognito, and by default puts them next to the program; give a
    /// folder the app owns. On Linux it holds the site data of a webview
    /// that is not incognito. macOS does not use it: WebKit keeps an app's
    /// site data where the system puts it.
    pub fn data_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.data_dir = Some(dir.into());
        self
    }
    /// Let the user open the engine's developer tools.
    pub fn devtools(mut self, on: bool) -> Self {
        self.devtools = on;
        self
    }
    /// Answer the addresses of the scheme `name` with `handler`, in the
    /// window's thread, with no network port. [`scheme::url`] gives an
    /// address under it and [`scheme::origin`] its origin, which stays the
    /// same between runs; [`scheme::serve`] serves files built into the
    /// app. `name` is lowercase ASCII, starts with a letter, and is not one
    /// the engines keep, such as `http` or `file`; [`Webview::open`] refuses
    /// any other.
    ///
    /// The navigation policy still decides whether the window may show the
    /// scheme's pages, and `wisp.invoke` answers them only when it does.
    pub fn scheme(mut self, name: impl Into<String>, handler: impl Fn(&scheme::Request) -> scheme::Response + 'static) -> Self {
        self.schemes.push(Scheme { name: name.into(), handler: Rc::new(handler), later: None });
        self
    }

    /// As [`scheme`](Self::scheme), for answers that take time, such as
    /// files read from a slow disk: `handler` gets each request with a
    /// [`scheme::Responder`], which may go to another thread and answer
    /// from there. On Linux the window goes on meanwhile. On Windows and
    /// macOS, for now, the window waits for the answer, so the handler must
    /// not need the window's thread to give it.
    pub fn scheme_async(mut self, name: impl Into<String>, handler: impl Fn(scheme::Request, scheme::Responder) + 'static) -> Self {
        let later: scheme::Later = Rc::new(handler);
        self.schemes.push(Scheme { name: name.into(), handler: scheme::waiting(later.clone()), later: Some(later) });
        self
    }
    /// Whether the system draws the window's title bar and frame. Without
    /// them the page draws its own title bar, and calls on
    /// [`Webview::start_drag`] to move the window.
    pub fn decorations(mut self, on: bool) -> Self {
        self.decorations = on;
        self
    }
    /// Where the window's top left corner goes, in logical pixels on the
    /// desktop, instead of where the system would put it. Wayland lets no
    /// app place its windows, so there it is ignored.
    pub fn position(mut self, x: f64, y: f64) -> Self {
        self.position = Some((x, y));
        self
    }
    /// Keep the window above others.
    pub fn always_on_top(mut self, on: bool) -> Self {
        self.always_on_top = on;
        self
    }
    /// The colour behind the page, shown before it paints and where it is
    /// transparent: red, green, blue and alpha.
    pub fn background(mut self, rgba: [u8; 4]) -> Self {
        self.background = Some(rgba);
        self
    }
}

/// A rectangle on the desktop, in logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Area {
    /// The left edge.
    pub x: f64,
    /// The top edge.
    pub y: f64,
    /// The width.
    pub width: f64,
    /// The height.
    pub height: f64,
}

/// What happens in a webview, delivered to the app as its own message.
/// More kinds may come in later versions, so a `match` needs a `_` arm.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Event {
    /// The user asked to close the window, or the app called
    /// [`Webview::request_close`]. The window stays open until the app
    /// calls [`Webview::close`].
    CloseRequested,
    /// The window is gone.
    Closed,
    /// The page called `wisp.invoke`. Settle it with [`Webview::resolve`] or
    /// [`Webview::reject`].
    Invoke(Invoke),
    /// A page finished loading.
    Loaded {
        /// The page's address.
        url: String,
    },
    /// A navigation or a new window the policy refused.
    Blocked {
        /// Where it would have gone.
        url: String,
    },
    /// The web engine failed, for example when its content process ended.
    Failed(String),
    /// The window moved; its top left corner is now here, in logical pixels.
    /// Wayland does not tell apps where their windows are, so there this
    /// never comes.
    Moved {
        /// The left edge.
        x: f64,
        /// The top edge.
        y: f64,
    },
    /// The page area changed size, in logical pixels.
    Resized {
        /// The width.
        width: f64,
        /// The height.
        height: f64,
    },
    /// What [`Webview::snapshot`] took: the page as a PNG image, or why
    /// there is none.
    Snapshot {
        /// The id the app gave.
        id: u64,
        /// The image, PNG-encoded.
        png: Result<Vec<u8>, String>,
    },
    /// How [`Webview::print_to_pdf`] ended.
    Printed {
        /// The id the app gave.
        id: u64,
        /// `Ok` once the file is written.
        result: Result<(), String>,
    },
}

/// A call from the page: `wisp.invoke(command, args)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invoke {
    /// Identifies the call to [`Webview::resolve`] and [`Webview::reject`].
    pub id: u64,
    /// The name the page gave.
    pub command: String,
    /// The arguments as JSON text: `JSON.stringify(args)`, or `null`.
    pub args: String,
}

/// A window showing web content. Lives on the thread that runs the app, and
/// closes its window when dropped.
pub struct Webview {
    view: platform::View,
}

impl Webview {
    /// Open a window and load `options`' address.
    ///
    /// `allow` decides every navigation, in the window's top frame and in
    /// the frames inside it; see [`same_origin`]. Events reach the app as
    /// `to_message(event)` through `proxy`. Call this on the thread that runs
    /// the app, for example in [`App::init`](wisp::App::init).
    pub fn open<M: Send + 'static>(
        options: WebviewOptions,
        allow: impl Fn(&str) -> bool + 'static,
        proxy: Proxy<M>,
        to_message: impl Fn(Event) -> M + 'static,
    ) -> io::Result<Webview> {
        if let Some(bad) = options.schemes.iter().find(|s| !scheme::valid_name(&s.name)) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{:?} cannot be an app's scheme", bad.name)));
        }
        let hooks = Hooks { emit: Box::new(move |event| proxy.send(to_message(event))), allow: Box::new(allow) };
        Ok(Webview { view: platform::View::open(&options, hooks)? })
    }

    /// Fulfil the page's call `id` with `json`, a JSON value.
    pub fn resolve(&self, id: u64, json: &str) {
        self.view.eval(&settle_script(id, true, json));
    }

    /// Reject the page's call `id` with `json`, a JSON value.
    pub fn reject(&self, id: u64, json: &str) {
        self.view.eval(&settle_script(id, false, json));
    }

    /// Run `script` in the page's top frame. Its result is not returned.
    pub fn eval(&self, script: &str) {
        self.view.eval(script);
    }

    /// Ask to close, as the window's close button does: the app receives
    /// [`Event::CloseRequested`].
    pub fn request_close(&self) {
        self.view.request_close();
    }

    /// Close the window now. [`Event::Closed`] follows.
    pub fn close(&mut self) {
        self.view.close();
    }

    /// Change the window's title.
    pub fn set_title(&self, title: &str) {
        self.view.set_title(title);
    }

    /// The size of the page area, in logical pixels; `None` once closed.
    pub fn size(&self) -> Option<(f64, f64)> {
        self.view.size()
    }

    /// Make the page area this size, in logical pixels.
    pub fn set_size(&self, width: f64, height: f64) {
        self.view.set_size(width, height);
    }

    /// Where the window's top left corner is, in logical pixels on the
    /// desktop; `None` once closed, and on Wayland, which does not say.
    pub fn position(&self) -> Option<(f64, f64)> {
        self.view.position()
    }

    /// Move the window's top left corner here, in logical pixels on the
    /// desktop. Wayland lets no app place its windows, so there it does
    /// nothing.
    pub fn set_position(&self, x: f64, y: f64) {
        self.view.set_position(x, y);
    }

    /// The smallest size the user can make the page area, in logical pixels.
    pub fn set_min_size(&self, width: f64, height: f64) {
        self.view.set_min_size(width, height);
    }

    /// Fill the screen, or stop.
    pub fn set_fullscreen(&self, on: bool) {
        self.view.set_fullscreen(on);
    }

    /// Whether the window fills the screen.
    pub fn is_fullscreen(&self) -> bool {
        self.view.is_fullscreen()
    }

    /// Maximize the window, or restore it.
    pub fn set_maximized(&self, on: bool) {
        self.view.set_maximized(on);
    }

    /// Whether the window is maximized.
    pub fn is_maximized(&self) -> bool {
        self.view.is_maximized()
    }

    /// Minimize the window.
    pub fn minimize(&self) {
        self.view.minimize();
    }

    /// Whether the window is minimized. Wayland does not tell apps, so
    /// there this is always false.
    pub fn is_minimized(&self) -> bool {
        self.view.is_minimized()
    }

    /// Take a picture of the page as the window shows it, whatever covers
    /// the window. It comes as [`Event::Snapshot`] with this `id`. A
    /// minimized window's page may not be drawn, so its picture can be
    /// stale. Linux only for now: elsewhere that event says so.
    pub fn snapshot(&self, id: u64) {
        self.view.snapshot(id);
    }

    /// Print the page to a PDF file at `path`, laid out by its print style
    /// rules, with these margins in millimetres: top, right, bottom, left.
    /// Nothing goes to a printer. How it ends comes as [`Event::Printed`]
    /// with this `id`. Linux only for now: elsewhere that event says so.
    pub fn print_to_pdf(&self, id: u64, path: &Path, margins: [f64; 4]) {
        self.view.print_to_pdf(id, path, margins);
    }

    /// Keep the window above others, or stop.
    pub fn set_always_on_top(&self, on: bool) {
        self.view.set_always_on_top(on);
    }

    /// Show the window and bring it to the front with the keyboard's focus,
    /// as far as the system lets an app.
    pub fn focus(&self) {
        self.view.focus();
    }

    /// Move the window with the pointer while its button is held: for a
    /// page that draws its own title bar, called when the button goes down
    /// on it.
    pub fn start_drag(&self) {
        self.view.start_drag();
    }

    /// Physical pixels per logical pixel on the window's screen.
    pub fn scale_factor(&self) -> f64 {
        self.view.scale_factor()
    }

    /// The part of the window's screen that panels and docks leave free, in
    /// logical pixels on the desktop.
    pub fn work_area(&self) -> Option<Area> {
        self.view.work_area()
    }
}

/// Whether `url` is on `origin`, given as `scheme://host[:port]` with no
/// path, as `window.location.origin` writes it. A policy for an app that
/// shows its own pages only: anything after the origin must begin a path,
/// query or fragment, so `https://a.test.evil` and `https://a.test@evil`
/// are not on `https://a.test`.
pub fn same_origin(url: &str, origin: &str) -> bool {
    url.strip_prefix(origin).is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '?', '#']))
}

/// What a platform backend needs from the app: where events go, and the
/// navigation policy.
pub(crate) struct Hooks {
    emit: Box<dyn Fn(Event)>,
    allow: Box<dyn Fn(&str) -> bool>,
}

impl Hooks {
    pub(crate) fn emit(&self, event: Event) {
        (self.emit)(event);
    }

    /// Whether a navigation to `url` may happen; reports it when not.
    pub(crate) fn navigate(&self, url: &str) -> bool {
        let allowed = (self.allow)(url);
        if !allowed {
            self.emit(Event::Blocked { url: url.to_string() });
        }
        allowed
    }

    /// A page asked to open another window, which never happens.
    pub(crate) fn new_window(&self, url: &str) {
        self.emit(Event::Blocked { url: url.to_string() });
    }

    /// A message from the bridge script, sent by the page at `page_url`.
    pub(crate) fn message(&self, page_url: &str, text: &str) {
        if !(self.allow)(page_url) {
            return;
        }
        if let Some(call) = parse_message(text) {
            self.emit(Event::Invoke(call));
        }
    }
}

/// The script that gives the page `wisp.invoke`. `post` is the engine's way
/// for a page to send the app a string.
pub(crate) fn bridge_script(post: &str) -> String {
    format!(
        r#"(() => {{
  if (window !== window.top || window.wisp) return;
  const post = (text) => {post};
  const pending = new Map();
  let next = 0;
  const invoke = (command, args) => new Promise((resolve, reject) => {{
    const id = ++next;
    pending.set(id, {{ resolve, reject }});
    try {{
      post(id + "\n" + String(command) + "\n" + JSON.stringify(args === undefined ? null : args));
    }} catch (error) {{
      pending.delete(id);
      reject(error);
    }}
  }});
  const settle = (id, ok, value) => {{
    const call = pending.get(id);
    if (!call) return;
    pending.delete(id);
    (ok ? call.resolve : call.reject)(value);
  }};
  Object.defineProperty(window, "wisp", {{ value: Object.freeze({{ invoke }}) }});
  Object.defineProperty(window, "__wispSettle", {{ value: settle }});
}})();"#
    )
}

/// The app's init script, made to run in the top frame only (WebView2 runs
/// injected scripts in every frame) and as the body of a function, so it
/// means the same on every engine.
pub(crate) fn init_script(source: &str) -> String {
    format!("if (window === window.top) (() => {{\n{source}\n}})();")
}

/// `id\ncommand\nargs`, as the bridge script sends a call.
fn parse_message(text: &str) -> Option<Invoke> {
    let (id, rest) = text.split_once('\n')?;
    let (command, args) = rest.split_once('\n')?;
    let id = id.parse().ok().filter(|&id| id > 0)?;
    Some(Invoke { id, command: command.to_string(), args: args.to_string() })
}

fn settle_script(id: u64, ok: bool, json: &str) -> String {
    format!("window.__wispSettle({id}, {ok}, {json});")
}

/// The README's examples, compiled as doctests.
#[doc = include_str!("../README.md")]
#[cfg(doctest)]
pub struct ReadmeDoctests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn same_origin_needs_the_whole_origin_and_nothing_glued_on() {
        let origin = "http://127.0.0.1:43210";
        let allowed = |url: &str| same_origin(url, origin);
        assert!(allowed("http://127.0.0.1:43210"));
        assert!(allowed("http://127.0.0.1:43210/"));
        assert!(allowed("http://127.0.0.1:43210/anything?else#here"));
        assert!(allowed("http://127.0.0.1:43210?q"));
        assert!(!allowed("http://127.0.0.1:432101/"), "another port");
        assert!(!allowed("http://127.0.0.1:43211/"), "another port");
        assert!(!allowed("https://127.0.0.1:43210/"), "another scheme");
        assert!(!allowed("http://localhost:43210/"), "another host");
        assert!(!allowed("http://127.0.0.1:43210.evil.test/"));
        assert!(!allowed("http://127.0.0.1:43210@evil.test/"));
        assert!(!allowed("file:///etc/passwd"));
        assert!(!allowed(""));
    }

    #[test]
    fn messages_parse_into_calls_and_malformed_ones_are_dropped() {
        assert_eq!(
            parse_message("7\nsave\n{\"a\":\"x\\ny\"}"),
            Some(Invoke { id: 7, command: "save".into(), args: "{\"a\":\"x\\ny\"}".into() })
        );
        // JSON.stringify never writes a raw newline, but a hand-made message
        // keeps everything after the second one as the arguments.
        assert_eq!(parse_message("1\nc\na\nb").unwrap().args, "a\nb");
        for bad in ["", "7", "7\nsave", "x\nsave\nnull", "-1\nsave\nnull", "0\nsave\nnull"] {
            assert_eq!(parse_message(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn calls_are_answered_only_from_allowed_pages() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = seen.clone();
        let hooks = Hooks {
            emit: Box::new(move |e| sink.borrow_mut().push(e)),
            allow: Box::new(|url: &str| same_origin(url, "https://app.test")),
        };
        hooks.message("https://evil.test/", "1\nsecret\nnull");
        hooks.message("https://app.test/page", "2\nfine\nnull");
        assert!(hooks.navigate("https://app.test/next"));
        assert!(!hooks.navigate("https://evil.test/"));
        hooks.new_window("https://app.test/popup");
        assert_eq!(
            *seen.borrow(),
            [
                Event::Invoke(Invoke { id: 2, command: "fine".into(), args: "null".into() }),
                Event::Blocked { url: "https://evil.test/".into() },
                Event::Blocked { url: "https://app.test/popup".into() },
            ]
        );
    }

    #[test]
    fn settling_calls_the_bridge() {
        assert_eq!(settle_script(3, true, "{\"x\":1}"), "window.__wispSettle(3, true, {\"x\":1});");
        assert_eq!(settle_script(4, false, "\"no\""), "window.__wispSettle(4, false, \"no\");");
        let bridge = bridge_script("window.webkit.messageHandlers.wisp.postMessage(text)");
        assert!(bridge.contains("const post = (text) => window.webkit.messageHandlers.wisp.postMessage(text);"));
        assert!(bridge.contains("\"__wispSettle\""));
    }
}
