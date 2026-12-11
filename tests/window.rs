//! The window API in the real engine's window: size, position, fullscreen,
//! maximize, always on top, minimize, the work area and the scale, with
//! the Moved and Resized events, for a window without decorations.
//!
//! Fullscreen and maximize need a window manager. On Linux they are checked
//! only when `WISP_WEBVIEW_WINDOW_MANAGER=1` says one is running (CI runs
//! one in Xvfb); position is not checked on Wayland, which does not let an
//! app place its windows. Needs a display, as `engine.rs` does.

use std::time::Duration;
use wisp::prelude::*;
use wisp_webview::scheme::{self, Files};
use wisp_webview::{Event, Webview, WebviewOptions};

static FILES: Files = &[("index.html", b"<!doctype html><title>window test</title><body style='background:transparent'>")];

#[derive(Debug)]
enum Msg {
    Web(Event),
    Step(u32),
    TimedOut,
}

struct Test {
    web: Option<Webview>,
    log: Vec<String>,
    started: bool,
}

const PAUSE: Duration = Duration::from_millis(1500);

impl App for Test {
    type Message = Msg;

    fn init(&mut self, cx: &mut Ctx<Msg>) {
        cx.after(Duration::from_secs(90), Msg::TimedOut);
        let options = WebviewOptions::new("wisp-webview window test", scheme::url("wintest", "/"))
            .size(400.0, 300.0)
            .position(60.0, 50.0)
            .decorations(false)
            .always_on_top(true)
            .background([16, 32, 48, 255])
            .incognito(true)
            .app_id("dev.wisp.webview-window-test")
            .scheme("wintest", scheme::serve(FILES, None));
        let origin = scheme::origin("wintest");
        let allow = move |url: &str| wisp_webview::same_origin(url, &origin);
        match Webview::open(options, allow, cx.proxy(), Msg::Web) {
            Ok(web) => self.web = Some(web),
            Err(e) => {
                self.log.push(format!("open failed: {e}"));
                cx.quit();
            }
        }
    }

    fn update(&mut self, msg: Msg, cx: &mut Ctx<Msg>) {
        let Some(web) = &mut self.web else { return };
        let next = |cx: &mut Ctx<Msg>, step: u32| cx.after(PAUSE, Msg::Step(step));
        match msg {
            Msg::TimedOut => {
                self.log.push("timed out".into());
                cx.quit();
            }
            Msg::Web(Event::Loaded { .. }) if !self.started => {
                self.started = true;
                next(cx, 1);
            }
            Msg::Web(Event::Moved { x, y }) => self.log.push(format!("moved {x} {y}")),
            Msg::Web(Event::Resized { width, height }) => self.log.push(format!("resized {width} {height}")),
            Msg::Web(Event::CloseRequested) => web.close(),
            Msg::Web(Event::Closed) => cx.quit(),
            Msg::Web(_) => {}
            Msg::Step(1) => {
                self.log.push(format!("scale {}", web.scale_factor()));
                match web.work_area() {
                    Some(a) if a.width > 0.0 && a.height > 0.0 => self.log.push("work area ok".into()),
                    other => self.log.push(format!("work area {other:?}")),
                }
                web.set_size(520.0, 380.0);
                next(cx, 2);
            }
            Msg::Step(2) => {
                self.log.push(format!("size {:?}", web.size()));
                web.set_position(140.0, 90.0);
                next(cx, 3);
            }
            Msg::Step(3) => {
                self.log.push(format!("position {:?}", web.position()));
                web.set_fullscreen(true);
                cx.after(PAUSE * 2, Msg::Step(4));
            }
            Msg::Step(4) => {
                self.log.push(format!("fullscreen {}", web.is_fullscreen()));
                web.set_fullscreen(false);
                cx.after(PAUSE * 2, Msg::Step(5));
            }
            Msg::Step(5) => {
                self.log.push(format!("fullscreen {}", web.is_fullscreen()));
                web.set_maximized(true);
                next(cx, 6);
            }
            Msg::Step(6) => {
                self.log.push(format!("maximized {}", web.is_maximized()));
                web.set_maximized(false);
                next(cx, 7);
            }
            Msg::Step(7) => {
                self.log.push(format!("maximized {}", web.is_maximized()));
                web.set_always_on_top(false);
                web.focus();
                web.start_drag();
                web.minimize();
                next(cx, 8);
            }
            Msg::Step(_) => web.request_close(),
        }
    }

    fn view(&self, _: WindowId) -> Element<Msg> {
        text("").into()
    }
}

fn display_present() -> bool {
    if cfg!(target_os = "linux") {
        std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some()
    } else {
        true
    }
}

fn main() {
    if !display_present() {
        assert!(std::env::var_os("WISP_WEBVIEW_REQUIRE_DISPLAY").is_none(), "no display, and the test was told to need one");
        println!("window test skipped: no display");
        return;
    }
    use std::sync::{Arc, Mutex};
    struct Out(Test, Arc<Mutex<Vec<String>>>);
    impl App for Out {
        type Message = Msg;
        fn init(&mut self, cx: &mut Ctx<Msg>) {
            self.0.init(cx);
            *self.1.lock().unwrap() = self.0.log.clone();
        }
        fn update(&mut self, msg: Msg, cx: &mut Ctx<Msg>) {
            self.0.update(msg, cx);
            *self.1.lock().unwrap() = self.0.log.clone();
        }
        fn view(&self, w: WindowId) -> Element<Msg> {
            self.0.view(w)
        }
    }
    let out = Arc::new(Mutex::new(Vec::new()));
    wisp::run_until_quit(Out(Test { web: None, log: Vec::new(), started: false }, out.clone())).expect("the event loop");
    let log = out.lock().unwrap().clone();
    for line in &log {
        println!("{line}");
    }
    let has = |s: &str| log.iter().any(|l| l == s);
    let wayland = cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some() && std::env::var("GDK_BACKEND").map_or(true, |b| !b.starts_with("x11"));
    let managed = !cfg!(target_os = "linux") || std::env::var_os("WISP_WEBVIEW_WINDOW_MANAGER").is_some();
    assert!(!has("timed out"), "{log:#?}");
    assert!(has("work area ok"), "{log:#?}");
    assert!(has("size Some((520.0, 380.0))"), "{log:#?}");
    assert!(has("resized 520 380"), "{log:#?}");
    if !wayland {
        assert!(has("position Some((140.0, 90.0))"), "{log:#?}");
        assert!(has("moved 140 90"), "{log:#?}");
    }
    if managed {
        let at = |s: &str| log.iter().position(|l| l == s);
        assert!(at("fullscreen true").is_some() && at("fullscreen false") > at("fullscreen true"), "{log:#?}");
        assert!(at("maximized true").is_some() && at("maximized false") > at("maximized true"), "{log:#?}");
    }
    println!("window test passed");
}
