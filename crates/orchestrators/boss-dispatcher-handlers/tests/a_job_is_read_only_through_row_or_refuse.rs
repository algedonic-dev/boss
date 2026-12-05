//! A single job — `GET /api/jobs/{id}` — is read in this crate only
//! through `handlers::common::row_or_refuse`, or through `get_row`, the
//! one helper that pairs the GET with it. Every other read is refused
//! here, by file and line.
//!
//! WHY THIS IS A TEST AND NOT A HABIT (backlog 602640e1). The jobs API
//! answers a single job as a bare `JobDetail`, and every handler then
//! judges the body by its `kind`, `status` or a step it looks for. A 200
//! body that is NOT a job — an error shape, a policy-narrowed answer, a
//! far side that restarted — fails that judgement exactly like a job of
//! another kind, and the handler returns `Ok(())`: a ready step skipped,
//! a release not tagged, an alarm not closed, and nothing said. f2eac973
//! cured the seven reads spelled `.get("data").cloned().unwrap_or(job)`
//! and the single-row rule in `a_data_array_is_read_only_by_rows_or_refuse`
//! holds that spelling; on 2026-09-27 about twenty plain reads with no
//! unwrap at all still took any body as the job, and on origin/main
//! 1ff72657 (2026-12-01) the count was forty-odd. A grep sweep found
//! them, and a grep sweep is what cannot keep them found.
//!
//! So the rule is mechanical: in the production text of `src/` (test
//! items blanked by `boss_testing::production_source`, and the
//! `tests.rs` / `tests/` / `*_tests.rs` files a parent declares under
//! `#[cfg(test)]` skipped), every format string that spells a single-job
//! URL — `/api/jobs/{…}` closed by the string's end or a query — sits
//! within [`BEFORE`] lines above or [`AFTER`] lines below a call to
//! `row_or_refuse(` or `get_row(`. A read with a deliberate absence
//! (a 404 answered `None`) still refuses a 200 that is not a row, at
//! the call site where a reviewer can see it.
//!
//! The window is a heuristic and says so: it is wide enough for the
//! hand-built requests (URL at the top, then the send, the status
//! arms and the parse — measured 2026-12-02, the longest put its
//! refusal 29 lines below its URL, `jobs_changes_return_the_build`'s
//! `read_job`), and narrow enough that a read pasted into a handler
//! without the refusal is caught.

use std::path::{Path, PathBuf};

/// Lines above the URL a `get_row(` call may open on: the call's name
/// sits on the line before its arguments in rustfmt's layout.
const BEFORE: usize = 3;
/// Lines below the URL the refusal may sit on.
const AFTER: usize = 30;
/// The spellings that refuse a body which is not a row.
const REFUSERS: [&str; 2] = ["row_or_refuse(", "get_row("];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read src dir") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// A test-only file: a parent declares it under `#[cfg(test)]`, so the
/// per-file blanking cannot see that it is a test.
fn test_only(rel: &Path) -> bool {
    rel.components().any(|c| c.as_os_str() == "tests")
        || rel.file_stem().is_some_and(|s| {
            let s = s.to_string_lossy();
            s == "tests" || s.ends_with("_tests")
        })
}

/// Whether `line` spells a single-job URL inside a string literal:
/// `/api/jobs/{` up to its `}`, then the literal's end or a query.
fn names_one_job(line: &str) -> bool {
    let needle = "/api/jobs/{";
    let mut from = 0;
    while let Some(i) = line[from..].find(needle) {
        let at = from + i + needle.len();
        from = at;
        let Some(close) = line[at..].find('}') else {
            return false;
        };
        if matches!(line[at + close + 1..].chars().next(), Some('"') | Some('?')) {
            return true;
        }
    }
    false
}

/// The calls that refuse in `code`: [`REFUSERS`], plus `self.<name>(`
/// for every method of the file whose own body calls `row_or_refuse(` —
/// a reader that already refuses inside (`credential.observe_installation`'s
/// `row`, `ops.judge`'s `job`) needs no second refusal at its call site.
fn refusers_in(code: &str) -> Vec<String> {
    let mut out: Vec<String> = REFUSERS.iter().map(|r| r.to_string()).collect();
    let mut from = 0;
    while let Some(i) = code[from..].find("fn ") {
        let at = from + i + 3;
        from = at;
        let name: String = code[at..]
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        let Some(open) = code[at..].find('{').map(|o| at + o) else {
            break;
        };
        // The body, by brace depth from its opening brace.
        let mut depth = 0usize;
        let mut end = code.len();
        for (k, c) in code[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = open + k;
                        break;
                    }
                }
                _ => {}
            }
        }
        if !name.is_empty() && code[open..end].contains("row_or_refuse(") {
            out.push(format!("self.{name}("));
        }
    }
    out
}

/// Every single-job URL line in the production `code` (comments
/// already blanked) with no refuser in its window, by 1-based line.
fn unrefused_lines(code: &str) -> Vec<usize> {
    let refusers = refusers_in(code);
    let lines: Vec<&str> = code.lines().collect();
    (0..lines.len())
        .filter(|&i| names_one_job(lines[i]))
        .filter(|&i| {
            let from = i.saturating_sub(BEFORE);
            let to = (i + AFTER).min(lines.len() - 1);
            !lines[from..=to]
                .iter()
                .any(|l| refusers.iter().any(|r| l.contains(r.as_str())))
        })
        .map(|i| i + 1)
        .collect()
}

#[test]
fn a_job_is_read_only_through_row_or_refuse() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    files.sort();
    let mut read = 0;
    let mut seen = 0;
    let mut offenders = Vec::new();
    for f in &files {
        let rel = f.strip_prefix(&src).unwrap_or(f);
        if test_only(rel) {
            continue;
        }
        let text = std::fs::read_to_string(f).expect("read source");
        let prod = boss_testing::production_source::production_text(&text)
            .unwrap_or_else(|e| panic!("{} does not parse: {e}", rel.display()));
        let code = boss_testing::production_source::without_comments(&prod);
        read += 1;
        seen += code.lines().filter(|l| names_one_job(l)).count();
        offenders.extend(
            unrefused_lines(&code)
                .into_iter()
                .map(|line| format!("src/{}:{line}", rel.display())),
        );
    }
    // A walk that reads nothing, or a detector that matches nothing,
    // passes every tree.
    assert!(
        read > 50,
        "the walk read {read} production files under {}",
        src.display()
    );
    assert!(
        seen > 20,
        "the detector saw {seen} single-job reads — it is not reading the tree"
    );
    assert!(
        offenders.is_empty(),
        "a single job is read without common::row_or_refuse — a 200 body that is not a job \
         would fail the handler's kind check and skip its work without a word (backlog \
         602640e1). Read it through common::get_row, or pass the body through row_or_refuse:\n  {}",
        offenders.join("\n  ")
    );
}

/// The detector on the spellings the tree holds and on the URLs that
/// are not a single-job read — a lint that matches nothing passes
/// every tree.
#[test]
fn the_detector_catches_a_bare_read_and_spares_a_refused_one() {
    for line in [
        "&format!(\"{}/api/jobs/{job_id}\", self.base()),",
        "let url = format!(\"{base}/api/jobs/{id}\");",
        "\"{}/api/jobs/{}\",",
        "&format!(\"{base}/api/jobs/{id}?full=true\"),",
        "self.read(&format!(\"/api/jobs/{car_id}\")).await?",
    ] {
        assert!(names_one_job(line), "must see: {line}");
    }
    for line in [
        "&format!(\"{base}/api/jobs/{id}/steps/{step}/metadata\"),",
        "&format!(\"{base}/api/jobs?kind=backlog-item\"),",
        "&format!(\"{base}/api/jobs\"),",
        "&format!(\"{base}/api/jobs/{id}/metadata\"),",
    ] {
        assert!(!names_one_job(line), "must spare: {line}");
    }
    let bare = "let job = get_json(\n    &self.client,\n    &format!(\"{}/api/jobs/{id}\", b),\n    rule,\n)\n.await?;\nif job[\"kind\"] != \"x\" { return Ok(()); }";
    assert_eq!(
        unrefused_lines(bare),
        vec![3],
        "a bare read is refused at its URL's line"
    );
    let refused = "let job = get_json(\n    &self.client,\n    &format!(\"{}/api/jobs/{id}\", b),\n    rule,\n)\n.await?;\nlet job = row_or_refuse(job, \"GET\")?;";
    assert!(
        unrefused_lines(refused).is_empty(),
        "a read through row_or_refuse passes"
    );
    let helper = "let job = get_row(\n    &self.client,\n    &format!(\"{}/api/jobs/{id}\", b),\n    rule,\n)\n.await?;";
    assert!(
        unrefused_lines(helper).is_empty(),
        "a read through get_row passes"
    );
    let wrapped = "async fn row(&self, p: &str) -> R {\n    let b = self.get(p).await?;\n    row_or_refuse(b, \"x\")\n}\nfn other() {}\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\nlet r = self.row(&format!(\"/api/jobs/{}\", id)).await?;";
    assert!(
        unrefused_lines(wrapped).is_empty(),
        "a method that refuses inside passes"
    );
    let unwrapped = wrapped.replace("row_or_refuse(b, \"x\")", "Ok(b)");
    assert_eq!(
        unrefused_lines(&unwrapped).len(),
        1,
        "a method that does not refuse is caught"
    );
    assert!(test_only(Path::new("handlers/x/tests.rs")));
    assert!(test_only(Path::new("handlers/x/tests/reader.rs")));
    assert!(test_only(Path::new(
        "handlers/jobs_idle_actor_watch/wire_tests.rs"
    )));
    assert!(!test_only(Path::new("handlers/jobs_auto_park.rs")));
}
