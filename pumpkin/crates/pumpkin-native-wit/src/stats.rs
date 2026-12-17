//! Native WIT import call counts, for measurement builds only.
//!
//! With `--features pumpkin-native-wit/host-op-stats` this counts every native WIT import call by
//! its import name (FINAL S0 host-op frequency table, reviewed in S5). Normal builds do not
//! compile this module, and the import path does not call it.
//!
//! With `PUMPKIN_HOST_OP_STATS=<file>` set, a background thread rewrites `<file>` every five
//! seconds with one `count<TAB>import` line per import, most called first.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Mutex, Once, PoisonError};
use std::time::Duration;

static COUNTS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);
static WRITER: Once = Once::new();

/// Counts one call of `import`.
pub fn count(import: &str) {
    WRITER.call_once(|| {
        if let Ok(path) = std::env::var("PUMPKIN_HOST_OP_STATS") {
            let _ = std::thread::Builder::new()
                .name("host-op-stats".into())
                .spawn(move || {
                    loop {
                        std::thread::sleep(Duration::from_secs(5));
                        let _ = std::fs::write(&path, render());
                    }
                });
        }
    });
    let mut counts = COUNTS.lock().unwrap_or_else(PoisonError::into_inner);
    let counts = counts.get_or_insert_with(HashMap::new);
    if let Some(n) = counts.get_mut(import) {
        *n += 1;
    } else {
        counts.insert(import.to_owned(), 1);
    }
}

/// Every counted import with its count, most called first.
#[must_use]
pub fn snapshot() -> Vec<(String, u64)> {
    let counts = COUNTS.lock().unwrap_or_else(PoisonError::into_inner);
    let mut out: Vec<_> = counts
        .iter()
        .flatten()
        .map(|(name, n)| (name.clone(), *n))
        .collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

fn render() -> String {
    let mut out = String::new();
    for (name, n) in snapshot() {
        let _ = writeln!(out, "{n}	{name}");
    }
    out
}
