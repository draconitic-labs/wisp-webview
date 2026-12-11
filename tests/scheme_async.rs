//! A scheme answered later: the page comes from a thread, one request is
//! answered 300 ms later from another while the window's loop goes on (on
//! Linux), one responder is dropped (a 500), and one is answered at once.
//! Needs a display, as `engine.rs` does.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;
use wisp::prelude::*;
use wisp_webview::scheme::{self, Response};
use wisp_webview::{Event, Webview, WebviewOptions};

const PAGE: &str = "<!doctype html><title>later test</title><script>
const get = (p) => fetch(p).then(async (r) => r.status + ' ' + await r.text(), (e) => 'error ' + e);
Promise.all([get('/slow'), get('/dropped'), get('/fast')]).then(([slow, dropped, fast]) =>
  window.wisp.invoke('result', { slow, dropped, fast }));
</script>";

#[derive(Debug)]
enum Msg {
    Web(Event),
    Tick,
    TimedOut,
}

struct Test {
    web: Option<Webview>,
    ticks: Rc<Cell<u32>>,
    asked_at: Rc<Cell<Option<u32>>>,
    log: Vec<String>,
}

impl App for Test {
    type Message = Msg;

    fn init(&mut self, cx: &mut Ctx<Msg>) {
        cx.after(Duration::from_secs(60), Msg::TimedOut);
        cx.after(Duration::from_millis(20), Msg::Tick);
        let (ticks, asked_at) = (self.ticks.clone(), self.asked_at.clone());
        let options = WebviewOptions::new("wisp-webview later test", scheme::url("later", "/"))
            .size(320.0, 200.0)
            .incognito(true)
            .app_id("dev.wisp.webview-later-test")
            .scheme_async("later", move |request, responder| match request.path.as_str() {
                "/" => {
                    std::thread::spawn(move || responder.respond(Response::ok("text/html; charset=utf-8", PAGE)));
                }
                "/slow" => {
                    asked_at.set(Some(ticks.get()));
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(300));
                        responder.respond(Response::ok("text/plain", "answered later"));
                    });
                }
                "/dropped" => drop(responder),
                _ => responder.respond(Response::ok("text/plain", "answered at once")),
            });
        let origin = scheme::origin("later");
        match Webview::open(options, move |url| wisp_webview::same_origin(url, &origin), cx.proxy(), Msg::Web) {
            Ok(web) => self.web = Some(web),
            Err(e) => {
                self.log.push(format!("open failed: {e}"));
                cx.quit();
            }
        }
    }

    fn update(&mut self, msg: Msg, cx: &mut Ctx<Msg>) {
        let Some(web) = &mut self.web else { return };
        match msg {
            Msg::Tick => {
                self.ticks.set(self.ticks.get() + 1);
                cx.after(Duration::from_millis(20), Msg::Tick);
            }
            Msg::TimedOut => {
                self.log.push("timed out".into());
                cx.quit();
            }
            Msg::Web(Event::Invoke(call)) if call.command == "result" => {
                self.log.push(call.args.clone());
                let waited = self.asked_at.get().map(|at| self.ticks.get() - at);
                self.log.push(format!("loop ran while waiting: {}", waited.is_some_and(|n| n >= 5)));
                web.resolve(call.id, "null");
                web.request_close();
            }
            Msg::Web(Event::CloseRequested) => web.close(),
            Msg::Web(Event::Closed) => cx.quit(),
            Msg::Web(_) => {}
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
        println!("later test skipped: no display");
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
    let test = Test { web: None, ticks: Rc::new(Cell::new(0)), asked_at: Rc::new(Cell::new(None)), log: Vec::new() };
    wisp::run_until_quit(Out(test, out.clone())).expect("the event loop");
    let log = out.lock().unwrap().clone();
    for line in &log {
        println!("{line}");
    }
    let has = |s: &str| log.iter().any(|l| l == s);
    assert!(!has("timed out"), "{log:#?}");
    assert!(has(r#"{"slow":"200 answered later","dropped":"500 the app gave no answer","fast":"200 answered at once"}"#), "{log:#?}");
    if cfg!(target_os = "linux") {
        assert!(has("loop ran while waiting: true"), "{log:#?}");
    }
    println!("later test passed");
}
