//! The stamp audit check (FINAL §5 S10 "CI check").
//!
//! A grep-like scan over the crate's sources finds every place where a value read from a game
//! clock (`get_world_age()`, the world's `world_age`, `query_gametime()`, a brain tick's
//! `tick.time`, helpers that return them) or a local derived from one is stored: a field
//! assignment, an atomic `store`/`swap`, a brain memory `set(types::X, ..)`, a setter call
//! (`set_*`, `reset_*`, `start_*`, `mark_*`, `record_*`, `add_*`), a map `insert`, or a
//! struct literal field. Each hit must have an entry in `stamp_audit.txt`:
//!
//! ```text
//! <path from src/> <field or setter> <class> [witness]  # note
//! ```
//!
//! Classes: `rebase` (moved by an entity's `TickStamps` rebase), `be_shift` (moved by
//! `BlockEntity::shift_stamps`), `world` (a world-clock value by design: day time, schedules,
//! G), `local` (used in the same tick only, or a false hit of the scan), `counter` (a tick
//! count, not a game time). `rebase` and `be_shift` entries name a witness: a snippet that must
//! occur in the crate's sources (the shift code), so a removed shift fails the check too.
//! `deferred` marks a known stamp the rebase cannot reach yet (listed in `impl_S10.md`).
//! `server/regions/` (the clock machinery itself) is not scanned.
//!
//! The scan is deliberately crude (no parser); a new stamp that it misses is a bug of the scan,
//! a hit that is not a stamp is listed as `local` with a note.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Value sources: reads of a game clock.
const SOURCES: [&str; 9] = [
    "get_world_age()",
    "clock_now()",
    "query_gametime()",
    ".world_age",
    "world_age()",
    "::game_time(",
    "game_time()",
    "tick.time",
    "region_game_time(",
];

/// Setter-like method prefixes that store their argument.
const SETTER_PREFIXES: [&str; 6] = ["set_", "reset_", "start_", "mark_", "record_", "add_"];

fn src_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// The file without its test module(s), line comments and doc comments, on one line, with
/// method chains and wrapped calls closed up (a call broken over lines reads as on one line).
fn normalized(text: &str) -> String {
    let mut code = String::with_capacity(text.len());
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed == "#[cfg(test)]"
            && lines
                .peek()
                .is_some_and(|next| next.trim_start().starts_with("mod "))
        {
            break;
        }
        let without_comment = trimmed.find("//").map_or(trimmed, |at| &trimmed[..at]);
        code.push_str(without_comment);
        code.push(' ');
    }
    let mut out = String::with_capacity(code.len());
    let mut last_space = false;
    for c in code.chars() {
        if c.is_whitespace() {
            last_space = true;
            continue;
        }
        // No space where rustfmt may break a line: before `.`, `?`, `)`, `]`, `,` and after
        // `(`, `[` (so witnesses match however a call is wrapped).
        if last_space
            && !out.is_empty()
            && !matches!(c, '.' | '?' | ')' | ']' | ',')
            && !out.ends_with(['(', '['])
        {
            out.push(' ');
        }
        last_space = false;
        out.push(c);
    }
    // rustfmt's trailing commas in wrapped calls.
    out.replace(",)", ")").replace(",]", "]")
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Whether `word` occurs in `text` as a whole identifier.
fn has_word(text: &str, word: &str) -> bool {
    let mut start = 0;
    while let Some(at) = text[start..].find(word) {
        let begin = start + at;
        let end = begin + word.len();
        let before = text[..begin].chars().next_back();
        let after = text[end..].chars().next();
        if !before.is_some_and(|c| is_ident_char(c) || c == '.')
            && !after.is_some_and(is_ident_char)
        {
            return true;
        }
        start = end;
    }
    false
}

/// The identifier that ends right before byte `at`.
fn ident_before(text: &str, at: usize) -> Option<&str> {
    let head = &text[..at];
    let start = head
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_ident_char(*c))
        .last()
        .map(|(i, _)| i)?;
    Some(&head[start..])
}

/// The identifier that starts at byte `at`.
fn ident_at(text: &str, at: usize) -> Option<&str> {
    let tail = &text[at..];
    let end = tail
        .char_indices()
        .find(|(_, c)| !is_ident_char(*c))
        .map_or(tail.len(), |(i, _)| i);
    (end > 0).then(|| &tail[..end])
}

struct Scan {
    tainted: BTreeSet<String>,
}

impl Scan {
    fn relevant(&self, text: &str) -> bool {
        SOURCES.iter().any(|source| text.contains(source))
            || self.tainted.iter().any(|name| has_word(text, name))
    }

    /// `let [mut] NAME [: T] = EXPR` statements whose EXPR reads a clock (to a fixpoint).
    fn taint(&mut self, code: &str) {
        loop {
            let before = self.tainted.len();
            for statement in code.split(';') {
                let mut start = 0;
                while let Some(at) = statement[start..].find("let ") {
                    let pos = start + at;
                    start = pos + 4;
                    if statement[..pos]
                        .chars()
                        .next_back()
                        .is_some_and(is_ident_char)
                    {
                        continue;
                    }
                    let rest = &statement[pos + 4..];
                    let rest = rest.strip_prefix("mut ").unwrap_or(rest);
                    // Plain bindings only: `let Some(x) = ..` and tuples are skipped.
                    let Some(name) = ident_at(rest, 0) else {
                        continue;
                    };
                    let after = &rest[name.len()..];
                    if !(after.starts_with(" = ") || after.starts_with(':'))
                        || !name.starts_with(|c: char| c.is_ascii_lowercase())
                        || name == "world"
                    {
                        continue;
                    }
                    let Some(eq) = rest.find(" = ") else {
                        continue;
                    };
                    let value = &rest[eq..];
                    let value = value.find(" let ").map_or(value, |end| &value[..end]);
                    if self.relevant(value) {
                        self.tainted.insert(name.to_string());
                    }
                }
            }
            if self.tainted.len() == before {
                break;
            }
        }
    }

    /// The sinks of one chunk (code between `;`, `{` and `}`).
    fn sinks(&self, chunk: &str, struct_literal: bool, out: &mut BTreeSet<String>) {
        if !self.relevant(chunk) {
            return;
        }
        for method in [".store(", ".swap(", ".insert("] {
            let mut start = 0;
            while let Some(at) = chunk[start..].find(method) {
                let pos = start + at;
                if let Some(field) = ident_before(chunk, pos)
                    && self.relevant(&chunk[pos..])
                {
                    out.insert(field.to_string());
                }
                start = pos + method.len();
            }
        }
        // `.field = value` (not `==`, `<=`, `>=`, `!=`).
        let mut start = 0;
        while let Some(at) = chunk[start..].find(" = ") {
            let pos = start + at;
            let lhs = &chunk[..pos];
            if let Some(field) = ident_before(chunk, pos)
                && lhs.len() > field.len()
                && lhs[..lhs.len() - field.len()].ends_with('.')
                && self.relevant(&chunk[pos..])
            {
                out.insert(field.to_string());
            }
            start = pos + 3;
        }
        // Brain memories.
        let mut start = 0;
        while let Some(at) = chunk[start..].find("set(types::") {
            let pos = start + at + "set(types::".len();
            if let Some(id) = ident_at(chunk, pos) {
                out.insert(format!("types::{id}"));
            }
            start = pos;
        }
        // Setters.
        for prefix in SETTER_PREFIXES {
            let pattern = format!(".{prefix}");
            let mut start = 0;
            while let Some(at) = chunk[start..].find(&pattern) {
                let pos = start + at + 1;
                if let Some(name) = ident_at(chunk, pos)
                    && chunk[pos + name.len()..].starts_with('(')
                    && self.relevant(&chunk[pos + name.len()..])
                {
                    out.insert(format!("fn:{name}"));
                }
                start = pos;
            }
        }
        // Struct literal fields: `name: value` with a clock value, or a tainted shorthand.
        if struct_literal {
            for item in chunk.split(',') {
                let item = item.trim();
                if let Some((name, value)) = item.split_once(':') {
                    let name = name.trim();
                    if ident_at(name, 0) == Some(name)
                        && !value.starts_with(':')
                        && self.relevant(value)
                    {
                        out.insert(name.to_string());
                    }
                } else if self.tainted.contains(item) {
                    out.insert(item.to_string());
                }
            }
        }
    }
}

/// Every (file, sink) of the crate.
fn scan() -> BTreeMap<String, BTreeSet<String>> {
    let src = src_dir();
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    let mut found = BTreeMap::new();
    for file in files {
        let rel = file
            .strip_prefix(&src)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
        // The clock domain machinery itself (region times, merges, the clock table).
        if rel.starts_with("server/regions/")
            || name.ends_with("_tests.rs")
            || name == "tests.rs"
            || rel.contains("/tests/")
        {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        if !SOURCES.iter().any(|source| text.contains(source)) {
            continue;
        }
        let code = normalized(&text);
        let mut scan = Scan {
            tainted: BTreeSet::new(),
        };
        scan.taint(&code);
        let mut sinks = BTreeSet::new();
        let mut chunk_start = 0;
        let mut opened_by_struct = false;
        for (i, c) in code.char_indices() {
            if matches!(c, ';' | '{' | '}') {
                let chunk = &code[chunk_start..i];
                scan.sinks(chunk, opened_by_struct, &mut sinks);
                opened_by_struct = c == '{'
                    && chunk
                        .trim_end()
                        .rsplit(|ch: char| !is_ident_char(ch))
                        .next()
                        .is_some_and(|word| word.chars().next().is_some_and(char::is_uppercase));
                chunk_start = i + 1;
            }
        }
        scan.sinks(&code[chunk_start..], opened_by_struct, &mut sinks);
        if !sinks.is_empty() {
            found.insert(rel, sinks);
        }
    }
    found
}

#[derive(Debug)]
struct Entry {
    class: String,
    witness: Option<String>,
}

fn audit_list() -> BTreeMap<(String, String), Entry> {
    let text = std::fs::read_to_string(src_dir().join("server/regions/stamp_audit.txt"))
        .unwrap_or_default();
    let mut entries = BTreeMap::new();
    for line in text.lines() {
        let line = line.find('#').map_or(line, |at| &line[..at]).trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(4, ' ');
        let (Some(file), Some(sink), Some(class)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let witness = parts
            .next()
            .map(|w| w.trim().trim_matches('`').to_string())
            .filter(|w| !w.is_empty());
        entries.insert(
            (file.to_string(), sink.to_string()),
            Entry {
                class: class.to_string(),
                witness,
            },
        );
    }
    entries
}

/// FINAL §5 S10: fails when a field (or setter, memory, map) stored from a game clock has no
/// audit entry, when a `rebase`/`be_shift` entry has no witness in the sources, or when an
/// entry's class is unknown.
#[test]
#[expect(
    clippy::print_stdout,
    reason = "the test lists deferred and stale entries"
)]
fn every_clock_stamp_is_audited() {
    let found = scan();
    let entries = audit_list();
    let mut all_sources = String::new();
    let mut files = Vec::new();
    rust_files(&src_dir(), &mut files);
    for file in files {
        if let Ok(text) = std::fs::read_to_string(&file) {
            all_sources.push_str(&normalized(&text));
            all_sources.push('\n');
        }
    }
    let mut missing = Vec::new();
    for (file, sinks) in &found {
        for sink in sinks {
            if !entries.contains_key(&(file.clone(), sink.clone())) {
                missing.push(format!("{file} {sink}"));
            }
        }
    }
    let mut broken = Vec::new();
    for ((file, sink), entry) in &entries {
        match entry.class.as_str() {
            "rebase" | "be_shift" => match &entry.witness {
                Some(witness) if all_sources.contains(witness.as_str()) => {}
                Some(witness) => broken.push(format!("{file} {sink}: witness `{witness}` gone")),
                None => broken.push(format!("{file} {sink}: {} needs a witness", entry.class)),
            },
            "world" | "local" | "counter" => {}
            "deferred" => println!("stamp audit: deferred {file} {sink}"),
            other => broken.push(format!("{file} {sink}: unknown class {other}")),
        }
    }
    let stale: Vec<_> = entries
        .keys()
        .filter(|(file, sink)| !found.get(file).is_some_and(|sinks| sinks.contains(sink)))
        .map(|(file, sink)| format!("{file} {sink}"))
        .collect();
    if !stale.is_empty() {
        println!("stamp audit entries the scan no longer finds: {stale:#?}");
    }
    assert!(
        missing.is_empty() && broken.is_empty(),
        "game-clock stamps without an audit entry (add them to server/regions/stamp_audit.txt \
         with a rebase or BE shift): {missing:#?}\nbroken entries: {broken:#?}"
    );
}

#[test]
fn the_scan_finds_stores_lets_setters_and_literals() {
    let code = normalized(
        "fn a(&self) {\n    let now = world\n        .get_world_age();\n    self.last\n        \
         .store(now, Relaxed);\n    self.other = 3;\n    self.until = now + 5;\n    \
         brain.set(types::LAST_SLEPT, now);\n    self.set_end(now + 1);\n    \
         *x = Some(Action { player, stamp: now });\n    if a == now { }\n}\n#[cfg(test)]\nmod \
         tests { fn b() { self.test_only.store(world.get_world_age()); } }",
    );
    let mut scan = Scan {
        tainted: BTreeSet::new(),
    };
    scan.taint(&code);
    assert!(scan.tainted.contains("now"));
    let mut sinks = BTreeSet::new();
    let mut start = 0;
    let mut literal = false;
    for (i, c) in code.char_indices() {
        if matches!(c, ';' | '{' | '}') {
            let chunk = &code[start..i];
            scan.sinks(chunk, literal, &mut sinks);
            literal = c == '{' && chunk.trim_end().ends_with("Action");
            start = i + 1;
        }
    }
    let sinks: Vec<_> = sinks.into_iter().collect();
    assert_eq!(
        sinks,
        ["fn:set_end", "last", "stamp", "types::LAST_SLEPT", "until"],
        "{code}"
    );
}
