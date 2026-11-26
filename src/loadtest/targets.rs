//! Resolves common k6 request expressions without running the script.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use tree_sitter::{Node, Parser, Tree};
use url::Url;

use super::k6::SmokeRequest;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TargetAnalysis {
    pub requests: Vec<SmokeRequest>,
    pub unresolved: Vec<String>,
}

pub fn targets(sources: &BTreeMap<String, String>, env: &BTreeMap<String, String>) -> TargetAnalysis {
    targets_for(sources, None, env)
}

pub fn targets_for(
    sources: &BTreeMap<String, String>,
    entry: Option<&str>,
    env: &BTreeMap<String, String>,
) -> TargetAnalysis {
    let mut parser = Parser::new();
    let files: BTreeMap<_, _> = sources
        .iter()
        .filter_map(|(name, source)| {
            let language = if name.ends_with(".ts") {
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()
            } else {
                tree_sitter_javascript::LANGUAGE.into()
            };
            parser.set_language(&language).ok()?;
            let tree = parser.parse(source, None)?;
            Some((name.as_str(), File { name, source, tree }))
        })
        .collect();
    let mut scan = Scan {
        files: &files,
        env,
        targets: TargetAnalysis::default(),
        seen: BTreeSet::new(),
    };
    let mut pending: Vec<_> = match entry {
        Some(name) => files.get(name).into_iter().collect(),
        None => files.values().collect(),
    };
    let mut visited = BTreeSet::new();
    while let Some(file) = pending.pop() {
        if !visited.insert(file.name) {
            continue;
        }
        for node in children(file.tree.root_node()) {
            if let Some(module) = file.module(node).and_then(|spec| scan.local_module(file, &spec)) {
                pending.push(module);
            }
        }
        let mut nodes = vec![file.tree.root_node()];
        while let Some(node) = nodes.pop() {
            if matches!(node.kind(), "call_expression" | "new_expression") {
                scan.call(file, node);
            }
            let mut cursor = node.walk();
            let children: Vec<_> = node.named_children(&mut cursor).collect();
            nodes.extend(children.into_iter().rev());
        }
    }
    scan.targets
}

#[derive(Clone, Copy)]
struct Expr<'a> {
    file: &'a File<'a>,
    node: Node<'a>,
}

impl<'a> Expr<'a> {
    fn text(self) -> &'a str {
        self.file.text(self.node)
    }

    fn field(self, name: &str) -> Option<Self> {
        Some(self.at(self.node.child_by_field_name(name)?))
    }

    fn child(self, index: u32) -> Option<Self> {
        Some(self.at(self.node.named_child(index)?))
    }

    fn at(self, node: Node<'a>) -> Self {
        Self { node, ..self }
    }

    fn items(self) -> impl Iterator<Item = Self> {
        children(self.node)
            .filter(|n| n.kind() != "comment")
            .map(move |n| self.at(n))
    }
}

struct File<'a> {
    name: &'a str,
    source: &'a str,
    tree: Tree,
}

impl File<'_> {
    fn text<'a>(&'a self, node: Node<'_>) -> &'a str {
        &self.source[node.byte_range()]
    }

    fn module(&self, node: Node<'_>) -> Option<String> {
        matches!(node.kind(), "import_statement" | "export_statement")
            .then(|| node.child_by_field_name("source"))
            .flatten()
            .and_then(|n| literal(self.text(n)))
    }
}

fn children(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    (0..node.named_child_count()).filter_map(move |i| node.named_child(i as u32))
}

fn literal(text: &str) -> Option<String> {
    if text.starts_with('"') {
        return serde_json::from_str(text).ok();
    }
    let text = text.strip_prefix('\'')?.strip_suffix('\'')?;
    if !text.contains('\\') {
        return Some(text.into());
    }
    serde_json::from_str(&format!("\"{}\"", text.replace("\\'", "'").replace('"', "\\\""))).ok()
}

fn declared<'a>(declaration: Expr<'a>, name: &str) -> Option<Expr<'a>> {
    if !matches!(declaration.node.kind(), "lexical_declaration" | "variable_declaration") {
        return None;
    }
    declaration
        .items()
        .find(|d| d.field("name").is_some_and(|n| n.text() == name))
}

enum Binding<'a> {
    Value(Expr<'a>),
    Import { module: String, name: &'a str },
}

fn binding<'a>(expr: Expr<'a>, name: &str) -> Option<Binding<'a>> {
    let mut previous = expr.node;
    while let Some(scope) = previous.parent() {
        if matches!(
            scope.kind(),
            "program" | "statement_block" | "for_statement" | "for_in_statement"
        ) {
            for node in children(scope) {
                let statement = expr.at(node);
                if let Some(variable) = declared(statement.field("declaration").unwrap_or(statement), name) {
                    return variable.field("value").map(Binding::Value);
                }
                if let Some(module) = expr.file.module(node).filter(|_| node.kind() == "import_statement") {
                    let clause = statement.child(0)?;
                    for item in clause.items() {
                        match item.node.kind() {
                            "identifier" if item.text() == name => {
                                return Some(Binding::Import {
                                    module,
                                    name: "default",
                                });
                            }
                            "namespace_import" if item.child(0).is_some_and(|id| id.text() == name) => {
                                return Some(Binding::Import { module, name: "*" });
                            }
                            "named_imports" => {
                                for spec in item.items() {
                                    let Some(imported) = spec.field("name") else { continue };
                                    if spec.field("alias").unwrap_or(imported).text() == name {
                                        return Some(Binding::Import {
                                            module,
                                            name: imported.text(),
                                        });
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        if scope
            .child_by_field_name("parameters")
            .is_some_and(|params| children(params).any(|n| expr.file.text(n) == name))
            || scope
                .child_by_field_name("parameter")
                .is_some_and(|n| expr.file.text(n) == name)
        {
            return None;
        }
        previous = scope;
    }
    None
}

struct Scan<'a> {
    files: &'a BTreeMap<&'a str, File<'a>>,
    env: &'a BTreeMap<String, String>,
    targets: TargetAnalysis,
    seen: BTreeSet<(String, String, String)>,
}

impl<'a> Scan<'a> {
    fn local_module(&self, file: &File<'_>, spec: &str) -> Option<&'a File<'a>> {
        if !spec.starts_with("./") && !spec.starts_with("../") {
            return None;
        }
        let path = Path::new(file.name).parent()?.join(spec);
        let mut normalized = PathBuf::new();
        for part in path.components() {
            match part {
                Component::Normal(part) => normalized.push(part),
                Component::CurDir => {}
                Component::ParentDir if normalized.pop() => {}
                _ => return None,
            }
        }
        let path = normalized.to_str()?;
        self.files
            .get(path)
            .or_else(|| self.files.get(format!("{path}.js").as_str()))
            .or_else(|| self.files.get(format!("{path}.ts").as_str()))
    }

    fn exported(&self, file: &'a File<'a>, name: &str) -> Option<Expr<'a>> {
        children(file.tree.root_node())
            .filter(|n| n.kind() == "export_statement")
            .find_map(|node| {
                let expr = Expr { file, node };
                if name == "default" {
                    return expr.field("value");
                }
                declared(expr.field("declaration")?, name)?.field("value")
            })
    }

    fn lookup(&self, expr: Expr<'a>, name: &str) -> Option<Expr<'a>> {
        match binding(expr, name)? {
            Binding::Value(value) => Some(value),
            Binding::Import { module, name } => self.exported(self.local_module(expr.file, &module)?, name),
        }
    }

    fn member(&self, expr: Expr<'a>, budget: &mut usize) -> Option<Expr<'a>> {
        let object = expr.field("object")?;
        let key = match expr.node.kind() {
            "subscript_expression" => self.string(expr.field("index")?, budget)?,
            _ => expr.field("property")?.text().to_string(),
        };
        if object.node.kind() == "identifier"
            && let Some(Binding::Import { module, name: "*" }) = binding(object, object.text())
        {
            return self.exported(self.local_module(expr.file, &module)?, &key);
        }
        let object = self.follow(object, budget)?;
        if object.node.kind() != "object" {
            return None;
        }
        object.items().find_map(|pair| {
            let k = pair.field("key")?;
            let name = literal(k.text()).unwrap_or_else(|| k.text().to_string());
            (name == key).then(|| pair.field("value")).flatten()
        })
    }

    fn follow(&self, expr: Expr<'a>, budget: &mut usize) -> Option<Expr<'a>> {
        *budget = budget.checked_sub(1)?;
        match expr.node.kind() {
            "identifier" => self.follow(self.lookup(expr, expr.text())?, budget),
            "member_expression" | "subscript_expression" => self.follow(self.member(expr, budget)?, budget),
            "parenthesized_expression" | "as_expression" | "satisfies_expression" => {
                self.follow(expr.child(0)?, budget)
            }
            _ => Some(expr),
        }
    }

    fn env_key(&self, expr: Expr<'a>, budget: &mut usize) -> Option<String> {
        if expr.field("object")?.text() != "__ENV" {
            return None;
        }
        match expr.node.kind() {
            "member_expression" => Some(expr.field("property")?.text().into()),
            "subscript_expression" => self.string(expr.field("index")?, budget),
            _ => None,
        }
    }

    fn string(&self, expr: Expr<'a>, budget: &mut usize) -> Option<String> {
        *budget = budget.checked_sub(1)?;
        match expr.node.kind() {
            "string" => literal(expr.text()),
            "identifier" => self.string(self.lookup(expr, expr.text())?, budget),
            "member_expression" | "subscript_expression" => {
                if let Some(key) = self.env_key(expr, budget) {
                    return self.env.get(&key).cloned();
                }
                self.string(self.member(expr, budget)?, budget)
            }
            "parenthesized_expression" | "as_expression" | "satisfies_expression" => {
                self.string(expr.child(0)?, budget)
            }
            "template_string" => {
                let mut out = String::new();
                for piece in expr.items() {
                    match piece.node.kind() {
                        "string_fragment" => out.push_str(piece.text()),
                        "template_substitution" => {
                            let value = piece.child(0).and_then(|p| self.string(p, budget));
                            out.push_str(value.as_deref().unwrap_or(":param"));
                        }
                        _ => return None,
                    }
                }
                Some(out)
            }
            "binary_expression" => {
                let left = expr.field("left")?;
                let right = expr.field("right")?;
                let value = self.string(left, budget);
                match expr.field("operator")?.text() {
                    "+" => Some(value? + &self.string(right, budget)?),
                    "||" => value.filter(|s| !s.is_empty()).or_else(|| {
                        self.env_key(left, budget)?;
                        self.string(right, budget)
                    }),
                    "??" => value.or_else(|| {
                        self.env_key(left, budget)?;
                        self.string(right, budget)
                    }),
                    _ => None,
                }
            }
            "call_expression" => {
                let tag = expr.field("function")?;
                let template = expr.field("arguments")?;
                if template.node.kind() == "template_string"
                    && self
                        .api(tag)
                        .is_some_and(|(module, name)| module == "k6/http" && name == "url")
                {
                    self.string(template, budget)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn api(&self, expr: Expr<'a>) -> Option<(String, &'a str)> {
        if expr.node.kind() == "identifier" {
            if let Binding::Import { module, name } = binding(expr, expr.text())? {
                return Some((module, name));
            }
            return None;
        }
        let receiver = expr.field("object")?;
        if let Binding::Import {
            module,
            name: "default" | "*",
        } = binding(receiver, receiver.text())?
        {
            return Some((module, expr.field("property")?.text()));
        }
        None
    }

    fn call(&mut self, file: &'a File<'a>, node: Node<'a>) {
        let expr = Expr { file, node };
        let Some(function) = expr.field("function").or_else(|| expr.field("constructor")) else {
            return;
        };
        let Some((module, name)) = self.api(function) else {
            return;
        };
        let Some(args) = expr.field("arguments").filter(|a| a.node.kind() == "arguments") else {
            return;
        };
        let mut args = args.items();
        let Some(first) = args.next() else { return };
        let mut budget = 256;
        match (module.as_str(), name) {
            ("k6/http", "batch") => self.batch(first, &mut budget),
            ("k6/http", "request" | "asyncRequest") => {
                if let Some(url) = args.next() {
                    let method = self.string(first, &mut budget).unwrap_or_default();
                    self.record(url, &method, &mut budget);
                }
            }
            ("k6/http", "get" | "post" | "put" | "del" | "patch" | "head" | "options") => {
                self.record(first, if name == "del" { "DELETE" } else { name }, &mut budget);
            }
            ("k6/ws", "connect") | ("k6/websockets" | "k6/experimental/websockets", "WebSocket") => {
                self.record(first, "GET", &mut budget)
            }
            _ => {}
        }
    }

    fn batch(&mut self, argument: Expr<'a>, budget: &mut usize) {
        let Some(list) = self.follow(argument, budget) else {
            self.unresolved(argument);
            return;
        };
        match list.node.kind() {
            "array" => {
                for item in list.items() {
                    self.batch_item(item, &mut 256);
                }
            }
            "object" => {
                for value in list.items().filter_map(|pair| pair.field("value")) {
                    self.batch_item(value, &mut 256);
                }
            }
            "call_expression" => {
                if self.batch_map(list, budget).is_none() {
                    self.unresolved(argument);
                }
            }
            _ => self.unresolved(argument),
        }
    }

    fn batch_map(&mut self, list: Expr<'a>, budget: &mut usize) -> Option<()> {
        let method = list.field("function")?;
        if method.field("property")?.text() != "map" {
            return None;
        }
        let items = self.follow(method.field("object")?, budget)?;
        let callback = list.field("arguments")?.child(0)?;
        let param = callback
            .field("parameter")
            .or_else(|| callback.field("parameters")?.child(0))?;
        let body = self.follow(callback.field("body")?, budget)?;
        if items.node.kind() != "array" || callback.node.kind() != "arrow_function" || param.node.kind() != "identifier"
        {
            return None;
        }
        let (url, verb) = self.batch_parts(body);
        if url?.text() != param.text() {
            return None;
        }
        for item in items.items() {
            self.record(item, &verb, &mut 256);
        }
        Some(())
    }

    fn batch_parts(&self, item: Expr<'a>) -> (Option<Expr<'a>>, String) {
        let (url, verb) = match item.node.kind() {
            "array" => (item.child(1), item.child(0)),
            "object" => {
                let property = |key| {
                    item.items().find_map(|pair| {
                        let name = pair.field("key")?.text();
                        (name == key || literal(name).as_deref() == Some(key))
                            .then(|| pair.field("value"))
                            .flatten()
                    })
                };
                (property("url"), property("method"))
            }
            _ => (Some(item), None),
        };
        (
            url,
            verb.map_or_else(|| "GET".into(), |verb| self.string(verb, &mut 256).unwrap_or_default()),
        )
    }

    fn batch_item(&mut self, expr: Expr<'a>, budget: &mut usize) {
        let item = self.follow(expr, budget).unwrap_or(expr);
        if let (Some(url), method) = self.batch_parts(item) {
            self.record(url, &method, budget);
        } else {
            self.unresolved(expr);
        }
    }

    fn record(&mut self, expr: Expr<'a>, method: &str, budget: &mut usize) {
        let Some((origin, path)) = self.string(expr, budget).as_deref().and_then(url_parts) else {
            self.unresolved(expr);
            return;
        };
        let method = method.to_ascii_uppercase();
        if self.seen.insert((origin.clone(), path.clone(), method.clone())) {
            self.targets.requests.push(SmokeRequest {
                origin,
                path,
                method,
                ..Default::default()
            });
        }
    }

    fn unresolved(&mut self, expr: Expr<'_>) {
        let location = format!("{}:{}", expr.file.name, expr.node.start_position().row + 1);
        if !self.targets.unresolved.contains(&location) {
            self.targets.unresolved.push(location);
        }
    }
}

pub(super) fn url_parts(raw: &str) -> Option<(String, String)> {
    let (scheme, rest) = raw.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.contains(":param") || !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https" | "ws" | "wss")
    {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    let host = url.host_str()?;
    let port = url.port().map_or_else(String::new, |p| format!(":{p}"));
    Some((format!("{}://{host}{port}", url.scheme()), url.path().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_imports_and_batch_arguments_without_counting_unused_literals() {
        let sources = BTreeMap::from([
            (
                "main.ts".into(),
                r#"
                import transport from 'k6/http';
                import { get as fetch } from 'k6/http';
                import app from './cfg/app.ts';
                import './health.js';
                const base: string = __ENV['BASE_URL'] ?? app.base;
                const assets = [`${base}/a.js`, `${base}/b.css`];
                const unused = 'https://unused.example/path';
                fetch(base);
                transport.batch(assets.map(asset => ['GET', asset]));
                transport.batch({index: {method: 'HEAD', url: base + '/headers'}});
                transport.get(__ENV.DYNAMIC_URL);
            "#
                .into(),
            ),
            (
                "cfg/app.ts".into(),
                "export default { base: 'https://shop.test', backup: 'https://backup.test' };".into(),
            ),
            (
                "health.js".into(),
                r#"
                import { request } from 'k6/http';
                request('GET', 'https://health.test?token=example');
            "#
                .into(),
            ),
            (
                "orphan.js".into(),
                r#"
                import http from 'k6/http';
                http.get('https://orphan.test');
            "#
                .into(),
            ),
        ]);
        let analysis = targets_for(&sources, Some("main.ts"), &BTreeMap::new());
        let urls: Vec<_> = analysis
            .requests
            .iter()
            .map(|r| (r.method.as_str(), r.origin.as_str(), r.path.as_str()))
            .collect();
        assert_eq!(
            urls,
            [
                ("GET", "https://shop.test", "/"),
                ("GET", "https://shop.test", "/a.js"),
                ("GET", "https://shop.test", "/b.css"),
                ("HEAD", "https://shop.test", "/headers"),
                ("GET", "https://health.test", "/"),
            ]
        );
        assert_eq!(analysis.unresolved, ["main.ts:12"]);
    }

    #[test]
    fn discards_credentials_and_reports_a_dynamic_authority() {
        let sources = BTreeMap::from([(
            "main.js".into(),
            r#"
            import http from 'k6/http';
            http.get('https://user:pass@shop.test?key=example');
            http.get(`https://${__ENV.HOST}/orders`);
        "#
            .into(),
        )]);
        let result = targets_for(&sources, Some("main.js"), &BTreeMap::new());
        assert_eq!(result.requests.len(), 1);
        assert_eq!(result.requests[0].origin, "https://shop.test");
        assert_eq!(result.requests[0].path, "/");
        assert_eq!(result.unresolved, ["main.js:4"]);
    }
}
