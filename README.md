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

## What a webview does

- **Options**: title, size and minimum size, an app id (on Linux the program
  name, Wayland app id and X11 window class, which desktops match to the
  launcher), a script that runs before the page's own on every load,
  incognito (nothing kept between runs), a folder for the engine's files,
  and developer tools.
- **Events**, delivered as the app's messages: close requested, closed, a
  call from the page, a page loaded, a navigation blocked, the engine
  failed.
- **Methods**: settle a call, run a script, ask to close (as the close
  button does), close, set the title.
- **Not yet**: on macOS a page's file input opens nothing, since WKWebView
  shows a file panel only through a delegate method the add-on does not
  have. WebKitGTK and WebView2 show their own.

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

## Testing

`tests/engine.rs` drives the real engine through wisp's loop, on a page
served from a loopback port as an app serves its own: the init script runs
first, calls resolve and reject, refused navigations and windows do not
happen, a script the app runs reaches the page, and closing goes through
the app. It needs a display. It passes on Linux in headless sway (Wayland)
and under Xvfb (X11), and on GitHub's Ubuntu, Windows and macOS runners.

## License

MIT
