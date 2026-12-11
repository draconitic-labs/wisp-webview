//! Snapshot and print in the real engine's window: the page as a PNG of the
//! window's size, and as a PDF file laid out by its print rules. Elsewhere
//! than Linux both must say they are not there yet. Needs a display, as
//! `engine.rs` does.

use std::path::PathBuf;
use std::time::Duration;
use wisp::prelude::*;
use wisp_webview::scheme::{self, Files};
use wisp_webview::{Event, Webview, WebviewOptions};

static FILES: Files = &[(
    "index.html",
    b"<!doctype html><title>capture test</title>\
<style>body{margin:0;background:#123456;color:#fff;font:20px sans-serif}@media print{body{background:#fff;color:#000}.screen{display:none}}</style>\
<p>A page for the snapshot and the PDF.</p><p class=screen>Only on screen.</p>",
)];

#[derive(Debug)]
enum Msg {
    Web(Event),
    TimedOut,
}

struct Test {
    web: Option<Webview>,
    pdf: PathBuf,
    log: Vec<String>,
    started: bool,
}

impl App for Test {
    type Message = Msg;

    fn init(&mut self, cx: &mut Ctx<Msg>) {
        cx.after(Duration::from_secs(90), Msg::TimedOut);
        let options = WebviewOptions::new("wisp-webview capture test", scheme::url("captest", "/"))
            .size(420.0, 260.0)
            .incognito(true)
            .app_id("dev.wisp.webview-capture-test")
            .scheme("captest", scheme::serve(FILES, None));
        let origin = scheme::origin("captest");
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
            Msg::TimedOut => {
                self.log.push("timed out".into());
                cx.quit();
            }
            Msg::Web(Event::Loaded { .. }) if !self.started => {
                self.started = true;
                self.log.push(format!("minimized {}", web.is_minimized()));
                web.snapshot(7);
            }
            Msg::Web(Event::Snapshot { id, png }) => {
                if let Ok(png) = &png {
                    keep("capture.png", png);
                }
                match png {
                    Ok(png) => match png_size(&png) {
                        Some((w, h)) => {
                            let scale = web.scale_factor();
                            let shown = (f64::from(w) / scale).round() as i64 == web.size().map_or(-1, |(w, _)| w.round() as i64)
                                && (f64::from(h) / scale).round() as i64 == web.size().map_or(-1, |(_, h)| h.round() as i64);
                            self.log.push(format!("snapshot {id} png {}x{}", w, h));
                            self.log.push(format!("snapshot is the window's size: {shown}"));
                            self.log.push(format!("snapshot colour {}", if png_has_colour(&png) { "seen" } else { "absent" }));
                        }
                        None => self.log.push(format!("snapshot {id} not a png")),
                    },
                    Err(e) => self.log.push(format!("snapshot {id} error {e}")),
                }
                web.print_to_pdf(8, &self.pdf, [16.0, 18.0, 16.0, 18.0]);
            }
            Msg::Web(Event::Printed { id, result }) => {
                match result {
                    Ok(()) => {
                        let bytes = std::fs::read(&self.pdf).unwrap_or_default();
                        keep("capture.pdf", &bytes);
                        let pages = bytes.windows(10).filter(|w| w == b"/Type /Pag" || w == b"/Type/Page").count();
                        self.log.push(format!("printed {id} pdf {} pages {}", bytes.starts_with(b"%PDF-"), pages > 0));
                    }
                    Err(e) => self.log.push(format!("printed {id} error {e}")),
                }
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

/// Save a result where CI keeps its screenshots, if it asks.
fn keep(name: &str, bytes: &[u8]) {
    if let Ok(dir) = std::env::var("WISP_WEBVIEW_SHOTS") {
        let _ = std::fs::write(PathBuf::from(dir).join(name), bytes);
    }
}

/// Width and height from a PNG's header.
fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() < 24 || &png[..8] != b"\x89PNG\r\n\x1a\n" || &png[12..16] != b"IHDR" {
        return None;
    }
    Some((u32::from_be_bytes(png[16..20].try_into().ok()?), u32::from_be_bytes(png[20..24].try_into().ok()?)))
}

/// Whether the image holds more than a blank: its compressed data is not
/// tiny. A blank frame of one colour packs into a few hundred bytes.
fn png_has_colour(png: &[u8]) -> bool {
    png.len() > 1500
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
        println!("capture test skipped: no display");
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
    let dir = std::env::temp_dir().join(format!("wisp-webview-capture-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a scratch folder");
    let pdf = dir.join("page.pdf");
    let out = Arc::new(Mutex::new(Vec::new()));
    wisp::run_until_quit(Out(Test { web: None, pdf: pdf.clone(), log: Vec::new(), started: false }, out.clone())).expect("the event loop");
    let _ = std::fs::remove_file(&pdf);
    let _ = std::fs::remove_dir(&dir);
    let log = out.lock().unwrap().clone();
    for line in &log {
        println!("{line}");
    }
    let has = |s: &str| log.iter().any(|l| l == s);
    assert!(!has("timed out"), "{log:#?}");
    assert!(has("minimized false"), "{log:#?}");
    if cfg!(target_os = "linux") {
        assert!(has("snapshot is the window's size: true"), "{log:#?}");
        assert!(has("snapshot colour seen"), "{log:#?}");
        assert!(has("printed 8 pdf true pages true"), "{log:#?}");
    } else {
        let not_yet = "wisp-webview does not do this on this platform yet";
        assert!(has(&format!("snapshot 7 error {not_yet}")), "{log:#?}");
        assert!(has(&format!("printed 8 error {not_yet}")), "{log:#?}");
    }
    println!("capture test passed");
}
