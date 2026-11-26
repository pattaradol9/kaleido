//! Reading a k6 script's text to learn what it needs before it can run: variables, secrets, other
//! files, protocols and builds of k6.
//!
//! These are text rules, not a JavaScript parser: they can miss a value read through a computed
//! name, which is reported as such.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;

use super::preflight::{secrets, strip_comments, writes_data};
pub use super::targets::{TargetAnalysis, targets, targets_for};

fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("valid pattern")
}

static ENV_DOT: LazyLock<Regex> = LazyLock::new(|| pattern(r"__ENV\s*(?:\?\.|\.)\s*([A-Za-z_]\w*)"));
static ENV_INDEX: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"__ENV\s*(?:\?\.)?\[\s*['"`]([A-Za-z_][\w.-]*)['"`]\s*\]"#));
static ENV_COMPUTED: LazyLock<Regex> = LazyLock::new(|| pattern(r#"__ENV\s*(?:\?\.)?\[\s*[^'"`\s\]]"#));
static ENV_UNPACK: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?:const|let|var)\s*\{([^}]*)\}\s*=\s*__ENV\b"));
/// What follows a use that gives it a fallback, possibly after a wrapping call such as `parseInt(`.
static FALLBACK: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r#"^\s*(?:(?:,\s*\d+\s*)?\)\s*)?(?:\|\||\?\?)\s*(?:'([^'\n]*)'|"([^"\n]*)"|`([^`$\n]*)`|(-?\d[\d._]*|true|false))?"#,
    )
});
/// A use that only tests the value: a flag, which the script runs without.
static TESTED: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\s*(?:===|!==|==|!=|&&|\?[^.?])"));
static FLAG_BEFORE: LazyLock<Regex> = LazyLock::new(|| pattern(r"\bif\s*\(\s*$"));
static FLAG_AFTER: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\s*\)"));
static SECRET_GET: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"\bsecrets\s*(?:\.\s*source\([^)]*\)\s*)?\.\s*get\(\s*['"`]([^'"`$]+)['"`]"#));
static IMPORT: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r#"(?:\bimport\s+(?:[^'"`;]*?\sfrom\s+)?|\bexport\s+[^'"`;]*?\sfrom\s+|\brequire\(\s*|\bimport\(\s*)['"]([^'"\n]+)['"]"#,
    )
});
static OPEN: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"(?:^|[^.\w])open\(\s*(?:['"`]([^'"`\n]*)['"`]\s*[,)]|([^)\n]*))"#));
static PROTO: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"\.load\(\s*\[([^\]]*)\]\s*,\s*((?:['"][^'"]+['"]\s*,?\s*)+)\)"#));
static QUOTED: LazyLock<Regex> = LazyLock::new(|| pattern(r#"['"]([^'"]+)['"]"#));
static HOST: LazyLock<Regex> = LazyLock::new(|| pattern(r"\b(?:https?|wss?)://([A-Za-z0-9.-]+(?::\d+)?)"));

/// Something one file asks for from disk.
#[derive(Debug, Clone, PartialEq)]
pub struct Reference {
    /// The path as written.
    pub path: String,
    /// `.proto` files may sit in any of these folders.
    pub folders: Vec<String>,
    pub line: usize,
}

fn line_of(code: &str, at: usize) -> usize {
    code[..at].bytes().filter(|&b| b == b'\n').count() + 1
}

/// The local files a script file asks for, and the lines of `open()` calls whose path is computed.
pub fn references(source: &str) -> (Vec<Reference>, Vec<usize>) {
    let code = strip_comments(source);
    let mut found = Vec::new();
    let mut computed = Vec::new();
    for m in IMPORT.captures_iter(&code) {
        let spec = &m[1];
        if spec.starts_with("./") || spec.starts_with("../") || spec.starts_with('/') {
            found.push(Reference {
                path: spec.to_string(),
                folders: Vec::new(),
                line: line_of(&code, m.get(1).map_or(0, |g| g.start())),
            });
        }
    }
    for m in OPEN.captures_iter(&code) {
        let at = m.get(1).or_else(|| m.get(2)).map_or(0, |g| g.start());
        match m.get(1) {
            Some(path) if !path.as_str().contains("${") => found.push(Reference {
                path: path.as_str().to_string(),
                folders: Vec::new(),
                line: line_of(&code, at),
            }),
            _ => computed.push(line_of(&code, at)),
        }
    }
    for m in PROTO.captures_iter(&code) {
        let folders: Vec<String> = QUOTED.captures_iter(&m[1]).map(|q| q[1].to_string()).collect();
        for file in QUOTED.captures_iter(&m[2]) {
            found.push(Reference {
                path: file[1].to_string(),
                folders: folders.clone(),
                line: line_of(&code, m.get(0).map_or(0, |g| g.start())),
            });
        }
    }
    (found, computed)
}

/// A value the script reads that has to be given to it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Need {
    pub name: String,
    /// What the script uses when the value is not given.
    pub default: Option<String>,
    /// The script runs without it: it has a fallback or is only tested.
    pub optional: bool,
    pub secret: bool,
    /// The first places it is read, as `file:line`.
    pub uses: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Requirements {
    /// Variables read from `__ENV`, the required ones first.
    pub env: Vec<Need>,
    /// Names asked of `k6/secrets`.
    pub secrets: Vec<String>,
    /// `HTTP`, `gRPC`, `WebSocket`, `Browser`.
    pub protocols: Vec<&'static str>,
    /// `k6/x/...` modules, which the standard k6 does not have.
    pub extensions: Vec<String>,
    /// Modules fetched from the network when the script starts.
    pub remote_imports: Vec<String>,
    /// Hosts written in the script.
    pub hosts: Vec<String>,
    /// Places where a variable's or file's name is computed, so it can't be listed.
    pub computed: Vec<String>,
    /// Lines that seem to hold a secret, with the value hidden.
    pub written_secrets: Vec<String>,
    /// The script sends requests that can change data.
    pub writes: bool,
}

impl Requirements {
    /// The required values that `given` does not provide.
    pub fn missing(&self, env: &[(String, String)], secret_values: &[(String, String)]) -> Vec<String> {
        let has = |list: &[(String, String)], name: &str| list.iter().any(|(n, v)| n == name && !v.is_empty());
        self.env
            .iter()
            .filter(|need| !need.optional && !has(env, &need.name))
            .map(|need| need.name.clone())
            .chain(self.secrets.iter().filter(|name| !has(secret_values, name)).cloned())
            .collect()
    }
}

/// What the script files, keyed by their path in the script's folder, need between them.
pub fn analyze(sources: &BTreeMap<String, String>) -> Requirements {
    let mut needs: BTreeMap<String, Need> = BTreeMap::new();
    let mut secret_names = BTreeSet::new();
    let mut modules = BTreeSet::new();
    let mut hosts = BTreeSet::new();
    let mut out = Requirements::default();
    for (file, source) in sources {
        let code = strip_comments(source);
        let mut used = |name: &str, at: usize, default: Option<String>, optional: bool| {
            let need = needs.entry(name.to_string()).or_insert_with(|| Need {
                name: name.to_string(),
                secret: super::is_secret_name(name),
                ..Default::default()
            });
            need.optional |= optional || default.is_some();
            if need.default.is_none() {
                need.default = default;
            }
            if need.uses.len() < 3 {
                need.uses.push(format!("{file}:{}", line_of(&code, at)));
            }
        };
        for found in ENV_DOT.captures_iter(&code).chain(ENV_INDEX.captures_iter(&code)) {
            let (Some(whole), Some(name)) = (found.get(0), found.get(1)) else {
                continue;
            };
            let after = &code[whole.end()..];
            let (default, optional) = match FALLBACK.captures(after) {
                Some(fallback) => (
                    (1..=4).find_map(|i| fallback.get(i)).map(|g| g.as_str().to_string()),
                    true,
                ),
                None => {
                    let flag = FLAG_BEFORE.is_match(&code[..whole.start()]) && FLAG_AFTER.is_match(after);
                    (None, flag || TESTED.is_match(after))
                }
            };
            used(name.as_str(), whole.start(), default, optional);
        }
        for unpack in ENV_UNPACK.captures_iter(&code) {
            let at = unpack.get(0).map_or(0, |g| g.start());
            for part in unpack[1].split(',') {
                let (name, default) = match part.split_once('=') {
                    Some((name, value)) => (name, Some(value.trim().trim_matches(['\'', '"', '`']).to_string())),
                    None => (part, None),
                };
                // `{ A: renamed }` reads the variable `A`.
                let name = name.split(':').next().unwrap_or_default().trim();
                if !name.is_empty() && !name.starts_with("...") {
                    used(name, at, default, false);
                }
            }
        }
        for m in ENV_COMPUTED.find_iter(&code) {
            out.computed.push(format!(
                "{file}:{} reads a variable by a computed name",
                line_of(&code, m.start())
            ));
        }
        for line in references(source).1 {
            out.computed
                .push(format!("{file}:{line} opens a file by a computed path"));
        }
        modules.extend(IMPORT.captures_iter(&code).map(|m| m[1].to_string()));
        secret_names.extend(SECRET_GET.captures_iter(&code).map(|m| m[1].to_string()));
        hosts.extend(HOST.captures_iter(&code).map(|m| m[1].to_string()));
        out.written_secrets
            .extend(secrets(&code).into_iter().map(|line| format!("{file} {line}")));
        out.writes |= writes_data(source);
    }
    if !modules.contains("k6/secrets") {
        secret_names.clear();
    }
    for (prefix, protocol) in [
        ("k6/http", "HTTP"),
        ("k6/net/grpc", "gRPC"),
        ("k6/ws", "WebSocket"),
        ("k6/websockets", "WebSocket"),
        ("k6/experimental/websockets", "WebSocket"),
        ("k6/browser", "Browser"),
        ("k6/experimental/browser", "Browser"),
    ] {
        if modules.contains(prefix) && !out.protocols.contains(&protocol) {
            out.protocols.push(protocol);
        }
    }
    out.extensions = modules.iter().filter(|m| m.starts_with("k6/x/")).cloned().collect();
    out.remote_imports = modules
        .iter()
        .filter(|m| m.starts_with("https://") || m.starts_with("http://"))
        .cloned()
        .collect();
    out.hosts = hosts
        .into_iter()
        .filter(|h| !out.remote_imports.iter().any(|m| m.contains(h.as_str())))
        .collect();
    out.secrets = secret_names.into_iter().collect();
    out.env = needs.into_values().collect();
    out.env.sort_by_key(|need| need.optional);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCRIPT: &str = r#"
import http from 'k6/http';
import secrets from 'k6/secrets';
import grpc from 'k6/net/grpc';
import faker from 'k6/x/faker';
import { uuid } from 'https://jslib.k6.io/k6-utils/1.4.0/index.js';
import { login } from './lib/auth.js';

const BASE = __ENV.BASE_URL || 'https://shop.example.com';
const USERS = parseInt(__ENV.USERS) || 10;
const TOKEN = __ENV['API_TOKEN'];
const { TENANT, REGION = 'th', PASS: password } = __ENV;
// const OLD = __ENV.COMMENTED_OUT;
const rows = open('./data/users.csv');
const other = open(`./data/${REGION}.json`);
client.load(['proto'], 'shop.proto');
export default async function () {
  if (__ENV.DEBUG) console.log(1);
  if (__ENV.MODE === 'fast') return;
  if (!__ENV.CUSTOMER_ID) throw new Error('no customer');
  const key = await secrets.get('payment-key');
  const x = __ENV[name];
  http.post(`${BASE}/x`, TOKEN);
}
"#;

    fn found() -> Requirements {
        analyze(&BTreeMap::from([("main.js".to_string(), SCRIPT.to_string())]))
    }

    #[test]
    fn variables_are_listed_as_required_or_optional() {
        let r = found();
        let list: Vec<_> = r
            .env
            .iter()
            .map(|n| (n.name.as_str(), n.optional, n.default.as_deref()))
            .collect();
        assert_eq!(
            list,
            [
                ("API_TOKEN", false, None),
                ("CUSTOMER_ID", false, None),
                ("PASS", false, None),
                ("TENANT", false, None),
                ("BASE_URL", true, Some("https://shop.example.com")),
                ("DEBUG", true, None),
                ("MODE", true, None),
                ("REGION", true, Some("th")),
                ("USERS", true, Some("10")),
            ]
        );
        assert!(r.env[0].secret);
        assert_eq!(r.env[0].uses, ["main.js:11"]);
    }

    #[test]
    fn everything_else_the_script_needs_is_found() {
        let r = found();
        assert_eq!(r.secrets, ["payment-key"]);
        assert_eq!(r.protocols, ["HTTP", "gRPC"]);
        assert_eq!(r.extensions, ["k6/x/faker"]);
        assert_eq!(r.remote_imports, ["https://jslib.k6.io/k6-utils/1.4.0/index.js"]);
        assert_eq!(r.hosts, ["shop.example.com"]);
        assert_eq!(r.computed.len(), 2, "{:?}", r.computed);
        assert!(r.writes);
        let given = vec![
            ("API_TOKEN".to_string(), "t".to_string()),
            ("CUSTOMER_ID".to_string(), "1".to_string()),
            ("PASS".to_string(), "p".to_string()),
            ("TENANT".to_string(), String::new()),
        ];
        assert_eq!(r.missing(&given, &[]), ["TENANT", "payment-key"]);
    }

    #[test]
    fn local_files_are_referenced() {
        let (files, computed) = references(SCRIPT);
        let paths: Vec<_> = files.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(paths, ["./lib/auth.js", "./data/users.csv", "shop.proto"]);
        assert_eq!(files[2].folders, ["proto"]);
        assert_eq!(computed.len(), 1);
        // A method called `open` is not the file function.
        assert_eq!(references("ws.open('wss://a'); socket.open( x )"), (vec![], vec![]));
    }

    #[test]
    fn static_targets_resolve_env_and_templates() {
        let sources = BTreeMap::from([(
            "main.js".to_string(),
            r#"
import http from 'k6/http';
import { uuid } from 'https://jslib.k6.io/k6-utils/1.4.0/index.js';

const BASE = __ENV.BASE_URL || 'https://shop.example.com';
const API = `${BASE}/v1`;
export default function () {
  http.get(`${API}/orders/${id}?page=1`);
  http.post('https://auth.example.com/token');
  http.get(BASE + '/health');
}
"#
            .to_string(),
        )]);
        let analysis = targets(&sources, &BTreeMap::new());
        let urls: Vec<_> = analysis
            .requests
            .iter()
            .map(|r| format!("{}{}", r.origin, r.path))
            .collect();
        assert!(
            urls.contains(&"https://shop.example.com/v1/orders/:param".to_string()),
            "{urls:?}"
        );
        assert!(urls.contains(&"https://auth.example.com/token".to_string()), "{urls:?}");
        assert!(
            urls.contains(&"https://shop.example.com/health".to_string()),
            "{urls:?}"
        );
        assert!(!urls.iter().any(|u| u.contains("jslib.k6.io")), "{urls:?}");

        let override_env = BTreeMap::from([("BASE_URL".to_string(), "https://staging.example.com".to_string())]);
        let overridden = targets(&sources, &override_env);
        assert!(
            overridden
                .requests
                .iter()
                .any(|r| r.origin == "https://staging.example.com" && r.path == "/v1/orders/:param")
        );
    }
}
