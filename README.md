# wisp-webview

An add-on for [wisp](https://github.com/draconitic-labs/wisp) apps: web
content in a window, through the operating system's own web engine.

wisp draws everything itself and depends on nothing. That stays true: this
add-on is a separate crate that an app opts into when it also needs to show
a web page. It opens a window holding the system's engine and runs it on
wisp's event loop, so one app can have wisp windows and webviews side by
side, and the page talks to the app through its ordinary messages.

| Platform | Engine | How it is reached |
|---|---|---|
| Linux | WebKitGTK 4.1 in a GTK 3 window | `dlopen` when the first webview opens, so building needs no development packages; GLib's main loop joins wisp's `poll` |
| Windows | WebView2 (Microsoft Edge) | its COM interfaces, in a window of the add-on's own; wisp's loop already serves the thread's messages |
| macOS | WKWebView | the Objective-C runtime and WebKit.framework; wisp's loop already runs AppKit's |

The only crate it depends on is wisp.

## Add it

```toml
[dependencies]
wisp = { git = "https://github.com/draconitic-labs/wisp" }
wisp-webview = { git = "https://github.com/draconitic-labs/wisp-webview" }
```

Name wisp as the add-on does, with no branch, tag or rev, so that Cargo
builds one wisp for both: with two, the add-on's `Proxy` would not be the
app's. `Cargo.lock` records the commit of each, `--locked` holds a build to
it, and `cargo update -p wisp -p wisp-webview` moves both.

On Linux the user's system needs WebKitGTK 4.1 and GTK 3 (Debian and Ubuntu:
`libwebkit2gtk-4.1-0`; Fedora: `webkit2gtk4.1`); a package of the app should
depend on them, since no tool can find a library loaded at run time. Windows
10 and 11 have the WebView2 runtime; macOS has WebKit.

## Use

```rust,no_run
use wisp::prelude::*;
use wisp_webview::{Event, Webview, WebviewOptions};

enum Msg { Web(Event) }

struct Viewer { web: Option<Webview> }

impl App for Viewer {
    type Message = Msg;

    fn init(&mut self, cx: &mut Ctx<Msg>) {
        let options = WebviewOptions::new("Viewer", "https://example.com/").size(1024.0, 768.0);
        let allow = |url: &str| wisp_webview::same_origin(url, "https://example.com");
        self.web = Some(Webview::open(options, allow, cx.proxy(), Msg::Web).expect("a web engine"));
    }

    fn update(&mut self, Msg::Web(event): Msg, cx: &mut Ctx<Msg>) {
        let Some(web) = &mut self.web else { return };
        match event {
            Event::Invoke(call) if call.command == "version" => web.resolve(call.id, "\"1.0\""),
            Event::Invoke(call) => web.reject(call.id, "\"unknown command\""),
            Event::CloseRequested => web.close(),
            Event::Closed => cx.quit(),
            _ => {}
        }
    }

    fn view(&self, _: WindowId) -> Element<Msg> { text("").into() }
}

fn main() -> std::io::Result<()> {
    wisp::run_until_quit(Viewer { web: None })
}
```

`wisp::run_until_quit` runs an app that starts with no wisp window, since
its first window is the webview; the app ends when it says so. In the page:

```js
const version = await wisp.invoke("version", null);
```

`examples/hello.rs` shows a page and a wisp window together: a button in the
page opens the wisp window.

## The app's own pages

An app serves its pages itself, under a scheme of its own, with no network
port: `WebviewOptions::scheme(name, handler)` answers every address of that
scheme. The origin is the same on every run, so the page's local storage is
too.

```rust,ignore
// build.rs: build the `ui` folder into the app
fn main() { wisp_webview::scheme::embed("ui", "ui_files"); }
```

```rust,ignore
use wisp_webview::scheme;

const UI: scheme::Files = include!(concat!(env!("OUT_DIR"), "/ui_files.rs"));

let options = WebviewOptions::new("Viewer", scheme::url("viewer", "/"))
    .scheme("viewer", scheme::serve(UI, Some("default-src 'self'")));
let origin = scheme::origin("viewer");
let allow = move |url: &str| wisp_webview::same_origin(url, &origin);
```

`scheme::serve` answers `/` with `index.html` and adds the
`Content-Security-Policy` given. A handler of the app's own can answer
anything else, such as pictures from the user's files. On Linux and macOS
the address is `viewer://localhost/`. WebView2 hands an app only `http`
and `https` addresses, so on Windows it is `http://viewer.localhost/`;
`scheme::url` and `scheme::origin` give the right one.

## What a webview does

- **Options**: title, size and minimum size, position, an app id (on Linux
  the program name, Wayland app id and X11 window class, which desktops
  match to the launcher), a script that runs before the page's own on every
  load, incognito (nothing kept between runs), a folder for the engine's
  files, developer tools, the app's schemes (answered in the handler, or
  later from any thread with `scheme_async`, so a slow read does not hold
  up the window), no system title bar, always on top, and the colour
  behind the page.
- **Events**, delivered as the app's messages: close requested (the close
  button, or the page's `window.close()`), closed, a call from the page, a
  page loaded, a navigation blocked, the engine failed, the window moved,
  the page area resized, a snapshot taken and a print finished. More kinds
  may come, so a `match` needs a `_` arm.
- **Methods**: settle a call, run a script, ask to close (as the close
  button does), close, set the title; get and set the size and position,
  set the minimum size, fullscreen, maximize, minimize, always on top,
  bring to the front, move with the pointer (`start_drag`, for a page that
  draws its own title bar), the scale and the screen's work area, and
  whether the window is minimized.
- **Snapshot and print** (Linux for now): `snapshot` takes the page as the
  window shows it, as a PNG, whatever covers the window; `print_to_pdf`
  writes the page to a PDF file, laid out by its print rules, with the
  margins given, through GTK's "Print to File" printer only, so nothing
  reaches a real printer. Each answers with an event carrying the app's id.
  On Windows and macOS those events say it is not there yet.
- **File inputs** open the system's chooser on all three: WebKitGTK and
  WebView2 show their own, and on macOS the add-on shows the open panel,
  with several files or folders as the input asks.
- **Wayland** lets no app place its windows or learn where they are, so
  there `position` is `None`, `set_position` does nothing and no `Moved`
  arrives. Nor does it say when a window is minimized, so there
  `is_minimized` is false.

## The page's boundary

- Every navigation, in the top frame and the frames inside it, goes to the
  app's policy first. A refused one does not happen and arrives as
  `Event::Blocked`. `same_origin` is the policy for an app that shows its
  own pages only.
- A page never opens another window. The engines' own popup blockers refuse
  the ones no click asked for; the rest reach the policy and are refused.
- `wisp.invoke` is answered only while the window shows a page the policy
  allows. The page sends a string; it cannot name a native function, only a
  command the app chooses to understand.

## Testing an app's interface

On Linux an app can be driven through WebDriver, as a browser is, for its
own interface tests. Start it from `WebKitWebDriver` (Fedora:
`webkitgtk6.0`; Ubuntu 26.04: `webkitgtk-webdriver`) with
`WISP_WEBVIEW_AUTOMATION=1` in the environment and `browserName`
`wisp-webview`; the webview then hands its page to the session. Without
that variable nothing changes. `ci/webdriver.py` drives `examples/hello`
this way: a WebDriver click goes through `wisp.invoke` to Rust and the
answer shows in the page.

## Testing

All of these drive the real engine through wisp's loop and need a display.
They pass on Linux in headless sway (Wayland) and under Xvfb with a window
manager (X11), and on GitHub's Ubuntu, Windows and macOS runners.

- `tests/engine.rs`: the init script runs first, calls resolve and reject,
  refused navigations and windows do not happen, a script the app runs
  reaches the page, and closing goes through the app.
- `tests/scheme.rs`: the page, its script and its data come from the app's
  scheme; the handler's Content-Security-Policy stops an inline script; a
  missing file is a 404; and local storage is still there in a second run.
- `tests/window.rs`: size, position, fullscreen, maximize, always on top and
  minimize, with the Moved and Resized events, for a window without a
  title bar. Fullscreen and maximize are checked where a window manager
  runs (`WISP_WEBVIEW_WINDOW_MANAGER=1`).
- `tests/scheme_async.rs`: a scheme answered later, from other threads,
  while the window's loop goes on (Linux); a dropped responder answers
  with a 500.
- `tests/capture.rs`: a snapshot is a PNG of the window's size with the
  page in it, and the page prints to a one-page PDF by its print rules
  (Linux); elsewhere both say they are not there yet.
- `tests/file_input.rs` (macOS): a real click opens the open panel, Escape
  cancels it and the page hears the cancel, then a file chosen by its path
  reaches the page with its content.

## License

MIT
