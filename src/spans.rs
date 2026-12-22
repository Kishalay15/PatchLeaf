use std::collections::BTreeMap;
use serde::{Deserialize, Serialize};
use typst::World;
use typst::layout::{Frame, FrameItem, Point, Transform};
use typst::syntax::{FileId, LinkedNode, Source, Span, SyntaxKind};
use typst::text::TextItem;
use typst_layout::PagedDocument;
use crate::world::LocalWorld;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpanKind {
    MarkupText,
    StringLiteral,
    Locked,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct LinkTarget {
    pub start: usize,
    pub end: usize,
    pub raw: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct EditRegion {
    pub id: String,
    pub page: usize,
    pub file: String,
    pub start: usize,
    pub end: usize,
    pub kind: SpanKind,
    pub raw: String,
    pub text: String,
    pub rects: Vec<Rect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<LinkTarget>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EditRequest {
    pub file: String,
    pub start: usize,
    pub end: usize,
    pub kind: SpanKind,
    pub expected_old: String,
    pub new_text: String,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct RegionKey {
    page: usize,
    file: String,
    start: usize,
    end: usize,
}

struct RegionAccum {
    kind: SpanKind,
    raw: String,
    text: String,
    rects: Vec<Rect>,
    link: Option<LinkTarget>,
}

pub fn extract_edit_regions(doc: &PagedDocument, world: &LocalWorld) -> Vec<EditRegion> {
    let mut map: BTreeMap<RegionKey, RegionAccum> = BTreeMap::new();
    for (page_idx, page) in doc.pages().iter().enumerate() {
        walk_frame(page_idx, &page.frame, Transform::identity(), world, &mut map);
    }
    map.into_iter()
        .enumerate()
        .map(|(idx, (k, v))| EditRegion {
            id: format!("r{idx}"),
            page: k.page,
            file: k.file,
            start: k.start,
            end: k.end,
            kind: v.kind,
            raw: v.raw,
            text: v.text,
            rects: v.rects,
            link: v.link,
        })
        .collect()
}

fn walk_frame(
    page: usize,
    frame: &Frame,
    ts: Transform,
    world: &LocalWorld,
    map: &mut BTreeMap<RegionKey, RegionAccum>,
) {
    for (pos, item) in frame.items() {
        let local_ts = ts.pre_concat(Transform::translate(pos.x, pos.y));
        match item {
            FrameItem::Group(group) => {
                let child_ts = local_ts.pre_concat(group.transform);
                walk_frame(page, &group.frame, child_ts, world, map);
            }
            FrameItem::Text(text) => {
                collect_text_runs(page, text, local_ts, world, map);
            }
            _ => {}
        }
    }
}

fn collect_text_runs(
    page: usize,
    text: &TextItem,
    ts: Transform,
    world: &LocalWorld,
    map: &mut BTreeMap<RegionKey, RegionAccum>,
) {
    let metrics = text.font.metrics();
    let asc = metrics.ascender.at(text.size);
    let desc = metrics.descender.at(text.size);

    let mut x_cursor = typst::layout::Abs::zero();
    let mut i = 0;
    while i < text.glyphs.len() {
        let span = text.glyphs[i].span.0;
        let run_start = x_cursor;
        let mut text_start = usize::MAX;
        let mut text_end = 0usize;
        while i < text.glyphs.len() && text.glyphs[i].span.0 == span {
            let r = text.glyphs[i].range();
            text_start = text_start.min(r.start);
            text_end = text_end.max(r.end);
            x_cursor += text.glyphs[i].x_advance.at(text.size);
            i += 1;
        }
        let run_end = x_cursor;
        if run_end <= run_start {
            continue;
        }
        let run_text = if text_start < text_end {
            text.text.get(text_start..text_end).unwrap_or("")
        } else {
            ""
        };
        let Some((file, start, end, kind, raw, display, link)) =
            classify_span(span, run_text, world)
        else {
            continue;
        };
        if kind == SpanKind::Locked && raw.trim().is_empty() {
            continue;
        }

        let p0 = Point::new(run_start, -asc).transform(ts);
        let p1 = Point::new(run_end, -desc).transform(ts);
        let rect = Rect {
            x: p0.x.to_pt().min(p1.x.to_pt()),
            y: p0.y.to_pt().min(p1.y.to_pt()),
            w: (p1.x.to_pt() - p0.x.to_pt()).abs(),
            h: (p1.y.to_pt() - p0.y.to_pt()).abs(),
        };

        let key = RegionKey { page, file, start, end };
        let entry = map.entry(key).or_insert_with(|| RegionAccum {
            kind,
            raw,
            text: display,
            rects: Vec::new(),
            link,
        });
        merge_line_rect(&mut entry.rects, rect);
    }
}

fn merge_line_rect(rects: &mut Vec<Rect>, next: Rect) {
    if let Some(prev) = rects.iter_mut().find(|r| {
        (r.y - next.y).abs() < 2.0
            && (r.h - next.h).abs() < 3.0
            && next.x <= r.x + r.w + 8.0
            && r.x <= next.x + next.w + 8.0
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

fn classify_span(
    span: Span,
    run_text: &str,
    world: &LocalWorld,
) -> Option<(String, usize, usize, SpanKind, String, String, Option<LinkTarget>)> {
    let file_id: FileId = span.id()?;
    let src = world.source(file_id).ok()?;
    let node = src.find(span)?;
    let range = node.range();
    let raw = src.text().get(range.clone())?.to_string();
    let file = world.rel_path(file_id);
    let link = find_enclosing_link_target(&node, src.text());

    match node.kind() {
        SyntaxKind::Text => Some((file, range.start, range.end, SpanKind::MarkupText, raw.clone(), raw, link)),
        SyntaxKind::Str => match unescape_typst_str(&raw) {
            Some(s) => Some((file, range.start, range.end, SpanKind::StringLiteral, raw, s, link)),
            None => Some((file, range.start, range.end, SpanKind::Locked, raw.clone(), raw, link)),
        },
        SyntaxKind::FuncCall if !run_text.is_empty() => {
            if let Some((s, e, sraw, unesc)) = find_unique_str_arg(&node, src.text(), run_text)
                .or_else(|| find_caller_str_arg(&node, src.root(), src.text(), run_text))
            {
                Some((file, s, e, SpanKind::StringLiteral, sraw, unesc, link))
            } else {
                Some((file, range.start, range.end, SpanKind::Locked, raw.clone(), raw, link))
            }
        }
        _ => Some((file, range.start, range.end, SpanKind::Locked, raw.clone(), raw, link)),
    }
}

fn find_enclosing_link_target(node: &LinkedNode<'_>, src_text: &str) -> Option<LinkTarget> {
    let mut cur = node.parent();
    while let Some(p) = cur {
        if p.kind() == SyntaxKind::FuncCall
            && let Some(callee) = p.children().next()
            && src_text.get(callee.range()) == Some("link")
            && let Some(args) = p.children().find(|c| c.kind() == SyntaxKind::Args)
            && let Some(str_node) = args.children().find(|c| c.kind() == SyntaxKind::Str)
        {
            let r = str_node.range();
            let raw = src_text.get(r.clone())?.to_string();
            let url = unescape_typst_str(&raw)?;
            return Some(LinkTarget {
                start: r.start,
                end: r.end,
                raw,
                url,
            });
        }
        cur = p.parent();
    }
    None
}

/// If a FuncCall has exactly one literal string argument whose unescaped value
/// matches the rendered text run, map edits straight to that argument's byte range.
fn find_unique_str_arg(
    call_node: &typst::syntax::LinkedNode<'_>,
    src_text: &str,
    rendered: &str,
) -> Option<(usize, usize, String, String)> {
    let args = call_node
        .children()
        .find(|c| c.kind() == SyntaxKind::Args)?;
    let mut found: Option<(usize, usize, String, String)> = None;
    for child in args.children() {
        let candidate = if child.kind() == SyntaxKind::Str {
            Some(child)
        } else if child.kind() == SyntaxKind::Named {
            child.children().find(|c| c.kind() == SyntaxKind::Str)
        } else {
            None
        };
        let Some(str_node) = candidate else { continue };
        let r = str_node.range();
        let Some(sraw) = src_text.get(r.clone()) else { continue };
        let Some(unesc) = unescape_typst_str(sraw) else { continue };
        if unesc == rendered {
            if found.is_some() {
                return None; // ambiguous
            }
            found = Some((r.start, r.end, sraw.to_string(), unesc));
        }
    }
    found
}

/// Trace `upper(param)` / `lower(param)` inside `#let fn(param, ...) = ...`
/// back to a unique matching literal string argument at a call site of `fn(...)`.
fn find_caller_str_arg(
    call_node: &LinkedNode<'_>,
    root: &typst::syntax::SyntaxNode,
    src_text: &str,
    rendered: &str,
) -> Option<(usize, usize, String, String)> {
    let callee = call_node.children().next()?;
    let transform = match src_text.get(callee.range())? {
        "upper" => 1u8,
        "lower" => 2u8,
        _ => return None,
    };
    let args = call_node
        .children()
        .find(|c| c.kind() == SyntaxKind::Args)?;
    let arg_ident = args.children().find(|c| c.kind() == SyntaxKind::Ident)?;
    let param_name = src_text.get(arg_ident.range())?;

    // Find enclosing `#let fn_name(...) = ...`
    let mut cur = call_node.parent();
    let mut fn_name: Option<&str> = None;
    while let Some(p) = cur {
        if p.kind() == SyntaxKind::LetBinding {
            let mut ch = p.children();
            if let Some(first) = ch.find(|c| c.kind() == SyntaxKind::Closure) {
                let name_node = first.children().find(|c| c.kind() == SyntaxKind::Ident)?;
                let params = first.children().find(|c| c.kind() == SyntaxKind::Params)?;
                let has_param = params
                    .children()
                    .any(|c| c.kind() == SyntaxKind::Ident && src_text.get(c.range()) == Some(param_name));
                if has_param {
                    fn_name = src_text.get(name_node.range());
                    break;
                }
            }
        }
        cur = p.parent();
    }
    let fn_name = fn_name?;

    let mut found: Option<(usize, usize, String, String)> = None;
    let mut stack = vec![LinkedNode::new(root)];
    while let Some(n) = stack.pop() {
        if n.kind() == SyntaxKind::FuncCall
            && let Some(c) = n.children().next()
            && src_text.get(c.range()) == Some(fn_name)
            && let Some(call_args) = n.children().find(|x| x.kind() == SyntaxKind::Args)
        {
            for arg in call_args.children() {
                let str_node = if arg.kind() == SyntaxKind::Str {
                    Some(arg)
                } else if arg.kind() == SyntaxKind::Named {
                    arg.children().find(|x| x.kind() == SyntaxKind::Str)
                } else {
                    None
                };
                let Some(str_node) = str_node else { continue };
                let r = str_node.range();
                let Some(sraw) = src_text.get(r.clone()) else { continue };
                let Some(unesc) = unescape_typst_str(sraw) else { continue };
                let matches = match transform {
                    1 => unesc.to_uppercase() == rendered,
                    2 => unesc.to_lowercase() == rendered,
                    _ => false,
                };
                if matches {
                    if found.is_some() {
                        return None; // ambiguous across call sites
                    }
                    found = Some((r.start, r.end, sraw.to_string(), unesc));
                }
            }
        }
        for ch in n.children() {
            stack.push(ch);
        }
    }
    found
}

fn unescape_typst_str(raw: &str) -> Option<String> {
    let inner = raw.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                _ => return None,
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

fn escape_typst_str(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn escape_typst_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut line_start = true;
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if c == '\n' {
            out.push(c);
            line_start = true;
            i += 1;
            continue;
        }
        let is_comment_open = c == '/' && matches!(next, Some('/' | '*'));
        let is_line_prefix = line_start && matches!(c, '=' | '-' | '+' | '/');
        let is_special = matches!(
            c,
            '\\' | '#' | '$' | '*' | '_' | '[' | ']' | '@' | '<' | '>' | '`' | '~'
        );
        if is_special || is_comment_open || is_line_prefix {
            out.push('\\');
        }
        out.push(c);
        if line_start && !c.is_whitespace() {
            line_start = false;
        }
        i += 1;
    }
    out
}

fn node_matches_kind(src: &str, start: usize, end: usize, kind: SpanKind) -> bool {
    let parsed = Source::detached(src.to_string());
    let root = LinkedNode::new(parsed.root());
    let mut node = match root.leaf_at(start, typst::syntax::Side::After) {
        Some(n) => n,
        None => return false,
    };
    while node.range().start != start || node.range().end != end {
        node = match node.parent() {
            Some(p) => p.clone(),
            None => return false,
        };
    }
    match kind {
        SpanKind::MarkupText => node.kind() == SyntaxKind::Text,
        SpanKind::StringLiteral => node.kind() == SyntaxKind::Str,
        SpanKind::Locked => false,
    }
}

pub fn apply_edits(src: &str, reqs: &[EditRequest]) -> Result<String, String> {
    let mut ordered: Vec<&EditRequest> = reqs.iter().collect();
    ordered.sort_by_key(|r| std::cmp::Reverse(r.start));
    for pair in ordered.windows(2) {
        if pair[0].start < pair[1].end {
            return Err("overlapping edit ranges".into());
        }
    }
    // Validate every edit against the original source AST before splicing.
    let mut replacements: Vec<(usize, usize, String)> = Vec::with_capacity(ordered.len());
    for req in ordered {
        let repl = validate_and_format_edit(src, req)?;
        replacements.push((req.start, req.end, repl));
    }
    let mut out = src.to_string();
    for (start, end, repl) in replacements {
        out.replace_range(start..end, &repl);
    }
    Ok(out)
}

#[cfg(test)]
pub fn apply_edit(src: &str, req: &EditRequest) -> Result<String, String> {
    apply_edits(src, std::slice::from_ref(req))
}

fn validate_and_format_edit(src: &str, req: &EditRequest) -> Result<String, String> {
    if req.kind == SpanKind::Locked {
        return Err("computed text is locked and cannot be edited directly".into());
    }
    if req.start > req.end || req.end > src.len() {
        return Err("edit range out of bounds".into());
    }
    if !src.is_char_boundary(req.start) || !src.is_char_boundary(req.end) {
        return Err("edit range splits a UTF-8 character".into());
    }
    let current = &src[req.start..req.end];
    if current != req.expected_old {
        return Err("source changed since preview loaded; reload and retry".into());
    }
    if !node_matches_kind(src, req.start, req.end, req.kind) {
        return Err("edit range does not match declared syntax node kind".into());
    }
    Ok(match req.kind {
        SpanKind::StringLiteral => escape_typst_str(&req.new_text),
        SpanKind::MarkupText => escape_typst_text(&req.new_text),
        SpanKind::Locked => unreachable!(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn compile_sample(name: &str, content: &str) -> (PathBuf, LocalWorld, PagedDocument) {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("typst_span_{name}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("doc.typ");
        fs::write(&file, content).unwrap();
        let world = LocalWorld::new(file).unwrap();
        let doc = world.compile().unwrap();
        (dir, world, doc)
    }

    #[test]
    fn groups_multiline_span_rects() {
        let src = "#set page(width: 6cm, height: auto, margin: 0.5cm)\nThis is one single long sentence that definitely wraps across multiple lines inside the page.";
        let (dir, world, doc) = compile_sample("wrap", src);
        let regions = extract_edit_regions(&doc, &world);
        let hit = regions
            .iter()
            .find(|r| r.text.contains("definitely wraps"))
            .expect("expected wrapped sentence region");
        assert_eq!(hit.kind, SpanKind::MarkupText);
        assert!(hit.rects.len() >= 2, "expected >=2 rects, got {}", hit.rects.len());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn extracts_and_escapes_macro_string_arg() {
        let src = "#let f(s) = s\n#f(\"Hello\")";
        let (dir, world, doc) = compile_sample("strarg", src);
        let regions = extract_edit_regions(&doc, &world);
        let hit = regions
            .iter()
            .find(|r| r.text == "Hello")
            .expect("expected string arg region");
        assert_eq!(hit.kind, SpanKind::StringLiteral);
        assert_eq!(hit.raw, "\"Hello\"");
        let req = EditRequest {
            file: hit.file.clone(),
            start: hit.start,
            end: hit.end,
            kind: hit.kind,
            expected_old: hit.raw.clone(),
            new_text: "He said \"hi\" \\ ok".into(),
        };
        let patched = apply_edit(src, &req).unwrap();
        assert_eq!(patched, "#let f(s) = s\n#f(\"He said \\\"hi\\\" \\\\ ok\")");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn escapes_markup_specials_and_compiles() {
        let src = "Plain text";
        let (dir, world, doc) = compile_sample("esc", src);
        let hit = extract_edit_regions(&doc, &world)
            .into_iter()
            .find(|r| r.text == "Plain text")
            .unwrap();
        let req = EditRequest {
            file: hit.file.clone(),
            start: hit.start,
            end: hit.end,
            kind: hit.kind,
            expected_old: hit.raw.clone(),
            new_text: "C# $100 *bold* _it_ [box] @ref <lbl> `code` \\".into(),
        };
        let patched = apply_edit(src, &req).unwrap();
        let mut w = world;
        w.set_override(&dir.join("doc.typ"), patched);
        assert!(w.compile().is_ok(), "escaped markup must compile cleanly");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_stale_or_invalid_range() {
        let src = "héllo world";
        let stale = EditRequest {
            file: "doc.typ".into(),
            start: 0,
            end: 6,
            kind: SpanKind::MarkupText,
            expected_old: "WRONG".into(),
            new_text: "ok".into(),
        };
        assert!(apply_edit(src, &stale).is_err());

        let oob = EditRequest {
            file: "doc.typ".into(),
            start: 0,
            end: 999,
            kind: SpanKind::MarkupText,
            expected_old: "".into(),
            new_text: "ok".into(),
        };
        assert!(apply_edit(src, &oob).is_err());

        let bad_utf8 = EditRequest {
            file: "doc.typ".into(),
            start: 2,
            end: 6,
            kind: SpanKind::MarkupText,
            expected_old: "".into(),
            new_text: "ok".into(),
        };
        assert!(apply_edit(src, &bad_utf8).is_err());

        let locked = EditRequest {
            file: "doc.typ".into(),
            start: 0,
            end: 6,
            kind: SpanKind::Locked,
            expected_old: "héllo".into(),
            new_text: "ok".into(),
        };
        assert!(apply_edit(src, &locked).is_err());
    }

    #[test]
    fn locks_computed_span() {
        let src = "#let a = \"foo\"\n#let b = \"bar\"\n#(a + b)";
        let (dir, world, doc) = compile_sample("computed", src);
        let regions = extract_edit_regions(&doc, &world);
        let hit = regions
            .iter()
            .find(|r| r.text.contains("foobar") || r.raw.contains("a + b"))
            .expect("expected computed span region");
        assert_eq!(hit.kind, SpanKind::Locked);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn locks_string_with_unicode_escape() {
        let src = "#let f(s) = s\n#f(\"a\\u{2013}b\")";
        let (dir, world, doc) = compile_sample("uesc", src);
        let regions = extract_edit_regions(&doc, &world);
        let hit = regions.iter().find(|r| r.raw.contains("2013")).expect("expected unicode str region");
        assert_eq!(hit.kind, SpanKind::Locked);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_forged_kind_on_non_text_span() {
        let src = "#let x = 1\n// secret comment\nHello";
        let comment_start = src.find("// secret").unwrap();
        let comment_end = comment_start + "// secret comment".len();
        let req = EditRequest {
            file: "doc.typ".into(),
            start: comment_start,
            end: comment_end,
            kind: SpanKind::MarkupText,
            expected_old: "// secret comment".into(),
            new_text: "pwned".into(),
        };
        assert!(apply_edit(src, &req).is_err());
    }

    #[test]
    fn escapes_tilde_comments_and_line_prefixes() {
        let src = "Plain text";
        let (dir, world, doc) = compile_sample("esc_more", src);
        let hit = extract_edit_regions(&doc, &world)
            .into_iter()
            .find(|r| r.text == "Plain text")
            .unwrap();
        let req = EditRequest {
            file: hit.file.clone(),
            start: hit.start,
            end: hit.end,
            kind: SpanKind::MarkupText,
            expected_old: hit.raw.clone(),
            new_text: "a~b // not comment /* ok */\n= Heading\n- bullet\n+ num\n/ term".into(),
        };
        let patched = apply_edit(src, &req).unwrap();
        assert!(patched.contains("\\~"), "tilde must be escaped: {patched}");
        assert!(patched.contains("\\//"), "line comment must be escaped: {patched}");
        assert!(patched.contains("\\/\\*"), "block comment open must be escaped: {patched}");
        assert!(patched.contains("\\= Heading"), "heading prefix must be escaped: {patched}");
        assert!(patched.contains("\\- bullet"), "list prefix must be escaped: {patched}");
        let mut w = world;
        w.set_override(&dir.join("doc.typ"), patched);
        assert!(w.compile().is_ok(), "escaped markup must compile cleanly");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn unlocks_upper_section_title_macro_arg() {
        let src = r#"#let r-section(title, body) = {
  block[#text(weight: "bold")[#upper(title)]]
  body
}
#r-section("Projects")[Some text]
#r-section("Education")[More text]"#;
        let (dir, world, doc) = compile_sample("upper_sec", src);
        let regions = extract_edit_regions(&doc, &world);
        let hit = regions
            .iter()
            .find(|r| r.text == "Projects")
            .expect("expected PROJECTS to resolve back to \"Projects\" literal");
        assert_eq!(hit.kind, SpanKind::StringLiteral);
        assert_eq!(hit.raw, "\"Projects\"");
        let patched = apply_edit(
            src,
            &EditRequest {
                file: hit.file.clone(),
                start: hit.start,
                end: hit.end,
                kind: hit.kind,
                expected_old: hit.raw.clone(),
                new_text: "Selected Projects".into(),
            },
        )
        .unwrap();
        assert!(patched.contains("#r-section(\"Selected Projects\")"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn extracts_and_edits_link_label_and_url() {
        let src = r#"See #link("https://old.example.com/")[(Try it here)] now."#;
        let (dir, world, doc) = compile_sample("link_edit", src);
        let regions = extract_edit_regions(&doc, &world);
        let hit = regions
            .iter()
            .find(|r| r.text == "(Try it here)")
            .expect("expected link label region");
        assert_eq!(hit.kind, SpanKind::MarkupText);
        let link = hit.link.as_ref().expect("expected attached LinkTarget");
        assert_eq!(link.url, "https://old.example.com/");
        assert_eq!(link.raw, "\"https://old.example.com/\"");

        let patched = apply_edits(
            src,
            &[
                EditRequest {
                    file: hit.file.clone(),
                    start: hit.start,
                    end: hit.end,
                    kind: hit.kind,
                    expected_old: hit.raw.clone(),
                    new_text: "(Live Demo)".into(),
                },
                EditRequest {
                    file: hit.file.clone(),
                    start: link.start,
                    end: link.end,
                    kind: SpanKind::StringLiteral,
                    expected_old: link.raw.clone(),
                    new_text: "https://new.example.com/".into(),
                },
            ],
        )
        .unwrap();
        assert_eq!(
            patched,
            r#"See #link("https://new.example.com/")[(Live Demo)] now."#
        );
        let _ = fs::remove_dir_all(dir);
    }
}
