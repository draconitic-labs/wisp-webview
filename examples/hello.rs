//! A web page and a native wisp window in one app.
//!
//! The page's buttons call Rust through `wisp.invoke`; one of them opens a
//! wisp window beside the webview. Closing the webview ends the app.
//!
//! `cargo run --example hello`

use wisp::prelude::*;
use wisp_webview::scheme::{self, Files};
use wisp_webview::{Event, Webview, WebviewOptions};

/// The app's files. A real app builds a folder in with `scheme::embed`.
static FILES: Files = &[("index.html", PAGE.as_bytes())];

const PAGE: &str = r#"<!doctype html>
<meta charset="utf-8">
<title>Hello</title>
<style>body { font: 16px system-ui, sans-serif; margin: 2em; } button { font: inherit; margin-right: .5em; }</style>
<h1>A page in a wisp app</h1>
<p><button id="greet">Ask Rust for a greeting</button><button id="native">Open a wisp window</button></p>
<p id="out"></p>
<script>
const out = document.getElementById("out");
document.getElementById("greet").onclick = async () => {
  out.textContent = await wisp.invoke("greet", { name: navigator.userAgent.includes("Mac") ? "macOS" : "you" });
};
document.getElementById("native").onclick = async () => {
  try { await wisp.invoke("open-native", null); out.textContent = "Opened."; }
  catch (error) { out.textContent = "Refused: " + error; }
};
</script>"#;

#[derive(Clone)]
enum Msg {
    Web(Event),
    CloseNative,
}

struct Hello {
    web: Option<Webview>,
    native: Option<WindowId>,
}

impl App for Hello {
    type Message = Msg;

    fn init(&mut self, cx: &mut Ctx<Msg>) {
        // The page comes from the app itself, under its own scheme.
        let options = WebviewOptions::new("wisp-webview: hello", scheme::url("hello", "/"))
            .size(720.0, 420.0)
            .app_id("dev.wisp.webview-hello")
            .incognito(true)
            .scheme("hello", scheme::serve(FILES, Some("default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'unsafe-inline'")));
        // This app shows its own pages only.
        let origin = scheme::origin("hello");
        let allow = move |url: &str| wisp_webview::same_origin(url, &origin);
        match Webview::open(options, allow, cx.proxy(), Msg::Web) {
            Ok(web) => self.web = Some(web),
            Err(e) => {
                eprintln!("hello: no web engine: {e}");
                cx.quit();
            }
        }
    }

    fn update(&mut self, msg: Msg, cx: &mut Ctx<Msg>) {
        match msg {
            Msg::CloseNative => {
                if let Some(id) = self.native.take() {
                    cx.close_window(id);
                }
            }
            Msg::Web(event) => {
                let Some(web) = &mut self.web else { return };
                match event {
                    Event::Invoke(call) => match call.command.as_str() {
                        "greet" => {
                            // A real app parses `call.args` with its JSON library.
                            let name = if call.args.contains("macOS") { "macOS" } else { "you" };
                            web.resolve(call.id, &format!("\"Hello, {name}, from Rust.\""));
                        }
                        "open-native" if self.native.is_none() => {
                            self.native = Some(cx.open_window(WindowOptions::new("A wisp window").size(320.0, 160.0)));
                            web.resolve(call.id, "null");
                        }
                        "open-native" => web.reject(call.id, "\"it is already open\""),
                        _ => web.reject(call.id, "\"no such command\""),
                    },
                    Event::CloseRequested => web.close(),
                    Event::Closed => cx.quit(),
                    Event::Failed(why) => eprintln!("hello: {why}"),
                    _ => {}
                }
            }
        }
    }

    fn view(&self, _window: WindowId) -> Element<Msg> {
        col![text("Drawn by wisp, beside a web page."), button("Close").on_press(Msg::CloseNative)].gap(12.0).padding(24.0).into()
    }

    fn close_requested(&mut self, window: WindowId, _cx: &mut Ctx<Msg>) -> bool {
        if self.native == Some(window) {
            self.native = None;
        }
        true
    }
}

fn main() {
    wisp::run_until_quit(Hello { web: None, native: None }).expect("the event loop");
}
