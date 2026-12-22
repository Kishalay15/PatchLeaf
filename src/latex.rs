use crate::PagePayload;
use crate::spans::{EditRegion, EditRequest, LinkTarget, Rect, SpanKind};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

pub struct LatexWorld {
    main_path: PathBuf,
    root: PathBuf,
    main_rel: String,
    engine: &'static str,
}

impl LatexWorld {
    pub fn new(main_path: PathBuf) -> Result<Self, String> {
        let canon = fs::canonicalize(&main_path)
            .map_err(|e| format!("cannot open {}: {e}", main_path.display()))?;
        let root = canon
            .parent()
            .ok_or_else(|| "main file has no parent directory".to_string())?
            .to_path_buf();
        let main_rel = canon
            .file_name()
            .ok_or_else(|| "main file has no name".to_string())?
            .to_string_lossy()
            .into_owned();
        let src = fs::read_to_string(&canon).map_err(|e| format!("cannot read {main_rel}: {e}"))?;
        let engine = detect_engine(&src);
        Ok(Self {
            main_path: canon,
            root,
            main_rel,
            engine,
        })
    }

    pub fn main_rel(&self) -> &str {
        &self.main_rel
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn resolve_path(&self, rel: &str) -> Result<PathBuf, String> {
        let p = Path::new(rel);
        if p.is_absolute() {
            return Err("absolute paths are not allowed".into());
        }
        let mut clean = PathBuf::new();
        for comp in p.components() {
            match comp {
                Component::Normal(seg) => clean.push(seg),
                Component::CurDir => {}
                Component::ParentDir => {
                    if !clean.pop() {
                        return Err("path escapes project root".into());
                    }
                }
                _ => return Err("invalid path component".into()),
            }
        }
        let full = self.root.join(&clean);
        let target = if full.exists() {
            fs::canonicalize(&full).map_err(|e| format!("cannot resolve {rel}: {e}"))?
        } else {
            full
        };
        if !target.starts_with(&self.root) {
            return Err("path escapes project root".into());
        }
        Ok(target)
    }

    fn build_in_temp(&self, override_text: Option<&str>) -> Result<(PathBuf, PathBuf, String), String> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("typst_edit_texbuild_{nanos}"));
        fs::create_dir_all(&tmp).map_err(|e| format!("cannot create temp dir: {e}"))?;

        let src_text = match override_text {
            Some(s) => s.to_string(),
            None => fs::read_to_string(&self.main_path)
                .map_err(|e| format!("cannot read {}: {e}", self.main_rel))?,
        };
        let tex_in_tmp = tmp.join(&self.main_rel);
        fs::write(&tex_in_tmp, &src_text).map_err(|e| format!("cannot write temp tex: {e}"))?;

        let engine = detect_engine(&src_text);
        let mut texinputs = self.root.to_string_lossy().into_owned();
        texinputs.push_str("//:");
        if let Ok(existing) = std::env::var("TEXINPUTS") {
            texinputs.push_str(&existing);
        }

        let out = Command::new(engine)
            .current_dir(&self.root)
            .env("TEXINPUTS", &texinputs)
            .arg("-no-shell-escape")
            .arg("-interaction=nonstopmode")
            .arg("-synctex=1")
            .arg(format!("-output-directory={}", tmp.display()))
            .arg(&tex_in_tmp)
            .output()
            .map_err(|e| format!("failed to run {engine}: {e}"))?;

        let stem = Path::new(&self.main_rel)
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        let pdf_path = tmp.join(format!("{stem}.pdf"));

        let stdout = String::from_utf8_lossy(&out.stdout);
        let has_real_error = stdout.lines().any(|l| {
            l.starts_with("! ") && !l.contains("pzdr")
        });
        if has_real_error || !pdf_path.exists() || fs::metadata(&pdf_path).map(|m| m.len()).unwrap_or(0) == 0 {
            let _ = fs::remove_dir_all(&tmp);
            let excerpt: Vec<&str> = stdout
                .lines()
                .filter(|l| l.starts_with("! ") || l.contains("Undefined") || l.contains("Emergency stop"))
                .take(6)
                .collect();
            let msg = if excerpt.is_empty() {
                format!("{engine} failed to produce PDF (exit {:?})", out.status.code())
            } else {
                format!("{engine} error:\n{}", excerpt.join("\n"))
            };
            return Err(msg);
        }
        let _ = self.engine; // kept for future info display
        Ok((tmp, pdf_path, src_text))
    }

    pub fn compile_pages(&self, override_text: Option<&str>) -> Result<Vec<PagePayload>, String> {
        let (tmp, pdf_path, src_text) = self.build_in_temp(override_text)?;
        let res = (|| -> Result<Vec<PagePayload>, String> {
            let bbox_out = Command::new("pdftotext")
                .args(["-bbox-layout", pdf_path.to_str().unwrap_or(""), "-"])
                .output()
                .map_err(|e| format!("pdftotext failed: {e}"))?;
            let bbox_xml = String::from_utf8_lossy(&bbox_out.stdout);
            let parsed_pages = parse_bbox_pages(&bbox_xml);
            let tex_entries = extract_latex_entries(&src_text, &self.main_rel);

            let mut pages = Vec::with_capacity(parsed_pages.len());
            for (idx, pg) in parsed_pages.into_iter().enumerate() {
                let pnum = (idx + 1).to_string();
                let svg_path = tmp.join(format!("page_{pnum}.svg"));
                let svg_out = Command::new("pdftocairo")
                    .args([
                        "-svg",
                        "-f",
                        &pnum,
                        "-l",
                        &pnum,
                        pdf_path.to_str().unwrap_or(""),
                        svg_path.to_str().unwrap_or(""),
                    ])
                    .output()
                    .map_err(|e| format!("pdftocairo failed: {e}"))?;
                if !svg_out.status.success() || !svg_path.exists() {
                    return Err("pdftocairo failed to render SVG".into());
                }
                let svg = fs::read_to_string(&svg_path)
                    .map_err(|e| format!("cannot read SVG: {e}"))?;
                let regions = match_lines_to_regions(idx, &pg.lines, &tex_entries);
                pages.push(PagePayload {
                    width: pg.width,
                    height: pg.height,
                    svg,
                    regions,
                });
            }
            Ok(pages)
        })();
        let _ = fs::remove_dir_all(&tmp);
        res
    }

    pub fn export_pdf(&self) -> Result<Vec<u8>, String> {
        let (tmp, pdf_path, _) = self.build_in_temp(None)?;
        let bytes = fs::read(&pdf_path).map_err(|e| format!("cannot read PDF: {e}"));
        let _ = fs::remove_dir_all(&tmp);
        bytes
    }
}

fn detect_engine(src: &str) -> &'static str {
    if src.contains("fontspec") || src.contains("{lato}") || src.contains("\\setmainfont") {
        "xelatex"
    } else {
        "pdflatex"
    }
}

struct BboxLine {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    text: String,
}

struct BboxPage {
    width: f64,
    height: f64,
    lines: Vec<BboxLine>,
}

fn attr_f64(tag: &str, name: &str) -> Option<f64> {
    let key = format!("{name}=\"");
    let start = tag.find(&key)? + key.len();
    let end = start + tag[start..].find('"')?;
    tag[start..end].parse().ok()
}

fn decode_xml_entities(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn parse_bbox_pages(xml: &str) -> Vec<BboxPage> {
    let mut pages = Vec::new();
    let mut cur_page: Option<BboxPage> = None;
    let mut cur_line: Option<(f64, f64, f64, f64, Vec<String>)> = None;

    for raw in xml.split('<') {
        if raw.is_empty() {
            continue;
        }
        let Some(gt) = raw.find('>') else { continue };
        let tag = &raw[..gt];
        let body = &raw[gt + 1..];

        if tag.starts_with("page ") {
            let width = attr_f64(tag, "width").unwrap_or(612.0);
            let height = attr_f64(tag, "height").unwrap_or(792.0);
            cur_page = Some(BboxPage {
                width,
                height,
                lines: Vec::new(),
            });
        } else if tag.starts_with("/page") {
            if let Some(pg) = cur_page.take() {
                pages.push(pg);
            }
        } else if tag.starts_with("line ") {
            let x0 = attr_f64(tag, "xMin").unwrap_or(0.0);
            let y0 = attr_f64(tag, "yMin").unwrap_or(0.0);
            let x1 = attr_f64(tag, "xMax").unwrap_or(x0);
            let y1 = attr_f64(tag, "yMax").unwrap_or(y0);
            cur_line = Some((x0, y0, x1 - x0, y1 - y0, Vec::new()));
        } else if tag.starts_with("word ") {
            if let Some(ref mut ln) = cur_line {
                let w = decode_xml_entities(body.trim());
                if !w.is_empty() {
                    ln.4.push(w);
                }
            }
        } else if tag.starts_with("/line") {
            if let (Some(pg), Some((x, y, w, h, words))) = (cur_page.as_mut(), cur_line.take())
                && !words.is_empty()
            {
                pg.lines.push(BboxLine {
                    x,
                    y,
                    w,
                    h,
                    text: words.join(" "),
                });
            }
        }
    }
    pages
}

struct TexEntry {
    file: String,
    start: usize,
    end: usize,
    raw: String,
    text: String,
    norm: String,
    link: Option<LinkTarget>,
}

fn normalize_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_tex_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'%' {
            let mut backslashes = 0;
            let mut j = i;
            while j > 0 && bytes[j - 1] == b'\\' {
                backslashes += 1;
                j -= 1;
            }
            if backslashes % 2 == 0 {
                return &line[..i];
            }
        }
    }
    line
}

fn find_brace_group(s: &str, open_idx: usize) -> Option<(usize, usize)> {
    let bytes = s.as_bytes();
    if bytes.get(open_idx) != Some(&b'{') {
        return None;
    }
    let mut depth = 0usize;
    let mut i = open_idx;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 1,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((open_idx + 1, i));
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Extract editable literal entries from the `.tex` body (after `\begin{document}`):
/// handles `\href{url}{label}`, `\textbf{...}`/`\textit{...}`/`\emph{...}`, and plain text lines.
fn extract_latex_entries(src: &str, file: &str) -> Vec<TexEntry> {
    let body_start = src
        .find("\\begin{document}")
        .map(|i| i + "\\begin{document}".len())
        .unwrap_or(0);
    let body_end = src.find("\\end{document}").unwrap_or(src.len());
    let body = &src[body_start..body_end];
    let mut entries = Vec::new();
    let mut offset = body_start;

    for raw_line in body.split_inclusive('\n') {
        let code = strip_tex_comment(raw_line.trim_end_matches('\n').trim_end_matches('\r'));
        // 1. Extract \href{url}{label} pairs
        let mut scan = 0;
        while let Some(pos) = code[scan..].find("\\href{") {
            let abs = scan + pos;
            let url_open = abs + "\\href".len();
            if let Some((us, ue)) = find_brace_group(code, url_open)
                && let Some((ls, le)) = find_brace_group(code, ue + 1)
            {
                let url = code[us..ue].to_string();
                let label = code[ls..le].to_string();
                let norm = normalize_ws(&label);
                if !norm.is_empty() {
                    entries.push(TexEntry {
                        file: file.to_string(),
                        start: offset + ls,
                        end: offset + le,
                        raw: label.clone(),
                        text: label,
                        norm,
                        link: Some(LinkTarget {
                            start: offset + us,
                            end: offset + ue,
                            raw: url.clone(),
                            url,
                        }),
                    });
                }
                scan = le + 1;
                continue;
            }
            break;
        }

        // 2. Extract plain text runs (skip lines that are pure commands/environments)
        let trimmed = code.trim();
        let lead_ws = code.len() - code.trim_start().len();
        if !trimmed.is_empty()
            && !trimmed.starts_with('\\')
            && !trimmed.contains('{')
            && !trimmed.contains('}')
        {
            let norm = normalize_ws(trimmed);
            if norm.len() >= 2 {
                entries.push(TexEntry {
                    file: file.to_string(),
                    start: offset + lead_ws,
                    end: offset + lead_ws + trimmed.len(),
                    raw: trimmed.to_string(),
                    text: trimmed.to_string(),
                    norm,
                    link: None,
                });
            }
        } else {
            // 3. Extract simple \textbf{...} / \textit{...} / \emph{...} / \item ... text
            for cmd in ["\\textbf{", "\\textit{", "\\emph{"] {
                let mut cs = 0;
                while let Some(p) = code[cs..].find(cmd) {
                    let abs = cs + p;
                    let open = abs + cmd.len() - 1;
                    if let Some((is, ie)) = find_brace_group(code, open) {
                        let inner = &code[is..ie];
                        let norm = normalize_ws(inner);
                        if !norm.is_empty() && !inner.contains('\\') && !inner.contains('{') {
                            entries.push(TexEntry {
                                file: file.to_string(),
                                start: offset + is,
                                end: offset + ie,
                                raw: inner.to_string(),
                                text: inner.to_string(),
                                norm,
                                link: None,
                            });
                        }
                        cs = ie + 1;
                        continue;
                    }
                    break;
                }
            }
            if let Some(rest) = trimmed.strip_prefix("\\item ") {
                let clean = rest.trim();
                let clean_lead = code.find(clean).unwrap_or(0);
                if !clean.is_empty() && !clean.contains('\\') && !clean.contains('{') {
                    entries.push(TexEntry {
                        file: file.to_string(),
                        start: offset + clean_lead,
                        end: offset + clean_lead + clean.len(),
                        raw: clean.to_string(),
                        text: clean.to_string(),
                        norm: normalize_ws(clean),
                        link: None,
                    });
                }
            }
        }
        offset += raw_line.len();
    }
    entries
}

fn match_lines_to_regions(page: usize, lines: &[BboxLine], entries: &[TexEntry]) -> Vec<EditRegion> {
    let mut map: BTreeMap<(usize, usize), EditRegion> = BTreeMap::new();
    for e in entries {
        // Match only when entry text appears inside a rendered line (handles inline macros & hrefs).
        for ln in lines {
            let ln_norm = normalize_ws(&ln.text);
            if e.norm.len() < 2 {
                continue;
            }
            if ln_norm == e.norm || (e.norm.len() >= 4 && ln_norm.contains(&e.norm)) {
                let rect = Rect {
                    x: ln.x,
                    y: ln.y,
                    w: ln.w,
                    h: ln.h,
                };
                map.entry((e.start, e.end))
                    .and_modify(|r| r.rects.push(rect.clone()))
                    .or_insert_with(|| EditRegion {
                        id: format!("l{page}_{}_{}", e.start, e.end),
                        page,
                        file: e.file.clone(),
                        start: e.start,
                        end: e.end,
                        kind: SpanKind::MarkupText,
                        raw: e.raw.clone(),
                        text: e.text.clone(),
                        rects: vec![rect],
                        link: e.link.clone(),
                        is_image: false,
                    });
                break;
            }
        }
    }
    map.into_values().collect()
}

fn escape_latex_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\textbackslash{}"),
            '&' => out.push_str("\\&"),
            '%' => out.push_str("\\%"),
            '$' => out.push_str("\\$"),
            '#' => out.push_str("\\#"),
            '_' => out.push_str("\\_"),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            '~' => out.push_str("\\textasciitilde{}"),
            '^' => out.push_str("\\textasciicircum{}"),
            other => out.push(other),
        }
    }
    out
}

fn escape_latex_url(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    for c in url.chars() {
        match c {
            '%' => out.push_str("\\%"),
            '#' => out.push_str("\\#"),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            '\\' => out.push_str("\\\\"),
            other => out.push(other),
        }
    }
    out
}

pub fn apply_latex_edits(src: &str, reqs: &[EditRequest]) -> Result<String, String> {
    let mut ordered: Vec<&EditRequest> = reqs.iter().collect();
    ordered.sort_by_key(|r| std::cmp::Reverse(r.start));
    for pair in ordered.windows(2) {
        if pair[0].start < pair[1].end {
            return Err("overlapping edit ranges".into());
        }
    }
    let mut out = src.to_string();
    for req in ordered {
        if req.kind == SpanKind::Locked {
            return Err("locked region cannot be edited".into());
        }
        if req.start > req.end || req.end > src.len() {
            return Err("edit range out of bounds".into());
        }
        if !src.is_char_boundary(req.start) || !src.is_char_boundary(req.end) {
            return Err("edit range splits a UTF-8 character".into());
        }
        if &src[req.start..req.end] != req.expected_old {
            return Err("source changed since preview loaded; reload and retry".into());
        }
        let repl = match req.kind {
            SpanKind::StringLiteral => escape_latex_url(&req.new_text),
            SpanKind::MarkupText => escape_latex_text(&req.new_text),
            SpanKind::Locked => unreachable!(),
        };
        out.replace_range(req.start..req.end, &repl);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_tex(name: &str, content: &str) -> (PathBuf, PathBuf) {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("typst_edit_tex_{name}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("doc.tex");
        fs::write(&file, content).unwrap();
        (dir, file)
    }

    #[test]
    fn latex_compiles_and_extracts_text_and_href() {
        let src = r#"\documentclass{article}
\usepackage{hyperref}
\begin{document}
Hello LaTeX World

\href{https://example.com}{Visit Site}
\end{document}
"#;
        let (dir, file) = tmp_tex("basic", src);
        let world = LatexWorld::new(file).unwrap();
        let pages = world.compile_pages(None).unwrap();
        assert_eq!(pages.len(), 1);
        assert!(pages[0].svg.contains("<svg"));

        let hello = pages[0]
            .regions
            .iter()
            .find(|r| r.text.contains("Hello LaTeX World"))
            .expect("expected Hello LaTeX World region");
        assert_eq!(hello.kind, SpanKind::MarkupText);

        let link = pages[0]
            .regions
            .iter()
            .find(|r| r.text == "Visit Site")
            .expect("expected Visit Site link region");
        let target = link.link.as_ref().expect("expected href LinkTarget");
        assert_eq!(target.url, "https://example.com");

        let pdf = world.export_pdf().unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn latex_escapes_special_chars_and_validates_bounds() {
        let src = r#"\begin{document}
Plain text
\end{document}"#;
        let start = src.find("Plain text").unwrap();
        let end = start + "Plain text".len();
        let req = EditRequest {
            file: "doc.tex".into(),
            start,
            end,
            kind: SpanKind::MarkupText,
            expected_old: "Plain text".into(),
            new_text: "50% & $100 #1 a_b".into(),
        };
        let patched = apply_latex_edits(src, &[req]).unwrap();
        assert!(patched.contains(r"50\% \& \$100 \#1 a\_b"));

        let stale = EditRequest {
            file: "doc.tex".into(),
            start,
            end,
            kind: SpanKind::MarkupText,
            expected_old: "WRONG".into(),
            new_text: "ok".into(),
        };
        assert!(apply_latex_edits(src, &[stale]).is_err());
    }

    #[test]
    fn latex_rejects_broken_dry_run_compile() {
        let src = r#"\documentclass{article}
\begin{document}
Hello
\end{document}
"#;
        let (dir, file) = tmp_tex("broken", src);
        let world = LatexWorld::new(file).unwrap();
        assert!(world.compile_pages(Some(r"\documentclass{article}\begin{document}\undefinedcommand")).is_err());
        let _ = fs::remove_dir_all(dir);
    }
}
