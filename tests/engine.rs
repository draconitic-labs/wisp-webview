//! The real engine, end to end, through wisp's event loop: the init script
//! runs before the page, `wisp.invoke` resolves and rejects, navigations and
//! new windows the policy refuses do not happen, and closing goes through
//! the app.
//!
//! Needs a display and the platform's web engine. Without a display it says
//! so and passes; set `WISP_WEBVIEW_REQUIRE_DISPLAY=1` (CI does) to make that
//! a failure. A test binary of its own (`harness = false`): GTK runs on one
//! thread, once per process.

use std::time::Duration;
use wisp::prelude::*;
use wisp_webview::{Event, Webview, WebviewOptions};

const PAGE: &str = r#"<!doctype html><title>engine test</title><script>
(async () => {
  const boot = window.__BOOT__;
  const echoed = await wisp.invoke("echo", { boot, n: 41 });
  let rejected = null;
  try { await wisp.invoke("fail", null); } catch (error) { rejected = error; }
  // The engine itself refuses a window no click asked for; one a click asks
  // for comes to the policy, which refuses it too (Event::Blocked).
  window.open("http://127.0.0.1:9/popup");
  location.href = "http://127.0.0.1:9/elsewhere";
  await new Promise((done) => setTimeout(done, 200));
  await wisp.invoke("report", { echoed, rejected, still: location.protocol });
})();
</script>"#;

#[derive(Debug)]
enum Msg {
    Web(Event),
    TimedOut,
}

struct Test {
    web: Option<Webview>,
    log: Vec<String>,
}

impl App for Test {
    type Message = Msg;

    fn init(&mut self, cx: &mut Ctx<Msg>) {
        cx.after(Duration::from_secs(60), Msg::TimedOut);
        let url = format!("data:text/html,{}", encode(PAGE));
        let options = WebviewOptions::new("wisp-webview engine test", url)
            .size(640.0, 480.0)
            .min_size(320.0, 240.0)
            .app_id("dev.wisp.webview-test")
            .init_script("window.__BOOT__ = 'before the page';")
            .incognito(true);
        let allow = |url: &str| url.starts_with("data:");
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
            Event::Blocked { url } => self.log.push(format!("blocked {url}")),
            Event::Failed(why) => self.log.push(format!("failed {why}")),
        }
    }

    fn view(&self, _: WindowId) -> Element<Msg> {
        text("").into()
    }
}

/// Percent-encode for a data URL.
fn encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b".-_~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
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
    let log = run(Test { web: None, log: Vec::new() });
    for line in &log {
        println!("{line}");
    }
    let want = [
        r#"invoke echo {"boot":"before the page","n":41}"#,
        r#"blocked http://127.0.0.1:9/elsewhere"#,
        r#"invoke report {"echoed":{"got":{"boot":"before the page","n":41}},"rejected":{"code":"test.no","message":"refused"},"still":"data:"}"#,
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
