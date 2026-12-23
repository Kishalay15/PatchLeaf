//! Adds and removes repeated resume items: bullets, and entries (jobs, projects, degrees).
//! Items are recognised by their shape in the source, never by section name.

use crate::latex::{escape_latex_text, escape_latex_url};
use crate::spans::{escape_typst_str, escape_typst_text};
use serde::{Deserialize, Serialize};
use std::ops::Range;
use typst::syntax::{LinkedNode, Side, Source, SyntaxKind};

type Bytes = Range<usize>;
type Edit = (Bytes, String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Bullet,
    Entry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    Add,
    Remove,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ItemRequest {
    pub file: String,
    pub at: usize,
    pub kind: Kind,
    pub op: Op,
    pub expected: String,
    #[serde(default)]
    pub fields: Vec<String>,
    pub max_pages: Option<usize>,
}

/// One text box of the "add" form, and the source it replaces in the copy.
#[derive(Debug, Clone, Serialize)]
pub struct Field {
    pub text: String,
    pub url: bool,
    pub bullet: bool,
    pub required: bool,
    #[serde(skip)]
    span: Bytes,
    #[serde(skip)]
    quoted: bool,
    #[serde(skip)]
    link: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub kind: Kind,
    pub raw: String,
    pub preview: String,
    pub removable: bool,
    pub fields: Vec<Field>,
    #[serde(skip)]
    insert: usize,
    #[serde(skip)]
    before: String,
    #[serde(skip)]
    copy: Bytes,
    #[serde(skip)]
    after: String,
    #[serde(skip)]
    drops: Vec<Bytes>,
    #[serde(skip)]
    links: Vec<Bytes>,
    #[serde(skip)]
    on_add: Vec<Edit>,
    #[serde(skip)]
    on_remove: Vec<Edit>,
}

pub fn find(src: &str, tex: bool, at: usize) -> Vec<Item> {
    if at >= src.len() {
        return Vec::new();
    }
    if tex { Tex::new(src).find(at) } else { find_typst(src, at) }
}

pub fn apply(src: &str, tex: bool, req: &ItemRequest) -> Result<String, String> {
    let item = find(src, tex, req.at)
        .into_iter()
        .find(|i| i.kind == req.kind && i.raw == req.expected)
        .ok_or("source changed since preview loaded; reload and retry")?;
    let edits = match req.op {
        Op::Remove if !item.removable => return Err("the only item here cannot be removed".into()),
        Op::Remove => item.on_remove,
        Op::Add => {
            let copy = fill(src, tex, &item, &req.fields)?;
            let mut edits = item.on_add;
            edits.push((item.insert..item.insert, item.before + &copy + &item.after));
            edits
        }
    };
    Ok(splice(src, 0..src.len(), edits))
}

fn fill(src: &str, tex: bool, item: &Item, values: &[String]) -> Result<String, String> {
    if values.len() != item.fields.len() {
        return Err("item fields changed; reload and retry".into());
    }
    // A blank line would start a new paragraph, so keep each value on one line.
    let values: Vec<String> = values
        .iter()
        .map(|v| v.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    let mut edits: Vec<Edit> = item.drops.iter().map(|d| (d.clone(), String::new())).collect();
    for (i, link) in item.links.iter().enumerate() {
        let parts = || item.fields.iter().zip(&values).filter(move |(f, _)| f.link == Some(i));
        if parts().all(|(_, v)| v.is_empty()) {
            edits.push((link.clone(), String::new()));
        } else if parts().any(|(_, v)| v.is_empty()) {
            return Err("Fill in both the link text and its URL, or leave both empty.".into());
        }
    }
    for (field, value) in item.fields.iter().zip(&values) {
        if field.required && value.is_empty() {
            return Err("Fill in the required boxes first.".into());
        }
        let text = match (tex, field.quoted) {
            (true, _) if field.url => escape_latex_url(value),
            (true, _) => escape_latex_text(value),
            (false, true) => escape_typst_str(value),
            (false, false) => escape_typst_text(value),
        };
        edits.push((field.span.clone(), text));
    }
    Ok(splice(src, item.copy.clone(), edits))
}

/// Rewrites `span` of `src`. Edits inside an already replaced range are skipped.
fn splice(src: &str, span: Bytes, mut edits: Vec<Edit>) -> String {
    edits.sort_by_key(|(r, _)| (r.start, std::cmp::Reverse(r.end)));
    let mut out = String::new();
    let mut pos = span.start;
    for (r, text) in edits {
        if r.start < pos {
            pos = pos.max(r.end.min(span.end));
            continue;
        }
        out.push_str(&src[pos..r.start]);
        out.push_str(&text);
        pos = r.end.min(span.end);
    }
    out + &src[pos..span.end]
}

/// Widens a range to whole lines when nothing else is on them.
fn whole_lines(src: &str, r: Bytes) -> Bytes {
    let start = src[..r.start].rfind('\n').map_or(0, |i| i + 1);
    let end = src[r.end..].find('\n').map_or(src.len(), |i| r.end + i + 1);
    if src[start..r.start].trim().is_empty() && src[r.end..end].trim().is_empty() {
        start..end
    } else {
        r
    }
}

fn indent(src: &str, pos: usize) -> Option<&str> {
    let line = &src[src[..pos].rfind('\n').map_or(0, |i| i + 1)..pos];
    line.trim().is_empty().then_some(line)
}

/// Source text as a person would read it, for labels and previews.
fn readable(raw: &str) -> String {
    let mut out = String::new();
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek().is_some_and(|n| n.is_ascii_punctuation()) {
            continue;
        }
        out.push(if c.is_whitespace() { ' ' } else { c });
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn single_field(src: &str, span: Bytes) -> Vec<Field> {
    let text = readable(&src[span.clone()]);
    vec![Field { text, url: false, bullet: true, required: true, span, quoted: false, link: None }]
}

/// What an entry is made of.
#[derive(Default)]
struct Parts {
    fields: Vec<Field>,
    texts: Vec<String>,
    links: Vec<Bytes>,
    drops: Vec<Bytes>,
    /// Typst `above:` and `below:` values.
    spacing: Vec<(String, Bytes)>,
}

impl Parts {
    fn field(&mut self, src: &str, span: Bytes, quoted: bool, url: bool, link: Option<usize>) {
        let raw = &src[span.clone()];
        let raw = raw.replace("-#linebreak(justify: true)", "").replace("#linebreak(justify: true)", " ");
        let text = readable(if quoted { raw.trim_matches('"') } else { &raw });
        if !text.chars().any(char::is_alphanumeric) {
            return;
        }
        if !url {
            self.texts.push(text.clone());
        }
        self.fields.push(Field { text, url, bullet: false, required: false, span, quoted, link });
    }

    /// The first bullet becomes a field, the rest stay out of the copy.
    fn bullet(&mut self, src: &str, body: Bytes, whole: Bytes) {
        self.texts.push(format!("• {}", readable(&src[body.clone()])));
        if self.fields.iter().any(|f| f.bullet) {
            self.drops.push(whole_lines(src, whole));
        } else {
            self.fields.extend(single_field(src, body));
        }
    }
}

enum Unit {
    /// Starts an entry. The name says which heads look alike.
    Head(Bytes, String),
    /// Belongs to the entry above it.
    Rest(Bytes),
    Break,
}

/// Bold paragraphs, as opposed to a named call or macro.
const BOLD: &str = "*";
const PAGE_BREAKS: [&str; 3] = ["pagebreak", "newpage", "clearpage"];

fn entries(units: &[Unit]) -> Vec<Option<(Bytes, &str)>> {
    let mut out: Vec<Option<(Bytes, &str)>> = Vec::new();
    for unit in units {
        match unit {
            Unit::Head(r, name) => out.push(Some((r.clone(), name))),
            Unit::Rest(r) => {
                if let Some(Some((span, _))) = out.last_mut() {
                    span.end = r.end;
                }
            }
            Unit::Break => out.push(None),
        }
    }
    out
}

fn find_entry(
    src: &str,
    at: usize,
    units: &[Unit],
    comments: &[Bytes],
    parts_of: impl Fn(Bytes) -> Parts,
) -> Option<Item> {
    let all = entries(units);
    let i = all.iter().position(|e| e.as_ref().is_some_and(|(r, _)| r.contains(&at)))?;
    let (span, name) = all[i].clone()?;
    let alike = |j: Option<usize>| match all.get(j?)? {
        Some((r, n)) if *n == name => Some(r.clone()),
        _ => None,
    };
    let (prev, next) = (alike(i.checked_sub(1)), alike(Some(i + 1)));
    let mut parts = parts_of(span.clone());
    let plain = parts.fields.iter().filter(|f| !f.bullet).count();
    let has_list = plain < parts.fields.len();
    let alone = prev.is_none() && next.is_none();
    // A title followed by a list, such as `#section("Skills")`, is a section heading.
    if plain == 0 || (alone && !has_list) || (has_list && plain < 2 && name != BOLD && name != "item") {
        return None;
    }
    parts.fields.iter_mut().find(|f| f.link.is_none())?.required = true;

    let inside = |r: &Bytes| {
        comments.iter().filter(|c| c.start < r.end && r.start < c.end).cloned().collect::<Vec<_>>()
    };
    let breaks_page = |r: &Bytes| PAGE_BREAKS.iter().any(|b| src[r.clone()].contains(b));
    let after = next.as_ref().map(|n| span.end..n.start);
    let ahead = prev.as_ref().map(|p| p.end..span.start);
    let before = [&after, &ahead]
        .into_iter()
        .flatten()
        .find(|gap| !breaks_page(gap))
        .map(|gap| {
            let cuts = inside(gap).into_iter().map(|c| {
                let line = whole_lines(src, c);
                (line.start.max(gap.start)..line.end.min(gap.end), String::new())
            });
            splice(src, gap.clone(), cuts.collect())
        })
        .unwrap_or_else(|| format!("\n\n{}", indent(src, span.start).unwrap_or("")));

    // Never delete a comment or page break along with the entry.
    let plain_gap = |gap: &Bytes| !breaks_page(gap) && inside(gap).is_empty();
    let cut = match (&after, &ahead) {
        (Some(gap), _) if plain_gap(gap) => span.start..gap.end,
        (_, Some(gap)) if plain_gap(gap) => gap.start..span.end,
        _ => whole_lines(src, span.clone()),
    };
    let mut on_add = Vec::new();
    let mut on_remove = vec![(cut, String::new())];
    // The last block often has its own trailing space, which belongs to the position.
    if let (Some(prev), None) = (&prev, &next) {
        let other = parts_of(prev.clone()).spacing;
        if other.iter().map(|(n, _)| n).eq(parts.spacing.iter().map(|(n, _)| n)) {
            for ((_, theirs), (_, ours)) in other.into_iter().zip(&parts.spacing) {
                on_add.push((ours.clone(), src[theirs.clone()].to_string()));
                on_remove.push((theirs, src[ours.clone()].to_string()));
            }
        }
    }
    parts.drops.extend(inside(&span).into_iter().map(|c| whole_lines(src, c)));
    Some(Item {
        kind: Kind::Entry,
        raw: src[span.clone()].to_string(),
        preview: parts.texts.join("\n"),
        removable: !alone,
        fields: parts.fields,
        insert: span.end,
        before,
        copy: span,
        after: String::new(),
        drops: parts.drops,
        links: parts.links,
        on_add,
        on_remove,
    })
}

// ---------------------------------------------------------------- Typst

/// Calls that sit inside a line of text.
const INLINE: [&str; 8] = ["link", "h", "text", "strong", "emph", "box", "upper", "smallcaps"];
/// Calls whose string arguments are settings, not document text.
const SETTINGS: [&str; 14] = [
    "image", "rgb", "grid", "block", "box", "table", "line", "rect", "par", "align", "stack", "figure",
    "list", "pad",
];

struct Typst<'a> {
    src: &'a str,
    comments: Vec<Bytes>,
    /// Functions in this file that render their argument as a list.
    list_fns: Vec<String>,
}

fn child<'a>(node: &LinkedNode<'a>, kind: SyntaxKind) -> Option<LinkedNode<'a>> {
    node.children().find(|c| c.kind() == kind)
}

fn walk(node: &LinkedNode, f: &mut impl FnMut(&LinkedNode)) {
    f(node);
    for c in node.children() {
        walk(&c, f);
    }
}

fn is_comment(kind: SyntaxKind) -> bool {
    matches!(kind, SyntaxKind::LineComment | SyntaxKind::BlockComment)
}

fn find_typst(src: &str, at: usize) -> Vec<Item> {
    let source = Source::detached(src);
    let root = LinkedNode::new(source.root());
    let mut typ = Typst { src, comments: Vec::new(), list_fns: Vec::new() };
    walk(&root, &mut |n| match n.kind() {
        k if is_comment(k) => typ.comments.push(n.range()),
        SyntaxKind::Closure => {
            let mut lists = false;
            walk(n, &mut |c| lists |= c.kind() == SyntaxKind::ListItem);
            if let Some(name) = child(n, SyntaxKind::Ident).filter(|_| lists) {
                typ.list_fns.push(src[name.range()].to_string());
            }
        }
        _ => {}
    });
    let Some(leaf) = root.leaf_at(at, Side::After) else { return Vec::new() };
    let ancestors = || std::iter::successors(Some(leaf.clone()), |n| n.parent().cloned());
    let bullet = ancestors().find_map(|n| typ.bullet_item(&n));
    let entry = ancestors()
        .filter(|n| n.kind() == SyntaxKind::Markup)
        .find_map(|n| find_entry(src, at, &typ.units(&n, true), &typ.comments, |r| typ.parts(&n, r)));
    bullet.into_iter().chain(entry).collect()
}

impl Typst<'_> {
    fn callee(&self, call: &LinkedNode) -> &str {
        call.children().next().map_or("", |c| &self.src[c.range()])
    }

    /// The text of a bullet: a `- item`, or a `[item]` in an array given to a list function.
    fn bullet_body(&self, node: &LinkedNode) -> Option<Bytes> {
        let is_bullet = match node.kind() {
            SyntaxKind::ListItem => true,
            SyntaxKind::ContentBlock if node.parent_kind() == Some(SyntaxKind::Array) => {
                std::iter::successors(node.parent().cloned(), |n| n.parent().cloned())
                    .find(|n| {
                        !matches!(n.kind(), SyntaxKind::Array | SyntaxKind::Args | SyntaxKind::Named | SyntaxKind::Parenthesized)
                    })
                    .is_some_and(|n| {
                        n.kind() == SyntaxKind::FuncCall && self.list_fns.iter().any(|f| f == self.callee(&n))
                    })
            }
            _ => false,
        };
        is_bullet.then(|| child(node, SyntaxKind::Markup).map(|m| m.range())).flatten()
    }

    fn bullet_item(&self, node: &LinkedNode) -> Option<Item> {
        let src = self.src;
        let body = self.bullet_body(node)?;
        let span = node.range();
        let comma = |n: &LinkedNode| n.next_sibling().filter(|c| c.kind() == SyntaxKind::Comma).map(|c| c.range().end);
        let line = indent(src, span.start);
        let (insert, before, after, removable, on_remove);
        if node.kind() == SyntaxKind::ListItem {
            let column = src[src[..span.start].rfind('\n').map_or(0, |i| i + 1)..span.start].chars().count();
            insert = span.end;
            before = format!("\n{}- ", line.map_or(" ".repeat(column), str::to_string));
            after = "";
            let near = |n: Option<LinkedNode>| n.is_some_and(|n| n.kind() == SyntaxKind::ListItem);
            removable = near(node.prev_sibling()) || near(node.next_sibling());
            on_remove = vec![(whole_lines(src, span.clone()), String::new())];
        } else {
            let end = comma(node);
            insert = end.unwrap_or(span.end);
            let gap = line.map_or(" ".to_string(), |l| format!("\n{l}"));
            before = format!("{}{gap}[", if end.is_none() { "," } else { "" });
            after = if end.is_some() { "]," } else { "]" };
            let others: Vec<_> = node
                .parent()?
                .children()
                .filter(|c| c.kind() == SyntaxKind::ContentBlock && c.range() != span)
                .collect();
            removable = !others.is_empty();
            let mut edits = vec![(whole_lines(src, span.start..insert), String::new())];
            // `([a])` is not an array, `([a],)` is.
            if let [only] = &others[..]
                && comma(only).is_none()
            {
                edits.push((only.range().end..only.range().end, ",".into()));
            }
            on_remove = edits;
        }
        Some(Item {
            kind: Kind::Bullet,
            raw: src[span].to_string(),
            preview: readable(&src[body.clone()]),
            removable,
            fields: single_field(src, body.clone()),
            insert,
            before,
            copy: body,
            after: after.into(),
            drops: Vec::new(),
            links: Vec::new(),
            on_add: Vec::new(),
            on_remove,
        })
    }

    /// Splits markup into entry heads and what follows them. With `nested`, calls that
    /// contain entries of their own are sections, so they break the run.
    fn units(&self, markup: &LinkedNode, nested: bool) -> Vec<Unit> {
        let mut units = Vec::new();
        let mut para: Option<(Bytes, bool)> = None;
        let mut sections: Vec<String> = Vec::new();
        let (mut own_line, mut hash) = (true, None);
        fn flush(para: &mut Option<(Bytes, bool)>, units: &mut Vec<Unit>) {
            match para.take() {
                Some((r, true)) => units.push(Unit::Head(r, BOLD.into())),
                Some((r, false)) => units.push(Unit::Rest(r)),
                None => {}
            }
        }
        for c in markup.children() {
            let kind = c.kind();
            if kind == SyntaxKind::Space || is_comment(kind) {
                own_line |= self.src[c.range()].contains('\n');
                continue;
            }
            if kind == SyntaxKind::Hash {
                hash = Some(c.range().start);
                continue;
            }
            let code = hash.take();
            let span = code.unwrap_or(c.range().start)..c.range().end;
            let name = if kind == SyntaxKind::FuncCall { self.callee(&c) } else { "" };
            match kind {
                SyntaxKind::Parbreak => {
                    flush(&mut para, &mut units);
                    own_line = true;
                    continue;
                }
                SyntaxKind::Heading
                | SyntaxKind::LetBinding
                | SyntaxKind::SetRule
                | SyntaxKind::ShowRule
                | SyntaxKind::ModuleImport
                | SyntaxKind::ModuleInclude => {
                    flush(&mut para, &mut units);
                    units.push(Unit::Break);
                }
                SyntaxKind::ListItem | SyntaxKind::EnumItem | SyntaxKind::TermItem => {
                    flush(&mut para, &mut units);
                    units.push(Unit::Rest(span));
                }
                SyntaxKind::FuncCall if matches!(name, "v" | "pagebreak" | "colbreak") => {
                    flush(&mut para, &mut units);
                }
                SyntaxKind::FuncCall if own_line && !INLINE.contains(&name) => {
                    flush(&mut para, &mut units);
                    if nested && self.has_entries(&c) {
                        sections.push(name.into());
                    }
                    let parts = self.parts(&c, c.range());
                    units.push(if parts.fields.iter().any(|f| f.bullet) && parts.fields.iter().all(|f| f.bullet) {
                        Unit::Rest(span)
                    } else {
                        Unit::Head(span, name.into())
                    });
                }
                _ => match &mut para {
                    Some((r, _)) => r.end = span.end,
                    None => para = Some((span, kind == SyntaxKind::Strong || name == "strong")),
                },
            }
            own_line = false;
        }
        flush(&mut para, &mut units);
        for unit in &mut units {
            if matches!(unit, Unit::Head(_, name) if sections.contains(name)) {
                *unit = Unit::Break;
            }
        }
        units
    }

    fn has_entries(&self, call: &LinkedNode) -> bool {
        let mut found = false;
        walk(call, &mut |n| {
            if !found && n.kind() == SyntaxKind::Markup {
                let units = self.units(n, false);
                found = units.windows(2).any(|w| matches!(w, [Unit::Head(..), Unit::Rest(_)]))
                    || entries(&units).windows(2).any(|w| matches!(w, [Some(a), Some(b)] if a.1 == b.1));
            }
        });
        found
    }

    fn parts(&self, within: &LinkedNode, span: Bytes) -> Parts {
        let mut parts = Parts::default();
        if within.range() == span {
            self.collect(within, None, false, &mut parts);
        } else {
            self.collect_markup(within, &span, None, &mut parts);
        }
        parts
    }

    fn collect_markup(&self, markup: &LinkedNode, span: &Bytes, link: Option<usize>, parts: &mut Parts) {
        let mut run: Option<Bytes> = None;
        for c in markup.children().filter(|c| span.start <= c.range().start && c.range().end <= span.end) {
            match c.kind() {
                SyntaxKind::Text | SyntaxKind::Shorthand | SyntaxKind::SmartQuote | SyntaxKind::Escape => {
                    run = Some(run.map_or(c.range().start, |r| r.start)..c.range().end);
                }
                SyntaxKind::Space | SyntaxKind::Hash => {}
                // `recom-#linebreak(justify: true)mendations` is one sentence, laid out by hand.
                SyntaxKind::FuncCall if self.callee(&c) == "linebreak" && self.src[c.range()].contains("justify") => {}
                _ => {
                    if let Some(r) = run.take() {
                        parts.field(self.src, r, false, false, link);
                    }
                    self.collect(&c, link, false, parts);
                }
            }
        }
        if let Some(r) = run {
            parts.field(self.src, r, false, false, link);
        }
    }

    fn collect(&self, node: &LinkedNode, link: Option<usize>, strings: bool, parts: &mut Parts) {
        if let Some(body) = self.bullet_body(node) {
            let comma = node.next_sibling().filter(|c| c.kind() == SyntaxKind::Comma);
            let end = comma.map_or(node.range().end, |c| c.range().end);
            return parts.bullet(self.src, body, node.range().start..end);
        }
        match node.kind() {
            SyntaxKind::Markup => self.collect_markup(node, &node.range(), link, parts),
            SyntaxKind::Str if strings => parts.field(self.src, node.range(), true, false, link),
            SyntaxKind::Equation
            | SyntaxKind::Raw
            | SyntaxKind::LetBinding
            | SyntaxKind::SetRule
            | SyntaxKind::ShowRule
            | SyntaxKind::ModuleImport => {}
            SyntaxKind::FuncCall => {
                let name = self.callee(node);
                let Some(args) = child(node, SyntaxKind::Args) else { return };
                if name == "link" {
                    let start = node.range().start;
                    let hash = usize::from(self.src[..start].ends_with('#'));
                    let id = Some(parts.links.len());
                    parts.links.push(start - hash..node.range().end);
                    if let Some(url) = child(&args, SyntaxKind::Str) {
                        parts.field(self.src, url.range(), true, true, id);
                    }
                    if let Some(body) = child(&args, SyntaxKind::ContentBlock) {
                        self.collect(&body, id, false, parts);
                    }
                    return;
                }
                let strings = !SETTINGS.contains(&name);
                for arg in args.children() {
                    if arg.kind() == SyntaxKind::Named {
                        let key = arg.children().next().map_or("", |k| &self.src[k.range()]);
                        if let (true, Some(value)) = (matches!(key, "above" | "below"), arg.children().last()) {
                            parts.spacing.push((key.into(), value.range()));
                        }
                        // `weight: "bold"` is a setting, `title: "Engineer"` is text.
                        let custom = strings && !INLINE.contains(&name);
                        arg.children().for_each(|v| self.collect(&v, link, custom, parts));
                    } else {
                        self.collect(&arg, link, strings, parts);
                    }
                }
            }
            _ => node.children().for_each(|c| self.collect(&c, link, strings, parts)),
        }
    }
}

// ---------------------------------------------------------------- LaTeX

/// Commands whose arguments are settings, not document text.
const TEX_SETTINGS: [&str; 16] = [
    "vspace", "hspace", "includegraphics", "color", "textcolor", "fontsize", "setlength", "addtolength", "label",
    "ref", "cite", "input", "rule", "begin", "end", "vskip",
];

struct Env {
    name: String,
    begin: usize,
    body: usize,
    close: usize,
    end: usize,
}

impl Env {
    fn is_list(&self) -> bool {
        matches!(self.name.as_str(), "itemize" | "enumerate")
    }
}

struct Tex<'a> {
    src: &'a str,
    /// The source with comments blanked out, at the same offsets.
    code: Vec<u8>,
    comments: Vec<Bytes>,
    envs: Vec<Env>,
}

impl<'a> Tex<'a> {
    fn new(src: &'a str) -> Self {
        let mut code = src.as_bytes().to_vec();
        let mut comments = Vec::new();
        let mut i = 0;
        while i < code.len() {
            match code[i] {
                b'\\' => i += 2,
                b'%' => {
                    let end = src[i..].find('\n').map_or(src.len(), |n| i + n);
                    comments.push(i..end);
                    // TeX joins the lines around a comment that has a line to itself.
                    let upto = if indent(src, i).is_some() { (end + 1).min(src.len()) } else { end };
                    code[i..upto].fill(b' ');
                    i = upto;
                }
                _ => i += 1,
            }
        }
        let mut tex = Self { src, code, comments, envs: Vec::new() };
        let mut open: Vec<Env> = Vec::new();
        let mut i = 0;
        while i < tex.code.len() {
            let Some((name, end)) = tex.command(i) else {
                i += 1;
                continue;
            };
            i = end;
            if name != "begin" && name != "end" {
                continue;
            }
            let after = tex.group(end);
            let env = src.get(end + 1..after.saturating_sub(1)).unwrap_or("").to_string();
            let start = end - name.len() - 1;
            i = after;
            if name == "begin" {
                while tex.group(i) > i {
                    i = tex.group(i);
                }
                open.push(Env { name: env, begin: start, body: i, close: 0, end: 0 });
            } else if let Some(n) = open.iter().rposition(|e| e.name == env) {
                open.truncate(n + 1);
                let done = open.pop().unwrap();
                tex.envs.push(Env { close: start, end: after, ..done });
            }
        }
        tex
    }

    /// The command at `i` and where its name ends. Escapes such as `\&` have an empty name.
    fn command(&self, i: usize) -> Option<(&'a str, usize)> {
        if self.code.get(i) != Some(&b'\\') {
            return None;
        }
        let len = self.code[i + 1..].iter().take_while(|b| b.is_ascii_alphabetic()).count();
        if len == 0 {
            return Some(("", (i + 2).min(self.code.len())));
        }
        Some((&self.src[i + 1..i + 1 + len], i + 1 + len))
    }

    /// The end of the `{...}` or `[...]` starting at `i`, or `i` if there is none.
    fn group(&self, i: usize) -> usize {
        let (open, close) = match self.code.get(i) {
            Some(b'{') => (b'{', b'}'),
            Some(b'[') => (b'[', b']'),
            _ => return i,
        };
        let (mut depth, mut j) = (0, i);
        while j < self.code.len() {
            match self.code[j] {
                b'\\' => j += 1,
                b if b == open => depth += 1,
                b if b == close => {
                    depth -= 1;
                    if depth == 0 {
                        return j + 1;
                    }
                }
                _ => {}
            }
            j += 1;
        }
        i
    }

    fn space(&self, i: usize) -> usize {
        i + self.code[i..].iter().take_while(|b| b.is_ascii_whitespace()).count()
    }

    fn trim_end(&self, r: Bytes) -> Bytes {
        let blank = self.code[r.clone()].iter().rev().take_while(|b| b.is_ascii_whitespace()).count();
        r.start..r.end - blank
    }

    fn env_at(&self, at: usize) -> Option<&Env> {
        self.envs.iter().filter(|e| e.body <= at && at < e.close).max_by_key(|e| e.begin)
    }

    /// The whole and the text of each `\item` directly in a list.
    fn items(&self, list: &Env) -> Vec<(Bytes, Bytes)> {
        let mut starts = Vec::new();
        let mut i = list.body;
        while i < list.close {
            if let Some(inner) = self.envs.iter().find(|e| e.begin == i) {
                i = inner.end;
            } else if let Some((name, end)) = self.command(i) {
                if name == "item" {
                    starts.push((i, end));
                }
                i = end;
            } else {
                i += 1;
            }
        }
        let ends = starts.iter().skip(1).map(|s| s.0).chain([list.close]);
        let spans = starts.iter().zip(ends);
        spans
            .map(|(&(start, name), end)| {
                let span = self.trim_end(start..end);
                let body = self.space(self.group(name)).min(span.end);
                (span.clone(), body..span.end)
            })
            .collect()
    }

    fn find(&self, at: usize) -> Vec<Item> {
        self.bullet_item(at).into_iter().chain(self.entry_item(at)).collect()
    }

    fn bullet_item(&self, at: usize) -> Option<Item> {
        let list = self.envs.iter().filter(|e| e.is_list() && e.body <= at && at < e.close).max_by_key(|e| e.begin)?;
        let items = self.items(list);
        let (span, body) = items.iter().find(|(s, _)| s.contains(&at))?.clone();
        Some(Item {
            kind: Kind::Bullet,
            raw: self.src[span.clone()].to_string(),
            preview: readable(&self.src[body.clone()]),
            removable: items.len() > 1,
            fields: single_field(self.src, body.clone()),
            insert: span.end,
            before: format!("\n{}\\item ", indent(self.src, span.start).unwrap_or("")),
            copy: body,
            after: String::new(),
            drops: Vec::new(),
            links: Vec::new(),
            on_add: Vec::new(),
            on_remove: vec![(whole_lines(self.src, span), String::new())],
        })
    }

    fn entry_item(&self, at: usize) -> Option<Item> {
        let mut env = self.env_at(at)?;
        while env.is_list() {
            env = self.env_at(env.begin)?;
        }
        if env.name.contains("tab") {
            return None;
        }
        // Without section environments, `\section{...}` commands are the borders.
        let (mut start, mut stop, mut i) = (env.body, env.close, env.body);
        while i < env.close {
            let Some((name, end)) = self.command(i) else {
                i += 1;
                continue;
            };
            if name.contains("section") {
                if i > at {
                    stop = i;
                    break;
                }
                start = self.group(end + usize::from(self.code.get(end) == Some(&b'*')));
            }
            i = end;
        }
        let units = self.units(start..stop);
        find_entry(self.src, at, &units, &self.comments, |r| self.parts(r))
    }

    fn units(&self, within: Bytes) -> Vec<Unit> {
        let mut units = Vec::new();
        let mut para: Option<(usize, bool)> = None;
        let mut i = within.start;
        while i < within.end {
            let text = self.space(i);
            if text > i {
                if self.code[i..text].iter().filter(|b| **b == b'\n').count() > 1 {
                    units.extend(self.paragraph(para.take(), i));
                }
                i = text;
            } else if let Some(env) = self.envs.iter().find(|e| e.begin == i) {
                if env.name.contains("tab") {
                    para.get_or_insert((i, false));
                } else {
                    units.extend(self.paragraph(para.take(), i));
                    units.push(if env.is_list() { Unit::Rest(env.begin..env.end) } else { Unit::Break });
                }
                i = env.end;
            } else if let Some((name, end)) = self.command(i) {
                if name == "item" {
                    units.extend(self.paragraph(para.take(), i));
                    para = Some((i, true));
                }
                para.get_or_insert((i, false));
                i = end;
            } else {
                para.get_or_insert((i, false));
                i = self.group(i).max(i + 1);
            }
        }
        units.extend(self.paragraph(para, within.end));
        units
    }

    fn paragraph(&self, para: Option<(usize, bool)>, end: usize) -> Option<Unit> {
        let (mut i, item) = para?;
        let end = self.trim_end(i..end).end;
        if item {
            return Some(Unit::Head(i..end, "item".into()));
        }
        // Skip spacing such as `\vspace{1em}` or a bare `\entrygap`.
        while let Some((name, after)) = self.command(i) {
            let star = after + usize::from(self.code.get(after) == Some(&b'*'));
            if !TEX_SETTINGS.contains(&name) && self.group(star) > star {
                break;
            }
            i = star;
            while self.group(i) > i {
                i = self.group(i);
            }
            i = self.space(i);
        }
        if i >= end {
            return None;
        }
        let text = &self.src[i..end];
        if ["\\textbf{", "{\\bf", "{\\textbf"].iter().any(|b| text.starts_with(b)) {
            return Some(Unit::Head(i..end, BOLD.into()));
        }
        if let Some((name, after)) = self.command(i) {
            let first = self.group(after);
            let second = self.space(first);
            if name != "href" && first > after && self.group(second) > second {
                return Some(Unit::Head(i..end, name.into()));
            }
        }
        Some(Unit::Rest(i..end))
    }

    fn parts(&self, span: Bytes) -> Parts {
        let mut parts = Parts::default();
        self.collect(span, None, &mut parts);
        parts
    }

    fn collect(&self, span: Bytes, link: Option<usize>, parts: &mut Parts) {
        let mut run = span.start;
        let mut i = span.start;
        while i < span.end {
            // (end of the text before this, where to continue)
            let next = if let Some(c) = self.comments.iter().find(|c| c.start == i) {
                c.end
            } else if let Some(env) = self.envs.iter().find(|e| e.begin == i && e.is_list()) {
                self.text(run..i, link, parts);
                if parts.fields.iter().any(|f| f.bullet) {
                    parts.drops.push(whole_lines(self.src, env.begin..env.end));
                }
                for (whole, body) in self.items(env) {
                    parts.bullet(self.src, body, whole);
                }
                run = env.end;
                env.end
            } else if let Some((name, end)) = self.command(i) {
                match name {
                    "" if self.code.get(i + 1) != Some(&b'\\') => {
                        i = end;
                        continue;
                    }
                    "" => self.group(end),
                    "href" | "url" => {
                        self.text(run..i, link, parts);
                        let id = Some(parts.links.len());
                        let url = self.group(end);
                        let body = if name == "href" { self.group(url) } else { url };
                        parts.links.push(i..body);
                        if url > end {
                            parts.field(self.src, end + 1..url - 1, false, true, id);
                        }
                        if body > url {
                            self.collect(url + 1..body - 1, id, parts);
                        }
                        run = body;
                        body
                    }
                    _ if TEX_SETTINGS.contains(&name) => {
                        let mut j = end + usize::from(self.code.get(end) == Some(&b'*'));
                        while self.group(j) > j {
                            j = self.group(j);
                            if name == "textcolor" && self.code[j - 1] == b'}' {
                                break;
                            }
                        }
                        j
                    }
                    _ if self.code.get(end) == Some(&b'[') => self.group(end),
                    _ => end,
                }
            } else if self.code[i] == b'$' {
                self.code[i + 1..span.end].iter().position(|b| *b == b'$').map_or(i + 1, |n| i + n + 2)
            } else if matches!(self.code[i], b'{' | b'}' | b'&' | b'~') {
                i + 1
            } else {
                i += 1;
                continue;
            };
            if run <= i {
                self.text(run..i, link, parts);
            }
            run = next;
            i = next;
        }
        if run < span.end {
            self.text(run..span.end, link, parts);
        }
    }

    fn text(&self, r: Bytes, link: Option<usize>, parts: &mut Parts) {
        let raw = &self.src[r.clone()];
        let first = |c: char| c.is_alphanumeric() || "(\"'`“‘".contains(c);
        if let Some(skip) = raw.find(first) {
            let start = r.start + skip;
            parts.field(self.src, start..start + raw[skip..].trim_end().len(), false, false, link);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TYP: &str = r##"#let section(title, body) = { strong(title); body }
#let bullets(items) = [#for it in items [
  - #it
]]
#section("EXPERIENCE")[
  #grid(
    columns: (1fr, auto),
    [*Contributor*], [May 2024],
    [GirlScript], [],
  )
  #v(4pt, weak: true)
  #bullets((
    [Learned *HTML*.],
    // [Old bullet.],
    [Used APIs.],
  ))
  #v(4pt, weak: true)
  #grid(
    columns: (1fr, auto),
    [*Intern*], [July 2025],
    [Lit Amor], [],
  )
  #v(4pt, weak: true)
  #bullets(([Led team.], [Built chat.]))
]
#section("PROJECTS")[
  #block(above: 0pt, below: 9pt)[
    *Notey* A notes app.#link("https://n.app")[(Try it)]
  ]
  #block(above: 0pt, below: 0pt)[
    *Blog* A blog app.
  ]
]
"##;

    const TEX: &str = r"\documentclass{article}
\begin{document}
\begin{rSection}{Education}

{\bf B.Tech}\hfill {2026}\\ KIIT \hfill {CGPA} : 8.14

{\bf School}\hfill {2022}\\ BVB \hfill {82\%}
% old note

\end{rSection}
\begin{rSection}{EXPERIENCE}
\internship{ALPHA}{Intern}{Jul 2026}
\begin{itemize}
    \itemsep -3pt {}
    \item Did A.
    % \item Hidden.
    \item Did B.
\end{itemize}

\newpage
\internship{BETA}{Clerk}{Jan 2026}
\begin{itemize}
    \item Did C.
\end{itemize}
\end{rSection}
\begin{rSection}{PROJECTS}
\vspace{-1em}
\item \textbf{Notey} {A notes app.}\href{https://n.app}{(Try it)}
% \item \textbf{Hidden} {Old.}
\item \textbf{Blog} {A blog app.}
\end{rSection}
\end{document}
";

    fn item(src: &str, tex: bool, click: &str, kind: Kind) -> Option<Item> {
        let at = src.find(click).unwrap();
        find(src, tex, at).into_iter().find(|i| i.kind == kind)
    }

    fn run(src: &str, tex: bool, click: &str, kind: Kind, op: Op, fields: &[&str]) -> Result<String, String> {
        let expected = item(src, tex, click, kind).expect("item").raw;
        apply(src, tex, &ItemRequest {
            file: String::new(),
            at: src.find(click).unwrap(),
            kind,
            op,
            expected,
            fields: fields.iter().map(|s| s.to_string()).collect(),
            max_pages: None,
        })
    }

    #[test]
    fn bullets_are_added_after_the_clicked_one() {
        let out = run(TYP, false, "HTML", Kind::Bullet, Op::Add, &["New #1\n line"]).unwrap();
        assert!(out.contains("    [Learned *HTML*.],\n    [New \\#1 line],\n    // [Old"), "{out}");
        let out = run(TYP, false, "Built chat", Kind::Bullet, Op::Add, &["X"]).unwrap();
        assert!(out.contains("([Led team.], [Built chat.], [X])"), "{out}");
        let out = run(TEX, true, "Did A", Kind::Bullet, Op::Add, &["50% & up"]).unwrap();
        assert!(out.contains("    \\item Did A.\n    \\item 50\\% \\& up\n    % \\item Hidden."), "{out}");
        let out = run("*Job*\n- One\n- Two\n\nEnd", false, "Two", Kind::Bullet, Op::Add, &["Three"]).unwrap();
        assert_eq!(out, "*Job*\n- One\n- Two\n- Three\n\nEnd");
    }

    #[test]
    fn bullets_are_removed_but_never_the_last_one() {
        let out = run(TYP, false, "Led team", Kind::Bullet, Op::Remove, &[]).unwrap();
        assert!(out.contains("(( [Built chat.],))"), "one element needs a comma: {out}");
        let out = run(TEX, true, "Did A", Kind::Bullet, Op::Remove, &[]).unwrap();
        assert!(out.contains("{}\n    % \\item Hidden.\n    \\item Did B."), "{out}");
        assert!(!item(TEX, true, "Did C", Kind::Bullet).unwrap().removable);
        assert!(run(TEX, true, "Did C", Kind::Bullet, Op::Remove, &[]).is_err());
    }

    #[test]
    fn projects_copy_the_neighbour_and_keep_spacing() {
        let out = run(TYP, false, "Blog", Kind::Entry, Op::Add, &["New", "Desc"]).unwrap();
        assert!(out.contains("below: 9pt)[\n    *Blog* A blog app.\n  ]\n  #block(above: 0pt, below: 0pt)[\n    *New* Desc\n  ]\n]"), "{out}");
        let out = run(TYP, false, "Blog", Kind::Entry, Op::Remove, &[]).unwrap();
        assert!(out.contains("below: 0pt)[\n    *Notey*") && !out.contains("Blog"), "{out}");
        let out = run(TYP, false, "Notey", Kind::Entry, Op::Add, &["New", "Desc", "", ""]).unwrap();
        assert!(out.contains("*New* Desc\n  ]\n  #block(above: 0pt, below: 0pt)"), "{out}");
        assert!(run(TYP, false, "Notey", Kind::Entry, Op::Add, &["New", "Desc", "https://x.y", ""]).is_err());

        let out = run(TEX, true, "Notey", Kind::Entry, Op::Add, &["New", "Desc", "https://x.y/a#b", "(See)"]).unwrap();
        assert!(out.contains("(Try it)}\n\\item \\textbf{New} {Desc}\\href{https://x.y/a\\#b}{(See)}\n% \\item"), "{out}");
        let out = run(TEX, true, "Notey", Kind::Entry, Op::Remove, &[]).unwrap();
        assert!(out.contains("\\vspace{-1em}\n% \\item \\textbf{Hidden} {Old.}\n\\item \\textbf{Blog}"), "{out}");
    }

    #[test]
    fn education_paragraphs_are_entries() {
        let out = run(TEX, true, "BVB", Kind::Entry, Op::Add, &["M.Tech", "2028", "IIT", "GPA", "9"]);
        assert!(out.is_err(), "field count must match");
        let out = run(TEX, true, "BVB", Kind::Entry, Op::Add, &["M.Tech", "2028", "IIT", "9"]).unwrap();
        assert!(out.contains("{82\\%}\n\n{\\bf M.Tech}\\hfill {2028}\\\\ IIT \\hfill {9}\n% old note"), "{out}");
    }

    #[test]
    fn jobs_carry_one_new_bullet_and_no_comments() {
        let out = run(TYP, false, "GirlScript", Kind::Entry, Op::Add, &["Dev", "2026", "Acme", "Shipped."]).unwrap();
        let new = &out[out.find("*Dev*").unwrap()..out.find("*Intern*").unwrap()];
        assert!(new.contains("[Acme], []") && new.contains("[Shipped.],\n  ))\n  #v("), "{new}");
        assert!(!new.contains("Old bullet") && !new.contains("APIs"), "{new}");

        let out = run(TEX, true, "ALPHA", Kind::Entry, Op::Add, &["GAMMA", "Dev", "2027", "Shipped."]).unwrap();
        let new = &out[out.find("\\internship{GAMMA}").unwrap()..out.find("\\newpage").unwrap()];
        assert_eq!(new, "\\internship{GAMMA}{Dev}{2027}\n\\begin{itemize}\n    \\itemsep -3pt {}\n    \\item Shipped.\n\\end{itemize}\n\n");
        assert_eq!(out.matches("\\newpage").count(), 1);
        let out = run(TEX, true, "ALPHA", Kind::Entry, Op::Remove, &[]).unwrap();
        assert!(out.contains("\\newpage\n\\internship{BETA}") && !out.contains("ALPHA"), "{out}");
    }

    #[test]
    fn sections_and_lone_text_are_not_entries() {
        assert!(item(TYP, false, "EXPERIENCE\")", Kind::Entry).is_none());
        assert!(item(TYP, false, "PROJECTS\")", Kind::Entry).is_none());
        let title = TEX.find("Education").unwrap();
        assert!(find(TEX, true, title).is_empty(), "a title is not part of the section's first entry");
        let two = "#block[*A* recom-#linebreak(justify: true)mended]\n#block[*B* b]";
        let texts: Vec<_> = item(two, false, "A", Kind::Entry).unwrap().fields.into_iter().map(|f| f.text).collect();
        assert_eq!(texts, ["A", "recommended"]);
        assert!(find("Just a paragraph.", false, 3).is_empty());
    }

    #[test]
    fn stale_or_empty_requests_are_refused() {
        let mut req = ItemRequest {
            file: String::new(),
            at: TEX.find("Did A").unwrap(),
            kind: Kind::Bullet,
            op: Op::Add,
            expected: "\\item Something else.".into(),
            fields: vec!["X".into()],
            max_pages: None,
        };
        assert!(apply(TEX, true, &req).is_err());
        req.expected = "\\item Did A.".into();
        req.fields = vec!["  ".into()];
        assert!(apply(TEX, true, &req).is_err());
        req.at = 1 << 40;
        assert!(apply(TEX, true, &req).is_err());
    }
}
