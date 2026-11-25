//! The work-session a dispatched run belongs to, read at the dispatch
//! (backlog 02654d45).
//!
//! `metadata.session` on an agent-run is what the crew board folds runs
//! under. Until this module it was written by ONE path: the Agent tool's
//! PreToolUse hook (`dispatch_hook.rs`), which links the run its prompt
//! names — and it finds that run only in the sentence `Your run is
//! agent-run <id>`. A coordinator that hands its agent a pointer prompt
//! without that sentence leaves the hook nothing to link, so the call is
//! counted as an UNTRACKED run on the session and the run it was
//! dispatched for records no session. Measured 2026-11-17 on the drain
//! session's packet 48c007cc: its `untracked_runs` rose 8 → 27 from
//! 14:47Z to 19:50Z, each step 10-35 s after a run it had just
//! dispatched was filed (aee467ca 19:49:51Z → 19:50:25Z), and every one
//! of those runs read `session: null`. The packet being closed by the
//! silence rule (14:02Z) was not the cause: the hook still held it and
//! wrote to it all afternoon.
//!
//! So the verb that FILES the run records it, from the dispatching shell
//! itself rather than from what anyone wrote in a prompt: the native
//! session id that shell carries, looked up as the work-session packets
//! that name it. A session the silence rule ended and a successor took
//! over (75c13c8f) shares that id across both packets, whichever
//! successor mechanism lands, so the open one is the answer and the
//! chain is followed without reading either car's pointer key.
//! Best-effort, like the hooks: an unreadable answer records nothing and
//! never stops a dispatch.
//!
//! WHICH VARIABLE, UNDER WHICH KEY, IS DATA (backlog 5c58d393, slice S2
//! of plan 4eeb127e). Each CLI family declares, on its harness row, the
//! variable its shells carry and the work-session key its writer records
//! the id under (`[session]`, `harness.rs`). This reads every declared
//! variable from the roster compiled into the binary, queries ONLY the
//! carrying family's key — so ids of two families never match each
//! other's rows — and links a work-session only when every packet naming
//! the id was filed by the actor this verb signs as, compared as strings
//! (an alias is never resolved: a false negative is stated, a guessed
//! link is not). A shell carrying two families' variables links nothing.
//! The run records the family beside the source (`session_namespace`).
//! Until a Codex writer records `codex_thread_id` (slice S3), a Codex
//! shell's id names no work-session, and the run says so on stderr.

use crate::harness::Session;
use serde_json::{Value, json};

/// The run's metadata key naming WHICH path supplied `session` (review
/// 08686447). The hook wrote `session` before this module existed, so a
/// run carrying one says nothing about whether the shell path ran; the
/// source beside it does, and it is what this car's proof counts.
pub(crate) const SESSION_SOURCE_KEY: &str = "session_source";

/// The run's metadata key naming WHICH native family the shell's id was
/// read under (`[session].namespace`; backlog 5c58d393, S2). Absent — null
/// — when the hook supplied the session, which observed no family.
pub(crate) const SESSION_NAMESPACE_KEY: &str = "session_namespace";

/// Which path supplied a run's session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    /// The Agent hook: handed with the prompt, or linked onto a run the
    /// prompt names (`dispatch_hook.rs`).
    Hook,
    /// The dispatching shell's own session variable, as its harness row
    /// declares it, looked up here.
    Shell,
}

impl Source {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Source::Hook => "hook",
            Source::Shell => "shell",
        }
    }
}

/// A run's session, the path that supplied it and the family it was read
/// under — written together, so a later writer of one cannot leave the
/// others describing a different packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Linked {
    pub(crate) session: String,
    pub(crate) source: Source,
    /// The shell's family; `None` for the hook, which observed none.
    pub(crate) namespace: Option<String>,
}

impl Linked {
    /// Write the three keys onto a run's metadata (or a metadata patch).
    /// A hook link writes the family as null: the merge door deletes a
    /// null key, so a relink of a run the shell filed leaves no stale
    /// family beside the hook's session.
    pub(crate) fn record(&self, metadata: &mut Value) {
        metadata["session"] = json!(self.session);
        metadata[SESSION_SOURCE_KEY] = json!(self.source.as_str());
        metadata[SESSION_NAMESPACE_KEY] = json!(self.namespace);
    }
}

/// The native session the dispatching shell carries: the family whose
/// declared variable it was read from, that family's work-session key,
/// the id, and the actor this verb signs as, read beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Native {
    pub(crate) namespace: String,
    pub(crate) env: String,
    pub(crate) key: String,
    pub(crate) id: String,
    /// The signer (`BOSS_ACTOR`, else the actor file); `None` when
    /// nothing names one, which links nothing.
    pub(crate) signer: Option<String>,
}

/// The session the shell running this verb supplied, when exactly one
/// family's declared variable is set and holds an id a work-session can
/// carry. The one place the variables are read.
///
/// Boxed for the call site (`dispatch.rs`, left untouched by S2, root
/// Q4): it hands `supplied.as_deref()` to [`for_the_run`], and `as_deref`
/// turns `Option<Box<Native>>` into the `Option<&Native>` it takes.
pub(crate) fn supplied() -> Option<Box<Native>> {
    let roster = match crate::harness::compiled() {
        Ok(roster) => roster,
        Err(e) => {
            eprintln!(
                "boss dispatch: the harness roster compiled into this binary does not read ({e}) \
                 — the run records no session"
            );
            return None;
        }
    };
    // The whole answer, not `.ok()`: that folded NotUnicode into unset,
    // so a second family's undecodable value hid it (review ac9c1baa B1).
    match in_shell(&crate::harness::sessions(&roster), |name| {
        std::env::var(name)
    }) {
        Ok(found) => found.map(|(family, id)| {
            Box::new(Native {
                namespace: family.namespace,
                env: family.env,
                key: family.key,
                id,
                signer: crate::identity::caller().map(|c| c.id),
            })
        }),
        Err(names) => {
            eprintln!("{}", ambiguous(&names));
            None
        }
    }
}

/// Which declared family the shell carries, read through `var`: none, one
/// (with its id, when the value is one a work-session can carry), or —
/// as an error naming the VARIABLES, never their values — more than one.
/// A blank variable is unset; a set one counts even when its value is no
/// usable id, because the shell is ambiguous either way. That includes a
/// value present but not Unicode (review ac9c1baa B1): only `NotPresent`
/// is unset. Such a value is never an id, and is dropped unread — the
/// error carries its bytes, and nothing here prints them.
fn in_shell(
    declared: &[Session],
    var: impl Fn(&str) -> std::result::Result<String, std::env::VarError>,
) -> std::result::Result<Option<(Session, String)>, Vec<String>> {
    let set: Vec<(&Session, Option<String>)> = declared
        .iter()
        .filter_map(|s| match var(&s.env) {
            Err(std::env::VarError::NotPresent) => None,
            Ok(value) if value.trim().is_empty() => None,
            Ok(value) => Some((s, Some(value))),
            Err(std::env::VarError::NotUnicode(_)) => Some((s, None)),
        })
        .collect();
    match set.as_slice() {
        [] => Ok(None),
        [(family, value)] => Ok(usable(value.clone()).map(|id| ((*family).clone(), id))),
        many => Err(many.iter().map(|(s, _)| s.env.clone()).collect()),
    }
}

/// What a shell carrying more than one family's variable is told.
fn ambiguous(names: &[String]) -> String {
    format!(
        "boss dispatch: this shell carries {} — more than one harness's session, and nothing \
         proves which is this shell's, so the run records no session",
        names.join(" and ")
    )
}

fn usable(raw: Option<String>) -> Option<String> {
    let id = raw?.trim().to_string();
    (!id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
    .then_some(id)
}

/// The work-sessions naming `id` under the family's own `key`, narrowed
/// at the server by the containment door.
pub(crate) fn sessions_query(key: &str, id: &str) -> String {
    let mut doc = serde_json::Map::new();
    doc.insert(key.to_string(), json!(id));
    let doc = Value::Object(doc).to_string();
    format!(
        "/api/jobs?kind=work-session&limit=200&metadata={}",
        percent_encoding::utf8_percent_encode(&doc, crate::job::QUERY_VALUE)
    )
}

/// The rows naming `id` under `key`. Re-checked here, since a server
/// that ignored `metadata=` would answer every work-session there is.
fn naming<'a>(key: &str, id: &str, rows: &'a [Value]) -> Vec<&'a Value> {
    rows.iter()
        .filter(|r| {
            r.get("metadata")
                .and_then(|m| m.get(key))
                .and_then(Value::as_str)
                == Some(id)
        })
        .collect()
}

/// Which packet the session is now: the newest OPEN one naming it, else
/// the newest of any status — a run dispatched from a session whose
/// packet has ended still belongs to that session, and saying so is the
/// truth.
pub(crate) fn current(key: &str, id: &str, rows: &[Value]) -> Option<String> {
    let mut named = naming(key, id, rows);
    named.sort_by_key(|r| {
        (
            r.get("status").and_then(Value::as_str) == Some("open"),
            r.get("opened_at")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        )
    });
    named
        .last()
        .and_then(|r| r.get("id").and_then(Value::as_str))
        .map(str::to_string)
}

/// The work-session `native` names, when it is the signer's — or the
/// sentence saying why none is linked. Every packet naming the id must
/// carry the signer as its `actor`, byte for byte (plan 4eeb127e, root
/// Q3): the id is caller-asserted, and one another actor filed is not
/// this shell's to claim. Two actors naming one id is a contested id,
/// and a contested id links nothing.
fn the_signers(native: &Native, rows: &[Value]) -> std::result::Result<String, String> {
    let Native {
        namespace,
        env,
        key,
        id,
        signer,
    } = native;
    let named = naming(key, id, rows);
    if named.is_empty() {
        return Err(format!(
            "no work-session names {namespace} session {id} (read from {env}, looked up as \
             metadata.{key})"
        ));
    }
    let Some(signer) = signer else {
        return Err(format!(
            "nothing names the actor running this verb, so {namespace} session {id} cannot be \
             held to it"
        ));
    };
    let mut others: Vec<&str> = named
        .iter()
        .map(|r| {
            r.pointer("/metadata/actor")
                .and_then(Value::as_str)
                .unwrap_or("no actor")
        })
        .filter(|actor| actor != signer)
        .collect();
    others.sort_unstable();
    others.dedup();
    if !others.is_empty() {
        return Err(format!(
            "{namespace} session {id} is named by work-sessions of {} as well as or instead of \
             {signer} — an id is linked only when every packet naming it is the signer's, and an \
             alias is never resolved",
            others.join(", ")
        ));
    }
    current(key, id, rows).ok_or_else(|| format!("no work-session names {namespace} session {id}"))
}

/// Every work-session naming the id, or an error when the answer does
/// not establish that it holds them all (review e78c33de). [`current`]
/// chooses newest-open-else-newest, which is only true of the WHOLE
/// matching set: 200 closed rows of a `total` of 201 left the open
/// successor outside the page, and choosing among them recorded a closed
/// packet. So a body with no `total`, or fewer rows than it counts, is
/// unknown — never paged, because a server that ignored `metadata=`
/// would page through every work-session there is to find one id.
fn whole(answer: Option<Value>) -> anyhow::Result<Vec<Value>> {
    let total = match &answer {
        Some(body) => crate::train::list_total(body)?,
        None => 0,
    };
    let rows = crate::train::rows(answer)?;
    if rows.len() < total {
        anyhow::bail!(
            "the lookup answered {} of {total} matching work-sessions — one page cannot say \
             which is current",
            rows.len()
        );
    }
    Ok(rows)
}

/// The session a run records: the hook's, when the hook handed the
/// prompt; otherwise the dispatching shell's, looked up through `get`
/// — each with the path that supplied it. `None` when neither names one,
/// the lookup cannot be read, or the session is not the signer's — said
/// on stderr, never a refusal.
pub(crate) async fn for_the_run<G, Fut>(
    handed: Option<&str>,
    supplied: Option<&Native>,
    get: G,
) -> Option<Linked>
where
    G: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Option<Value>>>,
{
    if let Some(session) = handed {
        return Some(Linked {
            session: session.to_string(),
            source: Source::Hook,
            namespace: None,
        });
    }
    let native = supplied?;
    let (namespace, id) = (&native.namespace, &native.id);
    let rows = match get(sessions_query(&native.key, id)).await {
        Ok(answer) => whole(answer),
        Err(e) => Err(e),
    };
    let found = match rows {
        Ok(rows) => the_signers(native, &rows),
        Err(e) => Err(format!(
            "the work-session of {namespace} session {id} could not be read ({e:#})"
        )),
    };
    match found {
        Ok(session) => Some(Linked {
            session,
            source: Source::Shell,
            namespace: Some(namespace.clone()),
        }),
        Err(why) => {
            eprintln!("boss dispatch: {why} — the run records no session");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SID: &str = "82b21cd0-0df7-4124-ae68-70f9136cd8c4";
    /// The actor the verb signs as in these fixtures, and another one.
    const ME: &str = "agent-claude-b";
    const OTHER: &str = "agent-codex";

    fn session(namespace: &str, env: &str, key: &str) -> Session {
        Session {
            namespace: namespace.into(),
            env: env.into(),
            key: key.into(),
        }
    }

    fn claude() -> Session {
        session("claude-code", "CLAUDE_CODE_SESSION_ID", "session_id")
    }

    fn codex() -> Session {
        session("codex", "CODEX_THREAD_ID", "codex_thread_id")
    }

    /// The shell's id `id` under `family`, read by a verb signing as `ME`.
    fn native(family: Session, id: &str) -> Native {
        Native {
            namespace: family.namespace,
            env: family.env,
            key: family.key,
            id: id.into(),
            signer: Some(ME.into()),
        }
    }

    /// A work-session naming `sid` under `key`, filed by `actor`.
    fn row_by(key: &str, id: &str, status: &str, opened_at: &str, sid: &str, actor: &str) -> Value {
        json!({"id": id, "kind": "work-session", "status": status, "opened_at": opened_at,
               "metadata": {key: sid, "actor": actor}})
    }

    fn row(id: &str, status: &str, opened_at: &str, sid: &str) -> Value {
        row_by("session_id", id, status, opened_at, sid, ME)
    }

    /// `for_the_run` over a lookup that answers `answer`, and the path it read.
    async fn linked(native: &Native, answer: Value) -> (Option<Linked>, String) {
        let asked = std::sync::Mutex::new(None);
        let got = for_the_run(None, Some(native), |path| {
            *asked.lock().unwrap() = Some(path);
            async move { Ok(Some(answer)) }
        })
        .await;
        let path = asked.lock().unwrap().clone().unwrap_or_default();
        (got, path)
    }

    /// THE DEFECT (02654d45): a run dispatched from a Claude Code shell,
    /// with no hook-handed session, recorded none. It records the open
    /// work-session that names the shell's session id — the successor,
    /// when the silence rule ended the first one — and, since S2 of plan
    /// 4eeb127e (backlog 5c58d393), the family that supplied it.
    #[tokio::test]
    async fn a_run_dispatched_from_a_session_shell_records_that_session() {
        let answer = json!({"data": [
            row("48c007cc-8f8c-4e96-a649-c9e94ba3a55d", "closed", "2026-11-16T13:38:01Z", SID),
            row("5ccd0000-0000-4000-8000-000000000002", "open", "2026-11-17T14:45:48Z", SID),
        ], "total": 2});
        let (got, path) = linked(&native(claude(), SID), answer).await;
        assert_eq!(
            got,
            Some(Linked {
                session: "5ccd0000-0000-4000-8000-000000000002".into(),
                source: Source::Shell,
                namespace: Some("claude-code".into()),
            }),
            "the open successor, not the ended packet, and the SHELL supplied it"
        );
        assert!(path.starts_with("/api/jobs?kind=work-session&"), "{path}");
        assert!(path.contains(SID), "narrowed to this session: {path}");
        assert!(path.contains("session_id"), "under Claude's key: {path}");
    }

    /// An ended session with no successor is still the session the run
    /// was dispatched from — the board folds it there, truthfully. The
    /// same holds under a family's own key (plan 4eeb127e, row 18).
    #[test]
    fn an_ended_session_without_a_successor_is_still_its_session() {
        let rows = [row(
            "48c007cc-8f8c-4e96-a649-c9e94ba3a55d",
            "closed",
            "2026-11-16T13:38:01Z",
            SID,
        )];
        assert_eq!(
            current("session_id", SID, &rows).as_deref(),
            Some("48c007cc-8f8c-4e96-a649-c9e94ba3a55d")
        );
        // Of two open packets the newer stands; a row naming another
        // session (a server that ignored the filter) is never taken.
        let rows = [
            row(
                "aaaaaaaa-0000-4000-8000-000000000001",
                "open",
                "2026-11-17T01:00:00Z",
                SID,
            ),
            row(
                "bbbbbbbb-0000-4000-8000-000000000002",
                "open",
                "2026-11-17T09:00:00Z",
                SID,
            ),
            row(
                "cccccccc-0000-4000-8000-000000000003",
                "open",
                "2026-11-17T23:00:00Z",
                "other",
            ),
        ];
        assert_eq!(
            current("session_id", SID, &rows).as_deref(),
            Some("bbbbbbbb-0000-4000-8000-000000000002")
        );
        assert_eq!(current("session_id", SID, &rows[2..]), None);
        let ended = [row_by(
            "codex_thread_id",
            "dddddddd-0000-4000-8000-000000000004",
            "closed",
            "2026-11-18T00:00:00Z",
            "thr_fixture-0001",
            ME,
        )];
        assert_eq!(
            current("codex_thread_id", "thr_fixture-0001", &ended).as_deref(),
            Some("dddddddd-0000-4000-8000-000000000004")
        );
        assert_eq!(current("session_id", "thr_fixture-0001", &ended), None);
    }

    /// The hook's session stands as handed; no shell id, or an answer
    /// that cannot be read, records nothing and refuses nothing.
    #[tokio::test]
    async fn the_hooks_session_stands_and_an_unread_lookup_records_nothing() {
        fn never(path: String) -> anyhow::Result<Option<Value>> {
            panic!("no lookup was owed, and {path} was read")
        }
        let unused = |p: String| async move { never(p) };
        let shell = native(claude(), SID);
        assert_eq!(
            for_the_run(Some("hooked"), Some(&shell), unused).await,
            Some(Linked {
                session: "hooked".into(),
                source: Source::Hook,
                namespace: None,
            })
        );
        assert_eq!(for_the_run(None, None, unused).await, None);
        let dark = |_: String| async { Err(anyhow::anyhow!("connection refused")) };
        assert_eq!(for_the_run(None, Some(&shell), dark).await, None);
        let empty = |_: String| async { Ok(None) };
        assert_eq!(for_the_run(None, Some(&shell), empty).await, None);
    }

    /// REVIEW e78c33de: a page is not the set. 200 closed rows of a
    /// `total` of 201 leave the open successor outside the page, and
    /// choosing among the 200 manufactured a closed answer. An answer
    /// that does not establish it holds every matching row — fewer rows
    /// than its `total`, or no `total` at all — records nothing.
    #[tokio::test]
    async fn a_partial_page_cannot_establish_the_session() {
        let page: Vec<Value> = (0..200)
            .map(|i| {
                row(
                    &format!("closed-{i:03}"),
                    "closed",
                    &format!("2026-11-{:02}T00:00:00Z", 1 + i % 17),
                    SID,
                )
            })
            .collect();
        let shell = native(claude(), SID);
        let (got, _) = linked(&shell, json!({"data": page, "total": 201})).await;
        assert_eq!(got, None, "a partial page chose {got:?}");

        let uncounted = json!({"data": [row("only-0", "open", "2026-11-17T00:00:00Z", SID)]});
        let (got, _) = linked(&shell, uncounted).await;
        assert_eq!(got, None, "an answer with no total chose {got:?}");
    }

    /// REVIEW 08686447: the hook wrote `session` before this car, so a
    /// run carrying one is no evidence the shell path ran. The run
    /// records WHICH path supplied it, beside it, and the car's proof
    /// counts only the shell's. Since S2 the family rides with it; the
    /// hook observed none, so it writes null — which the metadata merge
    /// door reads as a delete, so a relink leaves no stale family.
    #[test]
    fn a_runs_session_says_which_path_and_which_family_supplied_it() {
        let mut metadata = json!({"packet": "p"});
        Linked {
            session: "s-shell".into(),
            source: Source::Shell,
            namespace: Some("codex".into()),
        }
        .record(&mut metadata);
        assert_eq!(
            metadata,
            json!({"packet": "p", "session": "s-shell", SESSION_SOURCE_KEY: "shell",
                   SESSION_NAMESPACE_KEY: "codex"})
        );
        let mut metadata = json!({SESSION_NAMESPACE_KEY: "claude-code"});
        Linked {
            session: "s-hook".into(),
            source: Source::Hook,
            namespace: None,
        }
        .record(&mut metadata);
        assert_eq!(metadata[SESSION_SOURCE_KEY], "hook");
        assert_eq!(metadata["session"], "s-hook");
        assert_eq!(metadata[SESSION_NAMESPACE_KEY], Value::Null);
    }

    #[test]
    fn only_a_filename_shaped_id_is_a_session_id() {
        assert_eq!(usable(Some(format!(" {SID}\n"))).as_deref(), Some(SID));
        for bad in ["", "  ", "../x", "a b", "s/1"] {
            assert_eq!(usable(Some(bad.into())), None, "{bad:?}");
        }
        assert_eq!(usable(None), None);
    }

    /// THE VARIABLES ARE THE ROSTER'S (plan 4eeb127e, S2). The shell's
    /// session is read from every `[session].env` the compiled roster
    /// declares, once per family; a shell carrying ONE family's variable
    /// names that family. The values here are fixtures — no test reads
    /// this process's environment.
    #[test]
    fn a_shell_names_the_family_whose_variable_it_carries() {
        let declared = crate::harness::sessions(
            &crate::harness::compiled().expect("the compiled roster reads"),
        );
        assert_eq!(declared, vec![claude(), codex()], "one entry per family");
        let shell = |vars: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                vars.iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, v)| v.to_string())
                    .ok_or(std::env::VarError::NotPresent)
            }
        };
        assert_eq!(in_shell(&declared, shell(&[])), Ok(None));
        assert_eq!(
            in_shell(&declared, shell(&[("CODEX_THREAD_ID", "thr_fixture-0001")])),
            Ok(Some((codex(), "thr_fixture-0001".to_string())))
        );
        assert_eq!(
            in_shell(&declared, shell(&[("CLAUDE_CODE_SESSION_ID", SID)])),
            Ok(Some((claude(), SID.to_string())))
        );
        // A variable no row declares names nothing; a blank one is unset;
        // a value that is no session id records none.
        assert_eq!(
            in_shell(&declared, shell(&[("OTHER_THREAD_ID", "thr_fixture-0002")])),
            Ok(None)
        );
        assert_eq!(
            in_shell(
                &declared,
                shell(&[
                    ("CODEX_THREAD_ID", "thr_fixture-0001"),
                    ("CLAUDE_CODE_SESSION_ID", " ")
                ])
            ),
            Ok(Some((codex(), "thr_fixture-0001".to_string())))
        );
        assert_eq!(
            in_shell(&declared, shell(&[("CODEX_THREAD_ID", "../x")])),
            Ok(None)
        );
        // Present but not Unicode (review ac9c1baa B1): set, and no id.
        let undecodable = |name: &str| match name {
            "CODEX_THREAD_ID" => Err(not_unicode()),
            _ => Err(std::env::VarError::NotPresent),
        };
        assert_eq!(in_shell(&declared, undecodable), Ok(None));
    }

    /// What `std::env::var` answers for a variable that is set and does
    /// not decode. `in_shell` drops the payload unread, so a placeholder
    /// stands in for the bytes; the real 0xff rides the process-shaped
    /// test at the end of this module.
    fn not_unicode() -> std::env::VarError {
        std::env::VarError::NotUnicode(std::ffi::OsString::from("dropped unread"))
    }

    /// TWO FAMILIES IN ONE SHELL LINK NOTHING (plan 4eeb127e, row 12): a
    /// Codex started inside a Claude shell inherits
    /// CLAUDE_CODE_SESSION_ID, and nothing can prove which of the two is
    /// this shell's. The refusal names the VARIABLES and never a value.
    #[test]
    fn two_namespaces_in_one_shell_link_nothing() {
        let declared = vec![claude(), codex()];
        let both = |name: &str| match name {
            "CLAUDE_CODE_SESSION_ID" => Ok(SID.to_string()),
            "CODEX_THREAD_ID" => Ok("thr_fixture-0001".to_string()),
            _ => Err(std::env::VarError::NotPresent),
        };
        let names = in_shell(&declared, both).expect_err("two families are refused");
        assert_eq!(names, vec!["CLAUDE_CODE_SESSION_ID", "CODEX_THREAD_ID"]);
        let said = ambiguous(&names);
        assert!(
            said.contains("CLAUDE_CODE_SESSION_ID") && said.contains("CODEX_THREAD_ID"),
            "{said}"
        );
        assert!(
            !said.contains(SID) && !said.contains("thr_fixture-0001"),
            "a value was printed: {said}"
        );
        // Even when one of the two is no usable id: still two families.
        let garbled = |name: &str| match name {
            "CLAUDE_CODE_SESSION_ID" => Ok("a b".to_string()),
            "CODEX_THREAD_ID" => Ok("thr_fixture-0001".to_string()),
            _ => Err(std::env::VarError::NotPresent),
        };
        assert!(in_shell(&declared, garbled).is_err());
        // Or when one of the two does not decode at all (review ac9c1baa
        // B1): a valid Claude id beside it is still not this shell's.
        let undecodable = |name: &str| match name {
            "CLAUDE_CODE_SESSION_ID" => Ok(SID.to_string()),
            "CODEX_THREAD_ID" => Err(not_unicode()),
            _ => Err(std::env::VarError::NotPresent),
        };
        assert_eq!(
            in_shell(&declared, undecodable),
            Err(vec![
                "CLAUDE_CODE_SESSION_ID".to_string(),
                "CODEX_THREAD_ID".to_string()
            ])
        );
    }

    /// NAMESPACES NEVER CROSS (plan 4eeb127e, row 13): byte-equal ids in
    /// two families. A Codex shell queries `codex_thread_id` only, and a
    /// server that ignored the filter and answered Claude rows still
    /// links nothing; the reverse holds too.
    #[tokio::test]
    async fn a_codex_id_equal_to_a_claude_session_id_never_matches_the_claude_row() {
        let claude_rows = json!({"data": [
            row("5ccd0000-0000-4000-8000-000000000002", "open", "2026-11-17T14:45:48Z", SID),
        ], "total": 1});
        let (got, path) = linked(&native(codex(), SID), claude_rows).await;
        assert_eq!(got, None, "a Codex id matched a Claude row");
        assert!(path.contains("codex_thread_id"), "{path}");
        assert!(!path.contains("session_id"), "{path}");

        let codex_rows = json!({"data": [row_by(
            "codex_thread_id",
            "c0de0000-0000-4000-8000-000000000003",
            "open",
            "2026-11-17T14:45:48Z",
            SID,
            ME,
        )], "total": 1});
        let (got, _) = linked(&native(claude(), SID), codex_rows.clone()).await;
        assert_eq!(got, None, "a Claude id matched a Codex row");
        let (got, _) = linked(&native(codex(), SID), codex_rows).await;
        assert_eq!(
            got,
            Some(Linked {
                session: "c0de0000-0000-4000-8000-000000000003".into(),
                source: Source::Shell,
                namespace: Some("codex".into()),
            })
        );
    }

    /// AN ID NO WORK-SESSION NAMES RECORDS NONE (plan 4eeb127e, rows 7
    /// and 11). Until a writer records `codex_thread_id` (slice S3), every
    /// Codex shell is this case — an honest absence, said on stderr.
    #[tokio::test]
    async fn an_id_no_work_session_names_records_none() {
        let (got, path) = linked(
            &native(codex(), "thr_fixture-0001"),
            json!({"data": [], "total": 0}),
        )
        .await;
        assert_eq!(got, None);
        assert!(path.contains("thr_fixture-0001"), "{path}");
    }

    /// NEVER THE NEWEST OF AN ACTOR (plan 4eeb127e, row 10): an open
    /// work-session of the very actor signing, which names no thread, is
    /// not this shell's session — even from a server that ignored the
    /// filter and handed it over.
    #[tokio::test]
    async fn an_open_session_of_the_same_actor_without_the_key_is_never_chosen() {
        let unkeyed = json!({"data": [
            {"id": "05b00000-0000-4000-8000-000000000005", "kind": "work-session",
             "status": "open", "opened_at": "2026-11-18T17:01:47Z",
             "metadata": {"actor": ME}},
        ], "total": 1});
        let (got, _) = linked(&native(codex(), "thr_fixture-0001"), unkeyed).await;
        assert_eq!(got, None);
    }

    /// THE SESSION MUST BE THE SIGNER'S (plan 4eeb127e, row 14; root Q3).
    /// A caller-asserted id that names another actor's work-session links
    /// nothing. Equality is STRICT: an alias is never resolved, so the
    /// registered id and an address of one account do not match — a
    /// false negative the record states, never a guessed link. Any row of
    /// another actor naming the id refuses, and so does an unnamed signer.
    #[tokio::test]
    async fn a_session_of_another_actor_is_never_linked() {
        let theirs = json!({"data": [row_by(
            "session_id", "07e40000-0000-4000-8000-000000000006", "open",
            "2026-11-17T14:45:48Z", SID, OTHER,
        )], "total": 1});
        let (got, _) = linked(&native(claude(), SID), theirs).await;
        assert_eq!(got, None, "another actor's session was linked");

        let mixed = json!({"data": [
            row("5ccd0000-0000-4000-8000-000000000002", "open", "2026-11-17T14:45:48Z", SID),
            row_by("session_id", "07e40000-0000-4000-8000-000000000006", "closed",
                   "2026-11-16T14:45:48Z", SID, OTHER),
        ], "total": 2});
        let (got, _) = linked(&native(claude(), SID), mixed).await;
        assert_eq!(got, None, "an id two actors claim was linked");

        let alias = boss_testing::test_values::example_email();
        let aliased = json!({"data": [row_by(
            "session_id", "5ccd0000-0000-4000-8000-000000000002", "open",
            "2026-11-17T14:45:48Z", SID, &alias,
        )], "total": 1});
        let (got, _) = linked(&native(claude(), SID), aliased).await;
        assert_eq!(got, None, "an alias was resolved");

        let mine = json!({"data": [
            row("5ccd0000-0000-4000-8000-000000000002", "open", "2026-11-17T14:45:48Z", SID),
        ], "total": 1});
        let unnamed = Native {
            signer: None,
            ..native(claude(), SID)
        };
        let (got, _) = linked(&unnamed, mine).await;
        assert_eq!(got, None, "an unnamed signer was linked");
    }

    /// REVIEW ac9c1baa B1: A PRESENT VARIABLE COUNTS EVEN WHEN IT DOES NOT
    /// DECODE. `std::env::var(name).ok()` answered a non-Unicode value
    /// exactly as it answered an unset one, so a shell carrying a valid
    /// Claude id AND a `CODEX_THREAD_ID` holding byte 0xff was read as a
    /// Claude shell and linked — the two-family refusal above defeated by
    /// one byte. Measured by the reviewer on d0af0e03: this child observed
    /// 101. The shape is the real one: this test binary re-run as a child
    /// with a cleared environment the OS itself carries, read through the
    /// production getter in `supplied`, never a fixture closure. Beside it,
    /// the controls: one valid family still links, none set links nothing,
    /// and an undecodable value alone is present but never an id. No leg
    /// prints a value — neither the id nor the undecodable byte.
    #[cfg(unix)]
    #[test]
    fn a_present_variable_that_does_not_decode_still_counts_in_a_real_process() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        const CASE: &str = "BOSS_TEST_DISPATCH_SESSION_CASE";
        const NAME: &str = "dispatch_session::tests::\
                            a_present_variable_that_does_not_decode_still_counts_in_a_real_process";
        if let Ok(case) = std::env::var(CASE) {
            let got = supplied().map(|n| (n.namespace, n.id, n.signer));
            let want = match case.as_str() {
                "valid-family" => {
                    Some(("claude-code".to_string(), SID.to_string(), Some(ME.into())))
                }
                "two-families" | "absent-family" | "undecodable-alone" => None,
                other => panic!("no such case: {other}"),
            };
            assert_eq!(got, want, "case {case}");
            return;
        }
        let undecodable = || OsString::from_vec(vec![0xff]);
        let cases: [(&str, Vec<(&str, OsString)>); 4] = [
            (
                "two-families",
                vec![
                    ("CLAUDE_CODE_SESSION_ID", SID.into()),
                    ("CODEX_THREAD_ID", undecodable()),
                ],
            ),
            ("valid-family", vec![("CLAUDE_CODE_SESSION_ID", SID.into())]),
            ("absent-family", vec![]),
            (
                "undecodable-alone",
                vec![("CODEX_THREAD_ID", undecodable())],
            ),
        ];
        for (case, vars) in cases {
            let out =
                std::process::Command::new(std::env::current_exe().expect("this test's binary"))
                    .args(["--exact", NAME, "--nocapture"])
                    .env_clear()
                    .env(CASE, case)
                    .env("BOSS_ACTOR", ME)
                    .envs(vars)
                    .output()
                    .expect("re-run this test");
            let said = String::from_utf8_lossy(&out.stderr).into_owned();
            assert!(
                out.status.success(),
                "case {case}: stdout={} stderr={said}",
                String::from_utf8_lossy(&out.stdout)
            );
            assert!(
                !out.stdout.contains(&0xff) && !out.stderr.contains(&0xff),
                "case {case}: the undecodable value was printed"
            );
            assert!(!said.contains(SID), "case {case}: the id was printed");
            if case == "two-families" {
                assert!(
                    said.contains("CLAUDE_CODE_SESSION_ID and CODEX_THREAD_ID"),
                    "case {case}: the refusal names both variables: {said}"
                );
            }
        }
    }
}
