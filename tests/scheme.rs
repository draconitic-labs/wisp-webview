//! An app's own scheme, end to end in the real engine: the page, its script
//! and its data come from the app's handler with no port; the handler's
//! headers apply (its Content-Security-Policy stops an inline script); a
//! missing file is a 404; `wisp.invoke` answers the scheme's page; and the
//! page's local storage is still there in the next run, because its origin
//! is the same.
//!
//! Each run is a child process, since GTK starts once per process. Needs a
//! display, as `engine.rs` does.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use wisp::prelude::*;
use wisp_webview::scheme::{self, Files, Request, Response};
use wisp_webview::{Event, Webview, WebviewOptions};

const SCHEME: &str = "wisptest";

static FILES: Files = &[
    (
        "index.html",
        br#"<!doctype html><title>scheme test</title>
<script>window.inlineRan = true;</script>
<script src="app.js"></script>"#,
    ),
    (
        "app.js",
        br#"(async () => {
  const data = await (await fetch("data/value.json")).json();
  const missing = (await fetch("nothing-here.txt")).status;
  const before = localStorage.getItem("kept");
  localStorage.setItem("kept", "from run " + window.__RUN__);
  wisp.invoke("report", {
    origin: location.origin,
    data,
    missing,
    inline: window.inlineRan === true,
    before,
  });
})();"#,
    ),
    ("data/value.json", br#"{"answer":42}"#),
];

#[derive(Debug)]
enum Msg {
    Web(Event),
    TimedOut,
}

struct Child {
    run: u32,
    dir: PathBuf,
    web: Option<Webview>,
    report: Option<String>,
}

impl App for Child {
    type Message = Msg;

    fn init(&mut self, cx: &mut Ctx<Msg>) {
        cx.after(Duration::from_secs(60), Msg::TimedOut);
        let files = scheme::serve(FILES, Some("default-src 'self'; script-src 'self'"));
        let options = WebviewOptions::new("wisp-webview scheme test", scheme::url(SCHEME, "/"))
            .size(480.0, 320.0)
            .app_id("dev.wisp.webview-scheme-test")
            .init_script(format!("window.__RUN__ = {};", self.run))
            .data_dir(&self.dir)
            .scheme(SCHEME, move |request: &Request| -> Response { files(request) });
        let origin = scheme::origin(SCHEME);
        let allow = move |url: &str| wisp_webview::same_origin(url, &origin);
        match Webview::open(options, allow, cx.proxy(), Msg::Web) {
            Ok(web) => self.web = Some(web),
            Err(e) => {
                self.report = Some(format!("open failed: {e}"));
                cx.quit();
            }
        }
    }

    fn update(&mut self, msg: Msg, cx: &mut Ctx<Msg>) {
        let Msg::Web(event) = msg else {
            self.report.get_or_insert_with(|| "timed out".into());
            return cx.quit();
        };
        let Some(web) = &mut self.web else { return };
        match event {
            Event::Invoke(call) if call.command == "report" => {
                self.report = Some(call.args);
                web.resolve(call.id, "null");
                web.close();
            }
            Event::Invoke(call) => web.reject(call.id, "null"),
            Event::CloseRequested => web.close(),
            Event::Closed => cx.quit(),
            Event::Blocked { url } => eprintln!("blocked {url}"),
            Event::Failed(why) => eprintln!("failed {why}"),
            Event::Loaded { .. } => {}
        }
    }

    fn view(&self, _: WindowId) -> Element<Msg> {
        text("").into()
    }
}

fn child(run: u32, dir: &Path) -> String {
    use std::sync::{Arc, Mutex};
    struct Out(Child, Arc<Mutex<Option<String>>>);
    impl App for Out {
        type Message = Msg;
        fn init(&mut self, cx: &mut Ctx<Msg>) {
            self.0.init(cx);
            *self.1.lock().unwrap() = self.0.report.clone();
        }
        fn update(&mut self, msg: Msg, cx: &mut Ctx<Msg>) {
            self.0.update(msg, cx);
            *self.1.lock().unwrap() = self.0.report.clone();
        }
        fn view(&self, w: WindowId) -> Element<Msg> {
            self.0.view(w)
        }
    }
    let out = Arc::new(Mutex::new(None));
    wisp::run_until_quit(Out(Child { run, dir: dir.to_path_buf(), web: None, report: None }, out.clone())).expect("the event loop");
    out.lock().unwrap().clone().unwrap_or_else(|| "no report".into())
}

fn display_present() -> bool {
    if cfg!(target_os = "linux") {
        std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some()
    } else {
        true
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let [_, flag, run, dir] = args.as_slice()
        && flag == "--child"
    {
        println!("REPORT {}", child(run.parse().expect("a run number"), Path::new(dir)));
        return;
    }
    if !display_present() {
        assert!(std::env::var_os("WISP_WEBVIEW_REQUIRE_DISPLAY").is_none(), "no display, and the test was told to need one");
        println!("scheme test skipped: no display");
        return;
    }
    let dir = std::env::temp_dir().join(format!("wisp-webview-scheme-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a data folder");
    let exe = std::env::current_exe().expect("this test's path");
    let report = |run: u32| {
        let out = Command::new(&exe).args(["--child", &run.to_string()]).arg(&dir).output().expect("the child ran");
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        eprint!("{}", String::from_utf8_lossy(&out.stderr));
        stdout.lines().find_map(|l| l.strip_prefix("REPORT ").map(str::to_string)).unwrap_or_else(|| format!("no report; stdout: {stdout}"))
    };
    let first = report(1);
    let second = report(2);
    println!("run 1: {first}\nrun 2: {second}");
    let origin = scheme::origin(SCHEME);
    let expect = |before: &str| format!(r#"{{"origin":"{origin}","data":{{"answer":42}},"missing":404,"inline":false,"before":{before}}}"#);
    assert_eq!(first, expect("null"), "first run");
    assert_eq!(second, expect(r#""from run 1""#), "second run: local storage kept, since the origin is the same");
    println!("scheme test passed");
}
