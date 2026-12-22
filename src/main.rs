mod spans;
mod world;

use serde::Serialize;
use spans::{EditRegion, EditRequest, apply_edit, extract_edit_regions};
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use tiny_http::{Header, Method, Response, Server, StatusCode};
use typst_pdf::PdfOptions;
use typst_svg::SvgOptions;
use world::LocalWorld;

#[derive(Debug, Clone, Serialize)]
pub struct PagePayload {
    pub width: f64,
    pub height: f64,
    pub svg: String,
    pub regions: Vec<EditRegion>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StateResponse {
    pub file: String,
    pub can_undo: bool,
    pub pages: Vec<PagePayload>,
}

pub struct AppState {
    world: LocalWorld,
    undo: Vec<(PathBuf, String)>,
    backed_up: HashSet<PathBuf>,
}

impl AppState {
    pub fn new(main_path: PathBuf) -> Result<Self, String> {
        Ok(Self {
            world: LocalWorld::new(main_path)?,
            undo: Vec::new(),
            backed_up: HashSet::new(),
        })
    }

    pub fn state(&self) -> Result<StateResponse, String> {
        let doc = self.world.compile().map_err(|e| e.join("\n"))?;
        let mut all_regions = extract_edit_regions(&doc, &self.world);
        let svg_opts = SvgOptions::default();

        let pages = doc
            .pages()
            .iter()
            .enumerate()
            .map(|(idx, page)| {
                let mut regions = Vec::new();
                let mut keep = Vec::new();
                for r in all_regions.drain(..) {
                    if r.page == idx {
                        regions.push(r);
                    } else {
                        keep.push(r);
                    }
                }
                all_regions = keep;
                PagePayload {
                    width: page.frame.width().to_pt(),
                    height: page.frame.height().to_pt(),
                    svg: typst_svg::svg(page, &svg_opts),
                    regions,
                }
            })
            .collect();

        Ok(StateResponse {
            file: self.world.main_rel().to_string(),
            can_undo: !self.undo.is_empty(),
            pages,
        })
    }

    pub fn edit(&mut self, req: EditRequest) -> Result<StateResponse, String> {
        let path = self.world.resolve_path(&req.file)?;
        let old = fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", req.file))?;
        let patched = apply_edit(&old, &req)?;

        // Dry-run compile in memory before touching disk.
        self.world.set_override(&path, patched.clone());
        if let Err(errs) = self.world.compile() {
            self.world.clear_override(&path);
            return Err(format!("edit broke compilation:\n{}", errs.join("\n")));
        }
        self.world.clear_override(&path);

        if self.backed_up.insert(path.clone()) {
            let mut bak = path.clone().into_os_string();
            bak.push(".bak");
            let bak_path = PathBuf::from(bak);
            if !bak_path.exists() {
                fs::write(&bak_path, &old)
                    .map_err(|e| format!("cannot write backup {}: {e}", bak_path.display()))?;
            }
        }
        write_atomic(&path, &patched)?;
        self.undo.push((path, old));
        self.state()
    }

    pub fn undo(&mut self) -> Result<StateResponse, String> {
        let (path, prev) = self.undo.pop().ok_or_else(|| "nothing to undo".to_string())?;
        write_atomic(&path, &prev)?;
        self.state()
    }

    pub fn export_pdf(&self) -> Result<Vec<u8>, String> {
        let doc = self.world.compile().map_err(|e| e.join("\n"))?;
        typst_pdf::pdf(&doc, &PdfOptions::default())
            .map_err(|errs| errs.into_iter().map(|d| d.message.to_string()).collect::<Vec<_>>().join("\n"))
    }
}

fn write_atomic(path: &Path, content: &str) -> Result<(), String> {
    let mut tmp = path.to_path_buf().into_os_string();
    tmp.push(".typst-edit.tmp");
    let tmp_path = PathBuf::from(tmp);
    fs::write(&tmp_path, content).map_err(|e| format!("write failed: {e}"))?;
    fs::rename(&tmp_path, path).map_err(|e| format!("rename failed: {e}"))
}

fn json_response(status: u16, body: String) -> Response<std::io::Cursor<Vec<u8>>> {
    let header = Header::from_bytes(&b"Content-Type"[..], &b"application/json; charset=utf-8"[..]).unwrap();
    Response::from_data(body.into_bytes())
        .with_status_code(StatusCode(status))
        .with_header(header)
}

fn err_response(status: u16, msg: String) -> Response<std::io::Cursor<Vec<u8>>> {
    json_response(status, serde_json::json!({ "error": msg }).to_string())
}

fn parse_args() -> Result<(PathBuf, u16), String> {
    let mut args = std::env::args().skip(1);
    let mut file: Option<PathBuf> = None;
    let mut port: u16 = 7878;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => {
                let val = args.next().ok_or("--port requires a number")?;
                port = val.parse().map_err(|_| format!("invalid port: {val}"))?;
            }
            _ if file.is_none() => file = Some(PathBuf::from(arg)),
            other => return Err(format!("unexpected argument: {other}")),
        }
    }
    let file = file.ok_or("usage: typst-edit <file.typ> [--port 7878]")?;
    Ok((file, port))
}

fn handle_request(app: &mut AppState, req: &mut tiny_http::Request) -> Response<std::io::Cursor<Vec<u8>>> {
    let path = req.url().split('?').next().unwrap_or("/");
    match (req.method(), path) {
        (Method::Get, "/") => {
            let header = Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..]).unwrap();
            Response::from_data(b"UI pending (Task 4)".to_vec()).with_header(header)
        }
        (Method::Get, "/api/state") => match app.state() {
            Ok(st) => json_response(200, serde_json::to_string(&st).unwrap()),
            Err(e) => err_response(500, e),
        },
        (Method::Post, "/api/edit") => {
            let mut body = String::new();
            if let Err(e) = req.as_reader().read_to_string(&mut body) {
                return err_response(400, format!("bad request body: {e}"));
            }
            let edit_req: EditRequest = match serde_json::from_str(&body) {
                Ok(v) => v,
                Err(e) => return err_response(400, format!("invalid json: {e}")),
            };
            match app.edit(edit_req) {
                Ok(st) => json_response(200, serde_json::to_string(&st).unwrap()),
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
    let (file, port) = match parse_args() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let mut app = match AppState::new(file) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    };
    let addr = format!("127.0.0.1:{port}");
    let server = Server::http(&addr).unwrap_or_else(|e| {
        eprintln!("cannot bind {addr}: {e}");
        std::process::exit(1);
    });
    println!("typst-edit running at http://{addr}");
    for mut req in server.incoming_requests() {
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
}
