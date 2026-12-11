//! macOS: a page's file input opens the open panel, and what is chosen
//! there reaches the page. A real click (Core Graphics) on a label that
//! covers the page opens the panel; Escape cancels it, which must let the
//! next click open another; then a file is chosen by its path and the page
//! reports its name and content. WebKitGTK and WebView2 show their own
//! choosers, so elsewhere this test does nothing.
//!
//! Needs a session that accepts posted input, as GitHub's macOS runners do.

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("file input test: macOS only");
}

#[cfg(target_os = "macos")]
fn main() {
    mac::main();
}

#[cfg(target_os = "macos")]
mod mac {
    use std::time::Duration;
    use wisp::prelude::*;
    use wisp_webview::scheme::{self, Files};
    use wisp_webview::{Event, Webview, WebviewOptions};

    const DIR: &str = "/tmp/wisp-webview-file-input";

    static FILES: Files = &[(
        "index.html",
        br#"<!doctype html><title>file input test</title>
<style>label { position: fixed; inset: 0; display: grid; place-items: center; font: 32px sans-serif; background: #ddd; }</style>
<label for="f">choose a file</label><input id="f" type="file" style="display:none">
<script>
const f = document.getElementById("f");
document.querySelector("label").addEventListener("click", () => wisp.invoke("clicked", null));
f.addEventListener("cancel", () => wisp.invoke("cancelled", null));
f.addEventListener("change", async () => {
  const file = f.files[0];
  wisp.invoke("chosen", { name: file.name, text: await file.text() });
});
wisp.invoke("ready", null);
</script>"#,
    )];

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
            cx.after(Duration::from_secs(90), Msg::TimedOut);
            let options = WebviewOptions::new("wisp-webview file input test", scheme::url("fitest", "/"))
                .size(900.0, 700.0)
                .incognito(true)
                .scheme("fitest", scheme::serve(FILES, None));
            let origin = scheme::origin("fitest");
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
            match event {
                Event::Invoke(call) => {
                    println!("invoke {} {}", call.command, call.args);
                    self.log.push(format!("{} {}", call.command, call.args));
                    web.resolve(call.id, "null");
                    match call.command.as_str() {
                        "ready" => {
                            std::thread::spawn(driver);
                        }
                        "chosen" => web.close(),
                        _ => {}
                    }
                }
                Event::CloseRequested => web.close(),
                Event::Closed => cx.quit(),
                other => println!("event {other:?}"),
            }
        }

        fn view(&self, _: WindowId) -> Element<Msg> {
            text("").into()
        }
    }

    fn pause(ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    fn shot(name: &str) {
        if let Ok(dir) = std::env::var("WISP_WEBVIEW_SHOTS") {
            let _ = std::process::Command::new("screencapture").args(["-x", &format!("{dir}/{name}.png")]).status();
        }
    }

    /// Click the page until a panel is open (its Cancel button shows it),
    /// at most three times.
    fn open_panel(name: &str) {
        for attempt in 1..=3 {
            post::click_screen_centre();
            pause(2500);
            let open = ax::has_button("Cancel");
            println!("driver: {name}, click {attempt}: panel {}", if open { "open" } else { "not open" });
            shot(&format!("{name}-{attempt}"));
            if open {
                return;
            }
        }
    }

    /// Click the page, cancel the panel, click again, and choose the file.
    fn driver() {
        pause(1500);
        open_panel("1-panel");
        post::key(post::ESCAPE, 0);
        pause(1500);
        open_panel("2-panel-again");
        post::key(post::G, post::COMMAND | post::SHIFT);
        pause(1500);
        post::type_text(&format!("{DIR}/pick.txt"));
        pause(800);
        post::key(post::RETURN, 0);
        pause(1500);
        shot("3-picked");
        println!("driver: press Open: {}", ax::press_button("Open"));
    }

    pub fn main() {
        std::fs::create_dir_all(DIR).expect("a folder");
        std::fs::write(format!("{DIR}/pick.txt"), "picked through the panel").expect("the file");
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
        wisp::run_until_quit(Out(Test { web: None, log: Vec::new() }, out.clone())).expect("the event loop");
        let log = out.lock().unwrap().clone();
        println!("{log:#?}");
        let chosen = log.iter().position(|l| l == r#"chosen {"name":"pick.txt","text":"picked through the panel"}"#);
        assert!(chosen.is_some(), "the chosen file did not reach the page: {log:#?}");
        // WebKit reports a cancel on recent macOS; on older ones the second
        // panel opening at all is the proof that the first was answered.
        println!("cancel reported: {}", log.iter().any(|l| l.starts_with("cancelled")));
        println!("file input test passed");
    }

    /// Input through Core Graphics (CGEvent.h), posted where hardware input
    /// enters.
    mod post {
        use std::ffi::c_void;
        use std::ptr::null;

        type Ref = *const c_void;

        pub const RETURN: u16 = 0x24;
        pub const ESCAPE: u16 = 0x35;
        pub const G: u16 = 0x05;
        pub const SHIFT: u64 = 0x0002_0000;
        pub const COMMAND: u64 = 0x0010_0000;
        const LEFT_DOWN: u32 = 1;
        const LEFT_UP: u32 = 2;

        #[repr(C)]
        #[derive(Clone, Copy)]
        struct Point {
            x: f64,
            y: f64,
        }

        #[repr(C)]
        struct Rect {
            origin: Point,
            size: Point,
        }

        #[link(name = "CoreGraphics", kind = "framework")]
        unsafe extern "C" {
            fn CGMainDisplayID() -> u32;
            fn CGDisplayBounds(display: u32) -> Rect;
            fn CGEventCreateMouseEvent(source: Ref, kind: u32, at: Point, button: u32) -> Ref;
            fn CGEventCreateKeyboardEvent(source: Ref, key: u16, down: bool) -> Ref;
            fn CGEventSetFlags(event: Ref, flags: u64);
            fn CGEventKeyboardSetUnicodeString(event: Ref, len: usize, chars: *const u16);
            fn CGEventPost(tap: u32, event: Ref);
        }

        #[link(name = "CoreFoundation", kind = "framework")]
        unsafe extern "C" {
            fn CFRelease(r: Ref);
            fn CFRetain(r: Ref) -> Ref;
        }

        /// # Safety
        /// `r` is a live Core Foundation object.
        pub unsafe fn retain(r: Ref) -> Ref {
            // SAFETY: as the caller vouches.
            unsafe { CFRetain(r) }
        }

        /// Click the middle of the main display, where the window is.
        pub fn click_screen_centre() {
            // SAFETY: the main display's bounds; each event is released
            // after posting.
            unsafe {
                let b = CGDisplayBounds(CGMainDisplayID());
                let at = Point { x: b.origin.x + b.size.x / 2.0, y: b.origin.y + b.size.y / 2.0 };
                for kind in [LEFT_DOWN, LEFT_UP] {
                    let e = CGEventCreateMouseEvent(null(), kind, at, 0);
                    if !e.is_null() {
                        CGEventPost(0, e);
                        CFRelease(e);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(60));
                }
            }
        }

        fn press(code: u16, flags: u64, text: Option<&[u16]>) {
            for down in [true, false] {
                // SAFETY: no source; the event is released after posting;
                // the text lives for the call.
                unsafe {
                    let e = CGEventCreateKeyboardEvent(null(), code, down);
                    if e.is_null() {
                        continue;
                    }
                    CGEventSetFlags(e, flags);
                    if let Some(t) = text {
                        CGEventKeyboardSetUnicodeString(e, t.len(), t.as_ptr());
                    }
                    CGEventPost(0, e);
                    CFRelease(e);
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
        }

        pub fn key(code: u16, flags: u64) {
            press(code, flags, None);
        }

        pub fn type_text(s: &str) {
            for c in s.chars() {
                let mut buf = [0u16; 2];
                press(0, 0, Some(&*c.encode_utf16(&mut buf)));
            }
        }
    }

    /// A button pressed through the accessibility API (AXUIElement.h), as a
    /// screen reader would: Return does not always reach the panel's Open
    /// button after Go to Folder.
    mod ax {
        use std::ffi::c_void;
        use std::ptr::null;

        type Ref = *const c_void;

        #[link(name = "ApplicationServices", kind = "framework")]
        unsafe extern "C" {
            fn AXUIElementCreateApplication(pid: i32) -> Ref;
            fn AXUIElementCopyAttributeValue(el: Ref, attr: Ref, out: *mut Ref) -> i32;
            fn AXUIElementPerformAction(el: Ref, action: Ref) -> i32;
        }

        #[link(name = "CoreFoundation", kind = "framework")]
        unsafe extern "C" {
            fn CFStringCreateWithBytes(alloc: Ref, bytes: *const u8, len: isize, encoding: u32, external: u8) -> Ref;
            fn CFArrayGetCount(a: Ref) -> isize;
            fn CFArrayGetValueAtIndex(a: Ref, i: isize) -> Ref;
            fn CFEqual(a: Ref, b: Ref) -> u8;
            fn CFRelease(r: Ref);
        }

        struct Cf(Ref);

        impl Drop for Cf {
            fn drop(&mut self) {
                // SAFETY: an object this module created or copied.
                unsafe { CFRelease(self.0) }
            }
        }

        fn string(s: &str) -> Cf {
            // SAFETY: UTF-8 bytes, copied.
            Cf(unsafe { CFStringCreateWithBytes(null(), s.as_ptr(), s.len() as isize, 0x0800_0100, 0) })
        }

        fn attr(el: &Cf, name: &str) -> Option<Cf> {
            let mut out = null();
            // SAFETY: a live element and attribute name; the copy is ours.
            (unsafe { AXUIElementCopyAttributeValue(el.0, string(name).0, &mut out) } == 0 && !out.is_null()).then(|| Cf(out))
        }

        fn is(v: &Cf, s: &str) -> bool {
            // SAFETY: two live objects.
            unsafe { CFEqual(v.0, string(s).0) != 0 }
        }

        fn children(el: &Cf, name: &str) -> Vec<Cf> {
            let Some(list) = attr(el, name) else { return Vec::new() };
            // SAFETY: an array of elements, each retained for its `Cf`.
            (0..unsafe { CFArrayGetCount(list.0) }).map(|i| Cf(unsafe { super::post::retain(CFArrayGetValueAtIndex(list.0, i)) })).collect()
        }

        fn find(el: &Cf, title: &str, depth: u32) -> Option<Cf> {
            for k in children(el, "AXChildren") {
                if attr(&k, "AXRole").is_some_and(|r| is(&r, "AXButton")) && attr(&k, "AXTitle").is_some_and(|t| is(&t, title)) {
                    return Some(k);
                }
                if depth > 0
                    && let Some(b) = find(&k, title, depth - 1)
                {
                    return Some(b);
                }
            }
            None
        }

        /// Whether any window of this app has a button titled `title`.
        pub fn has_button(title: &str) -> bool {
            // SAFETY: an element for this process.
            let app = Cf(unsafe { AXUIElementCreateApplication(std::process::id() as i32) });
            children(&app, "AXWindows").iter().any(|w| find(w, title, 12).is_some())
        }

        pub fn press_button(title: &str) -> String {
            // SAFETY: an element for this process.
            let app = Cf(unsafe { AXUIElementCreateApplication(std::process::id() as i32) });
            let Some(button) = children(&app, "AXWindows").iter().find_map(|w| find(w, title, 12)) else {
                return format!("no button titled {title}");
            };
            // SAFETY: a live element and action name.
            match unsafe { AXUIElementPerformAction(button.0, string("AXPress").0) } {
                0 => "pressed".into(),
                e => format!("error {e}"),
            }
        }
    }
}
