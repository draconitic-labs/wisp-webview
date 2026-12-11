//! The real engine, end to end, through wisp's event loop: the init script
//! runs before the page, `wisp.invoke` resolves and rejects, navigations and
//! new windows the policy refuses do not happen, a script the app runs
//! reaches the page, and closing goes through the app.
//!
//! Needs a display and the platform's web engine. Without a display it says
//! so and passes; set `WISP_WEBVIEW_REQUIRE_DISPLAY=1` (CI does) to make that
//! a failure. A test binary of its own (`harness = false`): GTK runs on one
//! thread, once per process.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;
use wisp::prelude::*;
use wisp_webview::{Event, Webview, WebviewOptions};

const PAGE: &str = r#"<!doctype html><title>engine test</title><script>
(async () => {
  wisp.invoke("engine", navigator.userAgent);
  const boot = window.__BOOT__;
  const echoed = await wisp.invoke("echo", { boot, n: 41 });
  let rejected = null;
  try { await wisp.invoke("fail", null); } catch (error) { rejected = error; }
  // Called by the app once the navigation below is refused.
  window.finish = () => wisp.invoke("report", { echoed, rejected, still: location.pathname });
  // Some engines refuse a window no click asked for themselves; the rest
  // come to the policy, which refuses them (Event::Blocked). Port 2 is
  // another origin, and not one of the ports engines refuse outright.
  window.open("http://127.0.0.1:2/popup");
  location.href = "http://127.0.0.1:2/elsewhere";
})();
</script>"#;

#[derive(Debug)]
enum Msg {
    Web(Event),
    TimedOut,
}

struct Test {
    /// Where the page is served, as `http://127.0.0.1:port`.
    origin: String,
    web: Option<Webview>,
    log: Vec<String>,
}

impl App for Test {
    type Message = Msg;

    fn init(&mut self, cx: &mut Ctx<Msg>) {
        cx.after(Duration::from_secs(60), Msg::TimedOut);
        let options = WebviewOptions::new("wisp-webview engine test", format!("{}/", self.origin))
            .size(640.0, 480.0)
            .min_size(320.0, 240.0)
            .app_id("dev.wisp.webview-test")
            .init_script("window.__BOOT__ = 'before the page';")
            .incognito(true);
        let origin = self.origin.clone();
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
        let Msg::Web(event) = msg else {
            self.log.push("timed out".into());
            return cx.quit();
        };
        let Some(web) = &mut self.web else { return };
        match &event {
            Event::Invoke(call) => {
                self.log.push(format!("invoke {} {}", call.command, call.args));
                match call.command.as_str() {
                    "echo" => web.resolve(call.id, &format!("{{\"got\":{}}}", call.args)),
                    "fail" => web.reject(call.id, r#"{"code":"test.no","message":"refused"}"#),
                    "report" => web.request_close(),
                    "engine" => web.resolve(call.id, "null"),
                    _ => web.reject(call.id, "null"),
                }
            }
            Event::CloseRequested => {
                self.log.push("close requested".into());
                web.close();
            }
            Event::Closed => {
                self.log.push("closed".into());
                cx.quit();
            }
            Event::Loaded { .. } => self.log.push("loaded".into()),
            Event::Blocked { url } => {
                self.log.push(format!("blocked {url}"));
                if url.ends_with("/elsewhere") {
                    web.eval("finish()");
                }
            }
            Event::Failed(why) => self.log.push(format!("failed {why}")),
            _ => {}
        }
    }

    fn view(&self, _: WindowId) -> Element<Msg> {
        text("").into()
    }
}

/// Serve `PAGE` on a loopback port, as an app serves its own pages, and
/// return the origin.
fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let origin = format!("http://{}", listener.local_addr().expect("its address"));
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = [0u8; 8192];
            let _ = stream.read(&mut request);
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", PAGE.len());
            let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(PAGE.as_bytes()));
        }
    });
    origin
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
        println!("engine test skipped: no display");
        return;
    }
    let log = run(Test { origin: serve(), web: None, log: Vec::new() });
    for line in &log {
        println!("{line}");
    }
    let want = [
        r#"invoke echo {"boot":"before the page","n":41}"#,
        r#"blocked http://127.0.0.1:2/elsewhere"#,
        r#"invoke report {"echoed":{"got":{"boot":"before the page","n":41}},"rejected":{"code":"test.no","message":"refused"},"still":"/"}"#,
        "close requested",
        "closed",
    ];
    let mut at = 0;
    for line in &log {
        if at < want.len() && line == want[at] {
            at += 1;
        }
    }
    assert_eq!(at, want.len(), "expected, in order: {want:#?}\ngot: {log:#?}");
    assert!(log.iter().any(|l| l == "loaded"), "no load finished: {log:#?}");
    assert!(log.iter().any(|l| l == "invoke fail null"), "{log:#?}");
    assert!(!log.iter().any(|l| l.contains("/popup") && !l.starts_with("blocked")), "{log:#?}");
    println!("engine test passed");
}

/// Run the app and return its log.
fn run(app: Test) -> Vec<String> {
    use std::sync::{Arc, Mutex};
    struct Logged {
        inner: Test,
        out: Arc<Mutex<Vec<String>>>,
    }
    impl App for Logged {
        type Message = Msg;
        fn init(&mut self, cx: &mut Ctx<Msg>) {
            self.inner.init(cx);
            *self.out.lock().unwrap() = self.inner.log.clone();
        }
        fn update(&mut self, msg: Msg, cx: &mut Ctx<Msg>) {
            self.inner.update(msg, cx);
            *self.out.lock().unwrap() = self.inner.log.clone();
        }
        fn view(&self, w: WindowId) -> Element<Msg> {
            self.inner.view(w)
        }
    }
    let out = Arc::new(Mutex::new(Vec::new()));
    wisp::run_until_quit(Logged { inner: app, out: out.clone() }).expect("the event loop");
    out.lock().unwrap().clone()
}
