//! The observer grant door is served only with its ingress, and from one
//! place (review 29f9265c F1 on car dac34d04; design 38d4db5b Q2; backlog
//! 7bfa8db1).
//!
//! WHY. `POST /api/jobs/observer-grants`
//! (`boss_jobs::root_invocation::observer::http`) judges a lifecycle
//! observer grant and writes it through the landed grant writer. Its
//! grantor is the request's `CurrentUser`: the identity in `x-boss-user`,
//! asserted by whoever holds the shared machine token, which every agent
//! door holds. Design 38d4db5b Q2 asks for more than that at the write: a
//! platform-admin seat that is isolated from the executors it grants for,
//! and the first grants bound to a request David approved with his
//! passkey. The car first mounted the door in boss-jobs-api, so an
//! asserted name could write a grant; the adversarial review refused that
//! and asked for the route to stay unavailable until a verified isolated
//! grantor and the approved first-grant request are checked at the write.
//! As of 2026-12-10 the door takes that approval: the writer reads the
//! `ops-request` Q2 decided under lock, judges it
//! (`root_invocation::observer::grant_approval`), judges its approvers as
//! the grantor and spends it once in the grant's transaction.
//!
//! THE INGRESS LANDED WITH THE MOUNT (2026-12-10). The grant verb joined
//! the ops allowlist (`infra/ops/verbs/grant-lifecycle-observer.json`, a
//! passkey-approved verb whose argv files the grant at this door naming
//! the request it rides), so the first grant can now be filed as Q2
//! decided, and the door is mounted in boss-jobs-api, the one binary the
//! jobs API is. The caller's asserted name still grants nothing: the
//! grantor is the approval's passkey, judged from the record in the
//! write's own transaction, and an approval grants once. This pin now
//! holds the other half: the door is reached from exactly one production
//! place, that mount, and only while the verb that files its approvals
//! stands — a second router, a second mount, or a mount without the verb
//! is named here.
//!
//! WHAT COUNTS. In the production text of every `.rs` under `crates/`
//! (comments blanked, `#[cfg(test)]` items blanked, `tests/` trees not
//! read), outside the observer module itself: a path naming the module
//! (`observer::http`, or `observer::{…http…}` in a use list), and the
//! door's path as a string literal.
//!
//! tree-wide pin — it scans a tree no changed-file map can attribute to
//! this crate, so every scoped gate runs it whatever its scope.

use std::path::{Path, PathBuf};

use boss_testing::production_source::{production_text, without_comments};
use boss_testing::repo_root;
use regex::Regex;

/// The door's own module: the one place its router is defined.
const DOOR: &str = "crates/core/boss-jobs/src/root_invocation/observer/http.rs";
/// The observer module, which declares the door (`pub mod http;`).
const OBSERVER: &str = "crates/core/boss-jobs/src/root_invocation/observer.rs";
const PATH: &str = "/api/jobs/observer-grants";

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if p.file_name()
                .is_some_and(|n| n == "target" || n == "tests" || n == ".git")
            {
                continue;
            }
            walk(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// Each line of `text` (a Rust file at `rel`) that reaches the door.
fn reaches(rel: &str, text: &str) -> Vec<String> {
    let module = Regex::new(r"observer\s*::\s*(?:http\b|\{[^}]*\bhttp\b)").unwrap();
    let path = format!("\"{PATH}\"");
    let code =
        production_text(text).map_or_else(|_| without_comments(text), |p| without_comments(&p));
    code.lines()
        .enumerate()
        .filter(|(_, line)| module.is_match(line) || line.contains(&path))
        .map(|(i, line)| format!("{rel}:{}: {}", i + 1, line.trim()))
        .collect()
}

#[test]
fn the_scan_sees_each_way_to_reach_the_door() {
    let planted = "\
use boss_jobs::root_invocation::observer::{http, postgres};
fn mount(app: Router) -> Router {
    // observer::http::router( in a comment is not a mount
    app.merge(boss_jobs::root_invocation::observer::http::router(state))
        .route(\"/api/jobs/observer-grants\", post(other))
}
fn quiet() { let _ = observer::EveryRegisteredAgent::new(agents); }
#[cfg(test)]
mod tests { fn t() { let _ = observer::http::GRANTS_PATH; } }
";
    let found: Vec<usize> = reaches("x.rs", planted)
        .iter()
        .map(|f| f.split(':').nth(1).unwrap().parse().unwrap())
        .collect();
    assert_eq!(
        found,
        vec![1, 4, 5],
        "a use list naming the module, a mount and a second router spelling the path reach the \
         door; a comment, another observer module and a test item do not"
    );
}

/// The one production place the door may be reached from: its mount.
const MOUNT: &str = "crates/core/boss-jobs/src/bin/boss_jobs_api.rs";

#[test]
fn the_observer_grant_door_is_mounted_once_and_only_with_its_ingress() {
    let root = repo_root();
    // The scan must see the door it guards: a renamed or moved module
    // would leave every tree reading clean.
    let door = std::fs::read_to_string(root.join(DOOR)).expect("the observer grant door's module");
    assert!(
        door.contains(&format!(".route(\"{PATH}\", post(grant))"))
            && door.contains("pub fn router("),
        "{DOOR} no longer defines the router this pin guards; move the pin with it"
    );
    let mut files = Vec::new();
    walk(&root.join("crates"), &mut files);
    assert!(
        files.len() > 100,
        "the scan read {} files under crates/",
        files.len()
    );
    let found: Vec<String> = files
        .iter()
        .filter_map(|f| {
            let rel = f.strip_prefix(&root).ok()?.to_string_lossy().to_string();
            if rel == DOOR || rel == OBSERVER {
                return None;
            }
            let text = std::fs::read_to_string(f).ok()?;
            Some(reaches(&rel, &text))
        })
        .flatten()
        .collect();
    let elsewhere: Vec<&String> = found
        .iter()
        .filter(|f| !f.starts_with(&format!("{MOUNT}:")))
        .collect();
    assert!(
        elsewhere.is_empty(),
        "the observer grant door is reached from outside its module and its one mount ({MOUNT}), \
         so a second production router may serve {PATH}:\n  {}",
        elsewhere
            .iter()
            .map(|f| f.as_str())
            .collect::<Vec<_>>()
            .join("\n  ")
    );
    let mounts = found
        .iter()
        .filter(|f| f.contains("observer::http::router("))
        .count();
    assert_eq!(
        mounts,
        1,
        "{MOUNT} must mount the observer grant door exactly once; it reaches it at:\n  {}",
        found.join("\n  ")
    );
    // The ingress: the verb whose approved request the door judges, by the
    // name the judge reads, passkey-gated. Without it no approval can be
    // filed, and a mounted door would answer only refusals — or, if a
    // later judge loosened, grants nobody signed.
    let verb = boss_jobs::root_invocation::observer::grant_approval::GRANT_VERB;
    let file = root.join(format!("infra/ops/verbs/{verb}.json"));
    let spec: serde_json::Value = std::fs::read_to_string(&file)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| {
            panic!(
                "{} is absent or not JSON, and the grant door is mounted: the door is served only \
                 with the verb that files the approvals it judges",
                file.display()
            )
        });
    assert_eq!(
        spec["requires_approval"], true,
        "{verb} files a grant only under the owner's passkey approval"
    );
}
