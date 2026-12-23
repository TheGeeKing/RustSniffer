//! Text reports built from small templates.
//!
//! A template has a header, a detail part repeated for every element and a
//! footer. Each may use tags (`<%path%>`) and commands (`{leftpad{..}{..}{..}}`).

use std::fmt::Write as _;
use std::io::{self, Write};
use std::path::MAIN_SEPARATOR;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::filter::{Filter, Filtered, Totals};
use crate::format;
use crate::scan::Scan;
use crate::tree::{Node, NodeId, ROOT, SizeMode, Tree};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlockSort {
    None,
    FoldersFirst,
    FilesFirst,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FineSort {
    None,
    Name,
    DiskSize,
    LogicalSize,
    Created,
    Modified,
    Accessed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Template {
    pub name: String,
    pub file_name: String,
    pub block_sort: BlockSort,
    pub fine_sort: FineSort,
    pub descending: bool,
    pub header: String,
    pub detail: String,
    pub footer: String,
}

impl Template {
    pub fn built_in() -> Vec<Self> {
        let template = |name: &str, file: &str, block_sort, header: &str, detail: &str| Self {
            name: name.into(),
            file_name: file.into(),
            block_sort,
            fine_sort: FineSort::DiskSize,
            descending: true,
            header: header.into(),
            detail: detail.into(),
            footer: String::new(),
        };
        vec![
            template(
                "Grouped by folder",
                "report.txt",
                BlockSort::FilesFirst,
                "Contents of <%pathfile%> (<%disksize%>)\n",
                "{script}\n{if{<%isfolder%>}=={true}?{\n\t{&br}<%pathfile%> (<%disksize%>){&br}\n}:{\n\t{leftpad{<%disksize%>}{ }{12}}  <%filename%>{&br}\n}}",
            ),
            template(
                "File list",
                "files.txt",
                BlockSort::None,
                "",
                "{if{<%isfile%>}=={true}?{{leftpad{<%disksizebytes%>}{ }{15}}  <%filemodifydate%>  <%pathfile%>{&br}}}",
            ),
            template(
                "Folder tree",
                "tree.txt",
                BlockSort::FoldersFirst,
                "",
                "{if{<%isfolder%>}=={true}?{{nest{    }}<%filename%>  <%disksize%>{&br}}}",
            ),
            template(
                "CSV",
                "report.csv",
                BlockSort::None,
                "Path,Type,Size on disk,Logical size,Created,Modified\n",
                "\"<%pathfile%>\",{if{<%isfile%>}=={true}?{File}:{Folder}},<%disksizebytes%>,<%sizebytes%>,<%filecreatedate%>,<%filemodifydate%>\n",
            ),
        ]
    }
}

/// All tags, for the help menu of the editor.
pub const TAGS: &[&str] = &[
    "pathfile",
    "path",
    "file",
    "filename",
    "fileext",
    "size",
    "sizebytes",
    "disksize",
    "disksizebytes",
    "filecreatedate",
    "filemodifydate",
    "fileaccessdate",
    "filecreatetime",
    "filemodifytime",
    "fileaccesstime",
    "filecreateage",
    "filemodifyage",
    "fileaccessage",
    "isfile",
    "isfolder",
    "iscontainer",
    "containsfiles",
    "containsfolders",
    "containscontainers",
    "nestinglevel",
    "count",
    "localcount",
    "filecount",
    "localfilecount",
    "foldercount",
    "localfoldercount",
    "containercount",
    "localcontainercount",
];

pub const COMMANDS: &[&str] = &[
    "{&br}",
    "{&tab}",
    "{leftpad{text}{ }{10}}",
    "{rightpad{text}{ }{10}}",
    "{nest{text}}",
    "{if{a}=={b}?{then}:{else}}",
    "{script}",
    "{&curlyop}",
    "{&curlycl}",
    "{&angleop}",
    "{&anglecl}",
];

#[derive(Debug, PartialEq)]
enum Part {
    Text(String),
    /// Index in `TAGS`.
    Tag(usize),
    Pad {
        left: bool,
        text: Script,
        fill: Script,
        length: Script,
    },
    Nest(Script),
    If {
        a: Script,
        op: String,
        b: Script,
        then: Script,
        other: Script,
    },
}

type Script = Vec<Part>;

struct Parser<'a> {
    rest: &'a str,
    /// After `{script}`, tabs and line breaks only lay out the source.
    script_mode: bool,
}

fn parse(text: &str) -> Result<Script, String> {
    let text = text.replace("\r\n", "\n");
    let mut parser = Parser { rest: &text, script_mode: false };
    let script = parser.sequence()?;
    if parser.rest.is_empty() { Ok(script) } else { Err("There is a } without its {".into()) }
}

impl Parser<'_> {
    fn eat(&mut self, token: &str) -> bool {
        let found = self.rest.strip_prefix(token);
        self.rest = found.unwrap_or(self.rest);
        found.is_some()
    }

    fn expect(&mut self, token: &str) -> Result<(), String> {
        if self.eat(token) {
            return Ok(());
        }
        let near: String = self.rest.chars().take(20).collect();
        Err(format!("Expected {token} before {near:?}"))
    }

    fn skip_layout(&mut self) {
        if self.script_mode {
            self.rest = self.rest.trim_start_matches(['\n', '\t', ' ']);
        }
    }

    /// Parses until the end or an unmatched `}`.
    fn sequence(&mut self) -> Result<Script, String> {
        let mut parts = Vec::new();
        let mut text = String::new();
        while !self.rest.is_empty() && !self.rest.starts_with('}') {
            let literal = [
                ("{&br}", "\n"),
                ("{&tab}", "\t"),
                ("{&curlyop}", "{"),
                ("{&curlycl}", "}"),
                ("{&angleop}", "<"),
                ("{&anglecl}", ">"),
            ];
            if let Some((_, value)) = literal.iter().find(|(token, _)| self.eat(token)) {
                text.push_str(value);
            } else if self.eat("{script}") {
                self.script_mode = true;
            } else if self.rest.starts_with('{') || self.rest.starts_with("<%") {
                if !text.is_empty() {
                    parts.push(Part::Text(std::mem::take(&mut text)));
                }
                parts.push(self.command()?);
            } else {
                let c = self.rest.chars().next().unwrap();
                self.rest = &self.rest[c.len_utf8()..];
                if !(self.script_mode && matches!(c, '\n' | '\t')) {
                    text.push(c);
                }
            }
        }
        if !text.is_empty() {
            parts.push(Part::Text(text));
        }
        Ok(parts)
    }

    fn command(&mut self) -> Result<Part, String> {
        if self.eat("<%") {
            let (name, rest) = self.rest.split_once("%>").ok_or("A tag is missing its %>")?;
            self.rest = rest;
            let name = name.trim().to_lowercase();
            let index = TAGS.iter().position(|tag| *tag == name);
            return index.map(Part::Tag).ok_or(format!("Unknown tag <%{name}%>"));
        }
        let part = if self.eat("{leftpad") {
            self.pad(true)?
        } else if self.eat("{rightpad") {
            self.pad(false)?
        } else if self.eat("{nest") {
            Part::Nest(self.argument()?)
        } else if self.eat("{if") {
            let a = self.argument()?;
            self.skip_layout();
            let op = ["==", "!=", "<=", ">=", "<", ">"]
                .into_iter()
                .find(|op| self.eat(op))
                .ok_or("An {if} needs one of == != < <= > >=")?;
            let b = self.argument()?;
            self.skip_layout();
            self.expect("?")?;
            let then = self.argument()?;
            self.skip_layout();
            let other = if self.eat(":") { self.argument()? } else { Vec::new() };
            Part::If { a, op: op.into(), b, then, other }
        } else {
            let near: String = self.rest.chars().take(20).collect();
            return Err(format!("Unknown command at {near:?}"));
        };
        self.skip_layout();
        self.expect("}")?;
        Ok(part)
    }

    fn pad(&mut self, left: bool) -> Result<Part, String> {
        Ok(Part::Pad {
            left,
            text: self.argument()?,
            fill: self.argument()?,
            length: self.argument()?,
        })
    }

    fn argument(&mut self) -> Result<Script, String> {
        self.skip_layout();
        self.expect("{")?;
        let script = self.sequence()?;
        self.expect("}")?;
        Ok(script)
    }
}

/// Progressive counters, kept once for the report and once per folder.
#[derive(Clone, Copy, Default)]
struct Counters {
    elements: u64,
    files: u64,
    folders: u64,
}

/// One element, copied out of the tree so that formatting needs no lock.
struct Item {
    id: NodeId,
    node: Node,
    name: String,
    totals: Totals,
}

struct Context<'a> {
    item: &'a Item,
    /// Path of the containing folder.
    parent: &'a str,
    nesting: usize,
    contains_files: bool,
    contains_folders: bool,
    global: Counters,
    local: Counters,
    now: u32,
    separator: char,
}

impl Context<'_> {
    fn path(&self) -> String {
        join(self.parent, &self.item.name, self.separator)
    }

    fn tag(&self, tag: usize, out: &mut String) {
        let node = &self.item.node;
        let is_dir = node.is_dir();
        let name = &self.item.name;
        let (stem, extension) = match name.rsplit_once('.') {
            Some((stem, extension)) if !is_dir => (stem, extension),
            _ => (name.as_str(), ""),
        };
        let size = self.item.totals;
        let dates = [node.created, node.modified, node.accessed];
        let date = |i: usize| dates[i % 3];
        // Writing to a string cannot fail.
        let _ = match TAGS[tag] {
            "pathfile" => write!(out, "{}", self.path()),
            "path" => write!(out, "{}", self.parent),
            "file" => write!(out, "{stem}"),
            "filename" => write!(out, "{name}"),
            "fileext" => write!(out, "{extension}"),
            "size" => write!(out, "{}", format::bytes(size.logical)),
            "sizebytes" => write!(out, "{}", size.logical),
            "disksize" => write!(out, "{}", format::bytes(size.on_disk)),
            "disksizebytes" => write!(out, "{}", size.on_disk),
            "filecreatedate" | "filemodifydate" | "fileaccessdate" => {
                write!(out, "{}", format::time(date(tag), "%Y-%m-%d"))
            }
            "filecreatetime" | "filemodifytime" | "fileaccesstime" => {
                write!(out, "{}", format::time(date(tag), "%H:%M:%S"))
            }
            "filecreateage" | "filemodifyage" | "fileaccessage" => match date(tag) {
                0 => Ok(()),
                time => write!(out, "{}", format::age(self.now.saturating_sub(time) as u64)),
            },
            "isfile" => write!(out, "{}", !is_dir),
            "isfolder" | "iscontainer" => write!(out, "{is_dir}"),
            "containsfiles" => write!(out, "{}", self.contains_files),
            "containsfolders" | "containscontainers" => write!(out, "{}", self.contains_folders),
            "nestinglevel" => write!(out, "{}", self.nesting),
            "count" => write!(out, "{}", self.global.elements),
            "localcount" => write!(out, "{}", self.local.elements),
            "filecount" => write!(out, "{}", self.global.files),
            "localfilecount" => write!(out, "{}", self.local.files),
            "foldercount" | "containercount" => write!(out, "{}", self.global.folders),
            "localfoldercount" | "localcontainercount" => write!(out, "{}", self.local.folders),
            other => unreachable!("tag {other} has no value"),
        };
    }

    fn render(&self, script: &Script) -> String {
        let mut out = String::new();
        self.render_to(script, &mut out);
        out
    }

    fn render_to(&self, script: &Script, out: &mut String) {
        for part in script {
            match part {
                Part::Text(text) => out.push_str(text),
                Part::Tag(tag) => self.tag(*tag, out),
                Part::Pad { left, text, fill, length } => {
                    let text: Vec<char> = self.render(text).chars().collect();
                    // Bounded, so that a typo cannot use up all memory.
                    let length = self.render(length).trim().parse().unwrap_or(0usize).min(10_000);
                    let missing = length.saturating_sub(text.len());
                    let fill: String = self.render(fill).chars().cycle().take(missing).collect();
                    let extra = text.len().saturating_sub(length);
                    if *left {
                        out.push_str(&fill);
                        out.extend(&text[extra..]);
                    } else {
                        out.extend(&text[..text.len() - extra]);
                        out.push_str(&fill);
                    }
                }
                Part::Nest(text) => {
                    out.push_str(&self.render(text).repeat(self.nesting));
                }
                Part::If { a, op, b, then, other } => {
                    let (a, b) = (self.render(a), self.render(b));
                    let order = match (a.trim().parse::<f64>(), b.trim().parse::<f64>()) {
                        (Ok(a), Ok(b)) => a.partial_cmp(&b),
                        _ => Some(a.cmp(&b)),
                    };
                    let holds = order.is_some_and(|order| match op.as_str() {
                        "==" => order.is_eq(),
                        "!=" => order.is_ne(),
                        "<" => order.is_lt(),
                        "<=" => order.is_le(),
                        ">" => order.is_gt(),
                        _ => order.is_ge(),
                    });
                    self.render_to(if holds { then } else { other }, out);
                }
            }
        }
    }
}

/// Follow-up on a running export, shared with the UI.
#[derive(Default)]
pub struct Progress {
    pub elements: AtomicU64,
    pub cancelled: AtomicBool,
}

/// Part of a scan to export.
pub struct Selection<'a> {
    pub scan: &'a Scan,
    pub root: NodeId,
    pub filter: Option<Filter>,
}

impl Selection<'_> {
    /// Computes filtered totals, letting others use the tree in between.
    pub fn totals(&self) -> Option<Filtered> {
        let filter = self.filter.clone()?;
        let mut filtered = Filtered::new(filter, &self.scan.tree());
        loop {
            let tree = self.scan.tree();
            if filtered.is_stale(&tree) {
                filtered = Filtered::new(filtered.filter, &tree);
            } else if filtered.advance(&tree, 100_000) {
                return Some(filtered);
            }
        }
    }
}

struct Writer<'a, W> {
    selection: &'a Selection<'a>,
    /// Between the names in a path.
    separator: char,
    filtered: Option<Filtered>,
    template: &'a Template,
    detail: Script,
    out: W,
    global: Counters,
    limit: u64,
    progress: &'a Progress,
    now: u32,
}

/// Writes a report. Stops after `limit` elements, which is used for previews.
pub fn write(
    selection: &Selection,
    template: &Template,
    limit: u64,
    progress: &Progress,
    out: impl Write,
) -> Result<(), String> {
    let part = |name: &str, text: &str| parse(text).map_err(|e| format!("{name}: {e}"));
    let header = part("Header", &template.header)?;
    let detail = part("Detail", &template.detail)?;
    let footer = part("Footer", &template.footer)?;
    let mut writer = Writer {
        selection,
        filtered: selection.totals(),
        template,
        detail,
        out,
        global: Counters::default(),
        limit,
        progress,
        now: format::now(),
        separator: MAIN_SEPARATOR,
    };
    let (root, parent) = {
        let tree = selection.scan.tree();
        writer.separator = tree.separator();
        let root = writer.item(&tree, selection.root);
        if selection.root == ROOT {
            // Split a scanned path such as C:\Users into folder and name.
            let (parent, name) = split_root(&root.name, tree.separator());
            (Item { name, ..root }, parent)
        } else {
            let parent = tree.node(selection.root).parent().unwrap_or(ROOT);
            (root, tree.path(parent))
        }
    };
    let run = || -> io::Result<()> {
        let children = writer.children(root.id);
        writer.element(&header, &root, &children, &parent, 0, Counters::default())?;
        writer.folder(root, parent.clone(), footer)
    };
    run().map_err(|e| e.to_string())
}

impl<W: Write> Writer<'_, W> {
    fn item(&self, tree: &Tree, id: NodeId) -> Item {
        let node = tree.node(id);
        let totals = match &self.filtered {
            Some(filtered) => filtered.get(id),
            None => Totals {
                on_disk: node.size(SizeMode::OnDisk),
                logical: node.size(SizeMode::Logical),
                files: node.files,
            },
        };
        Item { id, node, name: tree.name(id).to_owned(), totals }
    }

    /// Contents of a folder that pass the filter, in export order.
    fn children(&self, id: NodeId) -> Vec<Item> {
        let mut items: Vec<Item> = {
            let tree = self.selection.scan.tree();
            tree.children(id).map(|child| self.item(&tree, child)).collect()
        };
        if self.filtered.is_some() {
            items.retain(|item| item.totals.files > 0);
        }
        match self.template.fine_sort {
            FineSort::None => {}
            FineSort::Name => items.sort_by_cached_key(|i| i.name.to_lowercase()),
            FineSort::DiskSize => items.sort_by_key(|i| i.totals.on_disk),
            FineSort::LogicalSize => items.sort_by_key(|i| i.totals.logical),
            FineSort::Created => items.sort_by_key(|i| i.node.created),
            FineSort::Modified => items.sort_by_key(|i| i.node.modified),
            FineSort::Accessed => items.sort_by_key(|i| i.node.accessed),
        }
        if self.template.descending {
            items.reverse();
        }
        match self.template.block_sort {
            BlockSort::None => {}
            BlockSort::FoldersFirst => items.sort_by_key(|i| !i.node.is_dir()),
            BlockSort::FilesFirst => items.sort_by_key(|i| i.node.is_dir()),
        }
        items
    }

    fn element(
        &mut self,
        script: &Script,
        item: &Item,
        children: &[Item],
        parent: &str,
        nesting: usize,
        local: Counters,
    ) -> io::Result<()> {
        let context = Context {
            item,
            separator: self.separator,
            parent,
            nesting,
            contains_files: children.iter().any(|c| !c.node.is_dir()),
            contains_folders: children.iter().any(|c| c.node.is_dir()),
            global: self.global,
            local,
            now: self.now,
        };
        let text = context.render(script).replace('\n', "\r\n");
        self.out.write_all(text.as_bytes())
    }

    fn is_over(&self) -> bool {
        self.global.elements >= self.limit || self.progress.cancelled.load(Ordering::Relaxed)
    }

    /// Writes the detail part for a folder and everything below it.
    fn folder(&mut self, root: Item, root_parent: String, footer: Script) -> io::Result<()> {
        struct Level {
            path: String,
            items: std::vec::IntoIter<Item>,
            local: Counters,
        }
        let detail = std::mem::take(&mut self.detail);
        let children = self.children(root.id);
        self.element(&detail, &root, &children, &root_parent, 0, Counters::default())?;
        self.global.elements += 1;
        self.global.folders += 1;

        // An explicit stack, since folders can be nested very deeply.
        let path = join(&root_parent, &root.name, self.separator);
        let mut stack =
            vec![Level { path, items: children.into_iter(), local: Counters::default() }];
        while let Some(level) = stack.last_mut() {
            let Some(item) = level.items.next().filter(|_| !self.is_over()) else {
                stack.pop();
                continue;
            };
            let is_dir = item.node.is_dir();
            let local = level.local;
            level.local.elements += 1;
            level.local.folders += is_dir as u64;
            level.local.files += !is_dir as u64;
            let parent = level.path.clone();
            let nesting = stack.len();
            let children = if is_dir { self.children(item.id) } else { Vec::new() };
            self.element(&detail, &item, &children, &parent, nesting, local)?;
            self.global.elements += 1;
            self.global.folders += is_dir as u64;
            self.global.files += !is_dir as u64;
            self.progress.elements.store(self.global.elements, Ordering::Relaxed);
            if is_dir {
                let path = join(&parent, &item.name, self.separator);
                stack.push(Level { path, items: children.into_iter(), local: Counters::default() });
            }
        }
        let children = self.children(root.id);
        self.element(&footer, &root, &children, &root_parent, 0, Counters::default())?;
        self.out.flush()
    }
}

fn join(parent: &str, name: &str, separator: char) -> String {
    match parent {
        "" => name.to_owned(),
        parent if parent.ends_with(separator) => format!("{parent}{name}"),
        parent => format!("{parent}{separator}{name}"),
    }
}

fn split_root(path: &str, separator: char) -> (String, String) {
    match path.rsplit_once(separator) {
        Some((parent, name)) if !name.is_empty() => {
            // Keep the separator of a drive root.
            let is_drive = parent.is_empty() || parent.ends_with(':');
            let end = if is_drive { &path[..=parent.len()] } else { parent };
            (end.into(), name.into())
        }
        _ => (String::new(), path.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::{Entry, flags};

    fn scan() -> Scan {
        let mut tree = Tree::new(r"C:\data");
        let file = |size| Entry { logical: size, on_disk: size, ..Default::default() };
        let dir = Entry { flags: flags::DIR, ..Default::default() };
        let sub = tree.insert(ROOT, "sub", &dir);
        tree.insert(sub, "a.txt", &file(2048));
        tree.insert(sub, "b.jpg", &file(100));
        tree.insert(ROOT, "c.jpg", &file(5));
        Scan::from_snapshot(tree, "test".into(), None)
    }

    fn template(detail: &str) -> Template {
        Template {
            name: "test".into(),
            file_name: String::new(),
            block_sort: BlockSort::FoldersFirst,
            fine_sort: FineSort::Name,
            descending: false,
            header: String::new(),
            detail: detail.into(),
            footer: String::new(),
        }
    }

    fn run(template: &Template, filter: &str, limit: u64) -> Result<String, String> {
        let scan = scan();
        let filter = Filter::parse(filter, &[]).unwrap();
        let selection = Selection { scan: &scan, root: ROOT, filter };
        let mut out = Vec::new();
        write(&selection, template, limit, &Progress::default(), &mut out)?;
        Ok(String::from_utf8(out).unwrap().replace("\r\n", "\n"))
    }

    fn detail(text: &str) -> String {
        run(&template(text), "", u64::MAX).unwrap()
    }

    #[test]
    fn walks_in_order_with_paths() {
        assert_eq!(
            detail("<%nestinglevel%> <%pathfile%>\n"),
            "0 C:\\data\n1 C:\\data\\sub\n2 C:\\data\\sub\\a.txt\n2 C:\\data\\sub\\b.jpg\n1 C:\\data\\c.jpg\n"
        );
        assert_eq!(
            run(&template("[<%path%>|<%file%>|<%fileext%>]"), "*.txt", 9).unwrap(),
            "[C:\\|data|][C:\\data|sub|][C:\\data\\sub|a|txt]"
        );
    }

    #[test]
    fn only_exports_what_the_filter_shows() {
        let text = run(&template("<%filename%>:<%sizebytes%> "), "*.jpg", u64::MAX).unwrap();
        assert_eq!(text, "data:105 sub:100 b.jpg:100 c.jpg:5 ");
    }

    #[test]
    fn commands() {
        let first = |text: &str| run(&template(text), "", 1).unwrap();
        assert_eq!(first("{leftpad{abc}{.}{5}}|{leftpad{abcdef}{.}{3}}"), "..abc|def");
        assert_eq!(first("{rightpad{abc}{-=}{6}}|{rightpad{abcdef}{.}{3}}"), "abc-=-|abc");
        assert_eq!(first("{if{10}>{9}?{yes}:{no}}{if{a}=={b}?{yes}}"), "yes");
        assert_eq!(first("{&curlyop}{&anglecl}{&tab}{&br}"), "{>\t\n");
        assert_eq!(first("{script}\n\ta\n\tb{&br}"), "ab\n");
        assert_eq!(first("{script}{if{1}<{2}\n\t?{x}\n\t:{y}\n}"), "x");
        assert_eq!(detail("{nest{-}}"), "------");
    }

    #[test]
    fn counters_start_at_zero() {
        assert_eq!(detail("<%count%><%localcount%><%filecount%> "), "000 100 200 311 412 ");
    }

    #[test]
    fn built_in_templates_work() {
        for template in Template::built_in() {
            assert!(run(&template, "", u64::MAX).unwrap().contains("sub"), "{}", template.name);
        }
        let grouped = run(&Template::built_in()[0], "", u64::MAX).unwrap();
        assert!(grouped.contains("C:\\data\\sub (2.1 KB)\n      2.0 KB  a.txt\n"), "{grouped}");
    }

    #[test]
    fn reports_mistakes() {
        for bad in ["<%nope%>", "<%path", "{what}", "{if{a}{b}?{c}}", "{nest{a}", "a}"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
