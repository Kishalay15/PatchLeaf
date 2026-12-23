use std::collections::BTreeMap;
use serde::{Deserialize, Serialize};
use typst::World;
use typst::layout::{Frame, FrameItem, Point, Transform};
use typst::syntax::{FileId, LinkedNode, Source, Span, SyntaxKind};
use typst::text::TextItem;
use typst::visualize::{Geometry, Paint, Shape};
use typst_layout::PagedDocument;
use crate::world::LocalWorld;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpanKind {
    MarkupText,
    StringLiteral,
    Rule,
    Locked,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuleMeta {
    pub width: String,
    pub thickness: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    pub supports_color: bool,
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_image: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<RuleMeta>,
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
    is_image: bool,
    rule: Option<RuleMeta>,
}

struct DetachedRun {
    page: usize,
    text: String,
    rect: Rect,
}

pub fn extract_edit_regions(doc: &PagedDocument, world: &LocalWorld) -> Vec<EditRegion> {
    let mut map: BTreeMap<RegionKey, RegionAccum> = BTreeMap::new();
    let mut detached: Vec<DetachedRun> = Vec::new();
    for (page_idx, page) in doc.pages().iter().enumerate() {
        walk_frame(
            page_idx,
            &page.frame,
            Transform::identity(),
            world,
            &mut map,
            &mut detached,
        );
    }
    resolve_detached_runs(&mut map, detached, world);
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
            is_image: v.is_image,
            rule: v.rule,
        })
        .collect()
}

/// Match detached text runs (e.g. `#strong(org)` / `#emph(dates)` inside macros)
/// back to literal `Str` arguments in the main `.typ` file when counts match exactly.
fn resolve_detached_runs(
    map: &mut BTreeMap<RegionKey, RegionAccum>,
    detached: Vec<DetachedRun>,
    world: &LocalWorld,
) {
    if detached.is_empty() {
        return;
    }
    let main_id = world.main();
    let Ok(src) = world.source(main_id) else {
        return;
    };
    let file = world.rel_path(main_id);
    let src_text = src.text();

    // Index all literal Str args in FuncCalls (skip `#let` / `#set` / `#show` / `#image` / `#link` / `#import` / `#include`)
    let mut ast_by_text: BTreeMap<String, Vec<(usize, usize, String)>> = BTreeMap::new();
    let mut stack = vec![LinkedNode::new(src.root())];
    while let Some(n) = stack.pop() {
        if n.kind() == SyntaxKind::FuncCall
            && let Some(callee) = n.children().next()
        {
            let name = src_text.get(callee.range()).unwrap_or("");
            if !matches!(
                name,
                "image" | "link" | "rgb" | "cmyk" | "text" | "page" | "document" | "set" | "font"
            ) && let Some(args) = n.children().find(|c| c.kind() == SyntaxKind::Args)
            {
                for arg in args.children() {
                    if arg.kind() == SyntaxKind::Str {
                        let r = arg.range();
                        if let Some(raw) = src_text.get(r.clone())
                            && let Some(unesc) = unescape_typst_str(raw)
                            && !unesc.trim().is_empty()
                        {
                            ast_by_text
                                .entry(unesc)
                                .or_default()
                                .push((r.start, r.end, raw.to_string()));
                        }
                    }
                }
            }
        }
        for ch in n.children() {
            stack.push(ch);
        }
    }
    for hits in ast_by_text.values_mut() {
        hits.sort_by_key(|h| h.0);
    }

    // Group detached runs by exact text in visual top-to-bottom order.
    let mut runs_by_text: BTreeMap<String, Vec<DetachedRun>> = BTreeMap::new();
    for run in detached {
        runs_by_text.entry(run.text.clone()).or_default().push(run);
    }
    for (text, mut runs) in runs_by_text {
        let Some(hits) = ast_by_text.get(&text) else {
            continue;
        };
        if runs.len() != hits.len() {
            continue;
        }
        runs.sort_by(|a, b| {
            a.page
                .cmp(&b.page)
                .then_with(|| a.rect.y.total_cmp(&b.rect.y))
                .then_with(|| a.rect.x.total_cmp(&b.rect.x))
        });
        for (run, (start, end, raw)) in runs.into_iter().zip(hits.iter()) {
            let key = RegionKey {
                page: run.page,
                file: file.clone(),
                start: *start,
                end: *end,
            };
            map.entry(key).or_insert_with(|| RegionAccum {
                kind: SpanKind::StringLiteral,
                raw: raw.clone(),
                text: text.clone(),
                rects: vec![run.rect],
                link: None,
                is_image: false,
                rule: None,
            });
        }
    }
}

fn walk_frame(
    page: usize,
    frame: &Frame,
    ts: Transform,
    world: &LocalWorld,
    map: &mut BTreeMap<RegionKey, RegionAccum>,
    detached: &mut Vec<DetachedRun>,
) {
    for (pos, item) in frame.items() {
        let local_ts = ts.pre_concat(Transform::translate(pos.x, pos.y));
        match item {
            FrameItem::Group(group) => {
                let child_ts = local_ts.pre_concat(group.transform);
                walk_frame(page, &group.frame, child_ts, world, map, detached);
            }
            FrameItem::Text(text) => {
                collect_text_runs(page, text, local_ts, world, map, detached);
            }
            FrameItem::Image(_, size, span) => {
                collect_image_region(page, *size, *span, local_ts, world, map);
            }
            FrameItem::Shape(shape, span) => {
                collect_rule_region(page, shape, *span, local_ts, world, map);
            }
            _ => {}
        }
    }
}

fn collect_image_region(
    page: usize,
    size: typst::layout::Size,
    span: Span,
    ts: Transform,
    world: &LocalWorld,
    map: &mut BTreeMap<RegionKey, RegionAccum>,
) {
    let Some(file_id) = span.id() else { return };
    let Ok(src) = world.source(file_id) else { return };
    let Some(node) = src.find(span) else { return };
    let mut cur = Some(node);
    let mut img_str = None;
    while let Some(n) = cur {
        if n.kind() == SyntaxKind::FuncCall
            && let Some(callee) = n.children().next()
            && src.text().get(callee.range()) == Some("image")
            && let Some(args) = n.children().find(|c| c.kind() == SyntaxKind::Args)
            && let Some(str_node) = args.children().find(|c| c.kind() == SyntaxKind::Str)
        {
            let r = str_node.range();
            if let Some(raw) = src.text().get(r.clone())
                && let Some(path) = unescape_typst_str(raw)
            {
                img_str = Some((r.start, r.end, raw.to_string(), path));
                break;
            }
        }
        cur = n.parent().cloned();
    }
    let Some((start, end, raw, path)) = img_str else {
        return;
    };
    let corners = [
        Point::zero().transform(ts),
        Point::new(size.x, typst::layout::Abs::zero()).transform(ts),
        Point::new(typst::layout::Abs::zero(), size.y).transform(ts),
        Point::new(size.x, size.y).transform(ts),
    ];
    let x0 = corners.iter().map(|p| p.x.to_pt()).fold(f64::INFINITY, f64::min);
    let y0 = corners.iter().map(|p| p.y.to_pt()).fold(f64::INFINITY, f64::min);
    let x1 = corners.iter().map(|p| p.x.to_pt()).fold(f64::NEG_INFINITY, f64::max);
    let y1 = corners.iter().map(|p| p.y.to_pt()).fold(f64::NEG_INFINITY, f64::max);
    let key = RegionKey {
        page,
        file: world.rel_path(file_id),
        start,
        end,
    };
    map.entry(key).or_insert_with(|| RegionAccum {
        kind: SpanKind::StringLiteral,
        raw,
        text: path,
        rects: vec![Rect {
            x: x0,
            y: y0,
            w: x1 - x0,
            h: y1 - y0,
        }],
        link: None,
        is_image: true,
        rule: None,
    });
}

pub enum RuleEdit {
    Remove,
    Update {
        width: String,
        thickness: String,
        color: Option<String>,
    },
}

fn is_valid_dim(s: &str, allow_percent: bool) -> bool {
    let units: &[&str] = if allow_percent {
        &["%", "pt", "cm", "mm", "in", "em"]
    } else {
        &["pt", "cm", "mm", "in", "em"]
    };
    let Some(unit) = units.iter().find(|u| s.ends_with(**u)) else {
        return false;
    };
    let num = &s[..s.len() - unit.len()];
    if num.is_empty() {
        return false;
    }
    let Ok(v) = num.parse::<f64>() else {
        return false;
    };
    v.is_finite() && v > 0.0 && v <= 2000.0
}

fn is_valid_hex_color(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn parse_rule_spec(spec: &str) -> Result<RuleEdit, String> {
    let trimmed = spec.trim();
    if trimmed == "remove" {
        return Ok(RuleEdit::Remove);
    }
    let parts: Vec<&str> = trimmed.split('|').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return Err("invalid rule edit payload".into());
    }
    let width = parts[0].trim();
    let thickness = parts[1].trim();
    if !is_valid_dim(width, true) {
        return Err("invalid rule width (use e.g. 100%, 50%, 3cm, 120pt)".into());
    }
    if !is_valid_dim(thickness, false) {
        return Err("invalid rule thickness (use e.g. 0.4pt, 1pt, 2pt)".into());
    }
    let color = if parts.len() == 3 && !parts[2].trim().is_empty() {
        let c = parts[2].trim();
        if !is_valid_hex_color(c) {
            return Err("invalid rule color (use #RRGGBB)".into());
        }
        Some(c.to_ascii_lowercase())
    } else {
        None
    };
    Ok(RuleEdit::Update {
        width: width.to_string(),
        thickness: thickness.to_string(),
        color,
    })
}

fn format_typst_rule(spec: &str) -> Result<String, String> {
    match parse_rule_spec(spec)? {
        RuleEdit::Remove => Ok("none".into()),
        RuleEdit::Update {
            width,
            thickness,
            color,
        } => {
            let paint = color
                .map(|c| format!("rgb(\"{c}\")"))
                .unwrap_or_else(|| "black".into());
            Ok(format!("line(length: {width}, stroke: {thickness} + {paint})"))
        }
    }
}

fn extract_typst_length_arg(raw: &str) -> Option<String> {
    let idx = raw.find("length:")?;
    let rest = raw[idx + "length:".len()..].trim_start();
    let end = rest
        .find([',', ')'])
        .unwrap_or(rest.len());
    let cand = rest[..end].trim();
    is_valid_dim(cand, true).then(|| cand.to_string())
}

fn collect_rule_region(
    page: usize,
    shape: &Shape,
    span: Span,
    ts: Transform,
    world: &LocalWorld,
    map: &mut BTreeMap<RegionKey, RegionAccum>,
) {
    let Geometry::Line(end_pt) = shape.geometry else {
        return;
    };
    let p0 = Point::zero().transform(ts);
    let p1 = end_pt.transform(ts);
    let dx = (p1.x.to_pt() - p0.x.to_pt()).abs();
    let dy = (p1.y.to_pt() - p0.y.to_pt()).abs();
    if dx < 10.0 || dy > 1.5 {
        return;
    }
    let Some(file_id) = span.id() else { return };
    let Ok(src) = world.source(file_id) else { return };
    let Some(node) = src.find(span) else { return };
    let mut cur = Some(node);
    let mut line_range = None;
    while let Some(n) = cur {
        if n.kind() == SyntaxKind::FuncCall
            && let Some(callee) = n.children().next()
            && src.text().get(callee.range()) == Some("line")
        {
            line_range = Some(n.range());
            break;
        }
        cur = n.parent().cloned();
    }
    let Some(r) = line_range else { return };
    let Some(raw) = src.text().get(r.clone()).map(|s| s.to_string()) else {
        return;
    };
    let thick_pt = shape
        .stroke
        .as_ref()
        .map(|s| s.thickness.to_pt())
        .unwrap_or(0.5);
    let color = shape.stroke.as_ref().and_then(|s| match &s.paint {
        Paint::Solid(c) => {
            let h = c.to_hex();
            Some(if h.len() >= 7 {
                h[..7].to_string()
            } else {
                h.to_string()
            })
        }
        _ => None,
    });
    let width = extract_typst_length_arg(&raw).unwrap_or_else(|| format!("{dx:.1}pt"));
    let thickness = format!("{thick_pt:.2}pt")
        .trim_end_matches("pt")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_string()
        + "pt";
    let x0 = p0.x.to_pt().min(p1.x.to_pt());
    let y0 = p0.y.to_pt().min(p1.y.to_pt());
    let rect = Rect {
        x: x0,
        y: y0 - 4.0,
        w: dx,
        h: dy.max(thick_pt) + 8.0,
    };
    let key = RegionKey {
        page,
        file: world.rel_path(file_id),
        start: r.start,
        end: r.end,
    };
    map.entry(key)
        .and_modify(|e| e.rects.push(rect.clone()))
        .or_insert_with(|| RegionAccum {
            kind: SpanKind::Rule,
            raw,
            text: format!("{width} · {thickness}"),
            rects: vec![rect],
            link: None,
            is_image: false,
            rule: Some(RuleMeta {
                width,
                thickness,
                color: Some(color.unwrap_or_else(|| "#000000".into())),
                supports_color: true,
            }),
        });
}

fn collect_text_runs(
    page: usize,
    text: &TextItem,
    ts: Transform,
    world: &LocalWorld,
    map: &mut BTreeMap<RegionKey, RegionAccum>,
    detached: &mut Vec<DetachedRun>,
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
        let p0 = Point::new(run_start, -asc).transform(ts);
        let p1 = Point::new(run_end, -desc).transform(ts);
        let rect = Rect {
            x: p0.x.to_pt().min(p1.x.to_pt()),
            y: p0.y.to_pt().min(p1.y.to_pt()),
            w: (p1.x.to_pt() - p0.x.to_pt()).abs(),
            h: (p1.y.to_pt() - p0.y.to_pt()).abs(),
        };
        let Some((file, start, end, kind, raw, display, link)) =
            classify_span(span, run_text, world)
        else {
            if !run_text.trim().is_empty() {
                detached.push(DetachedRun {
                    page,
                    text: run_text.to_string(),
                    rect,
                });
            }
            continue;
        };
        if kind == SpanKind::Locked && raw.trim().is_empty() {
            continue;
        }

        let key = RegionKey { page, file, start, end };
        let entry = map.entry(key).or_insert_with(|| RegionAccum {
            kind,
            raw,
            text: display,
            rects: Vec::new(),
            link,
            is_image: false,
            rule: None,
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

pub(crate) fn escape_typst_str(text: &str) -> String {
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

pub(crate) fn escape_typst_text(text: &str) -> String {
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
        SpanKind::Rule => {
            node.kind() == SyntaxKind::FuncCall
                && node
                    .children()
                    .next()
                    .and_then(|c| src.get(c.range()))
                    == Some("line")
        }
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
        SpanKind::Rule => format_typst_rule(&req.new_text)?,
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

    #[test]
    fn unlocks_internship_strong_emph_args() {
        let src = r#"#let internship(org, role, dates) = {
  block(width: 100%)[
    #strong(org)
    #v(4pt)
    #grid(
      columns: (1fr, auto),
      [#strong(role)], [#emph(dates)],
    )
  ]
}
#internship("CHARTER LAW CHAMBERS", "Legal Intern", "Jul 2026 - Aug 2026")"#;
        let (dir, world, doc) = compile_sample("intern_args", src);
        let regions = extract_edit_regions(&doc, &world);
        for want in ["CHARTER LAW CHAMBERS", "Legal Intern", "Jul 2026 - Aug 2026"] {
            let hit = regions
                .iter()
                .find(|r| r.text == want)
                .unwrap_or_else(|| panic!("expected region for {want:?}, got {regions:#?}"));
            assert_eq!(hit.kind, SpanKind::StringLiteral, "{want} must be StringLiteral");
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn extracts_image_region_and_updates_path() {
        let src = r#"#image("logo.svg", width: 3cm)"#;
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("typst_span_img_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="red"/></svg>"#;
        fs::write(dir.join("logo.svg"), svg).unwrap();
        let file = dir.join("doc.typ");
        fs::write(&file, src).unwrap();
        let world = LocalWorld::new(file).unwrap();
        let doc = world.compile().unwrap();
        let regions = extract_edit_regions(&doc, &world);
        let hit = regions
            .iter()
            .find(|r| r.text == "logo.svg" && r.kind == SpanKind::StringLiteral)
            .unwrap_or_else(|| panic!("expected image region, got {regions:#?}"));
        assert_eq!(hit.text, "logo.svg");
        assert_eq!(hit.rects.len(), 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn extracts_and_edits_typst_line_rule() {
        let src = "#let s(t) = [\n  *#t*\n  #block[#line(length: 100%, stroke: 0.4pt + black)]\n]\n#s(\"EDU\")";
        let (dir, world, doc) = compile_sample("rule", src);
        let regions = extract_edit_regions(&doc, &world);
        let hit = regions
            .iter()
            .find(|r| r.kind == SpanKind::Rule)
            .unwrap_or_else(|| panic!("expected Rule region, got {regions:#?}"));
        let meta = hit.rule.as_ref().expect("expected RuleMeta");
        assert_eq!(meta.width, "100%");
        assert!(meta.supports_color);

        let resized = apply_edit(
            src,
            &EditRequest {
                file: hit.file.clone(),
                start: hit.start,
                end: hit.end,
                kind: SpanKind::Rule,
                expected_old: hit.raw.clone(),
                new_text: "50%|1.5pt|#2563eb".into(),
            },
        )
        .unwrap();
        assert!(resized.contains(r##"line(length: 50%, stroke: 1.5pt + rgb("#2563eb"))"##));

        let removed = apply_edit(
            src,
            &EditRequest {
                file: hit.file.clone(),
                start: hit.start,
                end: hit.end,
                kind: SpanKind::Rule,
                expected_old: hit.raw.clone(),
                new_text: "remove".into(),
            },
        )
        .unwrap();
        assert!(removed.contains("[#none]"));

        assert!(
            apply_edit(
                src,
                &EditRequest {
                    file: hit.file.clone(),
                    start: hit.start,
                    end: hit.end,
                    kind: SpanKind::Rule,
                    expected_old: hit.raw.clone(),
                    new_text: "50% + eval(\"x\")|1pt|#000000".into(),
                },
            )
            .is_err()
        );
        let _ = fs::remove_dir_all(dir);
    }
}
