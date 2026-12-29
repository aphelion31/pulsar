//! Tenant-scope guard. Every SQL literal in src/ that touches a table with an `account_id` column must mention
//! `account_id`, unless it is listed in tests/tenant_scope_baseline.txt (already reviewed: the row is reached
//! through an id that an earlier query tied to the caller's account).
//!
//! A new unscoped query fails this test. Either add the `account_id` filter (preferred) or, after checking that
//! the ids come from an account-scoped lookup, regenerate the baseline:
//!     TENANT_SCOPE_UPDATE=1 cargo test --test tenant_scope

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

fn walk(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            walk(&p, ext, out);
        } else if p.extension().is_some_and(|e| e == ext) {
            out.push(p);
        }
    }
}

fn ident(tok: &str) -> String {
    let t = tok.trim_matches(|c: char| c == '"' || c == '(' || c == ')' || c == ',' || c == ';');
    t.rsplit('.')
        .next()
        .unwrap_or(t)
        .trim_matches('"')
        .to_lowercase()
}

fn tenant_tables(root: &Path) -> BTreeSet<String> {
    let mut files = Vec::new();
    walk(&root.join("migrations"), "sql", &mut files);
    let mut out = BTreeSet::new();
    for f in files {
        let text = fs::read_to_string(&f).unwrap();
        let mut current: Option<String> = None;
        for line in text.lines() {
            let t = line.trim();
            let up = t.to_uppercase();
            if up.starts_with("CREATE TABLE") {
                let rest = t["CREATE TABLE".len()..].trim_start();
                let rest = rest
                    .strip_prefix("IF NOT EXISTS")
                    .or_else(|| rest.strip_prefix("if not exists"))
                    .unwrap_or(rest)
                    .trim_start();
                let name = rest
                    .split(|c: char| c.is_whitespace() || c == '(')
                    .next()
                    .unwrap_or("");
                current = Some(ident(name));
            } else if t.starts_with(");") || t == ")" {
                current = None;
            } else if let Some(c) = &current {
                if t.starts_with("account_id ") || t.starts_with("\"account_id\" ") {
                    out.insert(c.clone());
                }
            }
            if up.starts_with("ALTER TABLE")
                && up.contains("ADD COLUMN")
                && up.contains("ACCOUNT_ID")
            {
                let name = t.split_whitespace().nth(2).unwrap_or("");
                let name = if name.eq_ignore_ascii_case("ONLY") {
                    t.split_whitespace().nth(3).unwrap_or("")
                } else {
                    name
                };
                out.insert(ident(name));
            }
        }
    }
    out
}

struct Literal {
    line: usize,
    text: String,
}

fn literals(src: &str) -> Vec<Literal> {
    let b: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let (mut i, mut line) = (0usize, 1usize);
    while i < b.len() {
        let c = b[i];
        if c == '\n' {
            line += 1;
            i += 1;
        } else if c == '/' && b.get(i + 1) == Some(&'/') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && b.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == '*' && b[i + 1] == '/') {
                if b[i] == '\n' {
                    line += 1;
                }
                i += 1;
            }
            i += 2;
        } else if c == 'r'
            && (b.get(i + 1) == Some(&'"') || b.get(i + 1) == Some(&'#'))
            && (i == 0 || !(b[i - 1].is_alphanumeric() || b[i - 1] == '_'))
        {
            let mut j = i + 1;
            let mut hashes = 0;
            while b.get(j) == Some(&'#') {
                hashes += 1;
                j += 1;
            }
            if b.get(j) != Some(&'"') {
                i += 1;
                continue;
            }
            j += 1;
            let start_line = line;
            let mut text = String::new();
            loop {
                if j >= b.len() {
                    break;
                }
                if b[j] == '"' && (0..hashes).all(|k| b.get(j + 1 + k) == Some(&'#')) {
                    j += 1 + hashes;
                    break;
                }
                if b[j] == '\n' {
                    line += 1;
                }
                text.push(b[j]);
                j += 1;
            }
            out.push(Literal {
                line: start_line,
                text,
            });
            i = j;
        } else if c == '"' {
            let start_line = line;
            let mut j = i + 1;
            let mut text = String::new();
            while j < b.len() && b[j] != '"' {
                if b[j] == '\\' && j + 1 < b.len() {
                    if b[j + 1] == '\n' {
                        line += 1;
                    }
                    text.push(' ');
                    j += 2;
                    continue;
                }
                if b[j] == '\n' {
                    line += 1;
                }
                text.push(b[j]);
                j += 1;
            }
            out.push(Literal {
                line: start_line,
                text,
            });
            i = j + 1;
        } else if c == '\'' {
            if b.get(i + 1) == Some(&'\\') {
                let mut j = i + 2;
                while j < b.len() && b[j] != '\'' {
                    j += 1;
                }
                i = j + 1;
            } else if b.get(i + 2) == Some(&'\'') {
                i += 3;
            } else {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    out
}

fn looks_like_sql(s: &str) -> bool {
    let t = s.trim_start().to_uppercase();
    let first = t.split_whitespace().next().unwrap_or("");
    match first {
        "SELECT" | "WITH" | "UPDATE" => t.contains(' '),
        "DELETE" => t.starts_with("DELETE FROM"),
        "INSERT" => t.starts_with("INSERT INTO"),
        _ => false,
    }
}

fn touched_tables(sql: &str) -> BTreeSet<String> {
    let toks: Vec<&str> = sql.split_whitespace().collect();
    let mut out = BTreeSet::new();
    for (i, t) in toks.iter().enumerate() {
        let up = t.to_uppercase();
        if matches!(up.as_str(), "FROM" | "JOIN" | "UPDATE" | "INTO") {
            if let Some(n) = toks.get(i + 1) {
                if !n.starts_with('(') {
                    out.insert(ident(n));
                }
            }
        }
    }
    out
}

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// key -> (file, line, tables, snippet)
fn scan(root: &Path) -> BTreeMap<String, (String, usize, Vec<String>, String)> {
    let tenant = tenant_tables(root);
    let mut files = Vec::new();
    walk(&root.join("src"), "rs", &mut files);
    let mut out = BTreeMap::new();
    for f in files {
        let rel = f.strip_prefix(root).unwrap().to_string_lossy().to_string();
        let src = fs::read_to_string(&f).unwrap();
        for lit in literals(&src) {
            if !looks_like_sql(&lit.text) {
                continue;
            }
            let norm = lit.text.split_whitespace().collect::<Vec<_>>().join(" ");
            let hit: Vec<String> = touched_tables(&norm)
                .into_iter()
                .filter(|t| tenant.contains(t))
                .collect();
            if hit.is_empty() || norm.to_lowercase().contains("account_id") {
                continue;
            }
            let key = format!("{}|{:016x}|{}", rel, fnv(&norm), hit.join(","));
            let snippet: String = norm.chars().take(110).collect();
            out.insert(key, (rel.clone(), lit.line, hit, snippet));
        }
    }
    out
}

#[test]
fn every_tenant_query_is_scoped_or_reviewed() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let found = scan(&root);
    let baseline_path = root.join("tests/tenant_scope_baseline.txt");
    if std::env::var("TENANT_SCOPE_UPDATE").is_ok() {
        let mut body = String::from(
            "# Reviewed SQL that touches an account_id table without mentioning account_id.\n# key = file|fnv1a(normalized sql)|tables. Regenerate with TENANT_SCOPE_UPDATE=1 cargo test --test tenant_scope\n",
        );
        for (k, (_, line, _, snip)) in &found {
            body.push_str(&format!("{k}  # {line}: {snip}\n").replace(" \n", "\n"));
        }
        fs::write(&baseline_path, body).unwrap();
        return;
    }
    let baseline: BTreeSet<String> = fs::read_to_string(&baseline_path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| l.split("  #").next().unwrap().trim().to_string())
        .collect();
    let new: Vec<String> = found
        .iter()
        .filter(|(k, _)| !baseline.contains(*k))
        .map(|(_, (f, l, t, s))| format!("  {f}:{l} [{}] {s}", t.join(",")))
        .collect();
    assert!(
        new.is_empty(),
        "{} SQL statement(s) touch an account_id table without an account_id filter:\n{}\nAdd `AND account_id = $n`, or if every id comes from an account-scoped lookup run TENANT_SCOPE_UPDATE=1 cargo test --test tenant_scope",
        new.len(),
        new.join("\n")
    );
}

#[test]
fn scanner_flags_an_unscoped_query() {
    let src = r#"let a = sqlx::query("SELECT name FROM teams WHERE id = $1"); let b = sqlx::query("SELECT 1 FROM teams WHERE id = $1 AND account_id = $2");"#;
    let lits: Vec<_> = literals(src)
        .into_iter()
        .filter(|l| looks_like_sql(&l.text))
        .collect();
    assert_eq!(lits.len(), 2);
    let unscoped: Vec<_> = lits
        .iter()
        .filter(|l| !l.text.to_lowercase().contains("account_id"))
        .collect();
    assert_eq!(unscoped.len(), 1);
    assert!(touched_tables(&unscoped[0].text).contains("teams"));
}
