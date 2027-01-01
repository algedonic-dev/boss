//! The platform document bundle — what an agent profile is told, read
//! from `infra/platform/documents/<profile>-rules.md` in the checkout
//! the verb stands in.
//!
//! WHY THIS EXISTS (design c87fb59b car 2, backlog 39d0b528). Until
//! 2026-09-18 the rules a builder was briefed with lived in a
//! scratchpad file under /tmp — `builders/RULES.md` — pasted into every
//! prompt by hand: unversioned, untested, one pod restart from gone,
//! and edited in place without a diff anyone reviewed. The rules are
//! per PROFILE, not per step (a `builder` is briefed the same way on a
//! backlog-item's `build` and a user-feedback's), so the document is
//! keyed by the profile the step's `agent` block declares (car 1,
//! `agent_spec`), and it rides the tree like every other platform
//! bundle. `boss brief` prints it after the packet and the invariants;
//! `boss dispatch` prints the same as the last part of the prompt.
//!
//! READ FROM THE CHECKOUT, NOT COMPILED IN. The invariants beside it
//! are derived from the files in the worktree the verb stands in
//! (`brief::invariants`), and the document follows the same rule: a
//! builder dispatched from a worktree reads the rules of the tree it
//! builds, and an edit here is live at the next dispatch with no seed
//! and no deploy. `include_str!` would have pinned the rules to
//! whichever tree the binary was built from, which on the pod is not
//! always the tree being briefed. The README in the directory says why
//! it is a directory and not a registry row.

use anyhow::{Context, Result};
use std::path::Path;

/// Repo-relative home of the bundle.
pub(crate) const DIR: &str = "infra/platform/documents";

/// The profile a step is briefed under when it declares none. Two
/// profiles have a document today — `builder` and `analyst`, the two
/// settings the platform bundle declares (8d32cc88) — and a step
/// declaring any other gets a one-line note naming the file that
/// would serve it, which is what every analyst dispatch got until
/// then. The test below reads that roster off the bundle, so the
/// count in this sentence is not a third copy of it.
pub(crate) const DEFAULT_PROFILE: &str = "builder";

/// The repo-relative path of a profile's rules document.
pub(crate) fn path_for(profile: &str) -> String {
    format!("{DIR}/{profile}-rules.md")
}

/// One key of a document's front-matter block, or `None` when the
/// file carries no block or the block does not name that key.
pub(crate) fn front_matter(doc: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}:");
    let mut lines = doc.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    lines
        .take_while(|l| l.trim() != "---")
        .find_map(|l| l.trim().strip_prefix(prefix.as_str()))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// The `profile:` a document's front-matter names, or `None` when the
/// file carries no front-matter block.
pub(crate) fn profile_of(doc: &str) -> Option<String> {
    front_matter(doc, "profile")
}

/// The LANE a document declares — which invariants the profile it
/// serves can actually act on (backlog c8faa7f3, 2026-09-19).
///
/// The invariants half of a brief was one set for everybody: the gate's
/// phase list, its uid and gid, fixture paths, the base check, the
/// probe-time rule — about forty lines, all of them about shipping a
/// car. The page-march pilot's first analyst dispatch (run d5e0f287)
/// measured what that costs the OTHER profile: an analyst ships no car,
/// enters no gate and pushes nothing, so not one of those lines was
/// actionable, and they crowded out what was.
///
/// The lane is declared HERE, in the front-matter beside the rules it
/// goes with, because a profile's rules and the invariants it is
/// briefed with are one editorial decision — and adding a profile stays
/// what the README says it is: dropping one file in.
pub(crate) fn lane_of(doc: &str) -> Option<String> {
    front_matter(doc, "lane")
}

/// The lane a brief renders under when no document declares one: the
/// lane that ships a car, which is what every brief carried before
/// c8faa7f3. A profile with no document — or a document with no `lane:`
/// line — is briefed exactly as it was.
pub(crate) const DEFAULT_LANE: &str = "car";

/// The lane for `profile`, read from its document in `repo`.
///
/// A lane no invariant is filed under is REFUSED, naming the file and
/// the lanes there are: rendered instead, it would print an empty
/// invariants section under a confident header — a brief that says
/// nothing where it used to say forty lines, and says it silently.
pub(crate) fn lane(repo: &Path, profile: &str) -> Result<String> {
    let declared = read(repo, profile)?
        .as_deref()
        .and_then(lane_of)
        .unwrap_or_else(|| DEFAULT_LANE.to_string());
    if !crate::brief::LANES.contains(&declared.as_str()) {
        anyhow::bail!(
            "{} declares lane `{declared}`, which no invariant is filed under; the lanes \
             are {:?}",
            path_for(profile),
            crate::brief::LANES
        );
    }
    Ok(declared)
}

/// The document without its front-matter block — what a reader is
/// shown.
pub(crate) fn body(doc: &str) -> String {
    let mut lines = doc.lines();
    if lines.next().map(str::trim) != Some("---") {
        return doc.to_string();
    }
    let rest: Vec<&str> = lines.skip_while(|l| l.trim() != "---").skip(1).collect();
    let mut out = rest.join("\n");
    out.push('\n');
    out.trim_start_matches('\n').to_string()
}

/// A profile's document, read from `repo`: `Ok(None)` when no file
/// serves that profile, `Err` when the file exists but does not name
/// the profile it is filed under — a document under the wrong name
/// is worse than none.
pub(crate) fn read(repo: &Path, profile: &str) -> Result<Option<String>> {
    let rel = path_for(profile);
    let path = repo.join(&rel);
    if !path.is_file() {
        return Ok(None);
    }
    let doc = std::fs::read_to_string(&path).with_context(|| format!("reading {rel}"))?;
    match profile_of(&doc) {
        Some(p) if p == profile => Ok(Some(doc)),
        Some(p) => {
            anyhow::bail!("{rel} is filed for profile `{profile}` but its front-matter names `{p}`")
        }
        None => anyhow::bail!("{rel} has no front-matter naming its profile"),
    }
}

/// How a rules document QUOTES an invariant instead of restating it:
/// `{{invariant:<name>}}` on a line of its own, expanded by `expand`
/// into that invariant's own lines (backlog 395d24ad, 2026-09-19).
///
/// THE CASE. The base-check advice lived twice — the `base check`
/// invariant in `brief.rs`, and rule 1 of the builder document, which
/// taught the same check in different words. Both said the tip-to-tip
/// `diff`, and both were corrected on the SAME DAY by two different
/// builders in two separate cars (8d054cb2 for the document, 9843aeb9
/// for the invariant), hours apart; the second only learned the first
/// existed while reading for its pin. Each car left a pin correctly
/// scoped to its own copy, which stops each copy drifting alone and
/// does nothing about them drifting APART — two pins that cannot see
/// each other. CLAUDE.md 9a is explicit that a pin is a holding
/// action and the collapse is the destination, and advice carries no
/// information in its second copy, so the document now quotes the
/// door rather than restating it.
pub(crate) const OPEN: &str = "{{invariant:";
pub(crate) const CLOSE: &str = "}}";

/// Every `{{invariant:<name>}}` in `body` replaced by that
/// invariant's block (`brief::block`: its lines, then where any value
/// was read from a file other than its authority), indented four
/// spaces as the brief indents them.
///
/// A name no invariant carries is REFUSED, naming the names there
/// are: rendered through, it would hand a builder a literal
/// placeholder under a confident header — the silence class, and the
/// one way a collapse can be worse than the duplication it replaced.
pub(crate) fn expand(body: &str, invariants: &[crate::brief::Invariant]) -> Result<String> {
    let mut out = String::new();
    let mut rest = body;
    while let Some(at) = rest.find(OPEN) {
        out.push_str(&rest[..at]);
        let tail = &rest[at + OPEN.len()..];
        let Some(end) = tail.find(CLOSE) else {
            anyhow::bail!("unterminated {OPEN} in a rules document: no {CLOSE} closes it");
        };
        let name = tail[..end].trim();
        let Some(inv) = invariants.iter().find(|i| i.name == name) else {
            anyhow::bail!(
                "a rules document quotes the invariant `{name}`, which this tree does not \
                 carry; the invariants are {:?}",
                invariants.iter().map(|i| i.name).collect::<Vec<_>>()
            );
        };
        // The invariant's whole block, attribution included — the
        // same lines the invariants section prints (a7469d74).
        for line in crate::brief::block(inv) {
            out.push_str(&format!("    {line}\n"));
        }
        // The lines each carry their own newline, so the one that
        // ended the placeholder's line would open a blank one.
        rest = tail[end + CLOSE.len()..]
            .strip_prefix('\n')
            .unwrap_or(&tail[end + CLOSE.len()..]);
    }
    out.push_str(rest);
    Ok(out)
}

/// Where a rules document asks for the COMMIT TRAILER — on a line of
/// its own, filled by [`fill_trailer`] when the prompt is rendered
/// (backlog 89d1572c, 2026-09-23).
///
/// THE CASE. Rule 5 of the builder document spelled the trailer as a
/// literal naming one model and version, and every builder dispatched
/// on 2026-09-23 ran as a newer one — so each car's commit credited the
/// wrong model unless the operator overrode the rule in that prompt,
/// which several did, by hand, every time. That is the per-prompt
/// restatement the uid invariant was wrong in ten times (cc9ddc5d),
/// and a document is the wrong home for the fact in the first place:
/// the CLI rendering it cannot know which model will read it.
///
/// THE HONEST SOURCE is the session that dispatches. Its harness hands
/// it its own attribution lines (the `Co-Authored-By` and session
/// lines it is told to end commits with); nothing hands them to a
/// process it runs, so the session SUPPLIES them through
/// [`TRAILER_ENV`], and the prompt says that is where they came from.
/// Unsupplied, the prompt says THAT — and sends the builder to its own
/// harness's lines — rather than printing a literal that may be wrong.
/// The pin `no_rules_document_renders_a_model_name_the_cli_cannot_know`
/// refuses a model name anywhere in a rendered document.
pub(crate) const TRAILER: &str = "{{trailer}}";

/// The variable the dispatching session puts its own attribution lines
/// in, one trailer per line, for `boss brief` and `boss dispatch` to
/// fill [`TRAILER`] with.
pub(crate) const TRAILER_ENV: &str = "BOSS_COMMIT_TRAILER";

/// The trailer the shell running this verb supplied, unvalidated —
/// [`fill_trailer`] judges it. The one place the variable is read, so
/// both verbs that render a brief read it the same way.
pub(crate) fn supplied_trailer() -> Option<String> {
    std::env::var(TRAILER_ENV).ok()
}

/// A git trailer line: `Token: value`, the token letters, digits and
/// hyphens. Anything else in a supplied value is prose, and prose
/// would land as the last paragraph of every commit the builder makes.
fn is_trailer_line(line: &str) -> bool {
    line.split_once(": ").is_some_and(|(token, value)| {
        !token.is_empty()
            && token.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && !value.trim().is_empty()
    })
}

/// The lines [`TRAILER`] renders as: the supplied lines and where they
/// came from, or the sentence saying none was supplied. A blank value
/// is no value. A value holding a line that is not a trailer is
/// REFUSED, naming the line.
fn trailer_block(supplied: Option<&str>) -> Result<Vec<String>> {
    let lines: Vec<&str> = supplied
        .into_iter()
        .flat_map(str::lines)
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return Ok(vec![
            format!("No trailer was supplied to this prompt: {TRAILER_ENV} was unset where it was"),
            "rendered, and the CLI cannot know which model will run you, so none is printed here"
                .into(),
            "rather than one that may be wrong. End the message with the commit attribution lines"
                .into(),
            "YOUR session's harness gives you, copied exactly — never a model name typed from memory,"
                .into(),
            "from an old commit, or from this document.".into(),
        ]);
    }
    if let Some(bad) = lines.iter().find(|l| !is_trailer_line(l)) {
        anyhow::bail!(
            "{TRAILER_ENV} holds `{bad}`, which is not a trailer line (`Token: value`); it \
             carries the dispatching session's own attribution lines, one per line"
        );
    }
    let mut out: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    out.push(format!(
        "(the dispatching session's own attribution lines, supplied through {TRAILER_ENV} when"
    ));
    out.push(
        "this prompt was rendered; if your harness gives you different ones, use those and say so)"
            .into(),
    );
    Ok(out)
}

/// `body` with [`TRAILER`] replaced by [`trailer_block`], indented four
/// spaces as an invariant's quote is. A body that asks for no trailer
/// is returned as it is, whatever was supplied.
pub(crate) fn fill_trailer(body: &str, supplied: Option<&str>) -> Result<String> {
    if !body.contains(TRAILER) {
        return Ok(body.to_string());
    }
    let block: String = trailer_block(supplied)?
        .iter()
        .map(|l| format!("    {l}\n"))
        .collect();
    Ok(body
        .replace(&format!("{TRAILER}\n"), &block)
        .replace(TRAILER, block.trim_end()))
}

/// How a rules document declares WHEN A SPAN OF IT APPLIES (backlog
/// f99ef3bb, design cc50af09): `{{unless:<SECTION>}}…{{end}}` is printed
/// unless the same START prints `<SECTION>`, which states it already.
///
/// THE CASE. Rule 7 of the builder document explains a trust-boundary
/// car's `--hold` in about 1,300 bytes, and every START of such a car
/// also prints a TRUST BOUNDARY section with the exact `--hold` and the
/// same reasons; rule 1 and the REPAIR section repeat each other the same
/// way. The builder START stood 2,913 bytes under its bound (2026-12-11).
///
/// WHY ONLY "ANOTHER SECTION STATES IT". Nothing at dispatch knows which
/// files a car will touch, so a rule bound to web work or to a probe
/// predicate cannot be dropped safely: the run that needed it would not
/// know it existed. A span left to a section of the SAME START loses
/// nothing, and the pointer in its place says where it went. This is the
/// invariants' rule (car 77d08038) for prose.
pub(crate) const UNLESS: &str = "{{unless:";
pub(crate) const END: &str = "{{end}}";

/// The sections a span may be left to. [`crate::brief::render_for`]
/// records each one it prints; a name not here is refused, because no
/// renderer would ever record it.
pub(crate) const TRUST_BOUNDARY: &str = "TRUST BOUNDARY";
pub(crate) const REPAIR: &str = "REPAIR";
pub(crate) const STATING: [&str; 2] = [REPAIR, TRUST_BOUNDARY];

/// What stands where a span was.
fn left_to(section: &str) -> String {
    format!("[not repeated here: this START's {section} section states it]")
}

/// `body` with each [`UNLESS`] span printed, or replaced by its pointer
/// when `stated` names that section. An unknown section, an unclosed or
/// nested span and a stray [`END`] are REFUSED whatever is stated, so a
/// bad document fails on every brief and not only on the one that would
/// have lost a rule.
fn leave_stated(body: &str, stated: &std::collections::BTreeSet<&str>) -> Result<String> {
    let no_stray_end = |text: &str| -> Result<()> {
        anyhow::ensure!(
            !text.contains(END),
            "a stray {END} in a rules document: no {UNLESS} opens it"
        );
        Ok(())
    };
    let mut out = String::new();
    let mut rest = body;
    while let Some((before, tail)) = rest.split_once(UNLESS) {
        no_stray_end(before)?;
        out.push_str(before);
        let (section, tail) = tail
            .split_once(CLOSE)
            .with_context(|| format!("unterminated {UNLESS} in a rules document"))?;
        anyhow::ensure!(
            STATING.contains(&section),
            "a rules document leaves a span to the section `{section}`, which no brief \
             records as stating one; the sections are {STATING:?}"
        );
        let (span, after) = tail
            .split_once(END)
            .with_context(|| format!("no {END} closes {UNLESS}{section}{CLOSE}"))?;
        anyhow::ensure!(
            !span.contains(UNLESS),
            "{UNLESS}{section}{CLOSE} holds another {UNLESS}; spans do not nest"
        );
        if stated.contains(section) {
            out.push_str(&left_to(section));
        } else {
            out.push_str(span);
        }
        rest = after;
    }
    no_stray_end(rest)?;
    out.push_str(rest);
    Ok(out)
}

/// The rules section of a brief: the document's body under a header
/// that names the profile and the file, or the one line that says
/// which file would serve a profile that has none.
///
/// Takes the invariants the brief already derived rather than deriving
/// them again — one reading of `infra/gate.sh --roster` per brief, and
/// the rules a builder reads cannot quote a different set from the one
/// printed above them.
#[cfg(test)]
pub(crate) fn section(
    repo: &Path,
    profile: &str,
    invariants: &[crate::brief::Invariant],
    trailer: Option<&str>,
) -> Result<String> {
    Ok(match read(repo, profile)? {
        Some(doc) => format!(
            "== THE RULES — profile `{profile}`, from {} ==\n\n{}",
            path_for(profile),
            fill_trailer(
                &expand(&leave_stated(&body(&doc), &Default::default())?, invariants)?,
                trailer
            )?
        ),
        None => format!(
            "== THE RULES — profile `{profile}` has no document ==\n\n\
             No file serves this profile. One would live at {} with a front-matter \
             `profile: {profile}` line.\n",
            path_for(profile)
        ),
    })
}

/// Plan both sections together: a quoted body stays in the rules, while
/// the invariant inventory and later quotes point to that same START.
/// `stated` names the sections above that state a span of the rules. A
/// span left to one is dropped BEFORE the quotes are planned, so an
/// invariant quoted only there keeps its body in the inventory.
pub(crate) fn sections(
    repo: &Path,
    profile: &str,
    invariants: &[crate::brief::Invariant],
    lane: &str,
    trailer: Option<&str>,
    stated: &std::collections::BTreeSet<&str>,
) -> Result<(String, String)> {
    let Some(doc) = read(repo, profile)? else {
        return Ok((
            crate::brief::invariant_section(invariants, lane),
            format!(
                "== THE RULES — profile `{profile}` has no document ==\n\n\
                 No file serves this profile. One would live at {} with a front-matter \
                 `profile: {profile}` line.\n",
                path_for(profile)
            ),
        ));
    };
    let (quoted, expanded) = plan_rules(&leave_stated(&body(&doc), stated)?, invariants)?;
    Ok((
        crate::brief::invariant_section_with_references(invariants, lane, &quoted),
        format!(
            "== THE RULES — profile `{profile}`, from {} ==\n\n{}",
            path_for(profile),
            fill_trailer(&expanded, trailer)?
        ),
    ))
}

fn plan_rules(
    body: &str,
    invariants: &[crate::brief::Invariant],
) -> Result<(std::collections::BTreeSet<String>, String)> {
    let mut quoted = std::collections::BTreeSet::new();
    let mut out = String::new();
    let mut rest = body;
    while let Some(at) = rest.find(OPEN) {
        out.push_str(&rest[..at]);
        let tail = &rest[at + OPEN.len()..];
        let end = tail
            .find(CLOSE)
            .context("unterminated invariant quote in a rules document")?;
        let name = tail[..end].trim();
        // Reuse the existing quote validator and block formatter, including
        // foreign-source attribution, rather than copying their semantics.
        let block = expand(&format!("{OPEN}{name}{CLOSE}\n"), invariants)?;
        let inv = invariants
            .iter()
            .find(|inv| inv.name == name)
            .context("validated invariant disappeared")?;
        // Explicit quotes also serve reviewers whose step lane deliberately
        // includes car checks. Preserve that existing applicability override.
        if quoted.insert(name.to_string()) {
            let mark = match inv.grounding {
                crate::brief::Grounding::Written => format!(" {}", crate::brief::WRITTEN_MARK),
                crate::brief::Grounding::Derived(_) => String::new(),
            };
            out.push_str(&format!(
                "    invariant:{name} [{}{mark}]\n{block}",
                inv.authority
            ));
        } else {
            out.push_str(&format!(
                "    See invariant:{name} earlier in THE RULES; its body and sources are in this START.\n"
            ));
        }
        rest = tail[end + CLOSE.len()..]
            .strip_prefix('\n')
            .unwrap_or(&tail[end + CLOSE.len()..]);
    }
    out.push_str(rest);
    Ok((quoted, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn a_profile_start_prints_each_quoted_invariant_body_once() {
        let root = repo();
        let invs = crate::brief::invariants(&root).expect("invariants");
        for profile in [
            "builder",
            "reviewer",
            "tenant-builder",
            "tenant-reviewer",
            "analyst",
        ] {
            let doc = read(&root, profile).expect("profile").expect("document");
            let start =
                crate::brief::render_with(&root, None, None, profile, None, None, None, None)
                    .expect("profile brief");
            for inv in invs.iter().filter(|inv| doc.contains(&quote_of(inv.name))) {
                let block = crate::brief::block(inv)
                    .iter()
                    .map(|line| format!("    {line}\n"))
                    .collect::<String>();
                assert_eq!(
                    start.matches(&block).count(),
                    1,
                    "{profile}: {} duplicated or lost",
                    inv.name
                );
                assert!(
                    start.contains(&inv.authority),
                    "{} authority lost",
                    inv.name
                );
            }
            assert!(!start.contains(OPEN), "unresolved invariant quote");
        }
    }

    /// EVERY RULE STILL REACHES A START (design cc50af09's completeness
    /// test). For every document in the bundle and every set of sections
    /// a brief can print, the rules are the document with only the spans
    /// left to a PRINTED section replaced by their pointer: no byte
    /// outside a span moves, and with no such section every span is
    /// there. The expectation is built from the raw text here, not by the
    /// function under test.
    #[test]
    fn only_a_span_its_start_states_leaves_the_rules_and_every_other_byte_stays() {
        let mut spans_seen = std::collections::BTreeSet::new();
        for entry in std::fs::read_dir(repo().join(DIR)).expect("the bundle") {
            let path = entry.expect("an entry").path();
            if !path.to_string_lossy().ends_with("-rules.md") {
                continue;
            }
            let text = body(&std::fs::read_to_string(&path).expect("readable"));
            for stated in [
                vec![],
                vec![REPAIR],
                vec![TRUST_BOUNDARY],
                vec![REPAIR, TRUST_BOUNDARY],
            ] {
                let mut want = text.clone();
                for piece in text.split(UNLESS).skip(1) {
                    let (section, tail) = piece.split_once(CLOSE).unwrap();
                    let (span, _) = tail.split_once(END).unwrap();
                    let whole = format!("{UNLESS}{section}{CLOSE}{span}{END}");
                    assert_eq!(text.matches(&whole).count(), 1);
                    want = if stated.contains(&section) {
                        want.replace(&whole, &left_to(section))
                    } else {
                        want.replace(&whole, span)
                    };
                    spans_seen.insert(section.to_string());
                }
                let got = leave_stated(&text, &stated.iter().copied().collect()).unwrap();
                assert_eq!(got, want, "{} under {stated:?}", path.display());
            }
        }
        assert_eq!(
            spans_seen.into_iter().collect::<Vec<_>>(),
            STATING,
            "each declared section has a span left to it, so this test is not vacuous"
        );
    }

    /// THE SAVING, IN BYTES, through the planner every brief renders with
    /// (f99ef3bb): what a START of a marked packet, and of a repair, no
    /// longer prints twice.
    #[test]
    fn leaving_a_span_to_its_section_saves_the_bytes_it_repeated() {
        let root = repo();
        let invs = crate::brief::invariants(&root).expect("invariants");
        let rules = |stated: &[&str]| {
            let stated = stated.iter().copied().collect();
            sections(&root, "builder", &invs, "car", None, &stated).expect("the builder sections")
        };
        let (inventory, whole) = rules(&[]);
        for (stated, at_least) in [(TRUST_BOUNDARY, 1200), (REPAIR, 200)] {
            let (same, left) = rules(&[stated]);
            assert_eq!(same, inventory, "no invariant moved");
            let saved = whole.len().saturating_sub(left.len());
            assert!(saved >= at_least, "{stated} saves {saved} bytes");
            println!("{stated}: the builder rules are {saved} bytes smaller");
        }
    }

    #[test]
    fn a_malformed_span_is_refused_whatever_the_start_states() {
        for bad in [
            "{{unless:WEB}}x{{end}}",
            "{{unless:REPAIR}}x",
            "{{unless:REPAIR",
            "{{unless:REPAIR}}a{{unless:REPAIR}}b{{end}}c{{end}}",
            "x{{end}}",
            "{{unless:REPAIR}}x{{end}} y{{end}}",
        ] {
            for stated in [vec![], vec![REPAIR]] {
                let stated = stated.into_iter().collect();
                assert!(leave_stated(bad, &stated).is_err(), "{bad:?} {stated:?}");
            }
        }
    }

    #[test]
    fn builder_start_points_preflight_rules_to_the_rendered_body() {
        let root = repo();
        let start = crate::brief::render_with(&root, None, None, "builder", None, None, None, None)
            .expect("builder brief");
        let (_, rules) = start.split_once("== THE RULES").expect("rules section");
        let (preamble, _) = rules.split_once("\n0. ").expect("numbered rules");
        assert!(preamble.contains("\n    invariant:pre-flight ["));
        assert!(preamble.contains("infra/gate.sh --lint"));

        for (number, reference) in [
            ("4. ", "pre-flight invariant above rule 0"),
            ("9. ", "pre-flight door above rule 0"),
            ("16. ", "pre-flight invariant above rule 0"),
        ] {
            let rule = rules
                .lines()
                .find(|line| line.starts_with(number))
                .expect("pre-flight rule");
            assert!(rule.contains(reference), "{rule}");
        }

        for line in rules.lines() {
            assert!(
                !line.contains("carried below")
                    && !line.contains("under rule 4")
                    && !line.contains("quoted in rule 4"),
                "{line}"
            );
        }
    }

    #[test]
    fn a_section_plan_keeps_repeated_quotes_and_unquoted_bodies_in_the_same_start() {
        use crate::brief::{Grounding, Invariant, Reading};
        let invs = vec![
            Invariant {
                name: "quoted",
                authority: "authority.toml".into(),
                lines: vec!["required α bytes".into()],
                lanes: vec![crate::brief::LANE_CAR],
                grounding: Grounding::Derived(vec![Reading::read("second.toml", "α")]),
            },
            Invariant {
                name: "unquoted",
                authority: "written.rs".into(),
                lines: vec!["other required body".into()],
                lanes: vec![crate::brief::LANE_CAR],
                grounding: Grounding::Written,
            },
        ];
        let (names, rules) = plan_rules(
            "before\n{{invariant:quoted}}\nbetween\n{{invariant:quoted}}\nafter\n",
            &invs,
        )
        .expect("plan");
        let start = format!(
            "{}{}",
            crate::brief::invariant_section_with_references(&invs, crate::brief::LANE_CAR, &names),
            rules
        );
        assert_eq!(names.len(), 1);
        assert_eq!(start.matches("    required α bytes\n").count(), 1);
        assert_eq!(start.matches("    other required body\n").count(), 1);
        assert_eq!(start.matches("(α read from second.toml)").count(), 1);
        assert!(start.contains("invariant:quoted [authority.toml]"));
        assert!(start.contains("See invariant:quoted in THE RULES below"));
        assert!(start.contains("See invariant:quoted earlier in THE RULES"));
        for prose in ["before\n", "between\n", "after\n"] {
            assert!(start.contains(prose));
        }
        let (none, untouched) = plan_rules("no quotes\n", &invs).expect("unquoted rules");
        assert!(none.is_empty());
        assert_eq!(untouched, "no quotes\n");
        assert!(plan_rules("{{invariant:missing}}", &invs).is_err());
        assert!(plan_rules("{{invariant:quoted", &invs).is_err());
    }

    /// The repo this test's own crate lives in — three levels up from
    /// `crates/orchestrators/boss-cli`.
    fn repo() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .canonicalize()
            .expect("the workspace root is above this crate")
    }

    /// THE BUNDLE PIN: the builder document exists, is filed under the
    /// profile it names, and names the gate's own checks — the reason
    /// a builder is briefed with it at all. The check names are read
    /// from the gate the way the brief derives them, not retyped.
    #[test]
    fn the_builder_document_exists_and_names_the_gates_checks() {
        let doc = read(&repo(), "builder")
            .expect("readable")
            .expect("infra/platform/documents/builder-rules.md is authored");
        assert_eq!(profile_of(&doc).as_deref(), Some("builder"));
        let text = body(&doc);
        let gate = std::fs::read_to_string(repo().join("infra/gate.sh")).expect("infra/gate.sh");
        for phase in ["fmt", "clippy", "svelte-check"] {
            assert!(
                crate::brief::gate_phases(&gate).iter().any(|p| p == phase),
                "the gate runs {phase}"
            );
            assert!(text.contains(phase), "the builder rules name `{phase}`");
        }
        // The pre-flight door is NOT in this list: it is quoted from
        // CLAUDE.md §Doors rather than named here, and
        // `the_builder_document_quotes_the_preflight_door` reads it
        // out of the file that decides it (backlog 5d919334).
        for door in ["wt-cargo", "boss gate", "BOSS_AGENT_RUN"] {
            assert!(text.contains(door), "the builder rules name `{door}`");
        }
        assert!(
            !text.starts_with("---"),
            "the body is the document without its front-matter"
        );
    }

    /// The three sentences three builders left on backlog dafa4203
    /// (2026-09-19), each a gate a builder reddened or nearly did:
    ///
    /// - 1b847556's first gate went red because a lint-only car (no
    ///   Rust crate touched) changed what the boss-testing pins
    ///   observe — they drive `infra/lint/*.sh` on the real bundle —
    ///   and the builder read "the touched crates' whole suite" as
    ///   none. The directories the rule names are read back from the
    ///   pins themselves: each one must be a real directory that at
    ///   least one boss-testing test references, so the list cannot
    ///   name a directory nothing pins.
    /// - 1b52c278 squashed with `reset --soft origin/main` after
    ///   another session's fetch had moved that ref, and folded the
    ///   other train's landed work into its commit as a reversal —
    ///   caught only by the diff read before push.
    /// - 0f2ecbda's `scratchpad/commit-msg.txt` was overwritten by a
    ///   concurrent builder's: the scratchpad root is shared.
    #[test]
    fn the_builder_document_names_what_an_infra_only_car_must_still_run() {
        let doc = read(&repo(), "builder")
            .expect("readable")
            .expect("infra/platform/documents/builder-rules.md is authored");
        let text = body(&doc);
        assert!(
            text.contains("crates/core/boss-testing"),
            "the builder rules name the crate whose pins drive infra scripts"
        );
        let tests = repo().join("crates/core/boss-testing/tests");
        let pins: Vec<String> = std::fs::read_dir(&tests)
            .expect("boss-testing/tests")
            .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap_or_default())
            .collect();
        for dir in [
            "infra/lint/",
            "infra/forge/",
            "infra/ops/",
            "infra/dev/",
            "infra/platform/",
        ] {
            assert!(repo().join(dir).is_dir(), "{dir} is a directory");
            assert!(
                pins.iter().any(|t| t.contains(dir.trim_end_matches('/'))),
                "a boss-testing pin reads {dir}"
            );
            assert!(
                text.contains(dir),
                "the builder rules name {dir} as pinned by boss-testing"
            );
        }
        for phrase in [
            "wt-cargo test -p boss-testing --all-features",
            "reset --soft origin/main",
            "scratchpad/builders/<packet id>/",
        ] {
            assert!(text.contains(phrase), "the builder rules say `{phrase}`");
        }
    }

    /// EVERY PROFILE'S WORKING FILES LIVE IN THE RUN'S OWN DIRECTORY
    /// (backlog dd747b4c). Two page-audit runs dispatched together on
    /// 2026-09-24 wrote the same generic names at the shared scratchpad
    /// root, and one filed five backlog-items with the other's content.
    /// THE RUN names the directory (`dispatch::working_dir`); each
    /// document refers to it by the phrase that section carries, so the
    /// spelling lives once in code and every profile is held to it.
    #[test]
    fn every_document_sends_working_files_to_the_directory_the_run_names() {
        let dir = repo().join(DIR);
        for entry in std::fs::read_dir(&dir).expect("the documents directory") {
            let path = entry.expect("entry").path();
            if !path.to_string_lossy().ends_with("-rules.md") {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("readable");
            assert!(
                text.contains(crate::dispatch::WORKING_DIR_REFERENCE),
                "{} must send working files to `{}`",
                path.display(),
                crate::dispatch::WORKING_DIR_REFERENCE
            );
            assert!(
                text.contains("dd747b4c"),
                "{} says why a run needs its own directory",
                path.display()
            );
        }
    }

    /// THE ANALYST DOCUMENT — what the OTHER profile owes (backlog
    /// 8d32cc88, 2026-09-19). Eleven steps in the platform bundle
    /// declare `analyst` and every one of them was dispatched with the
    /// one-line note naming the file that would have served it; the
    /// page march is about to add two more at 47 packets of volume.
    /// An analyst ships no car, so the phrases pinned here are the
    /// ones its own failures are made of: the empty read that is a
    /// denied scope rather than data, the wholesale `metadata`
    /// replacement a step PUT performs, the gap list longer than the
    /// ids filed, and the context a sign-off reader sees instead of
    /// the work steps.
    #[test]
    fn the_analyst_document_says_what_evidence_and_refusal_mean() {
        let doc = read(&repo(), "analyst")
            .expect("readable")
            .expect("infra/platform/documents/analyst-rules.md is authored");
        assert_eq!(profile_of(&doc).as_deref(), Some("analyst"));
        let text = body(&doc);
        for phrase in [
            // The doors it writes through (each checked against the
            // CLI's own roster by the test below).
            "boss-api PUT /api/jobs/",
            "boss job file",
            // The lane a filing RECORDS, required of a backlog-item
            // (c5dc81a1) — a required flag whose door document does not
            // name it is a trap the analyst walks into once per filing.
            "--channel",
            // ...and what produced a finding (9b473d4a), for the same
            // reason: the refusal is the first the analyst would hear.
            "--source",
            // ...and the defect class a follow-up joins (f4b0ad41 rule
            // 2): its refusal, too, would be the first the analyst heard.
            "--defect-class",
            "boss job patch",
            // The evidence rules, in the words the incidents left.
            "total",
            // Was `wholesale`, the step PUT's old replace, until that PUT
            // stopped taking metadata (e39a9d2a): the hazard is now which
            // door keeps the keys a write leaves out.
            "keeps every key you leave out",
            "read it back",
            "control",
            "count",
            "Measure now",
            "sign_off_context",
            "context_md",
            "single quotes",
        ] {
            assert!(text.contains(phrase), "the analyst rules say `{phrase}`");
        }
        // NOT A FORK OF THE BUILDER'S (the packet's own instruction):
        // an analyst has no worktree, no branch and no gate, so the
        // builder's doors must not appear here at all. A document that
        // tells an analyst to run cargo has been copied, not written.
        for builders_only in ["wt-cargo", "git push", "--park-", "cargo clippy"] {
            assert!(
                !text.contains(builders_only),
                "the analyst rules carry the builder's `{builders_only}`"
            );
        }
        assert!(
            !text.starts_with("---"),
            "the body is the document without its front-matter"
        );
    }

    /// The doors the analyst document names are doors that EXIST: the
    /// `boss job` verbs it points at are variants of `JobAction`, and
    /// the jobs-API shim it invokes bare is the versioned one under
    /// infra/dev/. A rules document naming a verb nobody shipped sends
    /// the agent to build the path by hand, which is the class the
    /// doors list exists to close (CLAUDE.md, Doors).
    #[test]
    fn the_analyst_documents_doors_are_doors_that_exist() {
        let text = body(
            &read(&repo(), "analyst")
                .expect("readable")
                .expect("the analyst rules are authored"),
        );
        let cli = std::fs::read_to_string(repo().join("crates/orchestrators/boss-cli/src/main.rs"))
            .expect("the CLI's command roster");
        let actions = cli
            .split_once("enum JobAction")
            .expect("`boss job` groups its verbs in JobAction")
            .1;
        for (verb, variant) in [
            ("boss job file", "    File {"),
            ("boss job patch", "    Patch {"),
        ] {
            assert!(text.contains(verb), "the analyst rules name `{verb}`");
            assert!(actions.contains(variant), "`{verb}` is a JobAction variant");
        }
        assert!(
            repo().join("infra/dev/boss-api").is_file(),
            "the jobs-API shim the rules invoke is versioned in the tree"
        );
        assert!(text.contains("boss-api"), "the analyst rules name the shim");
    }

    /// THE VERB IS THE DOOR AND THE PUT IS THE FALLBACK (backlog
    /// d1c03a44, 2026-09-19). This document is read once per analyst
    /// dispatch and the page march is about to be ~94 of them, so a
    /// mechanics section that teaches the hand-built PUT is ~94
    /// opportunities for the three silent failures `boss step complete`
    /// exists to refuse: an undeclared name stored as an annotation, a
    /// wholesale `metadata` replace, and a 204 read as evidence.
    ///
    /// Pinned BY NAME: the verb, the file door its long fields need
    /// (`controls_md`, `needs_md`, `gaps_md` are whole documents), and
    /// that the verb named is a `StepAction` variant that ships. The
    /// raw PUT's hazards stay pinned by the test above — the fallback
    /// keeps them on the page, it does not delete them.
    #[test]
    fn the_analyst_document_names_the_generic_completion_verb() {
        let text = body(
            &read(&repo(), "analyst")
                .expect("readable")
                .expect("the analyst rules are authored"),
        );
        for phrase in ["boss step complete", "--field ", "--field-file"] {
            assert!(text.contains(phrase), "the analyst rules name `{phrase}`");
        }
        let steps =
            std::fs::read_to_string(repo().join("crates/orchestrators/boss-cli/src/steps.rs"))
                .expect("the step verbs' module");
        let actions = steps
            .split_once("enum StepAction")
            .expect("`boss step` groups its verbs in StepAction")
            .1;
        assert!(
            actions.contains("    Complete {"),
            "`boss step complete` is a StepAction variant"
        );
        // THE KEYS, THEN THE STATUS ALONE. This pinned "one PUT" until
        // the step PUT stopped writing metadata (backlog e39a9d2a,
        // Stage 2's last car): a completion is now the merge door and
        // then a status-only PUT, and a document that still taught the
        // one PUT would teach a body the API answers with a 409.
        for phrase in ["merge door", "status alone", "refuses any"] {
            assert!(
                text.contains(phrase),
                "the analyst rules teach the two-write completion: `{phrase}`"
            );
        }
        assert!(
            !text.contains("one PUT"),
            "and no longer teach the one-PUT completion the API refuses"
        );
    }

    /// THE REVIEWER DOCUMENT (backlog bc9ef34f, 2026-09-30). The
    /// ship-a-change `review` step declares the `reviewer` profile so
    /// `boss dispatch` can open a run for an adversarial review instead
    /// of refusing the step by name. What the run must be told is
    /// narrow and pinned here: it ends on `boss review` INSIDE its own
    /// run, with the verdict set and the findings as a file — the
    /// record `boss release <car> --review <run>` releases on — and it
    /// completes its OWN run's `building`, never the car's `review`
    /// step, which the conductor completes when the car boards and
    /// which a reviewer's claim would otherwise be read as owing. And
    /// it is not a builder: no worktree of its own to build in, no
    /// gate, no push, and no release, which is the operator's act on
    /// the verdict.
    #[test]
    fn the_reviewer_document_ends_the_run_on_its_recorded_verdict() {
        let doc = read(&repo(), "reviewer")
            .expect("readable")
            .expect("infra/platform/documents/reviewer-rules.md is authored");
        assert_eq!(profile_of(&doc).as_deref(), Some("reviewer"));
        assert_eq!(
            lane(&repo(), "reviewer").expect("the lane reads"),
            crate::brief::LANE_STEP,
            "a reviewer ships no car, so it runs without a worktree of this tree"
        );
        let text = body(&doc);
        for phrase in [
            // The verdict, in the one shape `boss review` accepts and
            // `review_verdict::vouches` reads back.
            "BOSS_AGENT_RUN=<your run id> boss review <car> --verdict release|changes \
             --findings-file",
            // What the verdict is FOR, and whose act it is.
            "boss release <car> --review <your run id>",
            // Its own run closes on the verdict, not on the car boarding.
            "--step building --field result=delivered",
            "boss dispatch <your run id> --report --summary-file",
            // A reviewer reads the head its verdict will name.
            "reviewed_sha",
            // A review tree, locked, as rule 12 of the analyst's taught,
            // and NAMED FOR THE RUN (review 0545d1b1): wt-cargo names a
            // target after the tree's basename, so one shared name put
            // every concurrent reviewer in one cargo target.
            "git worktree add --lock --detach <that directory>/review-<first 8 of your run id>",
            // The test-safety invariants, QUOTED rather than pointed at
            // (review 0545d1b1): the step lane's invariants section
            // carries neither, so a rule saying "the bound the
            // invariants name" pointed at nothing.
            "{{invariant:cargo jobs}}",
            "{{invariant:the database}}",
            "wt-cargo",
            // The builder's run is in the brief; it is not the
            // reviewer's to close (review 0545d1b1 item 5).
            "never the car's builder run",
            // A claimed approval is read against its record (design
            // ecea7948): car 8b6929e2 said "approved" and nothing showed it.
            "a person approved, reviewed or chose its content",
            // A LANDED review compares the proof with the claim and
            // records which it was (backlog 490acf06): three landed
            // reviews measured production by hand on 2026-10-19 and the
            // number reached only their run reports.
            "`proof_probe` against the claim",
            "MEASURED: <the read, the number, when>",
            "NOT OBSERVED: <why it could not be read>",
        ] {
            assert!(text.contains(phrase), "the reviewer rules say `{phrase}`");
        }
        // The verb it names ships, with the flags it names.
        let steps =
            std::fs::read_to_string(repo().join("crates/orchestrators/boss-cli/src/steps.rs"))
                .expect("the step verbs' module");
        let review = steps
            .split_once("    Review {")
            .expect("`boss review` is a verb")
            .1;
        for field in ["verdict: String", "findings_file:"] {
            assert!(review.contains(field), "`boss review` takes `{field}`");
        }
        assert_eq!(
            crate::review_verdict::VERDICTS.join("|"),
            "release|changes",
            "the verdicts the document names are the ones `boss review` records"
        );
        // The quotes expand: both invariants exist in this tree.
        let invs = crate::brief::invariants(&repo()).expect("the invariants derive");
        let expanded = expand(&text, &invs).expect("the reviewer's quotes expand");
        assert!(expanded.contains("wt-cargo <cargo args>"), "{expanded}");
        // NOT A BUILDER: the car lane's shipping doors must not appear.
        // `wt-cargo` is NOT among them: a reviewer that runs a test
        // runs it through the bound (review 0545d1b1).
        for builders_only in ["git push", "--park-", "boss gate "] {
            assert!(
                !text.contains(builders_only),
                "the reviewer rules carry the builder's `{builders_only}`"
            );
        }
    }

    /// WHAT BLOCKS IS WRITTEN ONCE (backlog 1e775219; David, design 4bbc4b65).
    /// Until 2026-12-30 the rules asked for `blocking` or `advisory` and never
    /// said where the line is, so each account drew its own: on first reviews
    /// one sent back 73 percent and the others 19 and 23. The four cases stand
    /// in the reviewer rules and the tenant reviewer's point at them.
    #[test]
    fn the_reviewer_rules_say_what_makes_a_finding_block() {
        let doc = |name| read(&repo(), name).expect("reads").expect("is authored");
        let text = doc("reviewer");
        let line = text
            .lines()
            .find(|l| l.trim_start().starts_with("**What blocks"))
            .unwrap_or_else(|| panic!("the reviewer rules say what makes a finding `blocking`"));
        for case in [
            "in ordinary use",
            "lose data, spend money, expose a secret, give or remove authority",
            "cannot be undone",
            "other than what David decided",
            "no test would notice",
            "Every other finding is `advisory` and never makes a verdict `changes`",
            "file each as an item of its own",
        ] {
            assert!(line.contains(case), "the line lost `{case}`: {line}");
        }
        let tenant = doc("tenant-reviewer");
        assert!(tenant.contains("what blocks is rule 4 of [reviewer-rules.md](reviewer-rules.md)"));
        assert!(
            !tenant.contains("in ordinary use"),
            "one statement, not two"
        );
    }

    /// THE ROSTER IS THE BUNDLE, NOT A LIST HERE (CLAUDE.md 9a). The
    /// profiles that need a document are exactly the ones the platform
    /// Workflow rows' `agent` blocks declare, so this reads them from
    /// the bundle rather than naming them: a step that starts declaring
    /// a third profile fails here until a document serves it, instead
    /// of dispatching an agent with no rules at all — which is how
    /// `analyst` went eleven steps unserved.
    #[test]
    fn every_profile_the_platform_bundle_declares_has_a_document() {
        let bundle =
            boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
                .expect("the platform bundle parses");
        let profiles: std::collections::BTreeSet<String> = bundle
            .iter()
            .flat_map(|w| w.steps.iter().filter_map(|s| s.agent.as_ref()))
            .map(|a| a.profile.clone())
            .collect();
        assert!(
            profiles.contains(DEFAULT_PROFILE) && profiles.contains("analyst"),
            "the two settings in use are declared in the bundle: {profiles:?}"
        );
        let invs = crate::brief::invariants(&repo()).expect("the invariants derive");
        for profile in &profiles {
            let rendered = section(&repo(), profile, &invs, None).expect("the section renders");
            assert!(
                !rendered.contains("has no document"),
                "{} declares profile `{profile}` and nothing serves it",
                path_for(profile)
            );
        }
    }

    #[test]
    fn a_profile_with_no_document_is_a_line_that_names_the_file() {
        let invs = crate::brief::invariants(&repo()).expect("the invariants derive");
        let s = section(&repo(), "no-such-profile", &invs, None)
            .expect("a missing document is not an error");
        assert!(s.contains("has no document"), "{s}");
        assert!(
            s.contains("infra/platform/documents/no-such-profile-rules.md"),
            "{s}"
        );
    }

    #[test]
    fn the_section_names_the_profile_and_the_file_it_came_from() {
        let invs = crate::brief::invariants(&repo()).expect("the invariants derive");
        let s = section(&repo(), "builder", &invs, None).expect("the builder rules render");
        assert!(s.starts_with(
            "== THE RULES — profile `builder`, from infra/platform/documents/builder-rules.md =="
        ));
        assert!(s.contains("# Builder rules"));
    }

    /// THE LANE IS DECLARED BY EVERY DOCUMENT IN THE BUNDLE
    /// (c8faa7f3). A profile whose document names no lane is briefed
    /// with the car lane's forty lines — which is exactly what the
    /// analyst dispatch measured — so the bundle is walked rather than
    /// the two known names being asserted: a third document dropped in
    /// without a `lane:` line fails here instead of reaching an agent
    /// with the other profile's invariants.
    #[test]
    fn every_document_in_the_bundle_declares_the_lane_it_is_briefed_under() {
        let dir = repo().join(DIR);
        let mut seen = 0;
        for entry in std::fs::read_dir(&dir).expect("the document bundle") {
            let path = entry.expect("a bundle entry").path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(profile) = name.strip_suffix("-rules.md") else {
                continue;
            };
            let doc = std::fs::read_to_string(&path).expect("the document reads");
            let declared = lane_of(&doc)
                .unwrap_or_else(|| panic!("{name} declares no `lane:` in its front-matter"));
            assert!(
                crate::brief::LANES.contains(&declared.as_str()),
                "{name} declares lane `{declared}`, which no invariant is filed under: {:?}",
                crate::brief::LANES
            );
            assert_eq!(
                lane(&repo(), profile).expect("the lane reads"),
                declared,
                "the lane read for `{profile}` is the one its document declares"
            );
            seen += 1;
        }
        assert!(seen >= 2, "the bundle has both documents, saw {seen}");
        // The two settings in use, and they are NOT the same lane —
        // the whole point of the key.
        assert_eq!(lane(&repo(), "builder").expect("builder"), "car");
        assert_eq!(lane(&repo(), "analyst").expect("analyst"), "step");
        assert_eq!(lane(&repo(), "tenant-builder").expect("tenant"), "tenant");
        // A profile nothing serves is briefed as it always was.
        assert_eq!(
            lane(&repo(), "no-such-profile").expect("no document is not an error"),
            DEFAULT_LANE
        );
    }

    /// THE TENANT BUILDER'S DOCUMENT (design fd8b5143, backlog
    /// 6a34e9bc). It is read by the one profile that builds in a repo
    /// this tree does not hold, where the only human act on the route is
    /// David's approval of the merge — so what is pinned is exactly
    /// that: it names the approval route by its verbs and its design,
    /// every push it tells a builder to run pushes a BRANCH and never
    /// main, the repo comes from the instance rather than a parameter,
    /// and the run ends on the copied check the report refuses without.
    #[test]
    fn the_tenant_builder_document_names_the_approval_route_and_never_pushes_main() {
        assert_eq!(
            lane(&repo(), crate::dispatch::TENANT_BUILDER_PROFILE).expect("reads"),
            crate::brief::LANE_TENANT
        );
        let invs = crate::brief::invariants(&repo()).expect("the invariants derive");
        let text = section(
            &repo(),
            crate::dispatch::TENANT_BUILDER_PROFILE,
            &invs,
            None,
        )
        .expect("the tenant-builder rules render");
        assert!(text.contains("# Tenant builder rules"), "{text}");
        for phrase in [
            // The route to tenant main, by its verbs and its decisions.
            "merge-tenant-main",
            "plan-a-tenant-merge",
            "plan-sha256",
            "passkey",
            "17835005",
            "fd7090cc",
            // The repo is the instance's, quoted from its invariant.
            "never a parameter",
            crate::brief::INSTANCES,
            // The check and the receipt the run lands on.
            "boss tenant check",
            "tenant-check.txt",
            // The item's own exit (4bcf1265), which ends the run through
            // the delivery rule — and the hand fallback for a packet
            // pinned before that exit existed.
            "disposition=delivered",
            "agent-run-delivers-when-its-step-is-done",
            "result=delivered",
            "--tenant-check-file",
            "--tenant-branch",
            "--tenant-sha",
            "result=refused",
        ] {
            assert!(
                text.contains(phrase),
                "the tenant-builder rules say `{phrase}`"
            );
        }
        // Every push it SHOWS is a command pushing a named branch, and
        // none of them names main: the prose may say "never push main",
        // a command may not do it.
        let commands: Vec<&str> = text
            .split('`')
            .skip(1)
            .step_by(2)
            .filter(|c| c.contains(" push"))
            .collect();
        assert!(!commands.is_empty(), "the rules show the push: {text}");
        for c in &commands {
            assert!(c.contains("refs/heads/<branch>"), "pushes a branch: {c}");
            assert!(!c.contains("main"), "never main: {c}");
            assert!(!c.contains("--force"), "never forced: {c}");
        }
        // No car-lane mechanics: no park flag, no gate script.
        assert!(!text.contains("--park-"), "{text}");
        assert!(!text.contains("gate.sh"), "{text}");
    }

    /// A lane nothing is filed under is refused rather than rendered:
    /// the reader would get an empty invariants section under a
    /// confident header, which is silence where forty lines were.
    #[test]
    fn a_document_declaring_a_lane_no_invariant_uses_is_refused() {
        let dir = boss_testing::scratch_dir("documents-unknown-lane");
        let bundle = dir.join(DIR);
        std::fs::create_dir_all(&bundle).unwrap();
        std::fs::write(
            bundle.join("courier-rules.md"),
            "---\nprofile: courier\nlane: sidings\n---\n\n# Courier rules\n",
        )
        .unwrap();
        let err = lane(&dir, "courier").expect_err("refused");
        assert!(err.to_string().contains("`sidings`"), "{err}");
        assert!(err.to_string().contains("courier-rules.md"), "{err}");
    }

    #[test]
    fn front_matter_is_parsed_and_stripped() {
        let doc = "---\nprofile: analyst\nlane: step\n---\n\n# Analyst rules\n\n1. Read.\n";
        assert_eq!(front_matter(doc, "lane").as_deref(), Some("step"));
        assert_eq!(lane_of(doc).as_deref(), Some("step"));
        assert_eq!(lane_of("---\nprofile: builder\n---\n"), None);
        assert_eq!(profile_of(doc).as_deref(), Some("analyst"));
        assert_eq!(body(doc), "# Analyst rules\n\n1. Read.\n");
        assert_eq!(profile_of("# No front matter\n"), None);
        assert_eq!(body("# No front matter\n"), "# No front matter\n");
        assert_eq!(profile_of("---\nowner: x\n---\n"), None);
    }

    /// A file under one profile's name that names another is refused
    /// rather than served: the reader would be told the wrong rules
    /// under a confident header.
    #[test]
    fn a_document_filed_under_the_wrong_profile_is_refused() {
        let dir = boss_testing::scratch_dir("documents-wrong-profile");
        let bundle = dir.join(DIR);
        std::fs::create_dir_all(&bundle).unwrap();
        std::fs::write(
            bundle.join("builder-rules.md"),
            "---\nprofile: analyst\n---\n\n# not a builder\n",
        )
        .unwrap();
        let err = read(&dir, "builder").expect_err("refused");
        assert!(err.to_string().contains("names `analyst`"), "{err}");
        std::fs::write(bundle.join("builder-rules.md"), "# no front matter\n").unwrap();
        let err = read(&dir, "builder").expect_err("refused");
        assert!(err.to_string().contains("no front-matter"), "{err}");
    }

    /// The placeholder as a document writes it. Built rather than
    /// typed, because `{` doubles inside a format string and a test
    /// that typed the literal would be asserting a different string
    /// from the one `expand` looks for.
    fn quote_of(name: &str) -> String {
        format!("{OPEN}{name}{CLOSE}")
    }

    /// THE COLLAPSE (backlog 395d24ad, 2026-09-19). The base-check
    /// advice lived twice: the `base check` invariant in `brief.rs`
    /// and rule 1 of this document, teaching the same check in
    /// different words. Both said the tip-to-tip form, and both were
    /// corrected on the SAME DAY by two different builders in two
    /// separate cars (8d054cb2 for the document, 9843aeb9 for the
    /// invariant) — the second only learning the first existed while
    /// reading for its pin. Each car left its own pin, correctly
    /// scoped to its own copy, which stopped each copy drifting alone
    /// and did nothing about them drifting APART. So the document now
    /// QUOTES the invariant instead of restating it, and the
    /// restatement is refused here: one definition, one pin (CLAUDE.md
    /// 9a — a pin is a holding action, the collapse is the
    /// destination).
    #[test]
    fn the_builder_rules_quote_the_base_check_invariant_rather_than_restating_it() {
        let text = body(
            &read(&repo(), "builder")
                .expect("readable")
                .expect("the builder rules are authored"),
        );
        assert!(
            text.contains(&quote_of("base check")),
            "rule 1 quotes the base-check invariant rather than restating it"
        );
        // No second copy of the commands, in either flag spelling.
        for restated in [
            "merge-base --is-ancestor",
            "git diff --numstat origin/main",
            "git diff --stat origin/main",
        ] {
            assert!(
                !text.contains(restated),
                "the builder rules restate the base check's `{restated}`; quote the \
                 invariant instead (395d24ad)"
            );
        }
        // And what a builder actually reads carries the invariant's
        // own lines, verbatim.
        let invs = crate::brief::invariants(&repo()).expect("the invariants derive");
        let inv = invs
            .iter()
            .find(|i| i.name == "base check")
            .expect("a base-check invariant");
        let rendered = section(&repo(), "builder", &invs, None).expect("the section renders");
        for line in &inv.lines {
            assert!(
                rendered.contains(line.as_str()),
                "the rendered rules drop the invariant's line `{line}`"
            );
        }
        assert!(
            !rendered.contains(OPEN),
            "an unexpanded placeholder reached a reader: {rendered}"
        );
    }

    /// A placeholder naming an invariant this tree does not carry is
    /// REFUSED, naming the names there are. Rendered through, it would
    /// hand a builder a literal placeholder under a confident header —
    /// the silence class, and the one way a collapse can be worse than
    /// the duplication it replaced.
    #[test]
    fn a_document_quoting_an_invariant_that_does_not_exist_is_refused() {
        let invs = crate::brief::invariants(&repo()).expect("the invariants derive");
        let err = expand(
            &format!("before\n\n{}\n\nafter\n", quote_of("base chck")),
            &invs,
        )
        .expect_err("an unknown invariant name is refused");
        assert!(err.to_string().contains("base chck"), "{err}");
        assert!(err.to_string().contains("base check"), "{err}");
        let err = expand(&format!("{OPEN}base check\n"), &invs).expect_err("unterminated");
        assert!(err.to_string().contains("unterminated"), "{err}");
    }

    #[test]
    fn a_quoted_invariant_is_indented_as_a_block_and_the_prose_around_it_is_kept() {
        let invs = vec![crate::brief::Invariant {
            name: "base check",
            authority: "infra/gate.sh".into(),
            lines: vec!["one".into(), "two".into()],
            lanes: vec![crate::brief::LANE_CAR],
            grounding: crate::brief::Grounding::Written,
        }];
        assert_eq!(
            expand(
                &format!("before\n\n{}\n\nafter\n", quote_of("base check")),
                &invs
            )
            .expect("expands"),
            "before\n\n    one\n    two\n\nafter\n"
        );
        assert_eq!(
            expand("nothing to do\n", &invs).expect("expands"),
            "nothing to do\n"
        );
    }

    /// A QUOTED VALUE KEEPS ITS SOURCE (backlog a7469d74, 2026-09-22).
    /// The invariants section prints a reading whose file is not the
    /// invariant's authority under its lines; `expand` printed only the
    /// lines, so a builder reading rule 2 got the dev pod's cgroup with
    /// no file to check it against. A reading out of the authority
    /// itself adds no line, by the section's own predicate.
    #[test]
    fn a_quoted_invariant_names_the_file_a_foreign_value_was_read_from() {
        use crate::brief::{Grounding, Invariant, Reading};
        let invs = vec![Invariant {
            name: "cargo jobs",
            authority: "infra/dev/pod-build.env".into(),
            lines: vec!["jobs 6".into(), "cgroup 16".into()],
            lanes: vec![crate::brief::LANE_CAR],
            grounding: Grounding::Derived(vec![
                Reading::read("infra/dev/pod-build.env", "6"),
                Reading::read("infra/cluster/manifests/boss-dev.yaml", "16"),
            ]),
        }];
        assert_eq!(
            expand(
                &format!("before\n{}\nafter\n", quote_of("cargo jobs")),
                &invs
            )
            .expect("expands"),
            "before\n    jobs 6\n    cgroup 16\n    \
             (16 read from infra/cluster/manifests/boss-dev.yaml)\nafter\n"
        );
    }

    /// ONE RULE READ TWICE, pinned on the live tree: every invariant a
    /// rules document can quote expands to exactly the block the
    /// invariants section prints for it, attribution included, so the
    /// value and its source cannot be separated by which of the two a
    /// reader happens to read (a7469d74).
    #[test]
    fn a_quoted_invariant_expands_to_its_block_in_the_invariants_section() {
        let invs = crate::brief::invariants(&repo()).expect("the invariants derive");
        let mut foreign = 0;
        for inv in &invs {
            foreign += crate::brief::foreign_sources(inv).len();
            let block = crate::brief::invariant_section(std::slice::from_ref(inv), inv.lanes[0]);
            let quoted = expand(&format!("{}\n", quote_of(inv.name)), &invs).expect("expands");
            assert!(
                block.ends_with(&quoted),
                "the {:?} invariant quotes differently from its section block:\n\
                 {quoted}\n--- vs ---\n{block}",
                inv.name
            );
        }
        assert!(
            foreign > 0,
            "no invariant in this tree reads a value out of a second file, so this pin \
             checks nothing about attributions"
        );
    }

    /// THE PRE-FLIGHT DOOR IS QUOTED, NOT RESTATED (backlog 5d919334,
    /// 2026-09-22).
    ///
    /// Rules 4, 9 and 16 each named `infra/gate.sh --quick` in their
    /// own words — three copies of a door CLAUDE.md §Doors had already
    /// moved to `--lint`, after `--quick` alone cost two gates to
    /// clippy errors (410e21e2). Two builders hit the contradiction
    /// within one hour on 2026-09-22 and both judged the tree correct;
    /// a builder who did not notice would run the weaker door and pay
    /// for it at the gate. The whole contract of this document is that
    /// its invariants are DERIVED from the files that decide them, so
    /// the fix is 395d24ad's placeholder, not a corrected literal.
    ///
    /// The negative half is the load-bearing one: no gate.sh mode may
    /// be spelled in the body at all, because a second spelling is
    /// exactly what drifted.
    #[test]
    fn the_builder_document_quotes_the_preflight_door() {
        let doc = read(&repo(), "builder")
            .expect("readable")
            .expect("infra/platform/documents/builder-rules.md is authored");
        let text = body(&doc);
        assert!(
            text.contains("{{invariant:pre-flight}}"),
            "the builder rules no longer quote the pre-flight invariant"
        );
        assert!(
            !text.contains("infra/gate.sh --"),
            "the builder rules spell a gate.sh mode of their own; CLAUDE.md §Doors              decides it and {}pre-flight{} quotes it",
            OPEN,
            CLOSE
        );

        let invs = crate::brief::invariants(&repo()).expect("the invariants derive from this tree");
        let expanded = expand(&text, &invs).expect("the placeholder expands");
        let claude = std::fs::read_to_string(repo().join("CLAUDE.md")).expect("CLAUDE.md");
        let door = crate::brief::preflight_door(&claude).expect("§Doors names a door");
        assert!(
            expanded.contains(&door),
            "a builder reading the expanded rules never sees the door §Doors names: `{door}`"
        );
    }

    /// RULE 2'S REASON IS THE CARGO BOUND, QUOTED (backlog 28fc3a39,
    /// 2026-09-22). The rule told a builder not to run bare cargo and
    /// gave the cgroup as its reason — "the pod's 16 GiB / 8-CPU
    /// cgroup" — where `infra/cluster/manifests/boss-dev.yaml` declares
    /// twice the memory and twice the CPU. The same figure was half
    /// wrong in the `cargo jobs` invariant too, which is the shape
    /// 395d24ad settled: one derivation, quoted here, rather than two
    /// typed copies drifting apart.
    ///
    /// The negative half is the load-bearing one: no cgroup figure may
    /// be spelled in the body at all, because a second spelling is
    /// exactly what drifted.
    #[test]
    fn the_builder_document_quotes_the_cargo_bound() {
        let doc = read(&repo(), "builder")
            .expect("readable")
            .expect("infra/platform/documents/builder-rules.md is authored");
        let text = body(&doc);
        assert!(
            text.contains("{{invariant:cargo jobs}}"),
            "the builder rules no longer quote the cargo bound"
        );
        assert!(
            !text.contains("GiB"),
            "the builder rules spell a cgroup figure of their own; the dev pod's \
             manifest declares it and {}cargo jobs{} quotes it",
            OPEN,
            CLOSE
        );

        let invs = crate::brief::invariants(&repo()).expect("the invariants derive from this tree");
        let expanded = expand(&text, &invs).expect("the placeholder expands");
        let manifest = std::fs::read_to_string(repo().join(crate::brief::DEV_MANIFEST))
            .expect("the dev manifest");
        let limits =
            crate::brief::pod_cgroup_limits(&manifest).expect("the dev container declares limits");
        assert!(
            expanded.contains(&limits),
            "a builder reading the expanded rules never sees the cgroup the manifest \
             declares: `{limits}`"
        );
    }

    /// A model name as a trailer spells one — `Claude Opus 5`,
    /// `Claude Sonnet 4.6`. What the pin below refuses anywhere in a
    /// rendered rules document.
    fn names_a_model(text: &str) -> Option<String> {
        let re = regex::Regex::new(r"Claude (Opus|Sonnet|Haiku|Fable)\b[^\n]*")
            .expect("the pattern compiles");
        re.find(text).map(|m| m.as_str().to_string())
    }

    const A_TRAILER: &str = "Co-Authored-By: Claude Opus 9.9 (test context) <noreply@anthropic.com>\n\
         Claude-Session: https://claude.ai/code/session_test";

    /// THE PIN (backlog 89d1572c, 2026-09-23). Rule 5 of the builder
    /// rules spelled `Co-Authored-By: Claude Opus 5 (1M context)` while
    /// every builder dispatched that day ran as Claude Opus 5.5, so a
    /// car credited the wrong model unless the operator overrode the
    /// rule in each prompt — the per-prompt restatement that was wrong
    /// in ten briefs (cc9ddc5d). The CLI rendering a document cannot
    /// know which model will read it, so no document in the bundle may
    /// name one: rendered with no trailer supplied, not one model name
    /// and not one trailer line reaches a reader.
    #[test]
    fn no_rules_document_renders_a_model_name_the_cli_cannot_know() {
        let invs = crate::brief::invariants(&repo()).expect("the invariants derive");
        let mut seen = 0;
        for entry in std::fs::read_dir(repo().join(DIR)).expect("the bundle directory") {
            let path = entry.expect("a directory entry").path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(profile) = name.strip_suffix("-rules.md") else {
                continue;
            };
            seen += 1;
            let rendered = section(&repo(), profile, &invs, None).expect("the section renders");
            assert_eq!(
                names_a_model(&rendered),
                None,
                "{name} renders a model name; the dispatching session supplies the trailer \
                 through {TRAILER_ENV}"
            );
            assert!(
                !rendered
                    .lines()
                    .any(|l| l.trim_start().starts_with("Co-Authored-By:")),
                "{name} renders a trailer line of its own"
            );
        }
        assert!(
            seen >= 2,
            "the bundle holds the builder and analyst documents"
        );
    }

    /// The builder document asks for the trailer through the
    /// placeholder, once, rather than spelling one.
    #[test]
    fn the_builder_document_takes_its_trailer_from_the_placeholder() {
        let doc = read(&repo(), "builder")
            .expect("readable")
            .expect("infra/platform/documents/builder-rules.md is authored");
        assert_eq!(body(&doc).matches(TRAILER).count(), 1);
    }

    /// Supplied, the dispatching session's own lines reach the builder
    /// verbatim, and the prompt says where they came from — a trailer
    /// with no provenance is a literal someone typed.
    #[test]
    fn a_supplied_trailer_is_printed_verbatim_and_names_its_source() {
        let invs = crate::brief::invariants(&repo()).expect("the invariants derive");
        let s = section(&repo(), "builder", &invs, Some(A_TRAILER)).expect("renders");
        for line in A_TRAILER.lines() {
            assert!(
                s.contains(&format!("    {line}\n")),
                "the supplied line `{line}` is not in the rules: {s}"
            );
        }
        assert!(s.contains(TRAILER_ENV) && s.contains("dispatching session"));
        assert!(
            !s.contains(TRAILER),
            "an unexpanded placeholder reached a reader"
        );
    }

    /// Unsupplied, the rules SAY so and send the builder to its own
    /// harness's lines — never a silent hole, never a literal.
    #[test]
    fn an_unsupplied_trailer_says_so_and_names_the_harness() {
        let invs = crate::brief::invariants(&repo()).expect("the invariants derive");
        let s = section(&repo(), "builder", &invs, None).expect("renders");
        assert!(s.contains(TRAILER_ENV), "{s}");
        assert!(s.contains("harness"), "{s}");
        assert!(
            !s.contains(TRAILER),
            "an unexpanded placeholder reached a reader"
        );
        // A blank value is no value: it must not render as an empty
        // trailer under a confident header.
        let blank = section(&repo(), "builder", &invs, Some("  \n")).expect("renders");
        assert_eq!(blank, s);
    }

    /// A supplied value that is not trailer lines is REFUSED, naming
    /// the line: rendered through, prose would land as the last
    /// paragraph of every commit the builder makes.
    #[test]
    fn a_supplied_trailer_that_is_not_trailer_lines_is_refused() {
        let err = fill_trailer("x\n{{trailer}}\n", Some("Claude Opus 5.5, I think"))
            .expect_err("prose is not a trailer");
        assert!(
            format!("{err:#}").contains("Claude Opus 5.5, I think"),
            "{err:#}"
        );
        // A body with no placeholder is left alone whatever is supplied.
        assert_eq!(
            fill_trailer("no placeholder\n", Some(A_TRAILER)).expect("fills"),
            "no placeholder\n"
        );
    }
}
