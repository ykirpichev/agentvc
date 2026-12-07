//! The description `stack submit` writes into each PR.
//!
//! Two parts are kept up to date between markers, so text a person writes
//! outside them stays:
//!
//! - the summary ([`SUMMARY_BEGIN`] .. [`SUMMARY_END`]): what changed and
//!   why, from the agent's own report when an agent did the work (its
//!   commits carry an `Agent: agN` line), else from the commit messages;
//!   what was asked; the files touched with their line counts; the checks
//!   the agent ran; and the distinct commit subjects.
//! - the stack list ([`crate::stack::STACK_BEGIN`] ..), which keeps PRs of
//!   the stack that already merged, marked merged, so a PR still links
//!   back to the ones below it after they land.

use std::collections::HashSet;

use crate::agent::{Agent, CheckResult};

pub const SUMMARY_BEGIN: &str = "<!-- agentvc:summary:begin -->";
pub const SUMMARY_END: &str = "<!-- agentvc:summary:end -->";

/// Longest report kept for the last turn, and for each earlier one.
const REPORT_MAX: usize = 6000;
const EARLIER_MAX: usize = 1500;
const ASKED_MAX: usize = 600;
/// Files listed before "and N more".
const FILES_MAX: usize = 30;

/// One commit of the branch.
#[derive(Clone, Debug, Default)]
pub struct CommitText {
    pub subject: String,
    /// The message after the subject, trailers like `Agent: agN` removed.
    pub body: String,
}

impl CommitText {
    pub fn parse(message: &str) -> (CommitText, Vec<String>) {
        let mut lines = message.lines();
        let subject = lines.next().unwrap_or_default().trim().to_string();
        let mut agents = Vec::new();
        let mut body = Vec::new();
        for l in lines {
            if let Some(id) = l.trim().strip_prefix("Agent: ") {
                let id = id.trim();
                if id.starts_with("ag") && id[2..].chars().all(|c| c.is_ascii_digit()) {
                    agents.push(id.to_string());
                    continue;
                }
            }
            body.push(l);
        }
        let mut body = body.join("\n").trim().to_string();
        // A last paragraph of trailers (`Co-Authored-By: ...`) is not prose.
        let (rest, last) = match body.rfind("\n\n") {
            Some(i) => (&body[..i], &body[i + 2..]),
            None => ("", body.as_str()),
        };
        if !last.is_empty() && last.lines().all(is_trailer) {
            body = rest.trim().to_string();
        }
        (CommitText { subject, body }, agents)
    }
}

fn is_trailer(line: &str) -> bool {
    match line.split_once(": ") {
        Some((k, v)) => {
            !k.is_empty()
                && !v.trim().is_empty()
                && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                && k.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        }
        None => false,
    }
}

/// One changed file: `insertions`/`deletions` are `None` for a binary file.
#[derive(Clone, Debug)]
pub struct FileStat {
    pub path: String,
    pub insertions: Option<usize>,
    pub deletions: Option<usize>,
}

/// `git diff --numstat` output.
pub fn parse_numstat(out: &str) -> Vec<FileStat> {
    out.lines()
        .filter_map(|l| {
            let mut f = l.splitn(3, '\t');
            let a = f.next()?;
            let d = f.next()?;
            let p = f.next()?;
            Some(FileStat {
                path: p.to_string(),
                insertions: a.parse().ok(),
                deletions: d.parse().ok(),
            })
        })
        .collect()
}

/// One prompt to the agent and the report it ended that turn with.
#[derive(Clone, Debug, Default)]
pub struct Turn {
    pub asked: String,
    pub report: Option<String>,
}

/// What an agent was asked and answered, turn by turn.
pub fn turns_of(a: &Agent) -> Vec<Turn> {
    let mut turns = vec![Turn {
        asked: a.prompt.trim().to_string(),
        report: None,
    }];
    for m in &a.messages {
        let text = m.text.trim();
        if text.is_empty() {
            continue;
        }
        if m.from == "you" {
            // The first prompt is sometimes in the conversation too.
            if turns.len() == 1 && turns[0].report.is_none() && turns[0].asked == text {
                continue;
            }
            turns.push(Turn {
                asked: text.to_string(),
                report: None,
            });
        } else if m.from == "agent" {
            // The last thing it said in a turn is its report.
            turns.last_mut().expect("one turn").report = Some(text.to_string());
        }
    }
    turns
}

/// Everything the summary is made of.
#[derive(Clone, Debug, Default)]
pub struct Input {
    pub commits: Vec<CommitText>,
    pub files: Vec<FileStat>,
    /// Agents whose work is on the branch, oldest first, with their turns.
    pub agents: Vec<(Agent, Vec<Turn>)>,
}

/// The summary section, markers included.
pub fn render(input: &Input) -> String {
    format!(
        "{SUMMARY_BEGIN}\n<!-- Written by agentvc on each `stack submit`; text outside these markers is kept. -->\n{}\n{SUMMARY_END}",
        render_text(input)
    )
}

/// The summary agentvc writes by itself (no agent): the text of the
/// section, without its markers.
pub fn render_text(input: &Input) -> String {
    let mut s = String::new();
    // Turns of agents that did the work, in order.
    let turns: Vec<&Turn> = input.agents.iter().flat_map(|(_, t)| t.iter()).collect();
    let reported: Vec<&Turn> = turns
        .iter()
        .copied()
        .filter(|t| t.report.is_some())
        .collect();

    s += "## Summary\n\n";
    if let Some(last) = reported.last() {
        s += &clip(
            &unwrap(last.report.as_deref().unwrap_or_default()),
            REPORT_MAX,
        );
        s += "\n";
    } else {
        let mut seen = HashSet::new();
        let bodies: Vec<&str> = input
            .commits
            .iter()
            .map(|c| c.body.as_str())
            .filter(|b| !b.is_empty() && seen.insert(b.to_string()))
            .collect();
        if bodies.is_empty() {
            for sub in distinct_subjects(&input.commits) {
                s += &format!("- {sub}\n");
            }
        } else {
            s += &clip(&unwrap(&bodies.join("\n\n")), REPORT_MAX);
            s += "\n";
        }
    }

    if !turns.is_empty() {
        let mut seen = HashSet::new();
        let asked: Vec<&str> = turns
            .iter()
            .map(|t| t.asked.as_str())
            .filter(|a| !a.is_empty() && seen.insert(a.to_string()))
            .collect();
        if !asked.is_empty() {
            s += "\n## Asked\n\n";
            for a in asked {
                s += &quote(&clip(&unwrap(a), ASKED_MAX));
                s += "\n";
            }
        }
    }

    if reported.len() > 1 {
        s += &format!(
            "\n<details><summary>Earlier turns ({})</summary>\n\n",
            reported.len() - 1
        );
        for t in &reported[..reported.len() - 1] {
            s += &quote(&clip(&unwrap(&t.asked), ASKED_MAX));
            s += "\n\n";
            s += &clip(
                &unwrap(t.report.as_deref().unwrap_or_default()),
                EARLIER_MAX,
            );
            s += "\n\n";
        }
        s += "</details>\n";
    }

    if !input.files.is_empty() {
        let ins: usize = input.files.iter().filter_map(|f| f.insertions).sum();
        let del: usize = input.files.iter().filter_map(|f| f.deletions).sum();
        let n = input.files.len();
        s += &format!(
            "\n## Changes\n\n{n} file{} changed, +{ins} −{del}\n\n",
            if n == 1 { "" } else { "s" }
        );
        for f in input.files.iter().take(FILES_MAX) {
            let counts = match (f.insertions, f.deletions) {
                (Some(a), Some(d)) => format!("+{a} −{d}"),
                _ => "binary".into(),
            };
            s += &format!("- `{}` {counts}\n", f.path.replace('`', "'"));
        }
        if n > FILES_MAX {
            s += &format!("- and {} more\n", n - FILES_MAX);
        }
    }

    let checks: Vec<&CheckResult> = input
        .agents
        .iter()
        .filter_map(|(a, _)| a.tests.as_ref())
        .collect();
    if !checks.is_empty() {
        s += "\n## Testing\n\n";
        for c in checks {
            s += &format!(
                "- {} `{}` {} ({})\n",
                if c.passed { "✅" } else { "❌" },
                c.command.replace('`', "'"),
                if c.passed { "passed" } else { "failed" },
                duration(c.duration_ms)
            );
        }
    }

    let subjects = distinct_subjects(&input.commits);
    if subjects.len() > 1 && !reported.is_empty() {
        s += "\n## Commits\n\n";
        for sub in subjects {
            s += &format!("- {sub}\n");
        }
    }
    s.trim_end().to_string()
}

/// `body` with its summary replaced by `section`. A body without one gets
/// it after the stack list when the rest is what older agentvc versions
/// wrote (only commit subjects or the one commit's message), and is left
/// alone otherwise: a person wrote it. A PR `created` just now always gets
/// one, above whatever else its body holds (a footer GitHub tooling added).
/// `None`: leave the body as it is.
pub fn with_summary(
    body: &str,
    section: &str,
    commits: &[CommitText],
    created: bool,
) -> Option<String> {
    if let (Some(a), Some(b)) = (body.find(SUMMARY_BEGIN), body.find(SUMMARY_END)) {
        if a < b {
            return Some(format!(
                "{}{section}{}",
                &body[..a],
                &body[b + SUMMARY_END.len()..]
            ));
        }
    }
    let (head, rest) = split_stack(body);
    let generated = generated_by_old_versions(rest, commits);
    if !generated && !created {
        return None;
    }
    if !generated {
        return Some(
            format!("{}\n\n{section}\n\n{}", head.trim_end(), rest.trim_start())
                .trim_start()
                .to_string(),
        );
    }
    Some(if head.is_empty() {
        section.to_string()
    } else {
        format!("{}\n\n{section}", head.trim_end())
    })
}

/// The stack section (with whatever is before it) and the rest.
fn split_stack(body: &str) -> (&str, &str) {
    use crate::stack::STACK_END;
    match body.find(STACK_END) {
        Some(i) => body.split_at(i + STACK_END.len()),
        None => ("", body),
    }
}

fn generated_by_old_versions(rest: &str, commits: &[CommitText]) -> bool {
    let rest = rest.trim();
    if rest.is_empty() {
        return true;
    }
    let subjects: HashSet<&str> = commits.iter().map(|c| c.subject.as_str()).collect();
    let bullets = rest.lines().filter(|l| !l.trim().is_empty()).all(|l| {
        l.strip_prefix("- ")
            .is_some_and(|s| subjects.contains(s.trim()))
    });
    bullets || commits.iter().any(|c| !c.body.is_empty() && c.body == rest)
}

/// One entry of a stack list in a PR body: `- #N \`branch\``.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub number: u64,
    pub branch: String,
    pub merged: bool,
}

/// The PRs a body's stack list names, in order.
pub fn listed_in(body: &str) -> Vec<Listed> {
    use crate::stack::{STACK_BEGIN, STACK_END};
    let (Some(a), Some(b)) = (body.find(STACK_BEGIN), body.find(STACK_END)) else {
        return Vec::new();
    };
    if a > b {
        return Vec::new();
    }
    let mut out = Vec::new();
    for l in body[a..b].lines() {
        let l = l.trim_start();
        let Some(l) = l.strip_prefix("- ") else {
            continue;
        };
        let Some(i) = l.find('#') else { continue };
        let digits: String = l[i + 1..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        let Ok(number) = digits.parse::<u64>() else {
            continue;
        };
        let after = &l[i + 1 + digits.len()..];
        let branch = after
            .split('`')
            .nth(1)
            .map(str::to_string)
            .unwrap_or_default();
        out.push(Listed {
            number,
            branch,
            merged: after.contains("merged"),
        });
    }
    out
}

/// `text` with hard-wrapped lines joined. GitHub renders every newline in
/// a PR body as a line break, so a commit message or report wrapped at 72
/// columns breaks mid-sentence there. Lines of one paragraph or one list
/// item become one line; blank lines, headings, list items, quotes,
/// tables, HTML, rules, code (fenced or indented) and explicit breaks (two
/// trailing spaces or `\`) stay as they are.
pub fn unwrap(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    // Whether the last line out is prose that a next line may continue,
    // and the column its text starts at (2 for `- item`).
    let mut open: Option<usize> = None;
    let mut fence: Option<&str> = None;
    for line in text.lines() {
        let t = line.trim_start();
        let indent = line.len() - t.len();
        if let Some(f) = fence {
            if t.starts_with(f) && indent < 4 {
                fence = None;
            }
            out.push(line.to_string());
            continue;
        }
        if t.is_empty() {
            open = None;
            out.push(String::new());
            continue;
        }
        let fence_mark = ["```", "~~~"].into_iter().find(|f| t.starts_with(f));
        let block = fence_mark.is_some()
            || is_heading(t)
            || t.starts_with('>')
            || t.starts_with('|')
            || is_html(t)
            || is_rule(t)
            || list_marker(t).is_some();
        if let (Some(col), false) = (open, block) {
            // Deeper than the text it would continue: indented code.
            if indent < col + 4 {
                let last = out.last_mut().expect("an open line");
                last.push(' ');
                last.push_str(t.trim_end());
                if hard_break(line) {
                    open = None;
                }
                continue;
            }
        }
        if let Some(f) = fence_mark {
            fence = Some(f);
            open = None;
            out.push(line.to_string());
            continue;
        }
        open = if hard_break(line) || (block && list_marker(t).is_none()) {
            None
        } else if open.is_none() && indent >= 4 {
            // Indented code after a blank line or a block.
            None
        } else {
            Some(indent + list_marker(t).unwrap_or(0))
        };
        out.push(if open.is_some() {
            line.trim_end().to_string()
        } else {
            line.to_string()
        });
    }
    out.join("\n")
}

/// The width of a list marker that starts `t` (`- `, `* `, `+ `, `1. `,
/// `2) `), with its space.
fn list_marker(t: &str) -> Option<usize> {
    if ["- ", "* ", "+ "].iter().any(|m| t.starts_with(m)) {
        return Some(2);
    }
    let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
    let rest = &t[digits..];
    (digits > 0 && digits < 10 && (rest.starts_with(". ") || rest.starts_with(") ")))
        .then_some(digits + 2)
}

fn is_heading(t: &str) -> bool {
    let n = t.chars().take_while(|c| *c == '#').count();
    (1..=6).contains(&n) && t[n..].chars().next().is_none_or(char::is_whitespace)
}

/// `<details>`, `</sub>`, `<!-- ... -->`; not `<2>` or `<= 5`.
fn is_html(t: &str) -> bool {
    let mut c = t.chars();
    c.next() == Some('<')
        && c.next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '/' || c == '!')
}

fn is_rule(t: &str) -> bool {
    let t: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    t.len() >= 3
        && ["-", "*", "_"]
            .iter()
            .any(|c| t.chars().all(|x| x.to_string() == *c))
}

fn hard_break(line: &str) -> bool {
    line.ends_with("  ") || line.ends_with('\\')
}

fn distinct_subjects(commits: &[CommitText]) -> Vec<&str> {
    let mut seen = HashSet::new();
    commits
        .iter()
        .map(|c| c.subject.as_str())
        .filter(|s| !s.is_empty() && seen.insert(*s))
        .collect()
}

fn quote(text: &str) -> String {
    text.lines()
        .map(|l| {
            if l.is_empty() {
                ">".into()
            } else {
                format!("> {l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `text` cut to about `max` bytes at a line (or char) boundary.
fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = &text[..end];
    let cut = match cut.rfind('\n') {
        Some(i) if i > max / 2 => &cut[..i],
        _ => cut,
    };
    format!("{}\n\n…", cut.trim_end())
}

fn duration(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    if s >= 60 {
        format!("{}m {}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(m: &str) -> CommitText {
        CommitText::parse(m).0
    }

    #[test]
    fn trailers_name_the_agent_and_leave_the_body() {
        let (c, ids) = CommitText::parse("Speed up\n\nWhy it was slow.\n\nAgent: ag12\n");
        assert_eq!(c.subject, "Speed up");
        assert_eq!(c.body, "Why it was slow.");
        assert_eq!(ids, vec!["ag12"]);
        let (c, _) = CommitText::parse(
            "Fix\n\nWhy.\n\nCo-Authored-By: A <a@b>\nClaude-Session: https://x/y",
        );
        assert_eq!(c.body, "Why.");
    }

    #[test]
    fn repeated_commits_are_listed_once() {
        let m = "how is it compared to triton?\n\nhow is it compared to triton?\n\nAgent: ag3";
        let input = Input {
            commits: vec![commit(m), commit(m), commit(m)],
            ..Default::default()
        };
        let s = render(&input);
        assert_eq!(s.matches("how is it compared to triton?").count(), 1, "{s}");
    }

    #[test]
    fn an_agents_report_leads_with_asks_files_and_checks() {
        let json = serde_json::json!({
            "id": "ag3", "title": "t", "prompt": "Make it faster", "workspace": "w",
            "workspace_name": "w",
            "start": {"branch": "main", "commit": "x", "trunk": true},
            "mode": "new", "branch": "b", "worktree": "/x", "runner": "claude",
            "machine": "m", "state": "landed", "created_at": 0, "updated_at": 0,
            "tests": {"command": "cargo test", "exit_code": 0, "passed": true, "tail": [], "duration_ms": 83000},
            "messages": [
                {"from": "agent", "text": "Tiled the kernel: 1.8x faster.", "at": 1},
                {"from": "you", "text": "Compare with triton", "at": 2},
                {"from": "agent", "text": "Looking.", "at": 3},
                {"from": "agent", "text": "## Result\n\nWithin 5% of triton.", "at": 4}
            ]
        });
        let a: Agent = serde_json::from_value(json).unwrap();
        let turns = turns_of(&a);
        assert_eq!(turns.len(), 2);
        let input = Input {
            commits: vec![
                commit("Make it faster\n\nAgent: ag3"),
                commit("Compare\n\nAgent: ag3"),
            ],
            files: parse_numstat("10\t2\tsrc/k.py\n-\t-\timg.png\n"),
            agents: vec![(a, turns)],
        };
        let s = render(&input);
        let summary = s.find("Within 5% of triton.").unwrap();
        assert!(summary < s.find("## Asked").unwrap(), "{s}");
        assert!(s.contains("> Make it faster\n> Compare with triton"), "{s}");
        assert!(s.contains("Earlier turns (1)"), "{s}");
        assert!(s.contains("Tiled the kernel"), "{s}");
        assert!(s.contains("2 files changed, +10 −2"), "{s}");
        assert!(s.contains("- `img.png` binary"), "{s}");
        assert!(s.contains("✅ `cargo test` passed (1m 23s)"), "{s}");
        assert!(
            s.contains("## Commits\n\n- Make it faster\n- Compare\n"),
            "{s}"
        );
        assert!(!s.contains("Looking."), "{s}");
    }

    #[test]
    fn summaries_replace_their_own_and_old_generated_text_only() {
        let commits = vec![commit("A\n\nwhy"), commit("B")];
        let stack = format!(
            "{}\nlist\n{}",
            crate::stack::STACK_BEGIN,
            crate::stack::STACK_END
        );
        let old = format!("{stack}\n\n- A\n- B\n");
        let new = with_summary(&old, "SUM", &commits, false).unwrap();
        assert_eq!(new, format!("{stack}\n\nSUM"));
        let again = with_summary(
            &format!("{stack}\n\n{SUMMARY_BEGIN}x{SUMMARY_END}\n\nmine"),
            "SUM",
            &commits,
            false,
        )
        .unwrap();
        assert_eq!(again, format!("{stack}\n\nSUM\n\nmine"));
        assert!(
            with_summary(&format!("{stack}\n\nWritten by me"), "SUM", &commits, false).is_none()
        );
        let footer = with_summary(&format!("{stack}\n\n---\nfooter"), "SUM", &commits, true);
        assert_eq!(footer.unwrap(), format!("{stack}\n\nSUM\n\n---\nfooter"));
    }

    #[test]
    fn hard_wrapped_text_is_unwrapped() {
        let wrapped = "No behavior change: the policy is the same.\nB200 A/B: 23/23 PASS.\n\n- Drop dead code: the legacy split-K <2>/<4>/<8> versions (pick_split_G only\n  ever returned 1 or 16), unused helpers\n  and fallbacks.\n- Fold MIN_BLOCKS into constants; rename\nfoo to bar.\n  - nested item\n    wrapped\n\n## Testing\n\nRan it:\n\n    cargo test\n    cargo clippy\n\n```\nkeep\nthis\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n> quoted\n> lines\n\nhard  \nbreak\n1. one\n   more\n2) two";
        let want = "No behavior change: the policy is the same. B200 A/B: 23/23 PASS.\n\n- Drop dead code: the legacy split-K <2>/<4>/<8> versions (pick_split_G only ever returned 1 or 16), unused helpers and fallbacks.\n- Fold MIN_BLOCKS into constants; rename foo to bar.\n  - nested item wrapped\n\n## Testing\n\nRan it:\n\n    cargo test\n    cargo clippy\n\n```\nkeep\nthis\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n> quoted\n> lines\n\nhard  \nbreak\n1. one more\n2) two";
        assert_eq!(unwrap(wrapped), want);
        assert_eq!(unwrap(want), want, "unwrapping twice changes nothing");
        assert_eq!(
            unwrap("Text\n<details><summary>x</summary>\n#12 is fixed\n# Title"),
            "Text\n<details><summary>x</summary>\n#12 is fixed\n# Title"
        );
    }

    #[test]
    fn plain_summaries_are_unwrapped_with_one_heading_level() {
        let input = Input {
            commits: vec![commit(
                "Trim kernel\n\nNo behavior change: same kernels.\nB200 A/B: equal.\n\n- Drop dead code (pick_split_G only\n  ever returned 1 or 16).",
            )],
            files: parse_numstat("10\t2\tsrc/k.cu\n"),
            agents: vec![],
        };
        let s = render_text(&input);
        assert!(
            s.starts_with("## Summary\n\nNo behavior change: same kernels. B200 A/B: equal.\n\n- Drop dead code (pick_split_G only ever returned 1 or 16).\n"),
            "{s}"
        );
        assert!(s.contains("\n## Changes\n"), "{s}");
        assert!(!s.contains("###"), "{s}");
    }

    #[test]
    fn stack_lists_are_read_back() {
        let body = format!(
            "{}\n**Stack**\n\n- ✓ #3 `low` merged\n- #4 `mid`\n  - #5 `top` 👈 this PR\n\nOn `main`.\n{}",
            crate::stack::STACK_BEGIN,
            crate::stack::STACK_END
        );
        let l = listed_in(&body);
        assert_eq!(
            l.iter()
                .map(|x| (x.number, x.branch.as_str(), x.merged))
                .collect::<Vec<_>>(),
            vec![(3, "low", true), (4, "mid", false), (5, "top", false)]
        );
    }
}
