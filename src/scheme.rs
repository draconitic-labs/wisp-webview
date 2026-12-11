//! Addresses the app answers itself: its own files, and anything else it
//! serves under a scheme of its own, with no network port.
//!
//! An app names a scheme with [`WebviewOptions::scheme`](crate::WebviewOptions::scheme)
//! and answers each [`Request`] for it with a [`Response`]. The page's origin
//! stays the same from one run to the next, so its local storage does too.
//! [`url`] gives the address of a path under the scheme, which differs by
//! platform: WebView2 hands an app only `http` and `https` addresses, so on
//! Windows a scheme `app` is served as `http://app.localhost/`.

use std::fmt;
use std::path::Path;
use std::rc::Rc;

/// A request the page made for an address of the app's scheme.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// `GET`, `POST` and so on.
    pub method: String,
    /// The whole address.
    pub url: String,
    /// The path, from its first `/`, without the query or fragment, and
    /// still percent-encoded.
    pub path: String,
}

impl Request {
    /// The request for `url`, its path read from the address.
    pub(crate) fn new(method: &str, url: &str) -> Request {
        Request { method: if method.is_empty() { "GET".into() } else { method.to_string() }, url: url.to_string(), path: path_of(url).to_string() }
    }

    /// The path with its percent-escapes decoded, or `None` when they do not
    /// decode to UTF-8.
    pub fn decoded_path(&self) -> Option<String> {
        percent_decode(&self.path)
    }
}

/// The app's answer to a [`Request`].
#[derive(Clone, PartialEq, Eq)]
pub struct Response {
    /// The HTTP status.
    pub status: u16,
    /// The `Content-Type`.
    pub content_type: String,
    /// More headers, such as `Content-Security-Policy`.
    pub headers: Vec<(String, String)>,
    /// The content.
    pub body: Vec<u8>,
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response").field("status", &self.status).field("content_type", &self.content_type).field("headers", &self.headers).field("body", &format_args!("{} bytes", self.body.len())).finish()
    }
}

impl Response {
    /// A response with this status, type and content.
    pub fn new(status: u16, content_type: impl Into<String>, body: impl Into<Vec<u8>>) -> Response {
        Response { status, content_type: content_type.into(), headers: Vec::new(), body: body.into() }
    }

    /// `200 OK` with this type and content.
    pub fn ok(content_type: impl Into<String>, body: impl Into<Vec<u8>>) -> Response {
        Response::new(200, content_type, body)
    }

    /// `404 Not Found`.
    pub fn not_found() -> Response {
        Response::new(404, "text/plain; charset=utf-8", "not found")
    }

    /// The same response with one more header.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Response {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// The reason phrase of the status, for engines that want one.
    #[cfg_attr(target_os = "macos", expect(dead_code, reason = "NSHTTPURLResponse takes no reason phrase"))]
    pub(crate) fn reason(&self) -> &'static str {
        match self.status {
            200 => "OK",
            204 => "No Content",
            206 => "Partial Content",
            301 => "Moved Permanently",
            302 => "Found",
            304 => "Not Modified",
            400 => "Bad Request",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            500 => "Internal Server Error",
            _ => "",
        }
    }
}

/// How an app answers its scheme.
pub(crate) type Handler = Rc<dyn Fn(&Request) -> Response>;

/// How an app answers its scheme later: see
/// [`WebviewOptions::scheme_async`](crate::WebviewOptions::scheme_async).
pub(crate) type Later = Rc<dyn Fn(Request, Responder)>;

/// A scheme and the app's handler for it.
#[derive(Clone)]
pub(crate) struct Scheme {
    pub(crate) name: String,
    pub(crate) handler: Handler,
    /// Set for a scheme answered later, which the Linux backend serves
    /// without waiting; elsewhere `handler` waits for its answer.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) later: Option<Later>,
}

/// The answer to one request, given later, from any thread: see
/// [`WebviewOptions::scheme_async`](crate::WebviewOptions::scheme_async).
/// Dropping it unanswered answers with a 500.
pub struct Responder {
    send: Option<Box<dyn FnOnce(Response) + Send>>,
}

impl Responder {
    pub(crate) fn new(send: impl FnOnce(Response) + Send + 'static) -> Responder {
        Responder { send: Some(Box::new(send)) }
    }

    /// Answer the request.
    pub fn respond(mut self, response: Response) {
        if let Some(send) = self.send.take() {
            send(response);
        }
    }
}

impl Drop for Responder {
    fn drop(&mut self) {
        if let Some(send) = self.send.take() {
            send(Response::new(500, "text/plain; charset=utf-8", "the app gave no answer"));
        }
    }
}

impl fmt::Debug for Responder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Responder").field("answered", &self.send.is_none()).finish()
    }
}

/// `later` as a handler that waits for its answer, for a backend that
/// answers in the handler.
pub(crate) fn waiting(later: Later) -> Handler {
    Rc::new(move |request: &Request| {
        let (send, answer) = std::sync::mpsc::channel();
        later(request.clone(), Responder::new(move |response| {
            let _ = send.send(response);
        }));
        answer.recv().unwrap_or_else(|_| Response::new(500, "text/plain; charset=utf-8", "the app gave no answer"))
    })
}

impl fmt::Debug for Scheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scheme").field("name", &self.name).finish_non_exhaustive()
    }
}

/// Whether `name` can be a scheme: a lowercase ASCII letter, then lowercase
/// letters, digits, `+`, `-` or `.`; and not one the engines keep for
/// themselves.
pub(crate) fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '+' | '-' | '.'))
        && !matches!(name, "http" | "https" | "file" | "data" | "blob" | "about" | "javascript" | "ws" | "wss" | "ftp" | "webkit" | "resource")
}

/// The origin of `scheme`'s pages, as `window.location.origin` writes it:
/// `app://localhost`, or on Windows `http://app.localhost`. Give it to
/// [`same_origin`](crate::same_origin) as the policy for an app that shows
/// only its own pages.
pub fn origin(scheme: &str) -> String {
    if cfg!(windows) { format!("http://{scheme}.localhost") } else { format!("{scheme}://localhost") }
}

/// The address of `path` under `scheme`: `url("app", "/index.html")`.
pub fn url(scheme: &str, path: &str) -> String {
    let slash = if path.starts_with('/') { "" } else { "/" };
    format!("{}{slash}{path}", origin(scheme))
}

/// The path of `url`: from the first `/` after the authority to the query or
/// fragment, or `/` when there is none.
fn path_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let rest = &rest[rest.find(['/', '?', '#']).unwrap_or(rest.len())..];
    let path = &rest[..rest.find(['?', '#']).unwrap_or(rest.len())];
    if path.is_empty() { "/" } else { path }
}

/// `%XX` escapes decoded; `None` when an escape is malformed or the result is
/// not UTF-8.
pub fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3)?;
            let hex = std::str::from_utf8(hex).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The `Content-Type` for a file name, by its extension; `application/octet-stream`
/// for an unknown one.
pub fn content_type(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map_or("", |(_, ext)| ext).to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "txt" | "md" => "text/plain; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "bmp" => "image/bmp",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "pdf" => "application/pdf",
        "mp3" => "audio/mpeg",
        "ogg" | "oga" => "audio/ogg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "xml" => "application/xml",
        _ => "application/octet-stream",
    }
}

/// Files built into the app, by their path under the folder they came from,
/// as [`embed`] writes them.
pub type Files = &'static [(&'static str, &'static [u8])];

/// A handler that serves `files`: `/` is `index.html`, a path that names a
/// folder serves its `index.html`, and anything else that is not a file is
/// `404`. Every response carries `csp`, when given, as its
/// `Content-Security-Policy`.
pub fn serve(files: Files, csp: Option<&str>) -> impl Fn(&Request) -> Response + 'static {
    let csp = csp.map(str::to_string);
    move |request: &Request| {
        let Some(path) = request.decoded_path() else { return Response::new(400, "text/plain; charset=utf-8", "bad path") };
        let path = path.trim_start_matches('/');
        let index = if path.is_empty() { "index.html".to_string() } else { format!("{}/index.html", path.trim_end_matches('/')) };
        let found = files.iter().find(|(name, _)| *name == path).or_else(|| files.iter().find(|(name, _)| *name == index));
        let response = match found {
            Some((name, body)) => Response::ok(content_type(name), body.to_vec()),
            None => Response::not_found(),
        };
        match &csp {
            Some(csp) => response.header("Content-Security-Policy", csp.clone()),
            None => response,
        }
    }
}

/// For a build script: build every file under `dir` into the app. Writes
/// `$OUT_DIR/<name>.rs`, which holds a [`Files`] value, and tells Cargo to
/// build again when anything under `dir` changes. Then, in the app:
///
/// ```ignore
/// // build.rs
/// fn main() { wisp_webview::scheme::embed("ui", "ui_files"); }
///
/// // main.rs
/// const UI: wisp_webview::scheme::Files = include!(concat!(env!("OUT_DIR"), "/ui_files.rs"));
/// ```
///
/// Paths are relative to `dir`, with `/` between folders; hidden files and
/// folders (a name starting with `.`) are left out.
///
/// # Panics
/// When `dir` cannot be read or `OUT_DIR` is not set, as a build script
/// should.
pub fn embed(dir: impl AsRef<Path>, name: &str) {
    let dir = dir.as_ref();
    let root = std::fs::canonicalize(dir).unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
    let mut files = Vec::new();
    collect(&root, &root, &mut files);
    files.sort();
    let mut out = String::from("&[\n");
    for (rel, abs) in &files {
        out.push_str(&format!("    ({rel:?}, include_bytes!({abs:?}) as &[u8]),\n"));
    }
    out.push_str("]\n");
    let out_dir = std::env::var_os("OUT_DIR").expect("OUT_DIR is set for a build script");
    let target = Path::new(&out_dir).join(format!("{name}.rs"));
    std::fs::write(&target, out).unwrap_or_else(|e| panic!("cannot write {}: {e}", target.display()));
}

fn collect(root: &Path, dir: &Path, files: &mut Vec<(String, String)>) {
    println!("cargo:rerun-if-changed={}", dir.display());
    let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
    for entry in entries {
        let entry = entry.unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if path.is_dir() {
            collect(root, &path, files);
        } else if path.is_file() {
            println!("cargo:rerun-if-changed={}", path.display());
            let rel = path.strip_prefix(root).expect("under the root");
            let rel = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/");
            files.push((rel, path.to_string_lossy().into_owned()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_come_from_the_address() {
        assert_eq!(path_of("app://localhost/a/b.js?x=1#y"), "/a/b.js");
        assert_eq!(path_of("app://localhost"), "/");
        assert_eq!(path_of("app://localhost?q"), "/");
        assert_eq!(path_of("http://app.localhost/x%20y.png"), "/x%20y.png");
        assert_eq!(Request::new("", "app://localhost/x%20y.png").decoded_path().as_deref(), Some("/x y.png"));
        assert_eq!(Request::new("", "app://localhost/%zz").decoded_path(), None);
        assert_eq!(Request::new("", "app://localhost/").method, "GET");
    }

    #[test]
    fn scheme_names_are_checked() {
        for good in ["app", "lumen", "my-app", "a1.b+c"] {
            assert!(valid_name(good), "{good}");
        }
        for bad in ["", "App", "1app", "http", "file", "a b", "a:b", "data"] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn addresses_by_platform() {
        let expected = if cfg!(windows) { "http://app.localhost/x.html" } else { "app://localhost/x.html" };
        assert_eq!(url("app", "/x.html"), expected);
        assert_eq!(url("app", "x.html"), expected);
        assert!(crate::same_origin(&url("app", "/"), &origin("app")));
    }

    #[test]
    fn files_are_served_with_index_and_csp() {
        static FILES: Files = &[("index.html", b"<p>home"), ("js/app.js", b"go()"), ("docs/index.html", b"docs")];
        let serve = serve(FILES, Some("default-src 'self'"));
        let get = |path: &str| serve(&Request::new("GET", &url("app", path)));
        let home = get("/");
        assert_eq!((home.status, home.content_type.as_str(), home.body.as_slice()), (200, "text/html; charset=utf-8", &b"<p>home"[..]));
        assert_eq!(home.headers, [("Content-Security-Policy".to_string(), "default-src 'self'".to_string())]);
        assert_eq!(get("/js/app.js").content_type, "text/javascript; charset=utf-8");
        assert_eq!(get("/docs/").body, b"docs");
        assert_eq!(get("/docs").body, b"docs");
        assert_eq!(get("/missing.css").status, 404);
        assert_eq!(get("/../index.html").status, 404, "no way out of the files");
    }
}
