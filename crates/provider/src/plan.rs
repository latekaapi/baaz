//! A plan's steps (docs/90 7.5): the one reading of a plan written in
//! markdown, shared by Baaz's own plan card (a Muse `/plan` reply) and the
//! card a provider's native plan approval draws (Claude Code's
//! `ExitPlanMode`), so the same plan reads the same on both.

use aui_protocol::PlanSection;

/// The note Refine on a provider's own plan approval denies it with: the
/// agent keeps planning and waits for the person's next message.
pub const REFINE_NOTE: &str =
    "The person wants changes to this plan. Stop here and wait: their next message says what to change.";

/// The note Reject on a provider's own plan approval denies it with.
pub const REJECT_NOTE: &str =
    "The person rejected this plan. Do not carry it out; stop and wait for their next message.";

/// Turn a plan reply into the steps and section labels a `Block::Plan` renders.
///
/// Markdown headings become section labels. List items become numbered
/// steps.
///
/// A reply without headings or list items uses its paragraphs, because an empty plan card would be worse than
/// a one-item one. A heading with no items under it is dropped: a label with
/// nothing to label is a heading the model wrote for itself.
pub fn steps(reply: &str) -> (Vec<String>, Vec<PlanSection>) {
    let mut items: Vec<String> = Vec::new();
    let mut sections: Vec<PlanSection> = Vec::new();
    // Every heading label seen, itemless or not — kept alongside `sections`
    // (which drops an itemless one) so the all-headings fallback below has a
    // clean label to show instead of the heading's raw markdown line
    // (finding `support-18`).
    let mut headings: Vec<String> = Vec::new();
    // A line straight after a step that is neither a heading, a step nor
    // blank continues it (markdown's lazy continuation): dropped, a step
    // ended mid-sentence ("…; also", checkpoint C's J14). Code fences are
    // the plan's own example, never steps.
    let mut continues = false;
    let mut in_fence = false;
    for line in reply.lines() {
        let line = line.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            in_fence = !in_fence;
            continues = false;
            continue;
        }
        if in_fence {
            continue;
        }
        if line.is_empty() {
            continues = false;
        } else if let Some(rest) = heading(line) {
            continues = false;
            // A heading replaces an earlier one that gathered no items rather
            // than stacking on it: the later heading is the one in force.
            sections.retain(|s: &PlanSection| s.first_item < items.len());
            sections.push(PlanSection { label: rest.to_owned(), first_item: items.len() });
            headings.push(rest.to_owned());
        } else if let Some(rest) = list_item(line) {
            items.push(rest.to_owned());
            continues = true;
        } else if continues {
            if let Some(last) = items.last_mut() {
                last.push(' ');
                last.push_str(line);
            }
        }
    }
    // A trailing heading covers nothing at all.
    sections.retain(|s| s.first_item < items.len());
    if items.is_empty() {
        sections.clear();
        items = if headings.is_empty() {
            reply
                .split("\n\n")
                .map(|p| p.trim().replace('\n', " "))
                .filter(|p| !p.is_empty())
                .collect()
        } else {
            // A headings-only reply: the section labels are the only
            // structure it has, so they become the steps instead of each
            // heading's raw `## ` line being rendered as its own paragraph.
            headings
        };
    }
    items.retain(|s| !s.is_empty());
    (items, sections)
}

/// `## Step one` → `Step one`.
fn heading(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches('#');
    if rest.len() < line.len() && rest.starts_with(' ') {
        Some(rest.trim())
    } else {
        None
    }
}

/// `- do it`, `* do it`, `1. do it`, `1) do it` → `do it`.
fn list_item(line: &str) -> Option<&str> {
    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = line.strip_prefix(marker) {
            return Some(rest.trim());
        }
    }
    let digits: String = line.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let rest = &line[digits.len()..];
    for marker in [". ", ") "] {
        if let Some(rest) = rest.strip_prefix(marker) {
            return Some(rest.trim());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headings_become_sections_and_list_items_become_the_numbered_steps() {
        let reply = "## Read the code\nsome prose\n\n1. Change the validator\n2) Run the tests\n\n## Prove it\n- Update the docs";
        let (items, sections) = steps(reply);
        assert_eq!(items, vec!["Change the validator", "Run the tests", "Update the docs"]);
        assert_eq!(
            sections,
            vec![
                PlanSection { label: "Read the code".into(), first_item: 0 },
                PlanSection { label: "Prove it".into(), first_item: 2 },
            ]
        );
    }

    #[test]
    fn a_step_that_wraps_onto_the_next_line_keeps_its_words_and_fences_are_not_steps() {
        let reply = "1. **Verify**: run `pytest` and confirm all three tests pass; also\n   check the README still builds.\n2. Create `src/greet.py`:\n   ```python\n   - not a step\n   ```\n\nA closing note.";
        let (items, _) = steps(reply);
        assert_eq!(
            items,
            vec![
                "**Verify**: run `pytest` and confirm all three tests pass; also check the README still builds.".to_owned(),
                "Create `src/greet.py`:".to_owned(),
            ]
        );
    }

    #[test]
    fn a_heading_with_nothing_under_it_is_dropped() {
        let (items, sections) = steps("## Read the code\n## Change it\n- do the thing\n## Later");
        assert_eq!(items, vec!["do the thing"]);
        assert_eq!(sections, vec![PlanSection { label: "Change it".into(), first_item: 0 }]);
    }

    #[test]
    fn a_plan_with_no_structure_falls_back_to_paragraphs() {
        let reply = "**Plan:** Print `hello` to stdout.\n\nNo file was created.";
        let (items, sections) = steps(reply);
        assert_eq!(items, vec!["**Plan:** Print `hello` to stdout.", "No file was created."]);
        assert!(sections.is_empty());
    }

    #[test]
    fn a_hash_with_no_space_is_not_a_heading() {
        assert_eq!(steps("#tag only").0, vec!["#tag only"]);
    }

    /// **support-18 / A-MECH-22.** A headings-only reply has no list items at
    /// all, so every heading is itemless and `sections` ends up empty too —
    /// the old paragraph-split fallback then rendered each heading's raw
    /// `## ` line as a numbered step. The clean labels are used instead.
    #[test]
    fn an_all_headings_reply_uses_the_labels_not_the_raw_markdown_lines() {
        let reply = "## Read the code\n\n## Prove it\n\n## Ship it";
        let (items, sections) = steps(reply);
        assert_eq!(items, vec!["Read the code", "Prove it", "Ship it"]);
        assert!(sections.is_empty(), "an itemless heading is not a section");
    }
}
