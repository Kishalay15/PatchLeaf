use crate::PagePayload;
use crate::spans::{
    EditRegion, EditRequest, LinkTarget, Rect, RuleEdit, RuleMeta, SpanKind, parse_rule_spec,
};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::io::{self, Read, Seek};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};
#[cfg(test)]
use std::time::{SystemTime, UNIX_EPOCH};

const TOOL_TIMEOUT: Duration = Duration::from_secs(60);

fn run_tool(cmd: &mut Command, timeout: Duration) -> io::Result<(ExitStatus, Vec<u8>)> {
    // A pipe can fill while we wait, or stay open in a grandchild.
    let mut output = tempfile::tempfile()?;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(Stdio::null())
        .spawn()?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(10));
            }
            result => {
                let _ = child.kill();
                child.wait()?;
                result?;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("timed out after {} seconds", timeout.as_secs_f32()),
                ));
            }
        }
    };
    output.rewind()?;
    let mut bytes = Vec::new();
    output.read_to_end(&mut bytes)?;
    Ok((status, bytes))
}

pub struct LatexWorld {
    main_path: PathBuf,
    root: PathBuf,
    main_rel: String,
}

fn tex_path(path: &Path) -> String {
    // Temp paths can be short names like RUNNER~1, and TeX reads `~` as a space.
    #[cfg(windows)]
    let path = &fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let path = path.to_string_lossy();
    #[cfg(windows)]
    {
        // TeX expects normal drive or UNC paths instead of Windows verbatim prefixes.
        if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
            return format!("//{}", unc.replace('\\', "/"));
        }
        path.strip_prefix(r"\\?\").unwrap_or(&path).replace('\\', "/")
    }
    #[cfg(not(windows))]
    path.into_owned()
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
        Ok(Self {
            main_path: canon,
            root,
            main_rel,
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

    fn build_in_temp(
        &self,
        override_text: Option<&str>,
        extra_override: Option<(&str, &str)>,
    ) -> Result<(tempfile::TempDir, PathBuf, String), String> {
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let build = builder.prefix("patchleaf_texbuild_").tempdir()
            .map_err(|e| format!("cannot create temp dir: {e}"))?;
        let tmp = build.path();

        let src_text = match override_text {
            Some(s) => s.to_string(),
            None => fs::read_to_string(&self.main_path)
                .map_err(|e| format!("cannot read {}: {e}", self.main_rel))?,
        };
        let tex_in_tmp = tmp.join(&self.main_rel);
        fs::write(&tex_in_tmp, &src_text).map_err(|e| format!("cannot write temp tex: {e}"))?;

        if let Some((rel, content)) = extra_override {
            let dest = tmp.join(rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("cannot create temp subdir: {e}"))?;
            }
            fs::write(&dest, content).map_err(|e| format!("cannot write temp {rel}: {e}"))?;
        }

        let mut engine = detect_engine(&src_text);
        let sep = if cfg!(windows) { ';' } else { ':' };
        let mut texinputs = format!("{}//{sep}{}//{sep}", tex_path(tmp), tex_path(&self.root));
        if let Ok(existing) = std::env::var("TEXINPUTS") {
            texinputs.push_str(&existing);
        }

        // shortcut: skip doomed pdflatex run when mathptmx/times TFM metrics are absent locally
        // (avoids ~45s mktextfm stalls); temp-only NimbusRoman swap keeps original .tex untouched.
        if engine == "pdflatex"
            && let Some(patched_tmp) = mathptmx_to_nimbus_fallback(&src_text)
            && !has_ptmr7t_tfm()?
        {
            fs::write(&tex_in_tmp, &patched_tmp)
                .map_err(|e| format!("cannot write fallback temp tex: {e}"))?;
            engine = "xelatex";
        }

        let stem = Path::new(&self.main_rel)
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        let pdf_path = tmp.join(format!("{stem}.pdf"));

        let toc_path = tmp.join(format!("{stem}.toc"));
        let mut previous_toc = Vec::new();
        const MAX_PASSES: usize = 3;
        for pass in 1..=MAX_PASSES {
            let (status, stdout) = run_tool(
                Command::new(engine)
                    .current_dir(&self.root)
                    .env("TEXINPUTS", &texinputs)
                    .arg("-no-shell-escape")
                    .arg("-interaction=nonstopmode")
                    .arg(format!("-output-directory={}", tex_path(tmp)))
                    .arg(tex_path(&tex_in_tmp)),
                TOOL_TIMEOUT,
            )
            .map_err(|e| format!("failed to run {engine}: {e}"))?;
            let stdout = String::from_utf8_lossy(&stdout);

            let has_real_error = stdout
                .lines()
                .any(|l| l.starts_with("! ") && !l.contains("pzdr"));
            if has_real_error
                || !pdf_path.exists()
                || fs::metadata(&pdf_path).map(|m| m.len()).unwrap_or(0) == 0
            {
                let excerpt: Vec<&str> = stdout
                    .lines()
                    .filter(|l| {
                        l.starts_with("! ")
                            || l.contains("Undefined")
                            || l.contains("Emergency stop")
                    })
                    .take(6)
                    .collect();
                let msg = if excerpt.is_empty() {
                    format!("{engine} failed to produce PDF (exit {:?})", status.code())
                } else {
                    format!("{engine} error:\n{}", excerpt.join("\n"))
                };
                return Err(msg);
            }
            // A table of contents can change without a cross-reference warning.
            let toc = match fs::read(&toc_path) {
                Ok(bytes) => bytes,
                Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
                Err(e) => return Err(format!("cannot read table of contents: {e}")),
            };
            let rerun = stdout.contains("Rerun to get cross-references right")
                || stdout.contains("Rerun to get outlines right")
                || stdout.contains("Rerun to get citations correct");
            if !rerun && toc == previous_toc {
                break;
            }
            if pass == MAX_PASSES {
                return Err(format!(
                    "{engine} output did not stabilize after {MAX_PASSES} passes"
                ));
            }
            previous_toc = toc;
            // A failed pass must never reuse the previous PDF.
            fs::remove_file(&pdf_path).map_err(|e| format!("cannot replace temp PDF: {e}"))?;
        }
        Ok((build, pdf_path, src_text))
    }

    pub fn compile_pages(&self, override_text: Option<&str>) -> Result<Vec<PagePayload>, String> {
        self.compile_pages_with_override(override_text, None)
    }

    pub fn compile_pages_with_override(
        &self,
        override_text: Option<&str>,
        extra_override: Option<(&str, &str)>,
    ) -> Result<Vec<PagePayload>, String> {
        let (build, pdf_path, src_text) = self.build_in_temp(override_text, extra_override)?;
        let (status, bbox) = run_tool(
            Command::new("pdftotext").args(["-bbox-layout", pdf_path.to_str().unwrap_or(""), "-"]),
            TOOL_TIMEOUT,
        )
        .map_err(|e| format!("pdftotext failed: {e}"))?;
        let bbox_xml = String::from_utf8_lossy(&bbox);
        let parsed_pages = parse_bbox_pages(&bbox_xml);
        if !status.success() || parsed_pages.is_empty() {
            return Err("pdftotext failed to extract PDF pages".into());
        }
        let (tex_entries, tex_images) = extract_latex_entries(&src_text, &self.main_rel);
        let mut tex_rules = find_rule_entries(&src_text, &self.main_rel);
        if tex_rules.is_empty()
            && let Some(cls_rel) = find_local_cls(&src_text)
            && let Ok(cls_path) = self.resolve_path(&cls_rel)
        {
            let cls_text = match extra_override {
                Some((r, c)) if r == cls_rel => Some(c.to_string()),
                _ => fs::read_to_string(&cls_path).ok(),
            };
            if let Some(ct) = cls_text {
                tex_rules = find_rule_entries(&ct, &cls_rel);
            }
        }

        let mut pages = Vec::with_capacity(parsed_pages.len());
        let mut svg_images: Vec<(usize, Rect)> = Vec::new();
        let mut svg_rules: Vec<(usize, Rect, f64)> = Vec::new();
        for (idx, pg) in parsed_pages.iter().enumerate() {
            let pnum = (idx + 1).to_string();
            let svg_path = build.path().join(format!("page_{pnum}.svg"));
            let (status, _) = run_tool(
                Command::new("pdftocairo").args([
                    "-svg",
                    "-f",
                    &pnum,
                    "-l",
                    &pnum,
                    pdf_path.to_str().unwrap_or(""),
                    svg_path.to_str().unwrap_or(""),
                ]),
                TOOL_TIMEOUT,
            )
            .map_err(|e| format!("pdftocairo failed: {e}"))?;
            if !status.success() || !svg_path.exists() {
                return Err("pdftocairo failed to render SVG".into());
            }
            let svg = fs::read_to_string(&svg_path)
                .map_err(|e| format!("cannot read SVG: {e}"))?;
            for r in parse_svg_images(&svg) {
                svg_images.push((idx, r));
            }
            for (r, sw) in parse_svg_rules(&svg) {
                svg_rules.push((idx, r, sw));
            }
            pages.push(PagePayload {
                width: pg.width,
                height: pg.height,
                svg,
                regions: Vec::new(),
            });
        }
        let matched = match_entries_to_regions(&parsed_pages, &tex_entries);
        for (pg_payload, regs) in pages.iter_mut().zip(matched) {
            pg_payload.regions = regs;
        }
        for (img_entry, (pidx, rect)) in tex_images.into_iter().zip(svg_images) {
            pages[pidx].regions.push(EditRegion {
                id: format!("li{pidx}_{}_{}", img_entry.start, img_entry.end),
                page: pidx,
                file: img_entry.file,
                start: img_entry.start,
                end: img_entry.end,
                kind: SpanKind::StringLiteral,
                raw: img_entry.raw,
                text: img_entry.text,
                rects: vec![rect],
                link: None,
                is_image: true,
                rule: None,
            });
        }
        if !svg_rules.is_empty() && !tex_rules.is_empty() {
            if tex_rules.len() == 1 {
                let (rfile, rs, re, rraw) = &tex_rules[0];
                let (w_meta, t_meta) = parse_rule_meta(rraw, svg_rules[0].2);
                for pidx in 0..pages.len() {
                    let rects: Vec<Rect> = svg_rules
                        .iter()
                        .filter(|(p, _, _)| *p == pidx)
                        .map(|(_, r, _)| r.clone())
                        .collect();
                    if !rects.is_empty() {
                        pages[pidx].regions.push(EditRegion {
                            id: format!("lr{pidx}_{rs}_{re}"),
                            page: pidx,
                            file: rfile.clone(),
                            start: *rs,
                            end: *re,
                            kind: SpanKind::Rule,
                            raw: rraw.clone(),
                            text: format!("{w_meta} · {t_meta}"),
                            rects,
                            link: None,
                            is_image: false,
                            rule: Some(RuleMeta {
                                width: w_meta.clone(),
                                thickness: t_meta.clone(),
                                color: None,
                                supports_color: false,
                            }),
                        });
                    }
                }
            } else {
                for ((rfile, rs, re, rraw), (pidx, rect, sw)) in
                    tex_rules.into_iter().zip(svg_rules)
                {
                    let (w_meta, t_meta) = parse_rule_meta(&rraw, sw);
                    pages[pidx].regions.push(EditRegion {
                        id: format!("lr{pidx}_{rs}_{re}"),
                        page: pidx,
                        file: rfile,
                        start: rs,
                        end: re,
                        kind: SpanKind::Rule,
                        raw: rraw,
                        text: format!("{w_meta} · {t_meta}"),
                        rects: vec![rect],
                        link: None,
                        is_image: false,
                        rule: Some(RuleMeta {
                            width: w_meta,
                            thickness: t_meta,
                            color: None,
                            supports_color: false,
                        }),
                    });
                }
            }
        }
        Ok(pages)
    }

    pub fn export_pdf(&self) -> Result<Vec<u8>, String> {
        let (_build, pdf_path, _) = self.build_in_temp(None, None)?;
        let log = fs::read(pdf_path.with_extension("log"))
            .map_err(|e| format!("cannot verify LaTeX references: {e}"))?;
        let log = String::from_utf8_lossy(&log);
        if let Some(warning) = log.lines().find(|line| {
            (line.starts_with("LaTeX Warning:") || line.starts_with("Package "))
                && (line.contains("There were undefined references")
                    || line.contains("There were undefined citations")
                    || ((line.contains("Warning: Reference ") || line.contains("Warning: Citation "))
                        && line.contains("undefined")))
        }) {
            return Err(format!("Resolve missing references or citations before export.\n{warning}"));
        }
        fs::read(&pdf_path).map_err(|e| format!("cannot read PDF: {e}"))
    }
}

fn detect_engine(src: &str) -> &'static str {
    if src.contains("fontspec") || src.contains("{lato}") || src.contains("\\setmainfont") {
        "xelatex"
    } else {
        "pdflatex"
    }
}

struct BboxWord {
    rect: Rect,
    norm: String,
}

struct BboxPage {
    width: f64,
    height: f64,
    words: Vec<BboxWord>,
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

fn fold_match(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            c if c.is_whitespace() => {}
            '\u{00AD}' => {}
            '\u{FB00}' => out.push_str("ff"),
            '\u{FB01}' => out.push_str("fi"),
            '\u{FB02}' => out.push_str("fl"),
            '\u{FB03}' => out.push_str("ffi"),
            '\u{FB04}' => out.push_str("ffl"),
            '\u{2010}' | '\u{2011}' | '–' | '—' | '−' => out.push('-'),
            '‘' | '’' => out.push('\''),
            '“' | '”' => out.push('"'),
            other => out.push(other),
        }
    }
    out
}

fn unescape_latex_display(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            let rest = &raw[i..];
            if let Some(after) = rest.strip_prefix("\\textbackslash{}") {
                out.push('\\');
                i = raw.len() - after.len();
                continue;
            }
            if let Some(after) = rest.strip_prefix("\\textasciitilde{}") {
                out.push('~');
                i = raw.len() - after.len();
                continue;
            }
            if let Some(after) = rest.strip_prefix("\\textasciicircum{}") {
                out.push('^');
                i = raw.len() - after.len();
                continue;
            }
            if let Some(after) = rest.strip_prefix("\\~{}") {
                out.push('~');
                i = raw.len() - after.len();
                continue;
            }
            if let Some(after) = rest.strip_prefix("\\^{}") {
                out.push('^');
                i = raw.len() - after.len();
                continue;
            }
            if i + 1 < bytes.len() {
                let next = raw[i + 1..].chars().next().unwrap();
                match next {
                    '&' | '%' | '$' | '#' | '_' | '{' | '}' => {
                        out.push(next);
                        i += 1 + next.len_utf8();
                        continue;
                    }
                    ',' | ';' | ':' | ' ' => {
                        out.push(' ');
                        i += 1 + next.len_utf8();
                        continue;
                    }
                    _ => {}
                }
            }
        }
        let rest = &raw[i..];
        if rest.starts_with("---") {
            out.push('—');
            i += 3;
            continue;
        }
        if rest.starts_with("--") {
            out.push('–');
            i += 2;
            continue;
        }
        if rest.starts_with("``") {
            out.push('“');
            i += 2;
            continue;
        }
        if rest.starts_with("''") {
            out.push('”');
            i += 2;
            continue;
        }
        let ch = rest.chars().next().unwrap();
        out.push(if ch == '~' { ' ' } else { ch });
        i += ch.len_utf8();
    }
    out
}

fn parse_bbox_pages(xml: &str) -> Vec<BboxPage> {
    let mut pages = Vec::new();
    let mut cur_page: Option<BboxPage> = None;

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
                words: Vec::new(),
            });
        } else if tag.starts_with("/page") {
            if let Some(pg) = cur_page.take() {
                pages.push(pg);
            }
        } else if tag.starts_with("word ") {
            if let Some(pg) = cur_page.as_mut() {
                let text = decode_xml_entities(body.trim());
                let norm = fold_match(&text);
                if !norm.is_empty() {
                    let x0 = attr_f64(tag, "xMin").unwrap_or(0.0);
                    let y0 = attr_f64(tag, "yMin").unwrap_or(0.0);
                    let x1 = attr_f64(tag, "xMax").unwrap_or(x0);
                    let y1 = attr_f64(tag, "yMax").unwrap_or(y0);
                    pg.words.push(BboxWord {
                        rect: Rect {
                            x: x0,
                            y: y0,
                            w: x1 - x0,
                            h: y1 - y0,
                        },
                        norm,
                    });
                }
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
    link: Option<LinkTarget>,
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

fn skip_opt_bracket(s: &str, mut i: usize) -> usize {
    let bytes = s.as_bytes();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes.get(i) != Some(&b'[') {
        return i;
    }
    let mut depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 1,
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    i
}

fn skip_ws(s: &str, mut i: usize) -> usize {
    let bytes = s.as_bytes();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn skip_command_args(s: &str, mut i: usize, max_groups: usize) -> usize {
    if s.as_bytes().get(i) == Some(&b'*') {
        i += 1;
    }
    i = skip_opt_bracket(s, i);
    for _ in 0..max_groups {
        let j = skip_ws(s, i);
        if let Some((_, ge)) = find_brace_group(s, j) {
            i = ge + 1;
        } else {
            break;
        }
    }
    i
}

fn skip_comment_to_eol(s: &str, mut i: usize) -> usize {
    let bytes = s.as_bytes();
    while i < bytes.len() && bytes[i] != b'\n' {
        i += 1;
    }
    i
}

fn safe_escape_len(s: &str, i: usize) -> Option<usize> {
    let rest = &s[i..];
    for pat in [
        "\\textbackslash{}",
        "\\textasciitilde{}",
        "\\textasciicircum{}",
        "\\~{}",
        "\\^{}",
    ] {
        if rest.starts_with(pat) {
            return Some(pat.len());
        }
    }
    let mut chars = rest.strip_prefix('\\')?.chars();
    let c = chars.next()?;
    if matches!(c, '&' | '%' | '$' | '#' | '_' | '{' | '}' | ',' | ';' | ':' | ' ') {
        Some(1 + c.len_utf8())
    } else {
        None
    }
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn flush_text_run(src: &str, start: usize, end: usize, file: &str, out: &mut Vec<TexEntry>) {
    if start >= end {
        return;
    }
    let slice = &src[start..end];
    let trimmed = slice.trim();
    if trimmed.is_empty() {
        return;
    }
    let lead = slice.len() - slice.trim_start().len();
    let rs = start + lead;
    let re = rs + trimmed.len();
    let display = collapse_ws(&unescape_latex_display(trimmed));
    let folded = fold_match(&display);
    if folded.chars().count() < 2 && !folded.chars().any(|c| c.is_alphanumeric()) {
        return;
    }
    if folded.is_empty() || !display.chars().any(|c| c.is_alphanumeric()) {
        return;
    }
    out.push(TexEntry {
        file: file.to_string(),
        start: rs,
        end: re,
        raw: trimmed.to_string(),
        text: display,
        link: None,
    });
}

fn attr_str<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let key = format!("{name}=\"");
    let start = tag.find(&key)? + key.len();
    let end = start + tag[start..].find('"')?;
    Some(&tag[start..end])
}

fn parse_matrix(transform: &str) -> Option<[f64; 6]> {
    let inner = transform.strip_prefix("matrix(")?.strip_suffix(')')?;
    let nums: Vec<f64> = inner
        .split([',', ' '])
        .filter(|s| !s.is_empty())
        .map(|s| s.parse().ok())
        .collect::<Option<Vec<_>>>()?;
    if nums.len() == 6 {
        Some([nums[0], nums[1], nums[2], nums[3], nums[4], nums[5]])
    } else {
        None
    }
}

fn transformed_rect(x: f64, y: f64, w: f64, h: f64, m: [f64; 6]) -> Rect {
    let [a, b, c, d, e, f] = m;
    let pts = [
        (a * x + c * y + e, b * x + d * y + f),
        (a * (x + w) + c * y + e, b * (x + w) + d * y + f),
        (a * x + c * (y + h) + e, b * x + d * (y + h) + f),
        (a * (x + w) + c * (y + h) + e, b * (x + w) + d * (y + h) + f),
    ];
    let x0 = pts.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    let y0 = pts.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
    let x1 = pts.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
    let y1 = pts.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
    Rect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    }
}

fn parse_svg_images(svg: &str) -> Vec<Rect> {
    let mut defs: BTreeMap<String, (f64, f64, f64, f64)> = BTreeMap::new();
    let mut rects = Vec::new();
    for raw in svg.split('<') {
        let Some(gt) = raw.find('>') else { continue };
        let tag = &raw[..gt];
        if tag.starts_with("image ") {
            let x = attr_f64(tag, "x").unwrap_or(0.0);
            let y = attr_f64(tag, "y").unwrap_or(0.0);
            let w = attr_f64(tag, "width").unwrap_or(0.0);
            let h = attr_f64(tag, "height").unwrap_or(0.0);
            if let Some(id) = attr_str(tag, "id") {
                defs.insert(id.to_string(), (x, y, w, h));
            } else if w > 0.0 && h > 0.0 {
                let m = attr_str(tag, "transform")
                    .and_then(parse_matrix)
                    .unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
                rects.push(transformed_rect(x, y, w, h, m));
            }
        } else if tag.starts_with("use ") {
            let href = attr_str(tag, "xlink:href").or_else(|| attr_str(tag, "href"));
            if let Some(id) = href.and_then(|h| h.strip_prefix('#'))
                && let Some(&(x, y, w, h)) = defs.get(id)
                && w > 0.0
                && h > 0.0
            {
                let m = attr_str(tag, "transform")
                    .and_then(parse_matrix)
                    .unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
                rects.push(transformed_rect(x, y, w, h, m));
            }
        }
    }
    rects
}

fn parse_svg_rules(svg: &str) -> Vec<(Rect, f64)> {
    let mut out = Vec::new();
    for raw in svg.split('<') {
        let Some(gt) = raw.find('>') else { continue };
        let tag = &raw[..gt];
        if !tag.starts_with("path ") {
            continue;
        }
        let Some(d) = attr_str(tag, "d") else {
            continue;
        };
        let toks: Vec<&str> = d.split_whitespace().collect();
        let m = attr_str(tag, "transform")
            .and_then(parse_matrix)
            .unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        let [a, b, c, dd, e, f] = m;
        let xform = |x: f64, y: f64| (a * x + c * y + e, b * x + dd * y + f);

        if attr_str(tag, "fill") == Some("none")
            && let Some(sw) = attr_f64(tag, "stroke-width")
            && toks.len() == 6
            && toks[0] == "M"
            && toks[3] == "L"
            && let (Ok(x1), Ok(y1), Ok(x2), Ok(y2)) = (
                toks[1].parse::<f64>(),
                toks[2].parse::<f64>(),
                toks[4].parse::<f64>(),
                toks[5].parse::<f64>(),
            )
        {
            let (tx1, ty1) = xform(x1, y1);
            let (tx2, ty2) = xform(x2, y2);
            let dx = (tx2 - tx1).abs();
            let dy = (ty2 - ty1).abs();
            if dx >= 10.0 && dy <= 1.5 {
                out.push((
                    Rect {
                        x: tx1.min(tx2),
                        y: ty1.min(ty2) - 4.0,
                        w: dx,
                        h: dy.max(sw) + 8.0,
                    },
                    sw,
                ));
            }
        } else if toks.len() >= 13
            && toks[0] == "M"
            && toks[3] == "L"
            && toks[6] == "L"
            && toks[9] == "L"
            && toks[12] == "Z"
            && let (Ok(x1), Ok(y1), Ok(x2), Ok(y2), Ok(x3), Ok(y3), Ok(x4), Ok(y4)) = (
                toks[1].parse::<f64>(),
                toks[2].parse::<f64>(),
                toks[4].parse::<f64>(),
                toks[5].parse::<f64>(),
                toks[7].parse::<f64>(),
                toks[8].parse::<f64>(),
                toks[10].parse::<f64>(),
                toks[11].parse::<f64>(),
            )
        {
            // Thick `\hrule` bars render as filled rectangles in pdftocairo SVG.
            let pts = [xform(x1, y1), xform(x2, y2), xform(x3, y3), xform(x4, y4)];
            let x0 = pts.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
            let y0 = pts.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
            let x1 = pts.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
            let y1 = pts.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
            let dx = x1 - x0;
            let dy = y1 - y0;
            if dx >= 10.0 && dy > 0.0 && dy <= 12.0 && dx > dy * 5.0 {
                out.push((
                    Rect {
                        x: x0,
                        y: y0 - 4.0,
                        w: dx,
                        h: dy + 8.0,
                    },
                    dy,
                ));
            }
        }
    }
    out
}

fn has_ptmr7t_tfm() -> Result<bool, String> {
    static PRESENT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if let Some(&found) = PRESENT.get() {
        return Ok(found);
    }
    match run_tool(Command::new("kpsewhich").arg("ptmr7t.tfm"), TOOL_TIMEOUT) {
        Ok((status, bytes)) => Ok(*PRESENT.get_or_init(|| status.success() && !bytes.is_empty())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("kpsewhich failed: {e}")),
    }
}

fn mathptmx_to_nimbus_fallback(src: &str) -> Option<String> {
    const NIMBUS_DIR: &str = "/usr/share/fonts/opentype/urw-base35/";
    if !Path::new("/usr/share/fonts/opentype/urw-base35/NimbusRoman-Regular.otf").exists() {
        return None;
    }
    let replacement = format!(
        "\\usepackage{{fontspec}}\n\\setmainfont{{NimbusRoman}}[Path={NIMBUS_DIR},Extension=.otf,UprightFont=*-Regular,BoldFont=*-Bold,ItalicFont=*-Italic,BoldItalicFont=*-BoldItalic]"
    );
    for needle in ["\\usepackage{mathptmx}", "\\usepackage{times}"] {
        if src.contains(needle) {
            return Some(src.replacen(needle, &replacement, 1));
        }
    }
    None
}

pub fn resolve_cls_to_tex(cls_path: &Path) -> Result<PathBuf, String> {
    let canon = fs::canonicalize(cls_path)
        .map_err(|e| format!("cannot open {}: {e}", cls_path.display()))?;
    let cls_name = canon
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "invalid .cls filename".to_string())?;
    let dir = canon
        .parent()
        .ok_or_else(|| "class file has no parent directory".to_string())?;
    let mut tex_files: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("cannot read folder: {e}"))?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("tex"))
        .collect();
    tex_files.sort();
    for tex in tex_files {
        if let Ok(src) = fs::read_to_string(&tex)
            && find_local_cls(&src).as_deref() == Some(cls_name)
        {
            return fs::canonicalize(&tex).map_err(|e| format!("cannot resolve {}: {e}", tex.display()));
        }
    }
    Err(format!("no .tex document in this folder uses {cls_name}"))
}

fn find_local_cls(src: &str) -> Option<String> {
    let idx = src.find("\\documentclass")?;
    let mut i = idx + "\\documentclass".len();
    i = skip_opt_bracket(src, i);
    i = skip_ws(src, i);
    let (s, e) = find_brace_group(src, i)?;
    let name = src[s..e].trim();
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
        return None;
    }
    Some(format!("{name}.cls"))
}

fn find_rule_entries(src: &str, file: &str) -> Vec<(String, usize, usize, String)> {
    let mut out = Vec::new();
    let bytes = src.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            i = skip_comment_to_eol(src, i);
            continue;
        }
        if bytes[i] == b'\\' && src[i..].starts_with("\\hrule") {
            let after_cmd = i + "\\hrule".len();
            let next_is_alpha = bytes.get(after_cmd).is_some_and(|b| b.is_ascii_alphabetic());
            if !next_is_alpha {
                let mut end = after_cmd;
                loop {
                    let j = skip_ws(src, end);
                    let rest = &src[j..];
                    let kw = ["width", "height", "depth"]
                        .iter()
                        .find(|k| rest.starts_with(**k) && rest[k.len()..].starts_with(|c: char| c.is_ascii_whitespace()));
                    let Some(k) = kw else { break };
                    let mut p = skip_ws(src, j + k.len());
                    while p < bytes.len()
                        && !bytes[p].is_ascii_whitespace()
                        && bytes[p] != b'%'
                        && bytes[p] != b'}'
                        && bytes[p] != b'{'
                    {
                        p += 1;
                    }
                    end = p;
                }
                out.push((file.to_string(), i, end, src[i..end].to_string()));
                i = end;
                continue;
            }
        } else if bytes[i] == b'\\' && src[i..].starts_with("\\rule") {
            let after_cmd = i + "\\rule".len();
            let next_is_alpha = bytes.get(after_cmd).is_some_and(|b| b.is_ascii_alphabetic());
            if !next_is_alpha {
                let mut j = skip_opt_bracket(src, after_cmd);
                j = skip_ws(src, j);
                if let Some((_, we)) = find_brace_group(src, j) {
                    let k = skip_ws(src, we + 1);
                    if let Some((_, he)) = find_brace_group(src, k) {
                        let end = he + 1;
                        out.push((file.to_string(), i, end, src[i..end].to_string()));
                        i = end;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    out
}

fn tex_width_to_ui(v: &str) -> String {
    if v == "\\linewidth" || v == "\\textwidth" {
        "100%".into()
    } else if let Some(num) = v
        .strip_suffix("\\linewidth")
        .or_else(|| v.strip_suffix("\\textwidth"))
        && let Ok(f) = num.parse::<f64>()
    {
        format!("{}%", (f * 100.0).round() as i64)
    } else {
        v.to_string()
    }
}

fn parse_rule_meta(raw: &str, fallback_thick_pt: f64) -> (String, String) {
    let mut width = "100%".to_string();
    let mut thick = format!("{fallback_thick_pt:.2}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_string()
        + "pt";
    if raw.starts_with("\\rule") {
        let j = skip_ws(raw, skip_opt_bracket(raw, "\\rule".len()));
        if let Some((ws, we)) = find_brace_group(raw, j) {
            width = tex_width_to_ui(raw[ws..we].trim());
            let k = skip_ws(raw, we + 1);
            if let Some((hs, he)) = find_brace_group(raw, k) {
                thick = raw[hs..he].trim().to_string();
            }
        }
        return (width, thick);
    }
    let toks: Vec<&str> = raw.split_whitespace().collect();
    let mut k = 1;
    while k + 1 < toks.len() {
        match toks[k] {
            "width" => {
                width = tex_width_to_ui(toks[k + 1]);
                k += 2;
            }
            "height" => {
                thick = toks[k + 1].to_string();
                k += 2;
            }
            _ => k += 1,
        }
    }
    (width, thick)
}

fn format_latex_rule(expected_old: &str, spec: &str) -> Result<String, String> {
    match parse_rule_spec(spec)? {
        RuleEdit::Remove => Ok("\\relax".into()),
        RuleEdit::Update {
            width, thickness, ..
        } => {
            let tex_w = if let Some(pct) = width.strip_suffix('%') {
                let v: f64 = pct.parse().map_err(|_| "invalid rule percentage")?;
                let frac = v / 100.0;
                if (frac - 1.0).abs() < 1e-6 {
                    "\\linewidth".to_string()
                } else {
                    let s = format!("{frac:.3}");
                    let s = s.trim_end_matches('0').trim_end_matches('.');
                    format!("{s}\\linewidth")
                }
            } else {
                width
            };
            if expected_old.starts_with("\\rule") {
                Ok(format!("\\rule{{{tex_w}}}{{{thickness}}}"))
            } else {
                Ok(format!("\\hrule width {tex_w} height {thickness}"))
            }
        }
    }
}

/// Extract editable leaf entries from preamble (`\name`/`\address`) and body, plus `\includegraphics` images.
fn extract_latex_entries(src: &str, file: &str) -> (Vec<TexEntry>, Vec<TexEntry>) {
    let mut entries = Vec::new();
    let mut images = Vec::new();
    let doc_begin = src.find("\\begin{document}");
    let body_start = doc_begin
        .map(|i| i + "\\begin{document}".len())
        .unwrap_or(0);
    let body_end = src.find("\\end{document}").unwrap_or(src.len());

    if let Some(pre_end) = doc_begin {
        scan_preamble(src, 0, pre_end, file, &mut entries, &mut images);
    }
    scan_tex_range(src, body_start, body_end, file, &mut entries, &mut images);
    (entries, images)
}

fn scan_preamble(
    src: &str,
    mut i: usize,
    end: usize,
    file: &str,
    out: &mut Vec<TexEntry>,
    images: &mut Vec<TexEntry>,
) {
    let bytes = src.as_bytes();
    while i < end {
        match bytes[i] {
            b'%' => i = skip_comment_to_eol(src, i),
            b'\\' => {
                let cmd_start = i;
                i += 1;
                if i < end && bytes[i].is_ascii_alphabetic() {
                    while i < end && bytes[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    let cmd = &src[cmd_start + 1..i];
                    match cmd {
                        "newcommand" | "renewcommand" | "providecommand" => {
                            let mut j = skip_ws(src, i);
                            if bytes.get(j) == Some(&b'*') {
                                j += 1;
                            }
                            j = skip_ws(src, j);
                            if let Some((_, ge)) = find_brace_group(src, j) {
                                j = ge + 1;
                            } else if bytes.get(j) == Some(&b'\\') {
                                j += 1;
                                while j < end && bytes[j].is_ascii_alphabetic() {
                                    j += 1;
                                }
                            }
                            j = skip_opt_bracket(src, j);
                            j = skip_opt_bracket(src, j);
                            let k = skip_ws(src, j);
                            if let Some((_, be)) = find_brace_group(src, k) {
                                i = be + 1;
                            } else {
                                i = j;
                            }
                        }
                        "newenvironment" | "renewenvironment" => {
                            let mut j = skip_command_args(src, i, 1);
                            j = skip_opt_bracket(src, j);
                            j = skip_opt_bracket(src, j);
                            i = skip_command_args(src, j, 2);
                        }
                        "def" | "edef" | "gdef" | "xdef" => {
                            // skip control sequence and its replacement brace group
                            i = skip_ws(src, i);
                            while i < end && bytes[i] != b'{' && bytes[i] != b'\n' {
                                i += 1;
                            }
                            if let Some((_, be)) = find_brace_group(src, i) {
                                i = be + 1;
                            }
                        }
                        "name" | "address" => {
                            let j = skip_ws(src, i);
                            if let Some((gs, ge)) = find_brace_group(src, j) {
                                scan_tex_range(src, gs, ge, file, out, images);
                                i = ge + 1;
                            }
                        }
                        _ => {}
                    }
                } else if i < end {
                    i += src[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
                }
            }
            _ => i += 1,
        }
    }
}

fn scan_tex_range(
    src: &str,
    start: usize,
    end: usize,
    file: &str,
    out: &mut Vec<TexEntry>,
    images: &mut Vec<TexEntry>,
) {
    let bytes = src.as_bytes();
    let mut i = start;
    let mut run_start = start;

    while i < end {
        match bytes[i] {
            b'%' => {
                flush_text_run(src, run_start, i, file, out);
                i = skip_comment_to_eol(src, i);
                run_start = i;
            }
            b'&' | b'$' => {
                flush_text_run(src, run_start, i, file, out);
                if bytes[i] == b'$' {
                    // skip inline math `$...$`
                    i += 1;
                    while i < end && bytes[i] != b'$' {
                        if bytes[i] == b'\\' {
                            i += 1;
                        }
                        i += 1;
                    }
                }
                i += 1;
                run_start = i;
            }
            b'\n' => {
                let mut j = i + 1;
                let mut blank = false;
                while j < end && (bytes[j] == b' ' || bytes[j] == b'\t' || bytes[j] == b'\r') {
                    j += 1;
                }
                if bytes.get(j) == Some(&b'\n') {
                    blank = true;
                }
                if blank {
                    flush_text_run(src, run_start, i, file, out);
                    i = j + 1;
                    run_start = i;
                } else {
                    i += 1;
                }
            }
            b'{' => {
                flush_text_run(src, run_start, i, file, out);
                if let Some((gs, ge)) = find_brace_group(src, i) {
                    scan_tex_range(src, gs, ge, file, out, images);
                    i = (ge + 1).min(end);
                } else {
                    i += 1;
                }
                run_start = i;
            }
            b'}' => {
                flush_text_run(src, run_start, i, file, out);
                i += 1;
                run_start = i;
            }
            b'\\' => {
                if let Some(len) = safe_escape_len(src, i) {
                    i += len;
                    continue;
                }
                flush_text_run(src, run_start, i, file, out);
                let cmd_start = i;
                i += 1;
                if i >= end {
                    run_start = end;
                    break;
                }
                if bytes[i] == b'\\' {
                    i += 1;
                    if bytes.get(i) == Some(&b'*') {
                        i += 1;
                    }
                    i = skip_opt_bracket(src, i).min(end);
                    run_start = i;
                    continue;
                }
                if !bytes[i].is_ascii_alphabetic() {
                    i += src[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
                    run_start = i;
                    continue;
                }
                while i < end && bytes[i].is_ascii_alphabetic() {
                    i += 1;
                }
                let cmd = &src[cmd_start + 1..i];
                match cmd {
                    "href" => {
                        let u_open = skip_ws(src, i);
                        if let Some((us, ue)) = find_brace_group(src, u_open) {
                            let l_open = skip_ws(src, ue + 1);
                            if let Some((ls, le)) = find_brace_group(src, l_open) {
                                let url = src[us..ue].to_string();
                                let label = src[ls..le].to_string();
                                let display = collapse_ws(&unescape_latex_display(&label));
                                if !fold_match(&display).is_empty() {
                                    out.push(TexEntry {
                                        file: file.to_string(),
                                        start: ls,
                                        end: le,
                                        raw: label,
                                        text: display,
                                        link: Some(LinkTarget {
                                            start: us,
                                            end: ue,
                                            raw: url.clone(),
                                            url,
                                        }),
                                    });
                                }
                                i = (le + 1).min(end);
                                run_start = i;
                                continue;
                            }
                        }
                        run_start = i;
                    }
                    "begin" => {
                        let e_open = skip_ws(src, i);
                        if let Some((es, ee)) = find_brace_group(src, e_open) {
                            let env = &src[es..ee];
                            let mut j = ee + 1;
                            if matches!(
                                env,
                                "tabular" | "tabularx" | "array" | "longtable" | "minipage"
                            ) {
                                j = skip_opt_bracket(src, j);
                                if env == "tabularx" {
                                    j = skip_command_args(src, j, 1);
                                }
                                j = skip_command_args(src, j, 1);
                            } else if !matches!(
                                env,
                                "document"
                                    | "itemize"
                                    | "enumerate"
                                    | "description"
                                    | "center"
                                    | "flushleft"
                                    | "flushright"
                                    | "quote"
                                    | "figure"
                                    | "table"
                            ) {
                                // Environment title arg, e.g. `\begin{rSection}{Education}`
                                j = skip_opt_bracket(src, j);
                                let t_open = skip_ws(src, j);
                                if let Some((ts, te)) = find_brace_group(src, t_open) {
                                    scan_tex_range(src, ts, te, file, out, images);
                                    j = te + 1;
                                }
                            } else {
                                j = skip_opt_bracket(src, j);
                            }
                            i = j.min(end);
                        }
                        run_start = i;
                    }
                    "end" => {
                        i = skip_command_args(src, i, 1).min(end);
                        run_start = i;
                    }
                    "item" => {
                        i = skip_opt_bracket(src, i).min(end);
                        run_start = i;
                    }
                    "textcolor" | "colorbox" => {
                        let j = skip_command_args(src, i, 1);
                        let g_open = skip_ws(src, j);
                        if let Some((gs, ge)) = find_brace_group(src, g_open) {
                            scan_tex_range(src, gs, ge, file, out, images);
                            i = (ge + 1).min(end);
                        } else {
                            i = j.min(end);
                        }
                        run_start = i;
                    }
                    "includegraphics" => {
                        let mut j = i;
                        if bytes.get(j) == Some(&b'*') {
                            j += 1;
                        }
                        j = skip_opt_bracket(src, j);
                        j = skip_ws(src, j);
                        if let Some((ps, pe)) = find_brace_group(src, j) {
                            let path = src[ps..pe].to_string();
                            images.push(TexEntry {
                                file: file.to_string(),
                                start: ps,
                                end: pe,
                                raw: path.clone(),
                                text: path,
                                link: None,
                            });
                            i = (pe + 1).min(end);
                        } else {
                            i = j.min(end);
                        }
                        run_start = i;
                    }
                    "vspace" | "hspace" | "itemsep" | "label" | "ref" | "eqref" | "cite"
                    | "color" | "pagecolor" | "pagestyle" | "thispagestyle" | "pagenumbering"
                    | "input" | "include" | "usepackage" | "documentclass" | "geometry"
                    | "hypersetup" | "url" => {
                        i = skip_command_args(src, i, 1).min(end);
                        run_start = i;
                    }
                    "setlength" | "addtolength" | "fontsize" => {
                        i = skip_command_args(src, i, 2).min(end);
                        run_start = i;
                    }
                    "definecolor" => {
                        i = skip_command_args(src, i, 3).min(end);
                        run_start = i;
                    }
                    "newcommand" | "renewcommand" | "providecommand" | "newenvironment"
                    | "renewenvironment" => {
                        let j = skip_command_args(src, i, 1);
                        let j = skip_opt_bracket(src, j);
                        i = skip_command_args(src, j, 2).min(end);
                        run_start = i;
                    }
                    "bf" | "it" | "em" | "rm" | "sf" | "tt" | "sl" | "sc" | "bfseries"
                    | "itshape" | "scshape" | "mdseries" | "upshape" | "rmfamily" | "sffamily"
                    | "ttfamily" | "normalfont" | "tiny" | "scriptsize" | "footnotesize"
                    | "small" | "normalsize" | "large" | "Large" | "LARGE" | "huge" | "Huge"
                    | "raggedright" | "raggedleft" | "centering" | "hfill" | "vfill"
                    | "noindent" | "smallskip" | "medskip" | "bigskip" | "par" | "newline"
                    | "linebreak" | "pagebreak" | "newpage" | "clearpage" | "quad" | "qquad"
                    | "enspace" | "strut" | "hrule" | "hline" | "toprule" | "midrule"
                    | "bottomrule" | "selectfont" | "printname" | "maketitle" | "tableofcontents" => {
                        run_start = i;
                    }
                    _ => {
                        // Generic text command / user macro (e.g. `\textbf{...}`, `\section*{...}`, `\internship{a}{b}{c}`)
                        if bytes.get(i) == Some(&b'*') {
                            i += 1;
                        }
                        i = skip_opt_bracket(src, i);
                        let mut scanned_arg = false;
                        while i < end {
                            let j = skip_ws(src, i);
                            if let Some((gs, ge)) = find_brace_group(src, j) {
                                scan_tex_range(src, gs, ge, file, out, images);
                                i = (ge + 1).min(end);
                                scanned_arg = true;
                            } else {
                                break;
                            }
                        }
                        if !scanned_arg {
                            i = i.min(end);
                        }
                        run_start = i;
                    }
                }
            }
            _ => i += 1,
        }
    }
    flush_text_run(src, run_start, end, file, out);
}

fn merge_line_rect(rects: &mut Vec<Rect>, next: Rect) {
    if let Some(prev) = rects.iter_mut().find(|r| {
        (r.y - next.y).abs() < 3.0
            && (r.h - next.h).abs() < 4.0
            && next.x <= r.x + r.w + 18.0
            && r.x <= next.x + next.w + 18.0
    }) {
        let x0 = prev.x.min(next.x);
        let y0 = prev.y.min(next.y);
        let x1 = (prev.x + prev.w).max(next.x + next.w);
        let y1 = (prev.y + prev.h).max(next.y + next.h);
        prev.x = x0;
        prev.y = y0;
        prev.w = x1 - x0;
        prev.h = y1 - y0;
    } else {
        rects.push(next);
    }
}

struct PageIndex<'a> {
    hay: String,
    hay_lower: String,
    /// (byte_start, byte_end, word_idx) inside `hay`
    spans: Vec<(usize, usize, usize)>,
    words: &'a [BboxWord],
}

impl<'a> PageIndex<'a> {
    fn build(words: &'a [BboxWord]) -> Self {
        let mut hay = String::new();
        let mut spans = Vec::with_capacity(words.len());
        for (idx, w) in words.iter().enumerate() {
            let s = hay.len();
            hay.push_str(&w.norm);
            let e = hay.len();
            spans.push((s, e, idx));
        }
        let hay_lower = hay.to_lowercase();
        Self {
            hay,
            hay_lower,
            spans,
            words,
        }
    }

    fn find_rects(&self, needle: &str, start_word: usize) -> Option<(usize, Vec<Rect>)> {
        let start_byte = self
            .spans
            .get(start_word)
            .map(|x| x.0)
            .unwrap_or(self.hay.len());
        if start_byte >= self.hay.len() {
            return None;
        }
        let needle_lower = needle.to_lowercase();
        let short = needle.chars().count() < 3;
        let find_in = |text: &str, pat: &str| -> Option<(usize, usize)> {
            let mut from = start_byte;
            while let Some(rel) = text.get(from..)?.find(pat) {
                let s = from + rel;
                let e = s + pat.len();
                if !short
                    || (self.spans.iter().any(|x| x.0 == s) && self.spans.iter().any(|x| x.1 == e))
                {
                    return Some((s, e));
                }
                let step = text[s..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
                from = s + step;
            }
            None
        };
        let (ms, me) = find_in(&self.hay, needle).or_else(|| find_in(&self.hay_lower, &needle_lower))?;
        let mut rects = Vec::new();
        let mut last_word = start_word;
        for &(ws, we, widx) in &self.spans {
            if we > ms && ws < me {
                merge_line_rect(&mut rects, self.words[widx].rect.clone());
                last_word = widx;
            }
        }
        if rects.is_empty() {
            None
        } else {
            Some((last_word + 1, rects))
        }
    }

    fn find_rects_dehyph(&self, needle: &str, start_word: usize) -> Option<(usize, Vec<Rect>)> {
        let mut hay = String::new();
        let mut spans = Vec::with_capacity(self.words.len());
        for (idx, w) in self.words.iter().enumerate() {
            let s = hay.len();
            for c in w.norm.chars() {
                if c != '-' {
                    hay.push(c);
                }
            }
            spans.push((s, hay.len(), idx));
        }
        let pat: String = needle.chars().filter(|&c| c != '-').collect();
        if pat.is_empty() {
            return None;
        }
        let start_byte = spans.get(start_word).map(|x| x.0).unwrap_or(hay.len());
        let hay_lo = hay.to_lowercase();
        let pat_lo = pat.to_lowercase();
        let rel = hay.get(start_byte..)?.find(&pat).or_else(|| hay_lo.get(start_byte..)?.find(&pat_lo))?;
        let ms = start_byte + rel;
        let me = ms + pat.len();
        let mut rects = Vec::new();
        let mut last_word = start_word;
        for &(ws, we, widx) in &spans {
            if we > ms && ws < me {
                merge_line_rect(&mut rects, self.words[widx].rect.clone());
                last_word = widx;
            }
        }
        if rects.is_empty() {
            None
        } else {
            Some((last_word + 1, rects))
        }
    }
}

fn match_entries_to_regions(pages: &[BboxPage], entries: &[TexEntry]) -> Vec<Vec<EditRegion>> {
    let indices: Vec<PageIndex<'_>> = pages.iter().map(|p| PageIndex::build(&p.words)).collect();
    let mut out: Vec<BTreeMap<(usize, usize), EditRegion>> =
        (0..pages.len()).map(|_| BTreeMap::new()).collect();
    let mut cur_page = 0usize;
    let mut cur_word = 0usize;

    // shortcut: monotone word-cursor matching instead of SyncTeX subprocesses;
    // upgrade to parsing `.synctex.gz` if multi-column/float docs misplace duplicate short words.
    for e in entries {
        let needle = fold_match(&e.text);
        if needle.is_empty() {
            continue;
        }
        let try_search = |dehyph: bool, from_cur: bool| -> Option<(usize, usize, Vec<Rect>)> {
            let start_p = if from_cur { cur_page } else { 0 };
            for (pidx, pi) in indices.iter().enumerate().skip(start_p) {
                let sw = if from_cur && pidx == cur_page { cur_word } else { 0 };
                let hit = if dehyph {
                    pi.find_rects_dehyph(&needle, sw)
                } else {
                    pi.find_rects(&needle, sw)
                };
                if let Some((next_w, rects)) = hit {
                    return Some((pidx, next_w, rects));
                }
            }
            None
        };
        let (used_forward, matched) = if let Some(m) = try_search(false, true) {
            (true, Some(m))
        } else if let Some(m) = try_search(true, true) {
            (true, Some(m))
        } else if let Some(m) = try_search(false, false) {
            (false, Some(m))
        } else {
            (false, try_search(true, false))
        };
        if let Some((pidx, next_w, rects)) = matched {
            if used_forward {
                cur_page = pidx;
                cur_word = next_w;
            }
            out[pidx]
                .entry((e.start, e.end))
                .or_insert_with(|| EditRegion {
                    id: format!("l{pidx}_{}_{}", e.start, e.end),
                    page: pidx,
                    file: e.file.clone(),
                    start: e.start,
                    end: e.end,
                    kind: SpanKind::MarkupText,
                    raw: e.raw.clone(),
                    text: e.text.clone(),
                    rects,
                    link: e.link.clone(),
                    is_image: false,
                    rule: None,
                });
        }
    }
    out.into_iter().map(|m| m.into_values().collect()).collect()
}

pub(crate) fn escape_latex_text(text: &str) -> String {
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

pub(crate) fn escape_latex_url(url: &str) -> String {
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
            SpanKind::Rule => {
                let is_hrule = req.expected_old.starts_with("\\hrule")
                    && !req.expected_old["\\hrule".len()..]
                        .starts_with(|c: char| c.is_ascii_alphabetic());
                let is_rule = req.expected_old.starts_with("\\rule")
                    && !req.expected_old["\\rule".len()..]
                        .starts_with(|c: char| c.is_ascii_alphabetic());
                if !is_hrule && !is_rule {
                    return Err("rule edit target is not an \\hrule or \\rule".into());
                }
                format_latex_rule(&req.expected_old, &req.new_text)?
            }
            SpanKind::Locked => unreachable!(),
        };
        out.replace_range(req.start..req.end, &repl);
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MissingDep {
    pub label: String,
    pub reason: String,
    pub command: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PkgMgr {
    Apt,
    Dnf,
    Pacman,
    Brew,
    Winget,
    Generic,
}

fn current_pkg_mgr() -> PkgMgr {
    match std::env::consts::OS {
        "macos" => PkgMgr::Brew,
        "windows" => PkgMgr::Winget,
        "linux" => {
            let rel = fs::read_to_string("/etc/os-release").unwrap_or_default().to_lowercase();
            if rel.contains("ubuntu") || rel.contains("debian") || rel.contains("mint") || rel.contains("pop") {
                PkgMgr::Apt
            } else if rel.contains("fedora") || rel.contains("rhel") || rel.contains("centos") {
                PkgMgr::Dnf
            } else if rel.contains("arch") || rel.contains("manjaro") || rel.contains("endeavour") {
                PkgMgr::Pacman
            } else {
                PkgMgr::Generic
            }
        }
        _ => PkgMgr::Generic,
    }
}

fn is_safe_token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn binary_install_cmd(bin: &str, mgr: PkgMgr) -> String {
    match (bin, mgr) {
        ("pdftotext" | "pdftocairo", PkgMgr::Apt | PkgMgr::Generic) => "sudo apt install poppler-utils".into(),
        ("pdftotext" | "pdftocairo", PkgMgr::Dnf) => "sudo dnf install poppler-utils".into(),
        ("pdftotext" | "pdftocairo", PkgMgr::Pacman) => "sudo pacman -S poppler".into(),
        ("pdftotext" | "pdftocairo", PkgMgr::Brew) => "brew install poppler".into(),
        ("pdftotext" | "pdftocairo", PkgMgr::Winget) => "winget install oschwartz10612.Poppler".into(),
        ("xelatex", PkgMgr::Apt | PkgMgr::Generic) => "sudo apt install texlive-xetex".into(),
        ("xelatex", PkgMgr::Dnf) => "sudo dnf install texlive-xetex".into(),
        ("xelatex", PkgMgr::Pacman) => "sudo pacman -S texlive-xetex".into(),
        ("pdflatex", PkgMgr::Apt | PkgMgr::Generic) => "sudo apt install texlive-latex-recommended".into(),
        ("pdflatex", PkgMgr::Dnf) => "sudo dnf install texlive-scheme-medium".into(),
        ("pdflatex", PkgMgr::Pacman) => "sudo pacman -S texlive-basic".into(),
        ("pdflatex" | "xelatex", PkgMgr::Brew) => "brew install --cask mactex-no-gui".into(),
        ("pdflatex" | "xelatex", PkgMgr::Winget) => "winget install MiKTeX.MiKTeX".into(),
        _ => format!("install {bin}"),
    }
}

fn fonts_recommended_cmd(mgr: PkgMgr) -> String {
    match mgr {
        PkgMgr::Apt | PkgMgr::Generic => "sudo apt install texlive-fonts-recommended".into(),
        PkgMgr::Dnf => "sudo dnf install texlive-collection-fontsrecommended".into(),
        PkgMgr::Pacman => "sudo pacman -S texlive-fontsrecommended".into(),
        PkgMgr::Brew => "brew install --cask mactex-no-gui".into(),
        PkgMgr::Winget => "winget install MiKTeX.MiKTeX".into(),
    }
}

fn sty_install_cmd(file: &str, mgr: PkgMgr) -> String {
    let stem = file
        .strip_suffix(".sty")
        .or_else(|| file.strip_suffix(".cls"))
        .unwrap_or(file);
    match (stem, mgr) {
        ("mathptmx" | "times" | "helvet" | "palatino", _) => fonts_recommended_cmd(mgr),
        ("lato", PkgMgr::Apt | PkgMgr::Generic) => "sudo apt install texlive-fonts-extra fonts-lato".into(),
        ("enumitem" | "titlesec" | "fontawesome" | "fontawesome5" | "multirow" | "tabularx", PkgMgr::Apt | PkgMgr::Generic) => {
            "sudo apt install texlive-latex-extra".into()
        }
        ("geometry" | "hyperref" | "graphicx" | "xcolor", PkgMgr::Apt | PkgMgr::Generic) => {
            "sudo apt install texlive-latex-recommended".into()
        }
        (_, PkgMgr::Dnf) => format!("sudo dnf install 'tex({file})'"),
        (_, PkgMgr::Pacman) => format!("sudo pacman -F {file}"),
        (_, PkgMgr::Winget) => format!("Install \"{stem}\" via MiKTeX Console"),
        _ => format!("sudo tlmgr install {stem}"),
    }
}

pub fn detect_missing_deps(err_msg: &str) -> Vec<MissingDep> {
    detect_missing_deps_for(err_msg, current_pkg_mgr())
}

pub fn detect_missing_deps_for(err_msg: &str, mgr: PkgMgr) -> Vec<MissingDep> {
    let mut out: Vec<MissingDep> = Vec::new();
    let mut push_unique = |label: String, reason: String, command: String| {
        if !out.iter().any(|d| d.command == command) {
            out.push(MissingDep {
                label,
                reason,
                command,
            });
        }
    };

    let lower = err_msg.to_lowercase();
    let missing_bin_hint = lower.contains("no such file or directory")
        || lower.contains("not found")
        || lower.contains("cannot find the file")
        || lower.contains("os error 2");

    if missing_bin_hint {
        for bin in ["pdflatex", "xelatex", "pdftotext", "pdftocairo"] {
            if err_msg.contains(&format!("failed to run {bin}"))
                || err_msg.contains(&format!("{bin} failed"))
            {
                let reason = match bin {
                    "pdflatex" | "xelatex" => format!("{bin} is needed to compile this LaTeX document."),
                    _ => format!("{bin} (Poppler) is needed to render and inspect PDF pages."),
                };
                push_unique(bin.to_string(), reason, binary_install_cmd(bin, mgr));
            }
        }
    }

    // Missing TeX font metrics (e.g. mathptmx / times)
    if ["ptmr7t", "ptmb7t", "ptmri7t", "ptmbi7t", "zptmcm7t", "ptmr8t"]
        .iter()
        .any(|m| err_msg.contains(m))
        || (err_msg.contains("Metric (TFM) file not") && lower.contains("ptm"))
    {
        push_unique(
            "mathptmx / Times fonts".into(),
            "This document uses Times/mathptmx TeX font metrics that aren't installed locally.".into(),
            fonts_recommended_cmd(mgr),
        );
    }

    // `! LaTeX Error: File `foo.sty' not found.`
    let mut scan = 0;
    while let Some(pos) = err_msg[scan..].find("File `") {
        let s = scan + pos + "File `".len();
        if let Some(end_rel) = err_msg[s..].find('\'') {
            let file = &err_msg[s..s + end_rel];
            let tail = &err_msg[s + end_rel..];
            if (tail.starts_with("' not found") || err_msg.contains("not found"))
                && (file.ends_with(".sty") || file.ends_with(".cls"))
                && is_safe_token(file)
            {
                let reason = format!("LaTeX package `{file}` isn't installed on this computer.");
                push_unique(file.to_string(), reason, sty_install_cmd(file, mgr));
            }
            scan = s + end_rel + 1;
        } else {
            break;
        }
    }

    let font_install_cmd = |font: &str| match (font.to_ascii_lowercase().as_str(), mgr) {
        ("lato", PkgMgr::Apt | PkgMgr::Generic) => "sudo apt install fonts-lato".into(),
        ("lato", PkgMgr::Brew) => "brew install --cask font-lato".into(),
        ("lato", PkgMgr::Pacman) => "sudo pacman -S ttf-lato".into(),
        ("lato", PkgMgr::Dnf) => "sudo dnf install lato-fonts".into(),
        _ => format!("Install the \"{font}\" font on your system, then click Retry."),
    };

    // `! Package fontspec Error: The font "Lato" cannot be found.`
    let mut fscan = 0;
    while let Some(pos) = err_msg[fscan..].find("The font \"") {
        let s = fscan + pos + "The font \"".len();
        if let Some(end_rel) = err_msg[s..].find("\" cannot be found") {
            let font = &err_msg[s..s + end_rel];
            if is_safe_token(font) {
                push_unique(
                    font.to_string(),
                    format!("System font \"{font}\" isn't installed locally."),
                    font_install_cmd(font),
                );
            }
            fscan = s + end_rel + 1;
        } else {
            break;
        }
    }

    // TeX Live xelatex often prints `! I can't find file `FontName'.` before fontspec's message.
    let mut xscan = 0;
    while let Some(pos) = err_msg[xscan..].find("I can't find file `") {
        let s = xscan + pos + "I can't find file `".len();
        if let Some(end_rel) = err_msg[s..].find('\'') {
            let name = &err_msg[s..s + end_rel];
            let is_tfm = ["ptmr7t", "ptmb7t", "ptmri7t", "ptmbi7t", "zptmcm7t", "ptmr8t"]
                .contains(&name);
            let is_local_asset = [".tex", ".cls", ".sty", ".png", ".jpg", ".jpeg", ".pdf", ".svg"]
                .iter()
                .any(|ext| name.to_ascii_lowercase().ends_with(ext));
            if name.len() >= 3 && !is_tfm && !is_local_asset && is_safe_token(name) {
                push_unique(
                    name.to_string(),
                    format!("Font \"{name}\" isn't installed locally."),
                    font_install_cmd(name),
                );
            }
            xscan = s + end_rel + 1;
        } else {
            break;
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_timeout_allows_next_command() {
        if std::env::var_os("PATCHLEAF_TEST_SLEEP").is_some() {
            std::thread::sleep(Duration::from_secs(10));
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let mut slow = Command::new(&exe);
        slow.args([
            "--exact",
            "latex::tests::recovery_timeout_allows_next_command",
        ])
        .env("PATCHLEAF_TEST_SLEEP", "1");
        let start = Instant::now();
        let error = run_tool(&mut slow, Duration::from_millis(100)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(5));
        let (status, bytes) = run_tool(Command::new(exe).arg("--list"), TOOL_TIMEOUT).unwrap();
        assert!(status.success());
        assert!(String::from_utf8_lossy(&bytes).contains("recovery_timeout"));
    }

    #[test]
    fn recovery_missing_engine_cleans_preview_and_export() {
        // Isolate PATH and temp settings from concurrent tests.
        if let Some(file) = std::env::var_os("PATCHLEAF_TEST_TEX") {
            let world = LatexWorld::new(file.into()).unwrap();
            assert!(
                world
                    .compile_pages(None)
                    .err()
                    .unwrap()
                    .contains("pdflatex")
            );
            assert!(world.export_pdf().unwrap_err().contains("pdflatex"));
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("doc.tex");
        fs::write(
            &file,
            r"\documentclass{article}\begin{document}Private\end{document}",
        )
        .unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "latex::tests::recovery_missing_engine_cleans_preview_and_export",
            ])
            .env("PATCHLEAF_TEST_TEX", &file)
            .env("PATH", dir.path())
            .env("TMPDIR", dir.path())
            .env("TMP", dir.path())
            .env("TEMP", dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    fn tmp_tex(name: &str, content: &str) -> (PathBuf, PathBuf) {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("patchleaf_tex_{name}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("doc.tex");
        fs::write(&file, content).unwrap();
        (dir, file)
    }

    #[test]
    fn latex_uses_override_engine_without_synctex() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("doc.tex");
        fs::write(
            &file,
            r"\documentclass{article}\begin{document}Plain\end{document}",
        )
        .unwrap();
        let world = LatexWorld::new(file).unwrap();
        let src = r"\documentclass{article}
\usepackage{fontspec}
\begin{document}Override\end{document}";
        let (build, pdf, _) = world.build_in_temp(Some(src), None).unwrap();
        assert!(pdf.is_file());
        assert!(!build.path().join("doc.synctex.gz").exists());
        assert!(!build.path().join("doc.synctex").exists());
    }

    fn exported_text(src: &str) -> String {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("doc.tex");
        fs::write(&file, src).unwrap();
        let pdf = LatexWorld::new(file).unwrap().export_pdf().unwrap();
        let path = dir.path().join("export.pdf");
        fs::write(&path, pdf).unwrap();
        let (status, bytes) =
            run_tool(Command::new("pdftotext").arg(path).arg("-"), TOOL_TIMEOUT).unwrap();
        assert!(status.success());
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn unresolved_references_and_citations_allow_preview_only() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("doc.tex");
        for command in [r"\ref{missing}", r"\cite{missing}"] {
            let src = format!(
                r"\documentclass{{article}}\begin{{document}}See {command}.\end{{document}}"
            );
            fs::write(&file, src).unwrap();
            let world = LatexWorld::new(file.clone()).unwrap();
            assert!(!world.compile_pages(None).unwrap().is_empty());
            let result = world.export_pdf();
            assert!(result.is_err(), "export accepted {command}");
            assert!(result.unwrap_err().contains("missing"));
        }
    }

    #[test]
    fn latex_nested_package_in_spaced_project() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("sample project");
        let packages = root.join("local packages");
        fs::create_dir_all(&packages).unwrap();
        fs::write(
            packages.join("patchleafsample.sty"),
            r"\newcommand{\sample}{Found}",
        )
        .unwrap();
        let file = root.join("doc.tex");
        fs::write(
            &file,
            r"\documentclass{article}
\usepackage{patchleafsample}
\begin{document}\sample\end{document}",
        )
        .unwrap();
        let pdf = LatexWorld::new(file).unwrap().export_pdf().unwrap();
        assert!(pdf.starts_with(b"%PDF"));
    }

    #[test]
    fn latex_export_resolves_forward_reference() {
        let text = exported_text(
            r"\documentclass{article}
\begin{document}
See section \ref{target}.
\section{Details}\label{target}
\end{document}",
        );
        assert!(text.contains("See section 1."), "{text}");
    }

    #[test]
    fn latex_export_populates_contents_without_labels() {
        let text = exported_text(
            r"\documentclass{article}
\begin{document}
\tableofcontents
\section{Details}
\end{document}",
        );
        assert_eq!(text.matches("Details").count(), 2, "{text}");
    }

    #[test]
    fn latex_rejects_unstable_references() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("doc.tex");
        fs::write(
            &file,
            r"\documentclass{article}
\begin{document}
Unstable
\typeout{LaTeX Warning: Label(s) may have changed. Rerun to get cross-references right.}
\end{document}",
        )
        .unwrap();
        let world = LatexWorld::new(file).unwrap();
        assert!(
            world
                .export_pdf()
                .err()
                .is_some_and(|e| e.contains("3 passes"))
        );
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

    #[test]
    fn latex_unescapes_display_and_roundtrips_without_double_escape() {
        let src = r#"\documentclass{article}
\begin{document}
SC\&A Legal achieved 92\% coverage
\end{document}
"#;
        let (dir, file) = tmp_tex("unesc", src);
        let world = LatexWorld::new(file).unwrap();
        let pages = world.compile_pages(None).unwrap();
        let hit = pages[0]
            .regions
            .iter()
            .find(|r| r.raw.contains(r"SC\&A"))
            .expect("expected escaped line region");
        assert_eq!(hit.text, "SC&A Legal achieved 92% coverage");
        let req = EditRequest {
            file: hit.file.clone(),
            start: hit.start,
            end: hit.end,
            kind: hit.kind,
            expected_old: hit.raw.clone(),
            new_text: "SC&A Legal achieved 95% coverage".into(),
        };
        let patched = apply_latex_edits(src, &[req]).unwrap();
        assert!(patched.contains(r"SC\&A Legal achieved 95\% coverage"));
        assert!(!patched.contains(r"\textbackslash"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn latex_word_level_bbox_does_not_span_full_line() {
        let src = r#"\documentclass{article}
\begin{document}
\textbf{Alpha} and \textbf{Beta} on the very same rendered output line here
\end{document}
"#;
        let (dir, file) = tmp_tex("wordbox", src);
        let world = LatexWorld::new(file).unwrap();
        let pages = world.compile_pages(None).unwrap();
        let alpha = pages[0]
            .regions
            .iter()
            .find(|r| r.text == "Alpha")
            .expect("expected Alpha region");
        let beta = pages[0]
            .regions
            .iter()
            .find(|r| r.text == "Beta")
            .expect("expected Beta region");
        assert!(
            alpha.rects[0].x + alpha.rects[0].w < beta.rects[0].x,
            "Alpha {:?} must end before Beta {:?}",
            alpha.rects[0],
            beta.rects[0]
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn latex_groups_multiline_wrapped_paragraph_rects() {
        let src = r#"\documentclass{article}
\usepackage[paperwidth=6cm,paperheight=10cm,margin=0.5cm]{geometry}
\begin{document}
This is one single long sentence that definitely wraps across multiple lines inside the narrow page.
\end{document}
"#;
        let (dir, file) = tmp_tex("wrap", src);
        let world = LatexWorld::new(file).unwrap();
        let pages = world.compile_pages(None).unwrap();
        let hit = pages[0]
            .regions
            .iter()
            .find(|r| r.text.contains("definitely wraps"))
            .expect("expected wrapped paragraph region");
        assert!(
            hit.rects.len() >= 2,
            "expected >=2 merged line rects, got {}",
            hit.rects.len()
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn latex_extracts_preamble_name_address_and_distinct_href_rects() {
        let src = r#"\documentclass{article}
\usepackage{hyperref}
\makeatletter
\def\@name{}
\newcommand{\name}[1]{\def\@name{#1}}
\newcommand{\printname}{\centerline{\Large\bfseries \@name}}
\makeatother
\name{Ada Lovelace}
\newcommand{\address}[1]{#1}
\begin{document}
\printname
\centerline{\href{https://github.com/ada}{GitHub} \quad \href{https://linkedin.com/in/ada}{LinkedIn}}
\end{document}
"#;
        let (dir, file) = tmp_tex("preamble", src);
        let world = LatexWorld::new(file).unwrap();
        let pages = world.compile_pages(None).unwrap();
        let regs = &pages[0].regions;
        assert!(regs.iter().any(|r| r.text == "Ada Lovelace"), "missing preamble \\name");
        let gh = regs.iter().find(|r| r.text == "GitHub").expect("missing GitHub link");
        let li = regs.iter().find(|r| r.text == "LinkedIn").expect("missing LinkedIn link");
        assert_eq!(gh.link.as_ref().unwrap().url, "https://github.com/ada");
        assert_eq!(li.link.as_ref().unwrap().url, "https://linkedin.com/in/ada");
        assert!(
            gh.rects[0].x + gh.rects[0].w < li.rects[0].x,
            "GitHub {:?} must not overlap LinkedIn {:?}",
            gh.rects[0],
            li.rects[0]
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn latex_extracts_rsection_and_custom_macro_args() {
        let src = r#"\documentclass{article}
\newenvironment{rSection}[1]{\section*{\MakeUppercase{#1}}}{}
\newcommand{\internship}[3]{\textbf{#1} \\ \emph{#2} \hfill #3}
\begin{document}
\begin{rSection}{Education}
\internship{CHARTER LAW}{Legal Intern}{Jul 2026 -- Aug 2026}
\end{rSection}
\end{document}
"#;
        let (dir, file) = tmp_tex("macros", src);
        let world = LatexWorld::new(file).unwrap();
        let pages = world.compile_pages(None).unwrap();
        let regs = &pages[0].regions;
        assert!(regs.iter().any(|r| r.text == "Education"), "missing rSection title");
        assert!(regs.iter().any(|r| r.text == "CHARTER LAW"), "missing macro arg 1");
        assert!(regs.iter().any(|r| r.text == "Legal Intern"), "missing macro arg 2");
        assert!(
            regs.iter().any(|r| r.raw == "Jul 2026 -- Aug 2026"),
            "missing macro arg 3"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn latex_extracts_multiline_bullet_with_escaped_percent_and_inline_href() {
        let src = r#"\documentclass{article}
\usepackage[paperwidth=8cm,paperheight=12cm,margin=0.5cm]{geometry}
\usepackage{hyperref}
\begin{document}
\begin{itemize}
\item Built \textbf{HealthDekho} platform achieving 92\% automated line test coverage across all services and deployed reliably \href{https://example.com}{(Try it here)}
\end{itemize}
\end{document}
"#;
        let (dir, file) = tmp_tex("bullet", src);
        let world = LatexWorld::new(file).unwrap();
        let pages = world.compile_pages(None).unwrap();
        let regs = &pages[0].regions;
        assert!(regs.iter().any(|r| r.text == "HealthDekho"), "missing bold project name");
        let chunk = regs
            .iter()
            .find(|r| r.text.contains("92% automated"))
            .expect("missing wrapped bullet text chunk");
        assert!(
            chunk.rects.len() >= 2,
            "expected wrapped chunk >=2 rects, got {}",
            chunk.rects.len()
        );
        let link = regs
            .iter()
            .find(|r| r.text == "(Try it here)")
            .expect("missing inline href");
        assert_eq!(link.link.as_ref().unwrap().url, "https://example.com");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn latex_extracts_image_bbox_and_replaces_path() {
        // Minimal valid 1x1 RGB PNG (69 bytes)
        const TINY_PNG: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D,
            0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
            0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00,
            0x0C, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
            0x00, 0x03, 0x01, 0x01, 0x00, 0xC9, 0xFE, 0x92, 0xEF, 0x00, 0x00, 0x00,
            0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let src = r#"\documentclass{article}
\usepackage{graphicx}
\begin{document}
\includegraphics[width=2cm]{my_logo.png}
\end{document}
"#;
        let (dir, file) = tmp_tex("img", src);
        fs::write(dir.join("my_logo.png"), TINY_PNG).unwrap();
        let world = LatexWorld::new(file).unwrap();
        let pages = world.compile_pages(None).unwrap();
        let img = pages[0]
            .regions
            .iter()
            .find(|r| r.is_image)
            .expect("expected image region");
        assert_eq!(img.kind, SpanKind::StringLiteral);
        assert_eq!(img.raw, "my_logo.png");
        assert_eq!(img.text, "my_logo.png");
        // 2cm ≈ 56.69pt
        assert!(
            (img.rects[0].w - 56.69).abs() < 2.0,
            "expected width ~56.7pt, got {:?}",
            img.rects[0]
        );
        let req = EditRequest {
            file: img.file.clone(),
            start: img.start,
            end: img.end,
            kind: img.kind,
            expected_old: img.raw.clone(),
            new_text: "new logo_v2.png".into(),
        };
        let patched = apply_latex_edits(src, &[req]).unwrap();
        assert!(patched.contains(r"\includegraphics[width=2cm]{new logo_v2.png}"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn latex_duplicate_tokens_match_in_source_order() {
        let src = r#"\documentclass{article}
\begin{document}
\textbf{2026}

\textbf{2026}
\end{document}
"#;
        let (dir, file) = tmp_tex("dups", src);
        let world = LatexWorld::new(file).unwrap();
        let pages = world.compile_pages(None).unwrap();
        let hits: Vec<_> = pages[0].regions.iter().filter(|r| r.text == "2026").collect();
        assert_eq!(hits.len(), 2, "expected 2 separate 2026 regions");
        assert!(
            hits[0].rects[0].y < hits[1].rects[0].y,
            "first 2026 {:?} must appear above second {:?}",
            hits[0].rects[0],
            hits[1].rects[0]
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn fold_match_normalizes_unicode_hyphens_and_ligatures() {
        assert_eq!(fold_match("front\u{2010}end \u{FB01}le\u{2011}name"), "front-endfile-name");
    }

    #[test]
    fn latex_extracts_cls_hrule_and_edits_or_removes() {
        let cls = r#"\NeedsTeXFormat{LaTeX2e}
\ProvidesClass{mycv}
\LoadClass{article}
\newenvironment{rSection}[1]{\textbf{#1}\par\hrule\par}{}
"#;
        let tex = r#"\documentclass{mycv}
\begin{document}
\begin{rSection}{EDU}
School
\end{rSection}
\begin{rSection}{EXP}
Work
\end{rSection}
\end{document}
"#;
        let (dir, file) = tmp_tex("clsrule", tex);
        fs::write(dir.join("mycv.cls"), cls).unwrap();
        let world = LatexWorld::new(file).unwrap();
        let pages = world.compile_pages(None).unwrap();
        let hit = pages[0]
            .regions
            .iter()
            .find(|r| r.kind == SpanKind::Rule)
            .expect("expected cls hrule region");
        assert_eq!(hit.file, "mycv.cls");
        assert_eq!(hit.rects.len(), 2, "both section rules share one \\hrule");

        let resized = apply_latex_edits(
            cls,
            &[EditRequest {
                file: hit.file.clone(),
                start: hit.start,
                end: hit.end,
                kind: SpanKind::Rule,
                expected_old: hit.raw.clone(),
                new_text: "50%|1.5pt".into(),
            }],
        )
        .unwrap();
        assert!(resized.contains(r"\hrule width 0.5\linewidth height 1.5pt"));
        // Verify dry-run with overridden .cls compiles cleanly
        let after = world
            .compile_pages_with_override(None, Some(("mycv.cls", &resized)))
            .unwrap();
        let hit2 = after[0]
            .regions
            .iter()
            .find(|r| r.kind == SpanKind::Rule)
            .expect("re-edited rule should still be detected");
        assert_eq!(hit2.rule.as_ref().unwrap().width, "50%");

        let removed = apply_latex_edits(
            cls,
            &[EditRequest {
                file: hit.file.clone(),
                start: hit.start,
                end: hit.end,
                kind: SpanKind::Rule,
                expected_old: hit.raw.clone(),
                new_text: "remove".into(),
            }],
        )
        .unwrap();
        assert!(removed.contains(r"\relax"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn latex_mathptmx_falls_back_to_local_nimbus_without_touching_source() {
        let src = r#"\documentclass{article}
\usepackage{mathptmx}
\begin{document}
Hello Times Fallback
\end{document}
"#;
        let (dir, file) = tmp_tex("mathptmx", src);
        let world = LatexWorld::new(file.clone()).unwrap();
        let pages = world.compile_pages(None).unwrap();
        let hit = pages[0]
            .regions
            .iter()
            .find(|r| r.text == "Hello Times Fallback")
            .expect("expected text region via NimbusRoman fallback");
        assert_eq!(&src[hit.start..hit.end], "Hello Times Fallback");
        assert_eq!(fs::read_to_string(&file).unwrap(), src);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn latex_resolves_cls_to_sibling_tex() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("patchleaf_cls_resolve_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let cls = dir.join("myres.cls");
        fs::write(&cls, "\\ProvidesClass{myres}\\LoadClass{article}\n").unwrap();
        assert!(resolve_cls_to_tex(&cls).is_err());

        let tex = dir.join("cv.tex");
        fs::write(&tex, "\\documentclass{myres}\n\\begin{document}Hi\\end{document}\n").unwrap();
        assert_eq!(resolve_cls_to_tex(&cls).unwrap(), fs::canonicalize(&tex).unwrap());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn latex_edits_and_removes_rule_command() {
        let src = r#"\documentclass{article}
\begin{document}
Title

\rule{3cm}{1pt}

Body
\end{document}
"#;
        let (dir, file) = tmp_tex("rulecmd", src);
        let world = LatexWorld::new(file).unwrap();
        let pages = world.compile_pages(None).unwrap();
        let hit = pages[0]
            .regions
            .iter()
            .find(|r| r.kind == SpanKind::Rule)
            .expect("expected \\rule region");
        assert_eq!(hit.raw, r"\rule{3cm}{1pt}");

        let resized = apply_latex_edits(
            src,
            &[EditRequest {
                file: hit.file.clone(),
                start: hit.start,
                end: hit.end,
                kind: SpanKind::Rule,
                expected_old: hit.raw.clone(),
                new_text: "50%|2pt".into(),
            }],
        )
        .unwrap();
        assert!(resized.contains(r"\rule{0.5\linewidth}{2pt}"));

        let removed = apply_latex_edits(
            src,
            &[EditRequest {
                file: hit.file.clone(),
                start: hit.start,
                end: hit.end,
                kind: SpanKind::Rule,
                expected_old: hit.raw.clone(),
                new_text: "remove".into(),
            }],
        )
        .unwrap();
        assert!(removed.contains(r"\relax"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn detects_missing_binaries_across_os() {
        let err = "failed to run xelatex: No such file or directory (os error 2)";
        let apt = detect_missing_deps_for(err, PkgMgr::Apt);
        assert_eq!(apt.len(), 1);
        assert_eq!(apt[0].label, "xelatex");
        assert!(apt[0].command.contains("texlive-xetex"));

        let brew = detect_missing_deps_for("pdftotext failed: No such file or directory", PkgMgr::Brew);
        assert_eq!(brew[0].command, "brew install poppler");

        let win = detect_missing_deps_for("pdftocairo failed: program not found", PkgMgr::Winget);
        assert_eq!(win[0].command, "winget install oschwartz10612.Poppler");

        let arch = detect_missing_deps_for("failed to run pdflatex: No such file or directory", PkgMgr::Pacman);
        assert_eq!(arch[0].command, "sudo pacman -S texlive-basic");
    }

    #[test]
    fn detects_missing_sty_tfm_dedup_and_fontspec() {
        let sty = "! LaTeX Error: File `enumitem.sty' not found.";
        let hits = detect_missing_deps_for(sty, PkgMgr::Apt);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].label, "enumitem.sty");
        assert!(hits[0].command.contains("tlmgr install enumitem") || hits[0].command.contains("texlive-latex-extra"));

        let tfm = "pdflatex error:\n! Font OT1/ptm/m/n/10.95=ptmr7t at 10.95pt not loadable: Metric (TFM) file not\n! Font OT1/ptm/b/n/17.28=ptmb7t at 17.28pt not loadable: Metric (TFM) file not\n! Font OT1/ztmcm/m/n/10.95=zptmcm7t at 10.95pt not loadable: Metric (TFM) file";
        let thits = detect_missing_deps_for(tfm, PkgMgr::Apt);
        assert_eq!(thits.len(), 1, "multiple ptm/mathptmx TFMs must dedup to one");
        assert_eq!(thits[0].command, "sudo apt install texlive-fonts-recommended");

        let font = "! Package fontspec Error: The font \"Lato\" cannot be found.";
        let fhits = detect_missing_deps_for(font, PkgMgr::Apt);
        assert_eq!(fhits.len(), 1);
        assert_eq!(fhits[0].label, "Lato");
        assert!(fhits[0].command.contains("fonts-lato"));
    }

    #[test]
    fn detects_missing_ignores_syntax_errors_and_unsafe_names() {
        assert!(detect_missing_deps_for("pdflatex error:\n! Undefined control sequence.", PkgMgr::Apt).is_empty());

        let evil = "! LaTeX Error: File `foo;rm -rf /.sty' not found.";
        assert!(detect_missing_deps_for(evil, PkgMgr::Apt).is_empty());

        let evil_font = "! Package fontspec Error: The font \"Lato$(whoami)\" cannot be found.";
        let hits = detect_missing_deps_for(evil_font, PkgMgr::Apt);
        assert!(hits.is_empty(), "unsafe font name must not produce a command");
    }

    #[test]
    fn detects_xelatex_cant_find_file_font() {
        let log = "xelatex error:\n! I can't find file `NotARealFontXYZ'.\n! Emergency stop.\n! I can't find file `BI'.\n! I can't find file `B'.\n! I can't find file `NotARealFontXYZ'.";
        let hits = detect_missing_deps_for(log, PkgMgr::Apt);
        assert_eq!(hits.len(), 1, "expected only NotARealFontXYZ, got {hits:?}");
        assert_eq!(hits[0].label, "NotARealFontXYZ");
        assert!(hits[0].command.contains("NotARealFontXYZ"));

        assert!(
            detect_missing_deps_for("! I can't find file `chapter1.tex'.", PkgMgr::Apt).is_empty()
        );
        let ptm = "! I can't find file `ptmr7t'.\n! Font OT1/ptm/m/n/10.95=ptmr7t not loadable: Metric (TFM) file not";
        assert_eq!(detect_missing_deps_for(ptm, PkgMgr::Apt).len(), 1);
    }
}
