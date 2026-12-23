mod items;
mod latex;
mod spans;
mod world;

use latex::{LatexWorld, apply_latex_edits, resolve_cls_to_tex};
use serde::{Deserialize, Serialize};
use spans::{EditRegion, EditRequest, apply_edits, extract_edit_regions};

#[derive(Debug, Clone, Deserialize)]
struct EditPayload {
    #[serde(flatten)]
    edit: EditRequest,
    #[serde(default)]
    link_edit: Option<EditRequest>,
    image_id: Option<u64>,
}
use std::collections::VecDeque;
use std::fs;
use std::io::{self, Read, Write};
use tempfile::NamedTempFile;
use std::path::{Path, PathBuf};

const MAX_BODY: u64 = 1024 * 1024;
use tiny_http::{Header, Method, Response, Server, StatusCode};
use typst_pdf::PdfOptions;
use typst_svg::SvgOptions;
use world::LocalWorld;

#[derive(Debug, Deserialize)]
struct ItemQuery {
    file: String,
    at: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct PagePayload {
    pub width: f64,
    pub height: f64,
    pub svg: String,
    pub regions: Vec<EditRegion>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StateResponse {
    pub file: Option<String>,
    pub can_undo: bool,
    pub document_id: String,
    pub preview_error: Option<String>,
    pub recovery: Vec<String>,
    pub pages: Vec<PagePayload>,
}

enum DocBackend {
    Typst(LocalWorld),
    Latex(LatexWorld),
}

/// Marks a refused save whose result has more pages than the client allowed.
const TOO_LONG: &str = "too many pages: ";
const UNDO_BUDGET: usize = 32 * 1024 * 1024;
type UndoEntry = (PathBuf, String, String);

fn undo_cost(entry: &UndoEntry) -> usize {
    size_of::<UndoEntry>() + entry.0.capacity() + entry.1.capacity() + entry.2.capacity()
}

pub struct AppState {
    document_id: String,
    selection_id: String,
    recent: VecDeque<(PathBuf, String)>,
    backend: Option<DocBackend>,
    undo: VecDeque<UndoEntry>,
    undo_bytes: usize,
    pending_open: Option<PathBuf>,
    image_id: u64,
    pending_image: Option<PathBuf>,
}

fn load_backend(main_path: PathBuf) -> Result<DocBackend, String> {
    match main_path.extension().and_then(|e| e.to_str()) {
        Some("tex") => Ok(DocBackend::Latex(LatexWorld::new(main_path)?)),
        Some("cls") => {
            let tex_path = resolve_cls_to_tex(&main_path)?;
            Ok(DocBackend::Latex(LatexWorld::new(tex_path)?))
        }
        Some("typ") => Ok(DocBackend::Typst(LocalWorld::new(main_path)?)),
        _ => Err("only .typ, .tex, and .cls files are supported".into()),
    }
}

fn typst_pages(world: &LocalWorld) -> Result<Vec<PagePayload>, String> {
    let doc = world.compile().map_err(|e| e.join("\n"))?;
    let svg_opts = SvgOptions::default();
    let mut pages: Vec<_> = doc
        .pages()
        .iter()
        .map(|page| PagePayload {
            width: page.frame.width().to_pt(),
            height: page.frame.height().to_pt(),
            // Unset page fill stays transparent, like PDF export, so the UI paper shows
            svg: typst_svg::svg(
                &typst_layout::Page {
                    fill: typst::foundations::Smart::Custom(page.fill_or_transparent()),
                    ..page.clone()
                },
                &svg_opts,
            ),
            regions: Vec::new(),
        })
        .collect();
    for region in extract_edit_regions(&doc, world) {
        pages[region.page].regions.push(region);
    }
    Ok(pages)
}

fn new_id() -> String {
    use std::hash::{BuildHasher, RandomState};
    RandomState::new().hash_one(()).to_string()
}

impl AppState {
    pub fn empty() -> Self {
        Self {
            document_id: new_id(),
            selection_id: String::new(),
            recent: Default::default(),
            backend: None,
            undo: VecDeque::new(),
            undo_bytes: 0,
            pending_open: None,
            image_id: 0,
            pending_image: None,
        }
    }

    pub fn new(main_path: PathBuf) -> Result<Self, String> {
        Ok(Self {
            backend: Some(load_backend(main_path)?),
            ..Self::empty()
        })
    }

    pub fn set_pending_open(&mut self, path: PathBuf) -> String {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        self.selection_id = new_id();
        self.pending_open = Some(path);
        name
    }

    pub fn open_pending(&mut self) -> Result<StateResponse, String> {
        let path = self
            .pending_open
            .clone()
            .ok_or_else(|| "no file selected".to_string())?;
        self.open_file(path)
    }

    pub fn open_file(&mut self, main_path: PathBuf) -> Result<StateResponse, String> {
        let mut candidate = Self::new(main_path)?;
        let preview = candidate.state()?;
        candidate.recent = std::mem::take(&mut self.recent);
        *self = candidate;
        Ok(preview)
    }

    fn response(&self, pages: Vec<PagePayload>) -> StateResponse {
        StateResponse {
            file: self.backend.as_ref().map(|backend| match backend {
                DocBackend::Typst(w) => w.main_rel().to_string(),
                DocBackend::Latex(w) => w.main_rel().to_string(),
            }),
            document_id: self.document_id.clone(),
            can_undo: !self.undo.is_empty(),
            preview_error: None,
            recovery: Vec::new(),
            pages,
        }
    }

    pub fn state(&self) -> Result<StateResponse, String> {
        let pages = match &self.backend {
            Some(DocBackend::Typst(world)) => typst_pages(world)?,
            Some(DocBackend::Latex(world)) => world.compile_pages(None)?,
            None => Vec::new(),
        };
        Ok(self.response(pages))
    }

    pub fn edit(&mut self, req: EditRequest) -> Result<StateResponse, String> {
        self.edit_pair(req, None, None)
    }

    fn pick_image(&mut self, src: PathBuf) -> Result<(String, Option<u64>), String> {
        self.pending_image = None;
        let root = self.root_dir().ok_or("no file open")?;
        // root is canonical, so src must be too (symlinks, Windows `\\?\` prefix)
        if let Ok(real) = fs::canonicalize(&src)
            && let Ok(rel) = real.strip_prefix(root)
        {
            let parts: Vec<_> = rel.iter().map(|p| p.to_string_lossy()).collect();
            return Ok((parts.join("/"), None));
        }
        let name = src.file_name().and_then(|n| n.to_str()).ok_or("invalid image name")?;
        let ext = src.extension().and_then(|x| x.to_str()).unwrap_or_default();
        if !IMAGE_EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(ext)) {
            return Err("unsupported image extension".into());
        }
        self.image_id += 1;
        let selection = (name.to_owned(), Some(self.image_id));
        self.pending_image = Some(src);
        Ok(selection)
    }

    pub fn edit_pair(
        &mut self,
        mut req: EditRequest,
        link_edit: Option<EditRequest>,
        image_id: Option<u64>,
    ) -> Result<StateResponse, String> {
        let image = if let Some(id) = image_id {
            let src = self.pending_image.as_ref().filter(|p| {
                id == self.image_id && p.file_name() == Some(req.new_text.as_ref())
            }).ok_or("image selection expired, pick the image again")?;
            let root = self.root_dir().ok_or("no file open")?;
            let copy = import_image(src, root).map_err(|e| format!("cannot import image: {e}"))?;
            req.new_text = copy.path().file_name().unwrap().to_string_lossy().into_owned();
            Some(copy)
        } else {
            None
        };
        if link_edit.as_ref().is_some_and(|extra| extra.file != req.file) {
            return Err("linked edit must target the same file".into());
        }
        let file = req.file.clone();
        let cls_ok = req.kind == spans::SpanKind::Rule && link_edit.is_none();
        let reqs: Vec<_> = std::iter::once(req).chain(link_edit).collect();
        let preview = self.save(&file, cls_ok, None, |old, tex| {
            if tex { apply_latex_edits(old, &reqs) } else { apply_edits(old, &reqs) }
        })?;
        if let Some(mut copy) = image {
            copy.disable_cleanup(true);
            self.pending_image = None;
        }
        Ok(preview)
    }

    /// Reads a source file of the open document, checking that it may be edited.
    fn read_source(&self, file: &str, cls_ok: bool) -> Result<(PathBuf, String, bool), String> {
        let (path, tex) = match self.backend.as_ref().ok_or("no file open")? {
            DocBackend::Typst(world) => (world.resolve_path(file)?, false),
            DocBackend::Latex(world) => (world.resolve_path(file)?, true),
        };
        match (tex, path.extension().and_then(|e| e.to_str())) {
            (false, Some("typ")) | (true, Some("tex")) => {}
            (true, Some("cls")) if cls_ok => {}
            (false, _) => return Err("only .typ files can be edited".into()),
            (true, _) => return Err("only .tex files (or .cls rules) can be edited".into()),
        }
        let old = fs::read_to_string(&path).map_err(|e| format!("cannot read {file}: {e}"))?;
        Ok((path, old, tex))
    }

    /// Patches a source file, but only once the result is known to compile.
    fn save(
        &mut self,
        file: &str,
        cls_ok: bool,
        max_pages: Option<usize>,
        patch: impl FnOnce(&str, bool) -> Result<String, String>,
    ) -> Result<StateResponse, String> {
        let (path, old, tex) = self.read_source(file, cls_ok)?;
        let patched = patch(&old, tex)?;
        let pages = match self.backend.as_mut().ok_or("no file open")? {
            DocBackend::Typst(world) => {
                world.set_override(&path, patched.clone());
                let pages = typst_pages(world);
                world.clear_override(&path);
                pages
            }
            DocBackend::Latex(world) if path.extension().is_some_and(|e| e == "cls") => {
                world.compile_pages_with_override(None, Some((file, &patched)))
            }
            DocBackend::Latex(world) => world.compile_pages(Some(&patched)),
        }
        .map_err(|e| format!("edit broke compilation:\n{e}"))?;
        if max_pages.is_some_and(|max| pages.len() > max) {
            return Err(format!("{TOO_LONG}{}", pages.len()));
        }

        let recovery = write_atomic(&path, &old, &patched)
            .map_err(|e| format!("cannot save {}: {e}", path.display()))?;
        let paths = self.retain_displaced(recovery, &old);
        self.record_undo((path, old, patched));
        let mut preview = self.response(pages);
        preview.recovery = paths;
        Ok(preview)
    }

    fn items(&self, file: &str, at: usize) -> Result<Vec<items::Item>, String> {
        let (_, src, tex) = self.read_source(file, false)?;
        Ok(items::find(&src, tex, at))
    }

    fn edit_item(&mut self, req: &items::ItemRequest) -> Result<StateResponse, String> {
        self.save(&req.file, false, req.max_pages, |old, tex| items::apply(old, tex, req))
    }

    fn record_undo(&mut self, entry: UndoEntry) {
        self.undo_bytes += undo_cost(&entry);
        self.undo.push_back(entry);
        // Never undo across an edit too large to retain.
        while self.undo_bytes > UNDO_BUDGET {
            self.undo_bytes -= undo_cost(&self.undo.pop_front().unwrap());
        }
    }

    // A writer holding the original handle may finish after the atomic exchange.
    fn retain_displaced(&mut self, displaced: Option<PathBuf>, expected: &str) -> Vec<String> {
        let mut warnings = Vec::new();
        if let Some(path) = displaced {
            if fs::read(&path).as_deref().ok() == Some(expected.as_bytes()) {
                self.recent.push_back((path, expected.to_owned()));
            } else {
                warnings.push(path.display().to_string());
            }
        }
        if self.recent.len() > 5 {
            let (path, original) = self.recent.pop_front().unwrap();
            if fs::read(&path).as_deref().ok() != Some(original.as_bytes())
                || fs::remove_file(&path).is_err()
            {
                warnings.push(path.display().to_string());
            } else {
                #[cfg(windows)]
                let _ = fs::remove_dir(path.parent().unwrap());
            }
        }
        warnings
    }

    pub fn root_dir(&self) -> Option<&Path> {
        match self.backend.as_ref()? {
            DocBackend::Typst(w) => Some(w.root()),
            DocBackend::Latex(w) => Some(w.root()),
        }
    }

    pub fn undo(&mut self) -> Result<StateResponse, String> {
        let (path, prev, saved) = self
            .undo
            .back()
            .ok_or_else(|| "nothing to undo".to_string())?;
        let recovery = write_atomic(path, saved, prev)
            .map_err(|e| format!("cannot save {}: {e}", path.display()))?;
        let entry = self.undo.pop_back().unwrap();
        self.undo_bytes -= undo_cost(&entry);
        let paths = self.retain_displaced(recovery, &entry.2);
        let mut preview = self.state().unwrap_or_else(|error| {
            let mut result = self.response(Vec::new());
            result.preview_error = Some(error);
            result
        });
        preview.recovery = paths;
        Ok(preview)
    }

    pub fn export_pdf(&self) -> Result<Vec<u8>, String> {
        match self.backend.as_ref().ok_or_else(|| "no file open".to_string())? {
            DocBackend::Typst(world) => {
                let doc = world.compile().map_err(|e| e.join("\n"))?;
                typst_pdf::pdf(&doc, &PdfOptions::default()).map_err(|errs| {
                    errs.into_iter()
                        .map(|d| d.message.to_string())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
            }
            DocBackend::Latex(world) => world.export_pdf(),
        }
    }
}

const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "svg", "webp", "gif"];

fn import_image(src: &Path, root: &Path) -> io::Result<NamedTempFile> {
    let mut input = fs::File::open(src)?;
    let mut copy = tempfile::Builder::new()
        .prefix(src.file_name().unwrap())
        .rand_bytes(0)
        .tempfile_in(root)
        .or_else(|e| {
            if e.kind() != io::ErrorKind::AlreadyExists {
                return Err(e);
            }
            tempfile::Builder::new()
                .prefix(&format!("{}-", src.file_stem().unwrap().to_string_lossy()))
                .suffix(&format!(".{}", src.extension().unwrap().to_string_lossy()))
                .tempfile_in(root)
        })?;
    io::copy(&mut input, &mut copy)?;
    copy.as_file().sync_all()?;
    Ok(copy)
}

fn write_atomic(path: &Path, expected: &str, content: &str) -> io::Result<Option<PathBuf>> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut next = tempfile::Builder::new().prefix(".patchleaf-save-").tempfile_in(dir)?;
    next.write_all(content.as_bytes())?;
    let source = fs::File::options().read(true).write(true).open(path)?;
    source.try_lock()?;
    next.as_file().set_permissions(source.metadata()?.permissions())?;
    let mut bak = path.as_os_str().to_owned();
    bak.push(".bak");
    let bak = PathBuf::from(bak);
    let backup = if bak.try_exists()? {
        if !bak.symlink_metadata()?.is_file() {
            return Err(io::Error::other("backup path is not a regular file"));
        }
        None
    } else {
        let mut copy = NamedTempFile::new_in(dir)?;
        copy.write_all(expected.as_bytes())?;
        copy.as_file().sync_all()?;
        Some(copy)
    };
    next.as_file().sync_all()?;
    // Other editors can ignore advisory locks or replace the file by rename.
    #[cfg(unix)]
    let current = fs::read(path)?;
    #[cfg(not(unix))]
    let current = {
        let mut bytes = Vec::new();
        (&source).read_to_end(&mut bytes)?;
        bytes
    };
    if current != expected.as_bytes() {
        return Err(io::Error::other("file changed on disk, reload before editing"));
    }
    if let Some(copy) = backup {
        copy.persist_noclobber(bak)?;
    }
    publish(path, next, source)
}

// Capture the exact version displaced by the replacement, even after a racing rename.
fn publish(
    path: &Path,
    next: NamedTempFile,
    source: fs::File,
) -> io::Result<Option<PathBuf>> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, next.path(), CWD, path, RenameFlags::EXCHANGE)?;
        let mut next = next;
        next.disable_cleanup(true);
        drop(source);
        Ok(Some(next.path().to_owned()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let backup = tempfile::Builder::new()
            .prefix(".patchleaf-recovery-")
            .tempdir_in(path.parent().unwrap())?;
        let old = backup.path().join("previous");
        // ReplaceFileW opens the replacement without sharing, so close our handle first
        let next = next.into_temp_path();
        // SAFETY: all paths are NUL terminated and alive for the duration of the call.
        let ok = unsafe {
            ReplaceFileW(
                wide(path).as_ptr(),
                wide(&next).as_ptr(),
                wide(&old).as_ptr(),
                0,
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            if old.try_exists().unwrap_or(true) {
                return Err(io::Error::other(format!(
                    "{err}. Check {}",
                    backup.keep().display()
                )));
            }
            return Err(err);
        }
        drop(source);
        let _ = backup.keep();
        Ok(Some(old))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        next.persist(path)?;
        Ok(None)
    }
}

fn json_response(status: u16, body: String) -> Response<std::io::Cursor<Vec<u8>>> {
    let header = Header::from_bytes(&b"Content-Type"[..], &b"application/json; charset=utf-8"[..]).unwrap();
    Response::from_data(body.into_bytes())
        .with_status_code(StatusCode(status))
        .with_header(header)
}

fn err_response(status: u16, msg: String) -> Response<std::io::Cursor<Vec<u8>>> {
    let missing = latex::detect_missing_deps(&msg);
    json_response(
        status,
        serde_json::json!({ "error": msg, "missing": missing }).to_string(),
    )
}

fn parse_args() -> Result<(Option<PathBuf>, u16, bool), String> {
    let mut args = std::env::args().skip(1);
    let mut file: Option<PathBuf> = None;
    let mut port: u16 = 0;
    let mut no_open = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => {
                let val = args.next().ok_or("--port requires a number")?;
                port = val.parse().map_err(|_| format!("invalid port: {val}"))?;
            }
            "--no-open" => no_open = true,
            _ if file.is_none() => file = Some(PathBuf::from(arg)),
            other => return Err(format!("unexpected argument: {other}")),
        }
    }
    Ok((file, port, no_open))
}

fn header_val<'a>(req: &'a tiny_http::Request, name: &str) -> Option<&'a str> {
    req.headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

fn check_request_guards(
    host: Option<&str>,
    origin: Option<&str>,
    sec_fetch_site: Option<&str>,
    custom_hdr: Option<&str>,
    method: &str,
    port: u16,
) -> Result<(), String> {
    let ok_host = |h: &str| h == format!("127.0.0.1:{port}") || h == format!("localhost:{port}");
    match host {
        Some(h) if ok_host(h) => {}
        _ => return Err("forbidden host header".into()),
    }
    if method == "POST" {
        if sec_fetch_site == Some("cross-site") {
            return Err("cross-site request blocked".into());
        }
        if let Some(o) = origin {
            let ok_origin = o == format!("http://127.0.0.1:{port}")
                || o == format!("http://localhost:{port}");
            if !ok_origin {
                return Err("forbidden origin header".into());
            }
        }
        if custom_hdr != Some("1") {
            return Err("missing X-Patchleaf header".into());
        }
    }
    Ok(())
}

fn asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    Some(match path {
        "/logo.svg" => ("image/svg+xml", include_bytes!("../assets/patchleaf-logo.svg")),
        "/pixelify-sans.woff2" => ("font/woff2", include_bytes!("../assets/fonts/pixelify-sans.woff2")),
        "/jetbrains-mono.woff2" => ("font/woff2", include_bytes!("../assets/fonts/jetbrains-mono.woff2")),
        _ => return None,
    })
}

fn dispatch(
    req: tiny_http::Request,
    port: u16,
    worker: &std::sync::mpsc::SyncSender<tiny_http::Request>,
) {
    use std::sync::mpsc::TrySendError;
    let method_str = match req.method() {
        Method::Post => "POST",
        Method::Get => "GET",
        _ => "OTHER",
    };
    if let Err(msg) = check_request_guards(
        header_val(&req, "Host"),
        header_val(&req, "Origin"),
        header_val(&req, "Sec-Fetch-Site"),
        header_val(&req, "X-Patchleaf"),
        method_str,
        port,
    ) {
        let _ = req.respond(err_response(403, msg));
        return;
    }

    let path = req.url().split('?').next().unwrap_or("/");
    if *req.method() == Method::Get
        && let Some((content_type, bytes)) = asset(path)
    {
        let ct = Header::from_bytes("Content-Type", content_type).unwrap();
        let _ = req.respond(Response::from_data(bytes).with_header(ct));
        return;
    }
    match (req.method(), path) {
        (Method::Get, "/") => {
            let ct = Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..]).unwrap();
            let csp = Header::from_bytes(
                &b"Content-Security-Policy"[..],
                &b"default-src 'self'; img-src 'self' blob: data:; style-src 'unsafe-inline'; script-src 'unsafe-inline'"[..],
            )
            .unwrap();
            let nosniff = Header::from_bytes(&b"X-Content-Type-Options"[..], &b"nosniff"[..]).unwrap();
            let response = Response::from_data(include_str!("ui.html").as_bytes().to_vec())
                .with_header(ct)
                .with_header(csp)
                .with_header(nosniff);
            let _ = req.respond(response);
        }
        _ => match worker.try_send(req) {
            Ok(()) => {}
            Err(TrySendError::Full(req)) | Err(TrySendError::Disconnected(req)) => {
                let _ = req.respond(err_response(503, "Document busy. Retry shortly.".into()));
            }
        },
    }
}

fn read_json<T: serde::de::DeserializeOwned>(
    req: &mut tiny_http::Request,
) -> Result<T, Response<std::io::Cursor<Vec<u8>>>> {
    if req.body_length().is_some_and(|len| len as u64 > MAX_BODY) {
        return Err(err_response(413, "request body too large".into()));
    }
    let mut body = String::new();
    if let Err(e) = req.as_reader().take(MAX_BODY + 1).read_to_string(&mut body) {
        return Err(err_response(400, format!("bad request body: {e}")));
    }
    if body.len() as u64 > MAX_BODY {
        return Err(err_response(413, "request body too large".into()));
    }
    serde_json::from_str(&body).map_err(|e| err_response(400, format!("invalid json: {e}")))
}

fn handle_request(
    app: &mut AppState,
    req: &mut tiny_http::Request,
) -> Response<std::io::Cursor<Vec<u8>>> {
    let path = req.url().split('?').next().unwrap_or("/");
    let current = match path {
        "/api/edit" | "/api/items" | "/api/item" | "/api/pick-image" | "/api/undo" => {
            header_val(req, "X-Document") == Some(app.document_id.as_str())
        }
        "/api/pdf" => req.url().strip_prefix("/api/pdf?id=") == Some(app.document_id.as_str()),
        "/api/open" => app.pending_open.is_some()
            && header_val(req, "X-Selection") == Some(app.selection_id.as_str()),
        _ => true,
    };
    if !current {
        return err_response(409, "Document or selection changed. Reload or pick the file again.".into());
    }
    match (req.method(), path) {
        (Method::Get, "/api/state") => match app.state() {
            Ok(st) => json_response(200, serde_json::to_string(&st).unwrap()),
            Err(e) => err_response(500, e),
        },
        (Method::Post, "/api/edit") => {
            let payload: EditPayload = match read_json(req) {
                Ok(v) => v,
                Err(e) => return e,
            };
            match app.edit_pair(payload.edit, payload.link_edit, payload.image_id) {
                Ok(st) => json_response(200, serde_json::to_string(&st).unwrap()),
                Err(e) => err_response(400, e),
            }
        }
        (Method::Post, "/api/items") => {
            let at: ItemQuery = match read_json(req) {
                Ok(v) => v,
                Err(e) => return e,
            };
            match app.items(&at.file, at.at) {
                Ok(items) => json_response(200, serde_json::json!({ "items": items }).to_string()),
                Err(e) => err_response(400, e),
            }
        }
        (Method::Post, "/api/item") => {
            let payload: items::ItemRequest = match read_json(req) {
                Ok(v) => v,
                Err(e) => return e,
            };
            match app.edit_item(&payload) {
                Ok(st) => json_response(200, serde_json::to_string(&st).unwrap()),
                Err(e) => match e.strip_prefix(TOO_LONG).and_then(|n| n.parse::<usize>().ok()) {
                    Some(pages) => json_response(409, serde_json::json!({ "error": e, "pages": pages }).to_string()),
                    None => err_response(400, e),
                },
            }
        }
        (Method::Post, "/api/pick") => {
            let picked = rfd::FileDialog::new()
                .set_title("Open Typst, LaTeX, or Class Document")
                .add_filter("Typst, LaTeX & Class", &["typ", "tex", "cls"])
                .add_filter("Typst", &["typ"])
                .add_filter("LaTeX", &["tex"])
                .add_filter("LaTeX Class", &["cls"])
                .pick_file();
            let Some(path) = picked else {
                return json_response(200, serde_json::json!({ "cancelled": true }).to_string());
            };
            let file = app.set_pending_open(path);
            json_response(200, serde_json::json!({ "file": file, "selection_id": app.selection_id }).to_string())
        }
        (Method::Post, "/api/open") => {
            let file_name = app
                .pending_open
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            match app.open_pending() {
                Ok(st) => json_response(200, serde_json::to_string(&st).unwrap()),
                Err(e) => {
                    let missing = latex::detect_missing_deps(&e);
                    json_response(
                        400,
                        serde_json::json!({ "error": e, "file": file_name, "missing": missing })
                            .to_string(),
                    )
                }
            }
        }
        (Method::Post, "/api/pick-image") => {
            let Some(root) = app.root_dir().map(|p| p.to_path_buf()) else {
                return err_response(400, "no file open".into());
            };
            let picked = rfd::FileDialog::new()
                .set_title("Choose Image")
                .add_filter("Images", IMAGE_EXTENSIONS)
                .set_directory(&root)
                .pick_file();
            let Some(src_path) = picked else {
                return json_response(200, serde_json::json!({ "cancelled": true }).to_string());
            };
            match app.pick_image(src_path) {
                Ok((path, image_id)) => json_response(200, serde_json::json!({
                    "path": path, "image_id": image_id
                }).to_string()),
                Err(e) => err_response(400, e),
            }
        }
        (Method::Post, "/api/undo") => match app.undo() {
            Ok(st) => json_response(200, serde_json::to_string(&st).unwrap()),
            Err(e) => err_response(400, e),
        },
        (Method::Get, "/api/pdf") => match app.export_pdf() {
            Ok(bytes) => {
                let ct = Header::from_bytes(&b"Content-Type"[..], &b"application/pdf"[..]).unwrap();
                let cd = Header::from_bytes(
                    &b"Content-Disposition"[..],
                    &b"attachment; filename=\"document.pdf\""[..],
                )
                .unwrap();
                Response::from_data(bytes).with_header(ct).with_header(cd)
            }
            Err(e) => err_response(500, e),
        },
        _ => err_response(404, "not found".into()),
    }
}

fn main() {
    let (file, port, no_open) = match parse_args() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let mut app = match file {
        Some(path) => AppState::new(path).unwrap_or_else(|e| {
            eprintln!("error: {e}");
            std::process::exit(1);
        }),
        None => AppState::empty(),
    };
    let addr = format!("127.0.0.1:{port}");
    let server = Server::http(&addr).unwrap_or_else(|e| {
        eprintln!("cannot bind {addr}: {e}");
        std::process::exit(1);
    });
    let bound_port = server.server_addr().to_ip().map(|a| a.port()).unwrap_or(port);
    let url = format!("http://127.0.0.1:{bound_port}");
    println!("Patchleaf running at {url}");
    if !no_open {
        let _ = webbrowser::open(&url);
    }
    // Keep dialogs on the main thread and never queue stale edits behind a compile.
    let (worker, requests) = std::sync::mpsc::sync_channel(0);
    std::thread::spawn(move || {
        for req in server.incoming_requests() {
            dispatch(req, bound_port, &worker);
        }
    });
    for mut req in requests {
        let resp = handle_request(&mut app, &mut req);
        let _ = req.respond(resp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spans::SpanKind;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_doc(name: &str, content: &str) -> (PathBuf, PathBuf) {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("typst_app_{name}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("doc.typ");
        fs::write(&file, content).unwrap();
        (dir, file)
    }

    #[test]
    fn busy_document_still_serves_ui_and_rejects_overlapping_work() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let addr = server.server_addr().to_ip().unwrap();
        let (sender, _busy) = std::sync::mpsc::sync_channel(0);
        for (path, status) in [("/", "200"), ("/logo.svg", "200"), ("/api/state", "503")] {
            let client = std::thread::spawn(move || {
                let mut stream = std::net::TcpStream::connect(addr).unwrap();
                stream.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
                write!(stream, "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").unwrap();
                let mut response = String::new();
                stream.read_to_string(&mut response).unwrap();
                assert!(response.starts_with(&format!("HTTP/1.1 {status}")));
            });
            let request = server.recv_timeout(std::time::Duration::from_secs(5)).unwrap().unwrap();
            dispatch(request, addr.port(), &sender);
            client.join().unwrap();
        }
    }

    #[test]
    fn adding_a_page_needs_consent_and_can_be_undone() {
        let source = "#set page(height: 60pt, margin: 5pt)\n- One\n- Two";
        let (dir, file) = tmp_doc("items", source);
        let mut app = AppState::new(file.clone()).unwrap();
        let at = source.find("Two").unwrap();
        let item = app.items("doc.typ", at).unwrap().remove(0);
        let mut req = items::ItemRequest {
            file: "doc.typ".into(),
            at,
            kind: item.kind,
            op: items::Op::Add,
            expected: item.raw,
            fields: vec!["Three ".repeat(400)],
            max_pages: Some(1),
        };
        assert!(app.edit_item(&req).unwrap_err().starts_with(TOO_LONG));
        assert_eq!(fs::read_to_string(&file).unwrap(), source);
        req.max_pages = None;
        assert!(app.edit_item(&req).unwrap().pages.len() > 1);
        app.undo().unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), source);
        fs::write(&file, source.replace("Two", "Changed")).unwrap();
        assert!(app.edit_item(&req).is_err());
        req.file = "../doc.typ".into();
        assert!(app.edit_item(&req).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ui_assets_are_embedded() {
        let ui = include_str!("ui.html");
        for path in ["/logo.svg", "/pixelify-sans.woff2", "/jetbrains-mono.woff2"] {
            assert!(asset(path).is_some_and(|(_, bytes)| !bytes.is_empty()), "{path}");
            assert!(ui.contains(path), "{path} unused");
        }
        assert!(asset("/api/state").is_none());
        assert!(!ui.contains("https://fonts."));
    }

    #[test]
    fn stale_tab_cannot_act_on_an_identical_document() {
        use tiny_http::TestRequest;
        let (a, first) = tmp_doc("first", "Hello");
        let (b, second) = tmp_doc("second", "Hello");
        let mut app = AppState::new(first.clone()).unwrap();
        let stale = app.state().unwrap().document_id;
        app.set_pending_open(first.clone());
        let selection = app.selection_id.clone();
        app.set_pending_open(second.clone());
        let post = |path| TestRequest::new().with_method(Method::Post).with_path(path);
        let header = |name: &str, id: &str| Header::from_bytes(name, id).unwrap();
        let mut open = post("/api/open")
            .with_header(header("X-Selection", &selection))
            .into();
        assert_eq!(
            handle_request(&mut app, &mut open).status_code(),
            StatusCode(409)
        );
        let current = app.open_pending().unwrap().document_id;
        assert_ne!(stale, current);
        let edit = r#"{"file":"doc.typ","start":0,"end":5,"kind":"MarkupText","expected_old":"Hello","new_text":"World"}"#;
        for path in ["/api/edit", "/api/pick-image", "/api/undo"] {
            for req in [
                post(path),
                post(path).with_header(header("X-Document", &stale)),
            ] {
                let mut req = req.with_body(edit).into();
                assert_eq!(
                    handle_request(&mut app, &mut req).status_code(),
                    StatusCode(409)
                );
            }
        }
        let mut pdf = TestRequest::new()
            .with_path(&format!("/api/pdf?id={stale}"))
            .into();
        assert_eq!(
            handle_request(&mut app, &mut pdf).status_code(),
            StatusCode(409)
        );
        assert_eq!(fs::read_to_string(&second).unwrap(), "Hello");
        let mut req = post("/api/edit")
            .with_header(header("X-Document", &current))
            .with_body(edit)
            .into();
        assert_eq!(
            handle_request(&mut app, &mut req).status_code(),
            StatusCode(200)
        );
        let mut undo = post("/api/undo")
            .with_header(header("X-Document", &stale))
            .into();
        assert_eq!(
            handle_request(&mut app, &mut undo).status_code(),
            StatusCode(409)
        );
        assert_eq!(fs::read_to_string(first).unwrap(), "Hello");
        assert_eq!(fs::read_to_string(second).unwrap(), "World");
        fs::remove_dir_all(a).unwrap();
        fs::remove_dir_all(b).unwrap();
    }

    #[test]
    fn undo_evicts_oldest_and_keeps_latest_edit() {
        let (dir, file) = tmp_doc("budget", "Hello");
        let mut app = AppState::new(file.clone()).unwrap();
        let mut oldest = (file.clone(), String::new(), "Hello".to_owned());
        oldest.1 = String::with_capacity(UNDO_BUDGET - undo_cost(&oldest));
        app.record_undo(oldest);
        assert_eq!(app.undo_bytes, UNDO_BUDGET);
        assert!(app.edit(safety_edit()).unwrap().can_undo);
        assert_eq!(app.undo.len(), 1);
        assert_eq!(app.undo_bytes, undo_cost(&app.undo[0]));
        assert!(!app.undo().unwrap().can_undo);
        assert_eq!(app.undo_bytes, 0);
        assert_eq!(fs::read_to_string(file).unwrap(), "Hello");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn oversized_edit_clears_undo_without_skipping_a_write() {
        let mut app = AppState::empty();
        let path = PathBuf::from("doc.typ");
        app.record_undo((path.clone(), "A".into(), "B".into()));
        app.record_undo((path, "B".into(), String::with_capacity(UNDO_BUDGET)));
        assert_eq!(app.undo_bytes, 0);
        assert!(!app.response(Vec::new()).can_undo);
        assert!(app.undo().is_err());
    }

    #[test]
    fn committed_undo_survives_a_missing_preview_dependency() {
        let (dir, file) = tmp_doc("dependency", "Hello\n#include \"part.typ\"");
        let part = dir.join("part.typ");
        fs::write(&part, "Body").unwrap();
        let mut app = AppState::new(file.clone()).unwrap();
        app.edit(safety_edit()).unwrap();
        fs::remove_file(part).unwrap();
        let result = app.undo();
        assert_eq!(
            fs::read_to_string(file).unwrap(),
            "Hello\n#include \"part.typ\""
        );
        assert!(app.undo.is_empty());
        let response = result.unwrap();
        assert!(response.preview_error.is_some());
        assert!(!response.can_undo);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn late_writer_keeps_a_reachable_file() {
        use std::io::Seek;
        let (dir, file) = tmp_doc("late", "Hello");
        let mut writer = fs::File::options().write(true).open(&file).unwrap();
        let mut app = AppState::new(file.clone()).unwrap();
        app.edit(safety_edit()).unwrap();
        writer.rewind().unwrap();
        writer.write_all(b"Later").unwrap();
        drop(writer);
        assert_eq!(fs::read_to_string(&file).unwrap(), "World");
        let late = app.recent[0].0.clone();
        assert_eq!(fs::read_to_string(&late).unwrap(), "Later");
        app.undo().unwrap();
        let unchanged = app.recent[1].0.clone();
        for i in 0..2 {
            app.edit(safety_edit()).unwrap();
            let result = app.undo().unwrap();
            if i == 1 {
                assert_eq!(result.recovery, [late.display().to_string()]);
            }
        }
        assert_eq!(app.recent.len(), 5);
        app.edit(safety_edit()).unwrap();
        assert!(!unchanged.exists());
        assert_eq!(fs::read_to_string(late).unwrap(), "Later");
        fs::remove_dir_all(dir).unwrap();
    }

    // Windows refuses to rename over a file we hold open, so this race is unix only
    #[cfg(unix)]
    #[test]
    fn safety_last_instant_external_change_survives_replacement() {
        let (dir, file) = tmp_doc("racing", "Original");
        let source = fs::File::open(&file).unwrap();
        source.try_lock().unwrap();
        let mut next = NamedTempFile::new_in(&dir).unwrap();
        next.write_all(b"Patchleaf").unwrap();
        let mut outside = NamedTempFile::new_in(&dir).unwrap();
        outside.write_all(b"External").unwrap();
        outside.persist(&file).unwrap();
        let recovery = publish(&file, next, source).unwrap();
        let recovery = AppState::empty()
            .retain_displaced(recovery, "Original")
            .pop()
            .unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "Patchleaf");
        assert_eq!(fs::read_to_string(recovery).unwrap(), "External");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn safety_stale_save_and_locked_file_are_rejected() {
        let (dir, file) = tmp_doc("stale", "External");
        assert!(write_atomic(&file, "Hello", "World").is_err());
        let lock = fs::File::open(&file).unwrap();
        lock.try_lock().unwrap();
        assert!(write_atomic(&file, "External", "World").is_err());
        drop(lock);
        assert_eq!(fs::read_to_string(&file).unwrap(), "External");
        assert!(!dir.join("doc.typ.bak").exists());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn preview_has_no_background_unless_document_sets_one() {
        for (source, filled) in [("Hello", false), ("#set page(fill: rgb(\"#123456\"))\nHello", true)] {
            let (dir, file) = tmp_doc("fill", source);
            let svg = AppState::new(file).unwrap().state().unwrap().pages.remove(0).svg;
            assert!(!svg.contains("#ffffff"));
            assert_eq!(svg.contains("#123456"), filled);
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn image_beside_symlinked_document_is_not_imported() {
        let (dir, _) = tmp_doc("symlink", "Hello");
        fs::create_dir(dir.join("images")).unwrap();
        fs::write(dir.join("images/logo.svg"), "<svg/>").unwrap();
        let other = tempfile::tempdir().unwrap();
        let link = other.path().join("link");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        let mut app = AppState::new(link.join("doc.typ")).unwrap();
        let picked = app.pick_image(link.join("images/logo.svg")).unwrap();
        assert_eq!(picked, ("images/logo.svg".into(), None));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn safety_image_import_is_deferred_exclusive_and_retryable() {
        let (dir, file) = tmp_doc("image", r#"#image("logo.svg")"#);
        let other = tempfile::tempdir().unwrap();
        let src = other.path().join("logo.svg");
        let logo = dir.join("logo.svg");
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"></svg>"#;
        fs::write(&logo, svg).unwrap();
        fs::write(&src, svg.replace("10", "20")).unwrap();
        let mut app = AppState::new(file.clone()).unwrap();
        assert_eq!(app.pick_image(logo.clone()).unwrap().1, None);
        let (name, id) = app.pick_image(src.clone()).unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        assert_eq!(fs::read_to_string(&logo).unwrap(), svg);
        let mut edit = EditRequest {
            file: "doc.typ".into(),
            start: 7,
            end: 17,
            kind: SpanKind::StringLiteral,
            expected_old: "stale".into(),
            new_text: name,
        };
        assert!(app.edit_pair(edit.clone(), None, id).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        edit.expected_old = r#""logo.svg""#.into();
        app.edit_pair(edit, None, id).unwrap();
        let saved = fs::read_to_string(file).unwrap();
        let imported = saved.split('"').nth(1).unwrap();
        assert_ne!(imported, "logo.svg");
        assert_eq!(fs::read(dir.join(imported)).unwrap(), fs::read(src).unwrap());
        assert_eq!(fs::read_to_string(logo).unwrap(), svg);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn typst_preview_preserves_region_order_across_blank_pages() {
        let src = "Alpha\n\nBeta\n#pagebreak()\n#pagebreak()\nGamma";
        let (dir, file) = tmp_doc("pages", src);
        let pages = AppState::new(file).unwrap().state().unwrap().pages;
        assert_eq!(pages.len(), 3);
        let regions: Vec<_> = pages
            .iter()
            .enumerate()
            .flat_map(|(index, page)| {
                page.regions.iter().map(move |region| {
                    assert_eq!(region.page, index);
                    (index, region.text.as_str())
                })
            })
            .collect();
        assert_eq!(regions, [(0, "Alpha"), (0, "Beta"), (2, "Gamma")]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recovery_failed_open_preserves_undo_and_can_retry() {
        let (dir, file) = tmp_doc("recover", "Hello");
        let mut app = AppState::new(file.clone()).unwrap();
        app.edit(safety_edit()).unwrap();
        let other = dir.join("other.typ");
        fs::write(&other, "#let x = (").unwrap();
        app.set_pending_open(other.clone());
        assert!(app.open_pending().is_err());
        let old = app.state().unwrap();
        assert_eq!(old.file.as_deref(), Some("doc.typ"));
        assert!(old.can_undo);
        app.undo().unwrap();
        assert_eq!(fs::read_to_string(file).unwrap(), "Hello");
        app.edit(safety_edit()).unwrap();
        fs::write(other, "Repaired").unwrap();
        let new = app.open_pending().unwrap();
        assert_eq!(new.file.as_deref(), Some("other.typ"));
        assert!(!new.can_undo);
        assert!(app.open_pending().is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    fn safety_edit() -> EditRequest {
        EditRequest {
            file: "doc.typ".into(),
            start: 0,
            end: 5,
            kind: SpanKind::MarkupText,
            expected_old: "Hello".into(),
            new_text: "World".into(),
        }
    }

    #[test]
    fn safety_undo_keeps_external_changes_and_history() {
        let (dir, file) = tmp_doc("conflict", "Hello");
        let mut app = AppState::new(file.clone()).unwrap();
        app.edit(safety_edit()).unwrap();
        fs::write(&file, "External").unwrap();
        let retained = app.undo_bytes;
        assert!(app.undo().is_err());
        assert_eq!(app.undo_bytes, retained);
        assert_eq!(fs::read_to_string(&file).unwrap(), "External");
        fs::write(&file, "World").unwrap();
        app.undo().unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "Hello");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn safety_backup_failure_is_retryable() {
        let (dir, file) = tmp_doc("backup", "Hello");
        let mut app = AppState::new(file.clone()).unwrap();
        let bak = dir.join("doc.typ.bak");
        fs::create_dir(&bak).unwrap();
        assert!(app.edit(safety_edit()).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "Hello");
        assert!(app.undo.is_empty());
        fs::remove_dir(&bak).unwrap();
        app.edit(safety_edit()).unwrap();
        assert_eq!(fs::read_to_string(bak).unwrap(), "Hello");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn safety_preserves_existing_files() {
        let (dir, file) = tmp_doc("existing", "Hello");
        let tmp = dir.join("doc.typ.patchleaf.tmp");
        let bak = dir.join("doc.typ.bak");
        fs::write(&tmp, "unrelated").unwrap();
        fs::write(&bak, "original").unwrap();
        AppState::new(file).unwrap().edit(safety_edit()).unwrap();
        assert_eq!(fs::read_to_string(tmp).unwrap(), "unrelated");
        assert_eq!(fs::read_to_string(bak).unwrap(), "original");
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn safety_private_source_stays_private() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, file) = tmp_doc("private", "Hello");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let mut app = AppState::new(file.clone()).unwrap();
        app.edit(safety_edit()).unwrap();
        for path in [&file, &dir.join("doc.typ.bak")] {
            assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        app.undo().unwrap();
        assert_eq!(fs::metadata(file).unwrap().permissions().mode() & 0o777, 0o600);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn app_valid_edit_updates_disk_creates_bak_and_undoes() {
        let (dir, file) = tmp_doc("edit_undo", "Hello world");
        let mut app = AppState::new(file.clone()).unwrap();
        let st = app.state().unwrap();
        let hit = st.pages[0]
            .regions
            .iter()
            .find(|r| r.text == "Hello world")
            .unwrap()
            .clone();
        let req = EditRequest {
            file: hit.file,
            start: hit.start,
            end: hit.end,
            kind: hit.kind,
            expected_old: hit.raw,
            new_text: "Goodbye world".into(),
        };
        let after = app.edit(req).unwrap();
        assert!(after.can_undo);
        assert_eq!(fs::read_to_string(&file).unwrap(), "Goodbye world");
        assert_eq!(fs::read_to_string(dir.join("doc.typ.bak")).unwrap(), "Hello world");

        let undone = app.undo().unwrap();
        assert!(!undone.can_undo);
        assert_eq!(fs::read_to_string(&file).unwrap(), "Hello world");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn app_rejects_broken_or_stale_edit_without_touching_disk() {
        let (dir, file) = tmp_doc("bad_edit", "Hello world");
        let mut app = AppState::new(file.clone()).unwrap();
        let bad = EditRequest {
            file: "doc.typ".into(),
            start: 0,
            end: 5,
            kind: SpanKind::MarkupText,
            expected_old: "WRONG".into(),
            new_text: "Nope".into(),
        };
        assert!(app.edit(bad).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "Hello world");
        assert!(!dir.join("doc.typ.bak").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn app_rejects_path_traversal_edit() {
        let (dir, file) = tmp_doc("traversal", "Hello");
        let mut app = AppState::new(file.clone()).unwrap();
        let req = EditRequest {
            file: "../outside.typ".into(),
            start: 0,
            end: 5,
            kind: SpanKind::MarkupText,
            expected_old: "Hello".into(),
            new_text: "Hacked".into(),
        };
        assert!(app.edit(req).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn app_exports_valid_pdf_bytes() {
        let (dir, file) = tmp_doc("pdf", "Hello PDF");
        let app = AppState::new(file).unwrap();
        let bytes = app.export_pdf().unwrap();
        assert!(bytes.starts_with(b"%PDF-"), "expected PDF header");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn app_rejects_edit_that_fails_dry_run_compile() {
        let (dir, file) = tmp_doc("dryrun", "#let f(s) = s\n#include \"part.typ\"");
        let part = dir.join("part.typ");
        fs::write(&part, "hello").unwrap();
        let mut app = AppState::new(file.clone()).unwrap();
        let orig = fs::read_to_string(&file).unwrap();
        let start = orig.find("\"part.typ\"").unwrap();
        let end = start + "\"part.typ\"".len();
        let req = EditRequest {
            file: "doc.typ".into(),
            start,
            end,
            kind: SpanKind::StringLiteral,
            expected_old: "\"part.typ\"".into(),
            new_text: "missing.typ".into(),
        };
        assert!(app.edit(req).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), orig);
        assert!(!dir.join("doc.typ.bak").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn app_rejects_non_typ_edit_target() {
        let (dir, file) = tmp_doc("nontyp", "Hello");
        let txt = dir.join("notes.txt");
        fs::write(&txt, "secret").unwrap();
        let mut app = AppState::new(file).unwrap();
        let req = EditRequest {
            file: "notes.txt".into(),
            start: 0,
            end: 6,
            kind: SpanKind::MarkupText,
            expected_old: "secret".into(),
            new_text: "hacked".into(),
        };
        assert!(app.edit(req).is_err());
        assert_eq!(fs::read_to_string(&txt).unwrap(), "secret");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn check_request_guards_blocks_rebinding_and_csrf() {
        let ok = check_request_guards(Some("127.0.0.1:7878"), None, None, Some("1"), "POST", 7878);
        assert!(ok.is_ok());
        assert!(check_request_guards(Some("evil.com:7878"), None, None, Some("1"), "GET", 7878).is_err());
        assert!(check_request_guards(Some("127.0.0.1:7878"), Some("http://evil.com"), None, Some("1"), "POST", 7878).is_err());
        assert!(check_request_guards(Some("127.0.0.1:7878"), None, Some("cross-site"), Some("1"), "POST", 7878).is_err());
        assert!(check_request_guards(Some("127.0.0.1:7878"), None, None, None, "POST", 7878).is_err());
    }

    #[test]
    fn app_starts_empty_and_opens_file() {
        let (dir, file) = tmp_doc("open_file", "Hello empty");
        let mut app = AppState::empty();
        let st = app.state().unwrap();
        assert!(st.file.is_none());
        assert!(st.pages.is_empty());
        assert!(app.export_pdf().is_err());

        let opened = app.open_file(file).unwrap();
        assert_eq!(opened.file.as_deref(), Some("doc.typ"));
        assert_eq!(opened.pages.len(), 1);
        assert!(!opened.can_undo);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn app_pick_and_open_pending_flow() {
        let (dir, file) = tmp_doc("pending", "Pending doc");
        let mut app = AppState::empty();
        assert!(app.open_pending().is_err());
        let name = app.set_pending_open(file);
        assert_eq!(name, "doc.typ");
        let opened = app.open_pending().unwrap();
        assert_eq!(opened.file.as_deref(), Some("doc.typ"));
        assert!(app.open_pending().is_err(), "pending_open must be consumed");
        let _ = fs::remove_dir_all(dir);
    }
}
