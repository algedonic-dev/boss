//! `boss policy change <op> …` asks for one privilege change, as a
//! `change-a-privilege` packet a person signs (design 71f1113a, backlog
//! dfe749f9). `boss policy check <packet>` tells the signer or a reviewer
//! whether that packet's words follow from its rows and whether the row
//! has moved since.
//!
//! Neither writes a policy. `change` reads the row as it stands, works
//! out from the two rows whether access widens or narrows, and makes one
//! POST to the jobs API. `check` only reads. The write waits for backlog
//! 844aa03d, which reads the signed step through the same module
//! ([`boss_policy_client::privilege_change`]).
//!
//! A read that fails refuses. An unreadable rule is never "no rule": the
//! signer would be shown a change from nothing.

use anyhow::{Context, Result, anyhow, bail};
use boss_policy_client::privilege_change::{
    self, After, Before, Change, EveryKind, HOLDERS_MAX, Judged, KIND, Op, SIGNED_STEP,
};
use boss_policy_client::role_reader::RegistryRoles;
use boss_policy_client::types::rule_id;
use boss_policy_client::{Action, PolicyRule, Resource, Scope, UserOverride};
use chrono::{DateTime, Utc};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::steps::Wire;

/// What `boss policy change` was asked for, before anything is read.
pub(crate) struct Asked {
    pub(crate) op: Op,
    pub(crate) role: Option<String>,
    pub(crate) user: Option<String>,
    pub(crate) resource: String,
    pub(crate) action: Action,
    pub(crate) scope: Option<Scope>,
    pub(crate) expires: Option<DateTime<Utc>>,
    pub(crate) id: Option<String>,
    pub(crate) reason: String,
    pub(crate) dry_run: bool,
}

pub(crate) fn parse_op(word: &str) -> Result<Op, String> {
    Op::ALL
        .into_iter()
        .find(|op| op.as_str() == word)
        .ok_or_else(|| format!("one of {}", Op::ALL.map(Op::as_str).join(", ")))
}

/// The three services a change is read from. The packet goes to `jobs`.
struct Doors {
    jobs: Wire,
    policy: Wire,
    people: Wire,
}

impl Doors {
    fn live() -> Result<Self> {
        let base = crate::sor_client::resolve_jobs_base(None)?;
        let at = |base: String| Wire::at(base, crate::identity::caller());
        let people =
            crate::owner::people_base_from(std::env::var(crate::owner::PEOPLE_ENV).ok(), &base);
        Ok(Self {
            policy: at(crate::owner::on_port(&base, boss_ports::prod("policy")))?,
            people: at(people)?,
            jobs: at(base)?,
        })
    }

    /// The rule under `id`. Only the policy service's own "not found" for
    /// this id is absence.
    async fn rule(&self, id: &str) -> Result<Option<PolicyRule>> {
        let path = format!("/api/policy/rules/{id}");
        let (status, body) = self.policy.call_answering(Method::GET, &path, None).await?;
        let text = String::from_utf8_lossy(&body);
        if status == StatusCode::NOT_FOUND && text == format!("rule {id} not found") {
            return Ok(None);
        }
        if status != StatusCode::OK {
            bail!("could not read rule {id}, so nothing was filed: {status} {text}");
        }
        let rule: PolicyRule =
            serde_json::from_slice(&body).with_context(|| format!("GET {path} is not a rule"))?;
        if rule.id != id {
            bail!("GET {path} answered rule {}", rule.id);
        }
        Ok(Some(rule))
    }

    async fn overrides(&self, user: &str) -> Result<Vec<UserOverride>> {
        let path = format!("/api/policy/user-overrides/{user}");
        read(&self.policy, &path).await
    }

    async fn roles(&self) -> Result<RegistryRoles> {
        let (agents, automations, people) = tokio::try_join!(
            read(&self.jobs, "/api/agents"),
            read(&self.jobs, "/api/agents/automations"),
            read(&self.people, "/api/people"),
        )?;
        RegistryRoles::from_sources(agents, automations, people)
            .map_err(|e| anyhow!("could not read who holds which role: {e}"))
    }

    /// What stands on Create on `job` beside a `job:<kind>` row, for the
    /// door that asks both; `None` for every other row.
    async fn every_kind(
        &self,
        resource: &Resource,
        action: Action,
        own: &[UserOverride],
        role: Option<&str>,
    ) -> Result<Option<EveryKind>> {
        if !privilege_change::counts_every_kind(resource, action) {
            return Ok(None);
        }
        let job = Resource::job();
        Ok(Some(EveryKind {
            row: the_one(own, &job, action)?,
            role_rule: match role {
                Some(role) => self.rule(&rule_id(role, &job, action)).await?,
                None => None,
            },
        }))
    }

    async fn before_rule(&self, role: &str, resource: &Resource, action: Action) -> Result<Before> {
        let id = rule_id(role, resource, action);
        let (rule, roles, every_kind) = tokio::try_join!(
            self.rule(&id),
            self.roles(),
            self.every_kind(resource, action, &[], Some(role))
        )?;
        let mut role_holders = roles.holders(role).map_err(|e| anyhow!("{e}"))?;
        let role_holder_count = role_holders.len();
        role_holders.truncate(HOLDERS_MAX);
        Ok(Before::Rule {
            rule,
            role_holders,
            role_holder_count,
            every_kind,
        })
    }

    async fn before_override(
        &self,
        user: &str,
        resource: &Resource,
        action: Action,
    ) -> Result<Before> {
        let (overrides, roles) = tokio::try_join!(self.overrides(user), self.roles())?;
        let record = roles
            .lookup(user)
            .map_err(|e| anyhow!("{e}"))?
            .ok_or_else(|| {
                anyhow!(
                    "no registry knows `{user}`: an override names an active employee, a \
                     registered agent or a registered automation"
                )
            })?;
        // An override is found by the exact id a caller signs as, so one
        // written on an alias would never answer.
        if record.actor_id != user && !user.starts_with("automation:") {
            bail!(
                "`{user}` is another name for `{}`; name that id, which is the one the policy \
                 service looks an override up by",
                record.actor_id
            );
        }
        let own: Vec<_> = overrides
            .into_iter()
            .filter(|o| o.user_id == user)
            .collect();
        let row = the_one(&own, resource, action)?;
        let every_kind = self
            .every_kind(resource, action, &own, record.role.as_deref())
            .await?;
        let role_rule = match &record.role {
            Some(role) => self.rule(&rule_id(role, resource, action)).await?,
            None => None,
        };
        Ok(Before::Override {
            row,
            role: record.role,
            role_rule,
            every_kind,
        })
    }
}

/// One person's live override on this action and resource.
fn the_one(
    own: &[UserOverride],
    resource: &Resource,
    action: Action,
) -> Result<Option<UserOverride>> {
    let mut here = own
        .iter()
        .filter(|o| &o.resource == resource && o.action == action);
    let row = here.next().cloned();
    if let (Some(row), Some(_)) = (&row, here.next()) {
        bail!(
            "{} has more than one live override for {} on {resource}; which one answers is not \
             something a packet can say",
            row.user_id,
            action.as_str()
        );
    }
    Ok(row)
}

async fn read<T: DeserializeOwned>(wire: &Wire, path: &str) -> Result<T> {
    let body = wire
        .call(Method::GET, path, None)
        .await?
        .with_context(|| format!("GET {path} answered no body"))?;
    serde_json::from_value(body).with_context(|| format!("GET {path} answered something else"))
}

/// `boss policy change` against the system of record.
pub(crate) async fn change(asked: Asked) -> Result<()> {
    let base = crate::sor_client::resolve_jobs_base(None)?;
    let doors = Doors::live()?;
    let owner = match asked.dry_run {
        true => String::new(),
        false => crate::owner::for_filing_at(&base).await,
    };
    print!("{}", change_on(&doors, asked, &owner).await?);
    Ok(())
}

/// The change asked for, with its `before` read live.
async fn build(doors: &Doors, asked: &Asked) -> Result<Change> {
    let Asked {
        op, scope, expires, ..
    } = asked;
    let resource = Resource::new(asked.resource.clone());
    let word = op.as_str();
    let sets_a_scope = matches!(op, Op::RuleCreate | Op::RuleEdit | Op::OverrideCreate);
    if sets_a_scope != scope.is_some() {
        bail!(match sets_a_scope {
            true => format!("`{word}` needs --scope: which rows it allows"),
            false => format!("`{word}` takes no --scope: it removes the row as it stands"),
        });
    }
    if *op != Op::OverrideCreate && (expires.is_some() || asked.id.is_some()) {
        bail!("--expires and --id belong to `override-create` only");
    }
    if expires.is_some_and(|at| at <= boss_clock_client::wall_now()) {
        bail!("--expires is in the past, so the override would never answer");
    }
    let (before, after) = match (op.is_rule(), &asked.role, &asked.user) {
        (true, Some(role), None) => {
            let before = doors.before_rule(role, &resource, asked.action).await?;
            let live = match &before {
                Before::Rule { rule, .. } => rule.clone(),
                Before::Override { .. } => None,
            };
            let rule = match (scope, live) {
                (Some(scope), _) => {
                    PolicyRule::new(role, resource.clone(), asked.action, scope.clone())
                }
                (None, Some(live)) => PolicyRule {
                    active: false,
                    ..live
                },
                (None, None) => bail!(
                    "there is no rule {} to retire",
                    rule_id(role, &resource, asked.action)
                ),
            };
            (before, After::Rule { rule })
        }
        (false, None, Some(user)) => {
            let before = doors.before_override(user, &resource, asked.action).await?;
            let row = scope.as_ref().map(|scope| UserOverride {
                id: asked.id.clone().unwrap_or_else(|| {
                    format!("{user}-{resource}-{}", asked.action.as_str()).replace(':', "-")
                }),
                user_id: user.clone(),
                resource: resource.clone(),
                action: asked.action,
                scope: scope.clone(),
                reason: asked.reason.clone(),
                expires_at: *expires,
            });
            (before, After::Override { row })
        }
        (true, ..) => bail!("`{word}` changes a role's rule: name one --role and no --user"),
        (false, ..) => bail!("`{word}` changes one user's override: name one --user and no --role"),
    };
    Ok(Change {
        op: *op,
        reason: asked.reason.clone(),
        before,
        after,
    })
}

fn body(change: &Change, judged: &Judged, owner: &str) -> Result<Value> {
    Ok(json!({
        "kind": KIND,
        "status": "open",
        "owner_id": owner,
        "priority": "standard",
        "tags": [],
        "subject": { "subject_kind": "custom", "id": judged.target },
        "title": judged.headline,
        "metadata": change.metadata().map_err(|e| anyhow!(e))?,
    }))
}

async fn change_on(doors: &Doors, asked: Asked, owner: &str) -> Result<String> {
    if asked.reason.trim().is_empty() {
        bail!("a privilege change needs a reason, and none was given; nothing was filed");
    }
    let change = build(doors, &asked).await?;
    let judged = change
        .judge()
        .map_err(|e| anyhow!("{e}; nothing was filed"))?;
    let body = body(&change, &judged, owner)?;
    if asked.dry_run {
        return Ok(format!(
            "{}\n\n{}\n\nboss policy: DRY RUN, nothing was filed\n",
            judged.words,
            serde_json::to_string_pretty(&body)?
        ));
    }
    // The row goes live with the car that can write what is signed.
    let (status, text) = doors
        .jobs
        .call_answering(Method::GET, &format!("/api/workflows/{KIND}"), None)
        .await?;
    match status {
        StatusCode::OK => {}
        StatusCode::NOT_FOUND => bail!(
            "the {KIND} protocol is not live yet: the car that writes a signed change (backlog \
             844aa03d) brings it. Nothing was filed; --dry-run shows what would be"
        ),
        other => bail!(
            "could not read whether the {KIND} protocol is live, so nothing was filed: {other} {}",
            String::from_utf8_lossy(&text)
        ),
    }
    let filed = doors
        .jobs
        .call(Method::POST, "/api/jobs", Some(body))
        .await
        .with_context(|| format!("filing the {KIND} packet"))?
        .context("POST /api/jobs answered no body")?;
    let id = filed["id"]
        .as_str()
        .with_context(|| format!("POST /api/jobs answered no id: {filed}"))?;
    Ok(format!(
        "{}\n\nboss policy: filed {KIND} {id}. No policy was written. It waits for the passkey \
         of a platform-admin person who is not its filer, at /ux/jobs/{id}\n",
        judged.words
    ))
}

/// `boss policy check <packet>` against the system of record.
pub(crate) async fn check(packet: &str) -> Result<()> {
    print!("{}", check_on(&Doors::live()?, packet).await?);
    Ok(())
}

async fn check_on(doors: &Doors, packet: &str) -> Result<String> {
    let job = doors.jobs.resolve(packet, Some(KIND)).await?;
    if job["kind"] != KIND {
        bail!("{packet} is a {} packet, not a {KIND} one", job["kind"]);
    }
    let step = job["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| s["spec_slug"] == SIGNED_STEP)
        .with_context(|| format!("{packet} has no `{SIGNED_STEP}` step"))?;
    let (change, judged) = privilege_change::from_signed(&step["metadata"])
        .map_err(|e| anyhow!("DO NOT SIGN: {e}"))?;
    let row = |o: &UserOverride| (o.user_id.clone(), o.resource.clone(), o.action);
    let live = match (&change.before, &change.after) {
        (_, After::Rule { rule }) => {
            doors
                .before_rule(&rule.role, &rule.resource, rule.action)
                .await?
        }
        (Before::Override { row: Some(o), .. }, _) | (_, After::Override { row: Some(o) }) => {
            let (user, resource, action) = row(o);
            doors.before_override(&user, &resource, action).await?
        }
        _ => bail!("DO NOT SIGN: the packet names no row"),
    };
    if let Some(how) = privilege_change::moved(&change.before, &live) {
        bail!(
            "DO NOT SIGN: the row has moved since this packet was filed: {how}. Reject it and \
             file a new one"
        );
    }
    // Who the change reaches is what the signer decides on, and a packet
    // filed by hand can name anyone.
    if let (
        Before::Rule {
            role_holders: said,
            role_holder_count: was,
            ..
        },
        Before::Rule {
            role_holders: hold,
            role_holder_count: is,
            ..
        },
    ) = (&change.before, &live)
        && (said, was) != (hold, is)
    {
        bail!(
            "DO NOT SIGN: the packet says {was} hold the role [{}] and the registries say {is} \
             [{}]. Reject it and file a new one",
            said.join(", "),
            hold.join(", ")
        );
    }
    Ok(format!(
        "{}\n\nThe words follow from the packet's rows, and the row still stands as it was read \
         when the packet was filed.\n",
        judged.words
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;
    use axum::http::Uri;
    use axum::response::IntoResponse;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    const READER: &str = "automation:run-car-probe-reader";
    const RULE: &str = "/api/policy/rules/bookkeeper:asset:update";

    /// One stub in place of the three services. It answers what it is
    /// told and keeps every write it is sent.
    #[derive(Clone, Default)]
    struct Stub {
        answers: Arc<Mutex<BTreeMap<String, (u16, String)>>>,
        writes: Arc<Mutex<Vec<(String, Value)>>>,
    }

    impl Stub {
        fn says(&self, path: &str, status: u16, body: impl ToString) {
            self.answers
                .lock()
                .unwrap()
                .insert(path.into(), (status, body.to_string()));
        }
        fn writes(&self) -> Vec<(String, Value)> {
            self.writes.lock().unwrap().clone()
        }
    }

    async fn stub() -> (Stub, Doors) {
        let stub = Stub::default();
        stub.says(
            "/api/agents",
            200,
            json!({"data":[{"id":"agent-codex","aliases":["codex@a.test"],"role":"platform-admin"}],"total":1}),
        );
        stub.says(
            "/api/agents/automations",
            200,
            json!({"data":[{"id":READER,"role":"audit-readonly"}],"total":1}),
        );
        stub.says(
            "/api/people",
            200,
            json!([{"id":"emp-a","status":"active","role":"bookkeeper"}]),
        );
        stub.says(&format!("/api/policy/user-overrides/{READER}"), 200, "[]");
        stub.says(&format!("/api/workflows/{KIND}"), 200, "{}");
        let seen = stub.clone();
        let app = axum::Router::new().fallback(
            move |method: axum::http::Method, uri: Uri, body: Bytes| {
                let seen = seen.clone();
                async move {
                    let path = uri.path().to_string();
                    if method != axum::http::Method::GET {
                        let sent = serde_json::from_slice(&body).unwrap_or(Value::Null);
                        seen.writes
                            .lock()
                            .unwrap()
                            .push((format!("{method} {path}"), sent));
                        return (
                            axum::http::StatusCode::OK,
                            r#"{"id":"filed-1"}"#.to_string(),
                        )
                            .into_response();
                    }
                    let told = seen.answers.lock().unwrap().get(&path).cloned();
                    let (status, body) = told.unwrap_or_else(|| {
                        let id = path.rsplit('/').next().unwrap_or_default();
                        (404, format!("rule {id} not found"))
                    });
                    (axum::http::StatusCode::from_u16(status).unwrap(), body).into_response()
                }
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let wire = || {
            let caller = crate::identity::Caller {
                id: "agent-codex".into(),
                source: crate::identity::Source::Env,
            };
            Wire::at(base.clone(), Some(caller)).unwrap()
        };
        let doors = Doors {
            jobs: wire(),
            policy: wire(),
            people: wire(),
        };
        (stub, doors)
    }

    fn the_reader() -> Asked {
        Asked {
            op: Op::OverrideCreate,
            role: None,
            user: Some(READER.into()),
            resource: "pool-active".into(),
            action: Action::Read,
            scope: Some(Scope::All),
            expires: None,
            id: Some("probe-reader-reads-active-pools".into()),
            reason: "A recorded car probe reads the active pool rows".into(),
            dry_run: false,
        }
    }

    fn a_rule(op: Op, scope: Option<Scope>) -> Asked {
        Asked {
            op,
            role: Some("bookkeeper".into()),
            user: None,
            resource: "asset".into(),
            action: Action::Update,
            scope,
            id: None,
            ..the_reader()
        }
    }

    fn bookkeeper_rule(scope: Scope) -> Value {
        json!(PolicyRule::new(
            "bookkeeper",
            Resource::new("asset"),
            Action::Update,
            scope
        ))
    }

    /// The first packet this verb is for: one override, filed once, and
    /// no other write to any service.
    #[tokio::test]
    async fn an_override_is_filed_and_no_policy_is_written() {
        let (stub, doors) = stub().await;
        let said = change_on(&doors, the_reader(), "emp-david").await.unwrap();
        assert!(said.contains("No policy was written"), "{said}");
        let writes = stub.writes();
        let [(door, sent)] = writes.as_slice() else {
            panic!("one write, not {writes:?}")
        };
        assert_eq!(door, "POST /api/jobs");
        assert_eq!(sent["kind"], KIND);
        assert_eq!(sent["metadata"]["effect"], "widens");
        assert_eq!(
            sent["title"],
            "automation:run-car-probe-reader gains read on pool-active: every row"
        );
        assert_eq!(
            sent["metadata"]["after"]["override"]["id"],
            "probe-reader-reads-active-pools"
        );
        assert_eq!(sent["metadata"]["before"]["role"], "audit-readonly");
        privilege_change::from_signed(&sent["metadata"]).unwrap();
    }

    #[tokio::test]
    async fn a_rule_is_filed_with_the_row_as_it_stands() {
        let (stub, doors) = stub().await;
        stub.says(RULE, 200, bookkeeper_rule(Scope::All));
        for (asked, effect) in [
            (a_rule(Op::RuleRetire, None), "narrows"),
            (a_rule(Op::RuleEdit, Some(Scope::Self_)), "narrows"),
        ] {
            change_on(&doors, asked, "").await.unwrap();
            let (door, sent) = stub.writes().pop().unwrap();
            assert_eq!(door, "POST /api/jobs");
            assert_eq!(sent["metadata"]["effect"], effect);
            assert_eq!(
                sent["metadata"]["before"]["rule"],
                bookkeeper_rule(Scope::All)
            );
            assert_eq!(sent["metadata"]["before"]["role_holders"], json!(["emp-a"]));
        }
        // The row exists, so creating it is not the change it needs.
        let again = a_rule(Op::RuleCreate, Some(Scope::All));
        let refused = change_on(&doors, again, "").await.unwrap_err().to_string();
        assert!(refused.contains("already exists"), "{refused}");
        assert_eq!(stub.writes().len(), 2);
    }

    #[tokio::test]
    async fn what_is_not_one_change_with_a_reason_files_nothing() {
        let (stub, doors) = stub().await;
        let cases = [
            (
                Asked {
                    reason: " \n".into(),
                    ..the_reader()
                },
                "needs a reason",
            ),
            (
                Asked {
                    role: Some("bookkeeper".into()),
                    ..the_reader()
                },
                "one --user and no --role",
            ),
            (
                Asked {
                    user: Some(READER.into()),
                    ..a_rule(Op::RuleCreate, Some(Scope::All))
                },
                "one --role and no --user",
            ),
            (
                Asked {
                    user: Some("codex@a.test".into()),
                    ..the_reader()
                },
                "another name for `agent-codex`",
            ),
            (
                Asked {
                    user: Some("nobody-here".into()),
                    ..the_reader()
                },
                "no registry knows",
            ),
            (
                Asked {
                    expires: Some(DateTime::UNIX_EPOCH),
                    ..the_reader()
                },
                "in the past",
            ),
            (a_rule(Op::RuleRetire, None), "to retire"),
        ];
        for user in ["codex@a.test", "nobody-here"] {
            stub.says(&format!("/api/policy/user-overrides/{user}"), 200, "[]");
        }
        for (asked, why) in cases {
            let refused = change_on(&doors, asked, "").await.unwrap_err();
            let refused = format!("{refused:#}");
            assert!(refused.contains(why), "{why}: {refused}");
        }
        assert!(stub.writes().is_empty(), "{:?}", stub.writes());
    }

    /// A refused or failed read is not an absent row, and an absent
    /// protocol is not a packet.
    #[tokio::test]
    async fn an_unread_row_or_a_kind_that_is_not_live_files_nothing() {
        let (stub, doors) = stub().await;
        for (status, body) in [
            (403, "denied"),
            (503, "down"),
            (404, "no such route"),
            (200, "[]"),
        ] {
            stub.says(RULE, status, body);
            let asked = a_rule(Op::RuleCreate, Some(Scope::All));
            assert!(change_on(&doors, asked, "").await.is_err(), "{status}");
        }
        stub.says(&format!("/api/workflows/{KIND}"), 404, "");
        let refused = change_on(&doors, the_reader(), "").await.unwrap_err();
        assert!(refused.to_string().contains("not live yet"), "{refused}");
        let dry = Asked {
            dry_run: true,
            ..the_reader()
        };
        let said = change_on(&doors, dry, "").await.unwrap();
        assert!(said.contains("This WIDENS access"), "{said}");
        assert!(stub.writes().is_empty());
    }

    fn opens(role: &str, resource: Resource) -> Value {
        json!(PolicyRule::new(role, resource, Action::Create, Scope::All))
    }

    /// Create on `job` opens every kind and is asked first, so a change to
    /// one kind's row neither gives nor takes anything while it stands
    /// (backlog 3845a405).
    #[tokio::test]
    async fn a_change_to_one_kind_counts_the_grant_on_every_kind() {
        let kind = "/api/policy/rules/bookkeeper:job:ops-request:create";
        let every = "/api/policy/rules/bookkeeper:job:create";
        let asked = |op, scope| Asked {
            resource: "job:ops-request".into(),
            action: Action::Create,
            ..a_rule(op, scope)
        };
        for (op, scope, stands) in [
            (Op::RuleCreate, Some(Scope::All), false),
            (Op::RuleRetire, None, true),
        ] {
            let (stub, doors) = stub().await;
            if stands {
                let row = opens("bookkeeper", Resource::job_of_kind("ops-request"));
                stub.says(kind, 200, row);
            }
            // No grant on every kind: the row alone decides.
            let said = change_on(&doors, asked(op, scope.clone()), "")
                .await
                .unwrap();
            assert!(said.contains("so it is refused"), "{said}");
            assert!(!said.contains("NO ANSWER"), "{said}");

            stub.says(every, 200, opens("bookkeeper", Resource::job()));
            let said = change_on(&doors, asked(op, scope), "").await.unwrap();
            assert!(said.contains("This changes NO ANSWER today"), "{said}");
            for lie in [
                "WIDENS",
                "NARROWS",
                "gains",
                "loses",
                "Today: no rule",
                "After: no rule",
            ] {
                assert!(!said.contains(lie), "{lie}: {said}");
            }
            let sent = stub.writes().pop().unwrap().1;
            assert_eq!(sent["metadata"]["effect"], "changes-nothing-today");
            privilege_change::from_signed(&sent["metadata"]).unwrap();

            // The grant the words counted is a row the check reads again.
            let id = "11111111-1111-4111-8111-111111111111";
            let step = json!({"spec_slug": SIGNED_STEP, "metadata": sent["metadata"]});
            let packet = json!({"id": id, "kind": KIND, "steps": [step]});
            stub.says(&format!("/api/jobs/{id}"), 200, packet);
            check_on(&doors, id).await.unwrap();
            stub.says(every, 404, "rule bookkeeper:job:create not found");
            let moved = check_on(&doors, id).await.unwrap_err().to_string();
            assert!(moved.contains("the row has moved"), "{moved}");

            // Unread is not absent.
            stub.says(every, 503, "down");
            let unread = asked(op, (op == Op::RuleCreate).then_some(Scope::All));
            assert!(change_on(&doors, unread, "").await.is_err());
        }
    }

    /// A person's deny on one kind stops nothing while the role holds
    /// Create on `job`, and their own row on `job` answers before the role's.
    #[tokio::test]
    async fn an_override_on_one_kind_counts_the_persons_grant_on_every_kind() {
        let (stub, doors) = stub().await;
        let deny = || Asked {
            resource: "job:ops-request".into(),
            action: Action::Create,
            scope: Some(Scope::None),
            id: None,
            ..the_reader()
        };
        let role_holds = opens("audit-readonly", Resource::job());
        stub.says(
            "/api/policy/rules/audit-readonly:job:create",
            200,
            role_holds,
        );
        let kind = opens("audit-readonly", Resource::job_of_kind("ops-request"));
        stub.says(
            "/api/policy/rules/audit-readonly:job:ops-request:create",
            200,
            kind,
        );
        let said = change_on(&doors, deny(), "").await.unwrap();
        assert!(said.contains("This changes NO ANSWER today"), "{said}");

        let own = json!([UserOverride {
            id: "no-kind-at-all".into(),
            user_id: READER.into(),
            resource: Resource::job(),
            action: Action::Create,
            scope: Scope::None,
            reason: "x".into(),
            expires_at: None,
        }]);
        stub.says(&format!("/api/policy/user-overrides/{READER}"), 200, own);
        let said = change_on(&doors, deny(), "").await.unwrap();
        assert!(said.contains("This NARROWS access"), "{said}");
        let sent = stub.writes().pop().unwrap().1;
        privilege_change::from_signed(&sent["metadata"]).unwrap();
    }

    /// An override equal to its role's rule answers again once the role is
    /// narrowed, so it can be taken away while it changes nothing
    /// (backlog 3845a405).
    #[tokio::test]
    async fn an_override_equal_to_the_roles_rule_can_be_deleted() {
        let (stub, doors) = stub().await;
        let row = the_reader();
        let own = json!([UserOverride {
            id: row.id.clone().unwrap(),
            user_id: READER.into(),
            resource: Resource::new("pool-active"),
            action: Action::Read,
            scope: Scope::All,
            reason: row.reason.clone(),
            expires_at: None,
        }]);
        stub.says(&format!("/api/policy/user-overrides/{READER}"), 200, own);
        let role = PolicyRule::new(
            "audit-readonly",
            Resource::new("pool-active"),
            Action::Read,
            Scope::All,
        );
        stub.says(
            "/api/policy/rules/audit-readonly:pool-active:read",
            200,
            json!(role),
        );
        let delete = Asked {
            op: Op::OverrideDelete,
            scope: None,
            id: None,
            ..the_reader()
        };
        let said = change_on(&doors, delete, "").await.unwrap();
        assert!(said.contains("This changes NO ANSWER today"), "{said}");
        assert!(said.contains("is deleted"), "{said}");
        let sent = stub.writes().pop().unwrap().1;
        assert_eq!(sent["metadata"]["effect"], "changes-nothing-today");
        privilege_change::from_signed(&sent["metadata"]).unwrap();
    }

    /// A rule does not speak for a person whose own override answers.
    #[tokio::test]
    async fn a_rules_words_leave_out_a_person_with_an_override() {
        let (stub, doors) = stub().await;
        stub.says(RULE, 200, bookkeeper_rule(Scope::All));
        let said = change_on(&doors, a_rule(Op::RuleRetire, None), "")
            .await
            .unwrap();
        assert!(
            !said.to_lowercase().contains("everyone with role"),
            "{said}"
        );
        assert!(said.contains("whose own override answers"), "{said}");
    }

    #[tokio::test]
    async fn a_check_sees_a_row_that_moved_and_words_that_lie() {
        let (stub, doors) = stub().await;
        stub.says(RULE, 200, bookkeeper_rule(Scope::All));
        change_on(&doors, a_rule(Op::RuleRetire, None), "")
            .await
            .unwrap();
        let sent = stub.writes().pop().unwrap().1;
        let id = "11111111-1111-4111-8111-111111111111";
        let packet = |metadata: &Value| {
            json!({"id": id, "kind": KIND, "steps": [
                {"spec_slug": SIGNED_STEP, "metadata": metadata}
            ]})
        };
        let at = format!("/api/jobs/{id}");
        stub.says(&at, 200, packet(&sent["metadata"]));
        let said = check_on(&doors, id).await.unwrap();
        assert!(said.contains("This NARROWS access"), "{said}");

        stub.says(RULE, 200, bookkeeper_rule(Scope::Team));
        let moved = check_on(&doors, id).await.unwrap_err().to_string();
        assert!(moved.contains("the row has moved"), "{moved}");

        // One more person holds the role than the packet says.
        stub.says(RULE, 200, bookkeeper_rule(Scope::All));
        let one = json!({"id":"emp-a","status":"active","role":"bookkeeper"});
        let two = json!({"id":"emp-b","status":"active","role":"bookkeeper"});
        stub.says("/api/people", 200, json!([one, two]));
        let reach = check_on(&doors, id).await.unwrap_err().to_string();
        assert!(reach.contains("[emp-a, emp-b]"), "{reach}");
        stub.says("/api/people", 200, json!([one]));

        let mut lies = sent["metadata"].clone();
        lies["effect"] = json!("widens");
        stub.says(&at, 200, packet(&lies));
        let refused = check_on(&doors, id).await.unwrap_err().to_string();
        assert!(refused.contains("DO NOT SIGN: `effect`"), "{refused}");
        assert_eq!(stub.writes().len(), 1, "a check writes nothing");
    }
}
