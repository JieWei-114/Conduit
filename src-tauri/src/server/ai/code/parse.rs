//! One file of code, read with tree-sitter: what it defines (with the comment above each), and
//! every name it uses, each with the definition it is used in. A file with errors is read as far
//! as it can be, as editors do.

use tree_sitter::{Language, Node, Parser};

#[derive(Debug, Clone, PartialEq)]
pub struct Def {
    pub name: String,
    /// function, method, struct, class, trait, interface, enum, type, constant, macro
    pub kind: &'static str,
    /// the type or class it belongs to
    pub of: String,
    /// lines, from 1
    pub from: usize,
    pub to: usize,
    /// its first line or lines, up to its body
    pub head: String,
    pub doc: String,
    pub test: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Use {
    pub name: String,
    pub line: usize,
    /// the innermost definition it stands in, by its place in `defs`
    pub within: Option<usize>,
    pub call: bool,
    /// `x.name`: of something whose type is not known here
    pub member: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct File {
    pub lines: usize,
    pub defs: Vec<Def>,
    pub uses: Vec<Use>,
    /// names it brings in from elsewhere
    pub imports: Vec<String>,
}

/// The grammar for a file's name; none for what is not read as code.
pub fn language(name: &str) -> Option<Language> {
    Some(match name.rsplit_once('.')?.1 {
        "rs" => tree_sitter_rust::LANGUAGE.into(),
        "ts" | "mts" | "cts" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        "tsx" => tree_sitter_typescript::LANGUAGE_TSX.into(),
        "js" | "mjs" | "cjs" | "jsx" => tree_sitter_javascript::LANGUAGE.into(),
        "py" => tree_sitter_python::LANGUAGE.into(),
        "java" => tree_sitter_java::LANGUAGE.into(),
        "go" => tree_sitter_go::LANGUAGE.into(),
        _ => return None,
    })
}

fn kind(n: &Node, in_type: bool) -> Option<&'static str> {
    let function = if in_type { "method" } else { "function" };
    Some(match n.kind() {
        "function_item" | "function_signature_item" | "function_declaration" | "generator_function_declaration" | "function_definition" => function,
        "method_definition" | "method_declaration" | "constructor_declaration" | "method_signature" | "abstract_method_signature" => "method",
        "struct_item" => "struct",
        "class_declaration" | "abstract_class_declaration" | "class_definition" | "record_declaration" => "class",
        "trait_item" => "trait",
        "interface_declaration" => "interface",
        "enum_item" | "enum_declaration" => "enum",
        "type_item" | "type_alias_declaration" | "type_spec" => "type",
        "const_item" | "static_item" => "constant",
        "macro_definition" => "macro",
        // `const f = () => …` is a function to whoever looks for it; others only at the top
        "variable_declarator" => match n.child_by_field_name("value").map(|v| v.kind()) {
            Some("arrow_function" | "function_expression" | "function") => "function",
            _ if n.parent().and_then(|p| p.parent()).is_some_and(|p| matches!(p.kind(), "program" | "export_statement")) => "constant",
            _ => return None,
        },
        "public_field_definition" | "field_definition" if n.child_by_field_name("value").is_some_and(|v| v.kind() == "arrow_function") => "method",
        _ => return None,
    })
}

const NAMES: [&str; 6] = ["identifier", "type_identifier", "field_identifier", "property_identifier", "shorthand_property_identifier", "constant"];

pub fn read(name: &str, text: &str) -> Option<File> {
    let mut parser = Parser::new();
    parser.set_language(&language(name)?).ok()?;
    let tree = parser.parse(text, None)?;
    let mut out = File { lines: text.lines().count(), ..Default::default() };
    let mut at = Walk { text, out: &mut out, within: vec![], of: vec![], test: test_file(name), import: false };
    at.node(tree.root_node(), 0);
    out.imports.sort_unstable();
    out.imports.dedup();
    Some(out)
}

/// Told by its path: a file of tests.
fn test_file(name: &str) -> bool {
    let n = name.to_lowercase();
    [".test.", ".spec.", "_test.", "/tests/", "/test/", "/e2e/", "/__tests__/"].iter().any(|t| format!("/{n}").contains(t))
}

struct Walk<'a> {
    text: &'a str,
    out: &'a mut File,
    within: Vec<usize>,
    of: Vec<String>,
    test: bool,
    import: bool,
}

impl Walk<'_> {
    fn of(&self, n: Node) -> String {
        self.text.get(n.byte_range()).unwrap_or_default().to_string()
    }

    fn node(&mut self, n: Node, depth: usize) {
        // a file made by a program may nest without end
        if depth > 400 {
            return;
        }
        let k = n.kind();
        let (test, import) = (self.test, self.import);
        self.import |= matches!(k, "use_declaration" | "import_statement" | "import_declaration" | "import_from_statement");
        // the attribute stands before what it is about: `#[cfg(test)] mod tests`, `#[test] fn`
        if matches!(k, "mod_item" | "function_item") {
            let mut p = n.prev_named_sibling();
            while let Some(a) = p.filter(|a| matches!(a.kind(), "attribute_item" | "line_comment")) {
                let a_text = self.of(a);
                self.test |= a.kind() == "attribute_item" && (a_text.contains("cfg(test)") || a_text.contains("test]"));
                p = a.prev_named_sibling();
            }
        }
        let named = kind(&n, !self.of.is_empty()).and_then(|kind| Some((kind, n.child_by_field_name("name")?)));
        let (mut pushed, mut typed) = (false, false);
        if let Some((kind, name)) = named.filter(|x| !self.import && !matches!(x.1.kind(), "object_pattern" | "array_pattern")) {
            let head_to = n.child_by_field_name("body").or_else(|| n.child_by_field_name("value").and_then(|v| v.child_by_field_name("body"))).map_or(n.end_byte(), |b| b.start_byte());
            let head: String = self.text.get(n.start_byte()..head_to).unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
            let name = self.of(name);
            self.out.defs.push(Def {
                kind,
                of: self.receiver(n).or_else(|| self.of.last().cloned()).unwrap_or_default(),
                from: n.start_position().row + 1,
                to: n.end_position().row + 1,
                head: super::clip(head.trim_end_matches(['{', ' ']).trim_end_matches("=>").trim_end(), 240),
                doc: self.doc(n),
                test: self.test,
                name: name.clone(),
            });
            self.within.push(self.out.defs.len() - 1);
            pushed = true;
            if matches!(kind, "class" | "trait" | "interface" | "enum" | "struct") {
                self.of.push(name);
                typed = true;
            }
        } else if k == "impl_item" {
            if let Some(t) = n.child_by_field_name("type") {
                let whole = self.of(t);
                self.of.push(whole.split('<').next().unwrap_or_default().to_string());
                typed = true;
            }
        } else if NAMES.contains(&k) {
            let name = self.of(n);
            if self.import {
                self.out.imports.push(name);
            } else if !self.is_name_of_def(n) {
                let call = n.parent().is_some_and(|p| called(p, n));
                self.out.uses.push(Use { name, line: n.start_position().row + 1, within: self.within.last().copied(), call, member: matches!(k, "field_identifier" | "property_identifier") });
            }
        }
        // what a macro is given is not parsed: its words are still names (`tokio::select!`, `json!`)
        let mut c = n.walk();
        for child in n.named_children(&mut c) {
            self.node(child, depth + 1);
        }
        if pushed {
            self.within.pop();
        }
        if typed {
            self.of.pop();
        }
        (self.test, self.import) = (test, import);
    }

    /// Whether this is the name in a definition, not a use of it.
    fn is_name_of_def(&self, n: Node) -> bool {
        n.parent().is_some_and(|p| p.child_by_field_name("name") == Some(n) && kind(&p, true).is_some())
    }

    /// Go's `func (s *Server) Run()`: the type it is a method of.
    fn receiver(&self, n: Node) -> Option<String> {
        let r = self.of(n.child_by_field_name("receiver")?);
        let t = r.trim_matches(['(', ')']).split_whitespace().last()?;
        Some(t.trim_start_matches('*').split('[').next()?.to_string())
    }

    /// The comment right above, or a Python docstring: what the author says it is for.
    fn doc(&self, n: Node) -> String {
        let mut at = n;
        while let Some(p) = at.parent().filter(|p| matches!(p.kind(), "export_statement" | "lexical_declaration" | "variable_declaration" | "decorated_definition" | "type_declaration")) {
            at = p;
        }
        let (mut lines, mut top) = (vec![], at.start_position().row);
        let mut p = at.prev_named_sibling();
        while let Some(c) = p {
            let (text, attribute) = (self.of(c), matches!(c.kind(), "attribute_item" | "decorator" | "marker_annotation"));
            // some grammars count a line comment's line end to it
            let end = c.end_position().row - usize::from(text.ends_with('\n'));
            if !(attribute || c.kind().contains("comment")) || end + 1 < top {
                break;
            }
            if !attribute {
                lines.push(text);
            }
            top = c.start_position().row;
            p = c.prev_named_sibling();
        }
        lines.reverse();
        if lines.is_empty() {
            let first = n.child_by_field_name("body").and_then(|b| b.named_child(0)).and_then(|s| s.named_child(0));
            lines.extend(first.filter(|s| s.kind() == "string").map(|s| self.of(s)));
        }
        let words: Vec<&str> = lines.iter().flat_map(|l| l.lines()).map(|l| l.trim().trim_start_matches(['/', '*', '!', '#', '"']).trim_end_matches("*/").trim_end_matches('"').trim()).filter(|l| !l.is_empty()).collect();
        super::clip(&words.join(" "), 400)
    }
}

/// Whether `n` is what `p` calls: `n()`, `x.n()`, `x::n()`, `n!()`, `new N()`, `<N/>`.
fn called(p: Node, n: Node) -> bool {
    match p.kind() {
        "call_expression" | "call" => p.child_by_field_name("function") == Some(n),
        "macro_invocation" => p.child_by_field_name("macro") == Some(n),
        "method_invocation" => p.child_by_field_name("name") == Some(n),
        "new_expression" => p.child_by_field_name("constructor") == Some(n),
        "object_creation_expression" | "jsx_opening_element" | "jsx_self_closing_element" => true,
        // the last part of a path is what is called
        "field_expression" | "member_expression" | "scoped_identifier" | "attribute" | "selector_expression" | "generic_function" => p.named_child(p.named_child_count().saturating_sub(1) as u32) == Some(n) && p.parent().is_some_and(|q| called(q, p)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(f: &File) -> Vec<(&str, &str, &str)> {
        f.defs.iter().map(|d| (d.kind, d.of.as_str(), d.name.as_str())).collect()
    }
    fn calls(f: &File) -> Vec<(String, &str)> {
        f.uses.iter().filter(|u| u.call).map(|u| (u.within.map(|i| f.defs[i].name.clone()).unwrap_or_default(), u.name.as_str())).collect()
    }

    #[test]
    fn rust_is_read() {
        let f = read("a.rs", "use std::fs;\n/// Keeps a thing.\n/// Once.\n#[derive(Debug)]\npub struct Store { x: Row }\nimpl<T> Store<T> {\n  /// Opens it\n  pub fn open(p: &Path) -> Self { let a = helper(p); self::deep::go(); a.save() }\n}\nfn helper() {}\n#[cfg(test)]\nmod tests { #[test] fn works() { helper(); } }").unwrap();
        assert_eq!(seen(&f), [("struct", "", "Store"), ("method", "Store", "open"), ("function", "", "helper"), ("function", "", "works")]);
        assert_eq!((f.defs[0].doc.as_str(), f.defs[1].doc.as_str()), ("Keeps a thing. Once.", "Opens it"));
        assert_eq!(f.defs[1].head, "pub fn open(p: &Path) -> Self");
        assert_eq!(calls(&f), [("open".to_string(), "helper"), ("open".into(), "go"), ("open".into(), "save"), ("works".into(), "helper")]);
        assert_eq!(f.defs.iter().map(|d| d.test).collect::<Vec<_>>(), [false, false, false, true]);
        assert!(f.imports.contains(&"fs".to_string()));
    }

    #[test]
    fn typescript_and_its_components_are_read() {
        let f = read("a.tsx", "import { useLoad } from './ui';\n/** The page. */\nexport default function Page() { const add = async () => { await send(1); }; return <Row on={add} />; }\nexport const MOST = 5;\nclass A { run() { this.stop(); } }\nexport interface Note { id: string }").unwrap();
        assert_eq!(seen(&f), [("function", "", "Page"), ("function", "", "add"), ("constant", "", "MOST"), ("class", "", "A"), ("method", "A", "run"), ("interface", "", "Note")]);
        assert_eq!(f.defs[0].doc, "The page.");
        let g = read("b.rs", "fn a() -> Result<Self, String> { 1 }").unwrap();
        assert_eq!(g.defs[0].head, "fn a() -> Result<Self, String>");
        assert_eq!(calls(&f), [("add".to_string(), "send"), ("Page".into(), "Row"), ("run".into(), "stop")]);
        assert_eq!(f.imports, ["useLoad"]);
    }

    #[test]
    fn python_java_and_go_are_read() {
        let f = read("a.py", "class A:\n  def run(self):\n    \"\"\"Runs it.\"\"\"\n    return go(self.x)\n").unwrap();
        assert_eq!((seen(&f), f.defs[1].doc.as_str()), (vec![("class", "", "A"), ("method", "A", "run")], "Runs it."));
        let f = read("A.java", "/** Pays. */\nclass Pay { void run() { bank.send(1); new Slip(); } }").unwrap();
        assert_eq!(seen(&f), [("class", "", "Pay"), ("method", "Pay", "run")]);
        assert_eq!(calls(&f), [("run".to_string(), "send"), ("run".into(), "Slip")]);
        let f = read("a.go", "package a\n// Run runs.\nfunc (s *Server) Run() { s.stop() }\ntype Server struct{}").unwrap();
        assert_eq!(seen(&f), [("method", "Server", "Run"), ("type", "", "Server")]);
        assert_eq!(calls(&f), [("Run".to_string(), "stop")]);
    }

    #[test]
    fn a_broken_file_is_read_as_far_as_it_goes() {
        assert_eq!(read("a.rs", "fn one() {}\nfn two( {{{\n").unwrap().defs[0].name, "one");
        assert!(read("a.sql", "select 1").is_none());
    }
}
