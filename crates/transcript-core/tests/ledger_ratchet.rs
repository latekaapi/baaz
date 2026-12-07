//! Only the transcript builder assigns block positions. Scan provider folds
//! for positional deltas and retired ledgers, excluding comments and tests.

use std::path::{Path, PathBuf};

/// Positional deltas only the builder may build, and the index they carry.
const EVERY_FOLD: &[&str] = &[
    "block_index",
    "Delta::BlockAdded",
    "Delta::BlockUpdated",
    "Delta::BlockRemoved",
    "Delta::TextDelta",
    "Delta::ThinkingDelta",
    "Delta::ToolOutputDelta",
];

/// Retired position ledgers, grouped by provider so split modules are covered.
const RETIRED_LEDGERS: &[(&str, &[&str])] = &[
    ("provider-codex", &[
        "turn_blocks", "plan_cards", "approval_sites", "running_commands", "assistant_started", "CodexApprovalSite", "CommandSite",
    ]),
    ("provider-claude-code", &[
        "emitted", "approval_sites", "ApprovalSite", "TodoCard", "decided", "started: HashMap",
    ]),
    ("provider-muse", &[
        "Slots", "Slot", "TurnKey", "turn_keys", "turn_index", "block_order", "shift_slots", "reindex", "push_block",
        "assistant_turns", "user_keys",
    ]),
];

/// `source` with every `#[cfg(test)]` item and every comment line removed.
fn production(source: &str) -> Vec<(usize, String)> {
    let lines: Vec<&str> = source.lines().collect();
    let mut kept = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        if lines[index].trim_start().starts_with("#[cfg(test)]") {
            let (mut depth, mut opened) = (0i64, false);
            index += 1;
            while index < lines.len() {
                let line = lines[index];
                depth += line.matches('{').count() as i64 - line.matches('}').count() as i64;
                opened |= line.contains('{');
                index += 1;
                if (opened && depth <= 0) || (!opened && line.trim_end().ends_with(';')) {
                    break;
                }
            }
            continue;
        }
        let line = lines[index];
        if !line.trim_start().starts_with("//") {
            kept.push((index + 1, line.to_owned()));
        }
        index += 1;
    }
    kept
}

/// Whether `token` occurs in `line` as a whole word.
fn has_word(line: &str, token: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    line.match_indices(token).any(|(at, _)| {
        let before = line[..at].chars().next_back();
        let after = line[at + token.len()..].chars().next();
        !before.is_some_and(word) && !after.is_some_and(word)
    })
}

/// Every `(line, token)` of `source`'s production code naming a forbidden token.
fn violations(source: &str, ledger: &[&str]) -> Vec<String> {
    production(source)
        .into_iter()
        .flat_map(|(number, line)| {
            EVERY_FOLD
                .iter()
                .chain(ledger)
                .filter(|token| has_word(&line, token))
                .map(|token| format!("{number}: `{token}` in `{}`", line.trim()))
                .collect::<Vec<_>>()
        })
        .collect()
}

fn fold_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("provider fold directory") {
        let path = entry.expect("provider fold entry").path();
        if path.is_dir() {
            fold_files(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "rs") && !path.ends_with("tests.rs") {
            // A child `tests.rs` is the fold's unit tests, which may match on deltas.
            files.push(path);
        }
    }
}

#[test]
fn only_the_builder_creates_positional_deltas() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut failures = Vec::new();
    for provider in ["provider-acp", "provider-claude-code", "provider-codex", "provider-muse"] {
        let ledger = RETIRED_LEDGERS.iter().find(|(name, _)| *name == provider).map_or(&[][..], |(_, tokens)| *tokens);
        let src = crates.join(provider).join("src");
        let mut files = Vec::new();
        let module = src.join("fold.rs");
        if module.is_file() {
            files.push(module);
        }
        let split = src.join("fold");
        if split.is_dir() {
            fold_files(&split, &mut files);
        }
        assert!(!files.is_empty(), "the scan missed the {provider} fold");
        files.sort();
        for path in files {
            let fold = path.strip_prefix(&crates).expect("under crates").display();
            let source = std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{fold}: {err}"));
            failures.extend(violations(&source, ledger).into_iter().map(|found| format!("{fold}:{found}")));
        }
    }
    assert!(!crates.join("provider-muse/src/fold/slots.rs").exists(), "Muse's slot ledger is back");
    assert!(failures.is_empty(), "a fold assigns block positions:\n{}", failures.join("\n"));
}

#[test]
fn the_ratchet_detects_planted_positional_deltas_and_ignores_tests_and_comments() {
    let planted = "    d.push(Delta::BlockUpdated { turn_id, block_index: 3, block });";
    let found = violations(planted, &[]);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found.iter().any(|hit| hit.contains("`Delta::BlockUpdated`")));
    assert!(found.iter().any(|hit| hit.contains("`block_index`")));

    let hidden = format!("// {planted}\n#[cfg(test)]\nmod tests {{\n    fn t() {{ {planted} }}\n}}");
    assert!(violations(&hidden, &[]).is_empty());
    assert!(violations("fn index_rows(previous_block_index: usize) {}", &[]).is_empty(), "whole words only");
}
