# wisp-webview

Use the operating system's web engine to show a page in a [wisp](https://github.com/draconitic-labs/wisp) desktop app. Native windows and webviews share one event loop, so a button in a page can open a native window or ask Rust for a result. The [hello example](examples/hello.rs) shows both kinds of window together.

## Add it

Add these dependencies to `Cargo.toml`. The only Rust crate that wisp-webview depends on is wisp.

```toml
[dependencies]
wisp = { git = "https://github.com/draconitic-labs/wisp" }
wisp-webview = { git = "https://github.com/draconitic-labs/wisp-webview" }
```

Keep the same Git URL for wisp in both places. Adding a branch, tag or revision to one declaration can make Cargo build two copies. Then the app and the webview have different `Proxy` types, even if their source is identical.

Commit `Cargo.lock` and build with `--locked` to keep both revisions fixed. To update them together, run `cargo update -p wisp -p wisp-webview`.

### Runtime requirements

- **Linux** uses WebKitGTK 4.1 in a GTK 3 window. The first webview loads WebKitGTK with `dlopen` and integrates GLib's event loop with wisp's `poll`. You can build without the development packages. Declare the runtime dependencies when packaging the app because automatic dependency detection can miss libraries loaded at runtime. The WebKitGTK package is `libwebkit2gtk-4.1-0` on Debian and Ubuntu and `webkit2gtk4.1` on Fedora.
- **Windows** uses the Microsoft Edge WebView2 runtime through COM. The webview has its own window, and wisp handles the thread's messages. Windows 10 and 11 normally include this runtime.
- **macOS** uses WKWebView through WebKit.framework and the Objective-C runtime. wisp already runs the AppKit event loop.

## Open a page and handle a call

This viewer opens a webview first. `wisp::run_until_quit` lets the app start without a separate native window. The app checks the origin, answers the `version` command and rejects unknown commands. When the window finishes closing, it quits.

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

From an allowed page, call Rust with `wisp.invoke`. The promise resolves to the version string the app supplied.

```js
const version = await wisp.invoke("version", null);
```

### Navigation and permissions

The app's policy checks navigation in the main frame and its child frames. A refused navigation produces `Event::Blocked`. Use `same_origin` to limit an app to its own pages.

Pages cannot open another window directly. The engine blocks unsolicited popups, and the add-on refuses the remaining requests after consulting the policy.

The app answers `wisp.invoke` only while the window shows an allowed page. The page supplies a command string. Rust decides which commands it recognizes and what each one can do.

## Serve files bundled with the app

An app can handle its own URLs without listening on a network port. A stable origin lets the page reuse local storage between runs.

To embed a folder at build time, make `wisp-webview` available to `build.rs` as well. Use the same Git URL under `[build-dependencies]` in `Cargo.toml`.

```rust,ignore
// build.rs: build the `ui` folder into the app
fn main() { wisp_webview::scheme::embed("ui", "ui_files"); }
```

Load the generated file list and register a handler for the `viewer` scheme.

```rust,ignore
use wisp_webview::scheme;

const UI: scheme::Files = include!(concat!(env!("OUT_DIR"), "/ui_files.rs"));

let options = WebviewOptions::new("Viewer", scheme::url("viewer", "/"))
    .scheme("viewer", scheme::serve(UI, Some("default-src 'self'")));
let origin = scheme::origin("viewer");
let allow = move |url: &str| wisp_webview::same_origin(url, &origin);
```

`scheme::serve` maps `/` to `index.html` and adds the supplied `Content-Security-Policy`. You can supply a custom handler for other resources. Use `scheme_async` when a slow read should finish on another thread.

On Linux and macOS, this example opens `viewer://localhost/`. WebView2 hands only HTTP and HTTPS requests to the app, so Windows uses `http://viewer.localhost/`. The `scheme::url` and `scheme::origin` helpers choose the appropriate form.

## Control a webview

### Window settings

At creation, choose the title, size, minimum size, position, background color, title bar and whether the window stays on top. On Linux the application ID also sets the program name, Wayland app ID and X11 window class used to match the desktop launcher.

You can choose an engine data folder, use incognito mode to discard data between runs, enable developer tools and run an initialization script before the page's scripts on every load.

At runtime, the app can change the title, size, position and minimum size. It can enter fullscreen mode, maximize, minimize, raise the window or keep it on top. For a custom title bar, `start_drag` moves the window with the pointer. The app can also query display scale, usable screen area and minimized state.

Wayland leaves placement to the compositor. There, `position` returns `None`, `set_position` has no effect and the app receives no `Moved` event. Wayland also withholds the minimized state, so `is_minimized` returns false.

### Events and page operations

Events arrive as app messages. They report page loads, blocked navigation, calls, engine failures, moves, resizes, completed snapshots and print results. Include a `_` arm when matching events so the app can handle new variants.

A close request and a closed window are separate events. The window's close button, `window.close()` and a request from Rust give the app a chance to respond before closing. Rust can also close the window directly, run a script or resolve or reject a call.

File inputs open the system chooser. WebKitGTK and WebView2 provide their own integration. On macOS the add-on opens the system panel and allows multiple files or folders when the input requests them.

### Capture and print

On Linux, `snapshot` captures the visible page as a PNG even if another window covers it. `print_to_pdf` uses the page's print layout and the requested margins. It sends the result only to GTK's “Print to File” destination.

Both operations return an event carrying the ID supplied by the app. On Windows and macOS the event reports that the operation is unavailable.

## Test an app's interface

On Linux, start the app from `WebKitWebDriver` with `WISP_WEBVIEW_AUTOMATION=1` and `browserName` set to `wisp-webview`. The driver comes from `webkitgtk6.0` on Fedora and `webkitgtk-webdriver` on Ubuntu 26.04. The webview joins a session only when you enable this option.

[The WebDriver example](ci/webdriver.py) clicks a button in `examples/hello`. The click reaches Rust through `wisp.invoke`, and the page displays the reply.

## Test the crate

The integration tests run the system engine through wisp's event loop and need a display. They have run under headless sway on Wayland, Xvfb with a window manager on X11 and GitHub's Ubuntu, Windows and macOS runners.

- [Engine](tests/engine.rs) checks script order, replies and rejections, navigation, blocked windows, script execution and closing.
- [Scheme](tests/scheme.rs) checks bundled pages, scripts, data, the security policy, missing files and storage across runs.
- [Window](tests/window.rs) checks a window without a title bar, including position, size, move and resize events, always-on-top mode and minimization. Set `WISP_WEBVIEW_WINDOW_MANAGER=1` with a window manager to check fullscreen and maximize.
- [Asynchronous scheme](tests/scheme_async.rs) checks that the Linux event loop continues while another thread responds. Dropping the responder produces HTTP 500.
- [Capture](tests/capture.rs) checks the PNG dimensions and page content and a one-page PDF on Linux. On other platforms it checks that both operations report their absence.
- [File input](tests/file_input.rs) on macOS checks that a click opens the chooser, Escape reports cancellation and a selected file reaches the page with its contents.

## License

wisp-webview uses the [MIT License](LICENSE).
