//! THE SIGNED ACT that opens or closes one address (design a85730d5 Q1,
//! David 2026-12-30; backlog 4b42e9ec part 3): render the plan again,
//! refuse a byte of difference, write what it names, read it from
//! outside, and take an opening back that does not read as signed.
//!
//! NOTHING CALLS IT YET. The protocol that carries David's passkey, the
//! durable [`Attempt`] and the way out of the cluster for [`Outside`] are
//! owed on 4b42e9ec, and whoever calls this must hold the signature.
//!
//! ONE SIGNATURE IS ONE ATTEMPT. The attempt is recorded before the first
//! write and its ending after the last, so a delivery that finds it ended
//! answers the same ending, and one that finds it begun writes nothing new:
//! it only finishes what was left. An opening that was interrupted is taken
//! back and not judged, because nobody read it from outside while it
//! stood.
//!
//! ONLY WHAT THIS ACT CREATED IS DELETED, by the id Cloudflare answered.
//! An application at the address whose creation was never answered is
//! named in an alarm and left: with no policy on it, it admits nobody.

use std::future::Future;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::access_exception::{
    Act, Address, Answer, Writes, outside_failures, outside_paths, plan_close, plan_open,
};
use super::access_exception_read::{Unsigned, read_gateway};
use super::credential_issuer::{AccessApps, ExceptionWrites};
use super::dns_observe::AccessDeclaration;

/// The longest one call may take. Cloudflare's client has no limit of its
/// own, and [`SETTLE_AFTER`] is only true of an act that ends.
const CALL_LIMIT: Duration = Duration::from_secs(20);
/// How often the outside check asks, and the pause between: a write at
/// the edge is not read everywhere at once.
const CHECKS: usize = 6;
const PAUSE: Duration = Duration::from_secs(5);
/// How often an application is deleted before a person is asked.
const DELETES: usize = 3;
/// An attempt younger than this may still be running somewhere else.
const SETTLE_AFTER: chrono::Duration = chrono::Duration::minutes(30);

/// One path of one host, asked from outside, through Cloudflare, with no
/// session.
#[async_trait]
pub trait Outside: Send + Sync {
    async fn ask(&self, host: &str, path: &str) -> Result<Answer, String>;
}

/// The attempt a signature allows, as the record holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Begun {
    pub at: DateTime<Utc>,
    /// The application this attempt created, once Cloudflare named it.
    pub app_id: Option<String>,
    pub ended: Option<Outcome>,
}

/// The record of one signature's attempt. It must outlive the process.
#[async_trait]
pub trait Attempt: Send + Sync {
    async fn read(&self) -> Result<Option<Begun>, String>;
    /// Records the attempt, only if none is recorded: `false` means
    /// another delivery was first.
    async fn begin(&self, at: DateTime<Utc>) -> Result<bool, String>;
    async fn created(&self, app_id: &str) -> Result<(), String>;
    async fn ended(&self, outcome: &Outcome) -> Result<(), String>;
}

/// How a signed act ended. Each ending is final for its signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing was written.
    Refused(String),
    /// Written, and read from outside as signed.
    Done,
    /// An opening that did not stand: no application of this act is left.
    Undone { why: Vec<String> },
    /// The account or the edge is not what was signed, and this act may
    /// not put it right. A person has to look.
    Alarm { why: Vec<String> },
}

pub struct SignedAct<'a> {
    pub account_id: &'a str,
    pub access: &'a dyn AccessApps,
    pub writes: &'a dyn ExceptionWrites,
    pub unsigned: &'a dyn Unsigned,
    pub outside: &'a dyn Outside,
    pub attempt: &'a dyn Attempt,
}

async fn within<T>(what: &str, call: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    match tokio::time::timeout(CALL_LIMIT, call).await {
        Ok(answer) => answer.map_err(|e| format!("{what}: {e}")),
        Err(_) => Err(format!(
            "{what}: no answer in {} seconds",
            CALL_LIMIT.as_secs()
        )),
    }
}

impl SignedAct<'_> {
    /// Carry out `act` on `address` if the plan still renders as `signed`.
    /// An error means there is no ending on the record yet: call again,
    /// with the same signature.
    pub async fn run(
        &self,
        act: Act,
        declaration: &AccessDeclaration,
        address: &Address,
        signed: &str,
        now: DateTime<Utc>,
    ) -> Result<Outcome, String> {
        if let Some(begun) = within("read the attempt", self.attempt.read()).await? {
            if let Some(ended) = begun.ended {
                return Ok(ended);
            }
            let outcome = self.settle(act, address, begun, now).await?;
            return self.ended(outcome).await;
        }
        let live = within(
            "list applications",
            self.access.access_apps(self.account_id),
        )
        .await?;
        let plan = match act {
            Act::Open => {
                let gateway =
                    within("read the gateway", read_gateway(self.unsigned, address)).await?;
                plan_open(declaration, &live, address, &gateway)
            }
            Act::Close => plan_close(declaration, &live, address),
        };
        let plan = match plan {
            Ok(plan) => plan,
            Err(why) => return Ok(Outcome::Refused(why)),
        };
        if plan.text != signed {
            return Ok(Outcome::Refused(format!(
                "the plan is no longer the one that was signed; it now reads:\n{}",
                plan.text
            )));
        }
        if !within("record the attempt", self.attempt.begin(now)).await? {
            return Err("another delivery has begun this attempt".to_string());
        }
        let outcome = self.write(act, address, plan.writes).await;
        self.ended(outcome).await
    }

    /// An ending nobody recorded is no ending: the next delivery would
    /// find an attempt that looks interrupted.
    async fn ended(&self, outcome: Outcome) -> Result<Outcome, String> {
        within("record the ending", self.attempt.ended(&outcome)).await?;
        Ok(outcome)
    }

    async fn write(&self, act: Act, address: &Address, writes: Writes) -> Outcome {
        match writes {
            Writes::Open {
                app,
                policy,
                body_sha256,
            } => {
                let created = within(
                    "create the application",
                    self.access.create_access_app(self.account_id, &app),
                )
                .await;
                let app_id = match created {
                    Ok(id) => id,
                    Err(why) => return self.unnamed(address, why).await,
                };
                let opened = async {
                    within("record the application", self.attempt.created(&app_id)).await?;
                    within(
                        "create the policy",
                        self.writes
                            .create_everyone_bypass(self.account_id, &app_id, &policy),
                    )
                    .await
                };
                let wrong = match opened.await {
                    Ok(()) => self.wrong_outside(act, address, &body_sha256).await,
                    Err(why) => vec![why],
                };
                if wrong.is_empty() {
                    Outcome::Done
                } else {
                    self.undo(&app_id, wrong).await
                }
            }
            Writes::Close { app_id } => match self.delete(&app_id).await {
                Err(why) => Outcome::Alarm { why },
                Ok(()) => self.closed(address).await,
            },
        }
    }

    /// Finish an attempt that a stopped process left.
    async fn settle(
        &self,
        act: Act,
        address: &Address,
        begun: Begun,
        now: DateTime<Utc>,
    ) -> Result<Outcome, String> {
        if now.signed_duration_since(begun.at) < SETTLE_AFTER {
            return Err(format!(
                "the attempt begun at {} may still be running",
                begun.at.to_rfc3339()
            ));
        }
        let why = format!(
            "the attempt begun at {} was interrupted",
            begun.at.to_rfc3339()
        );
        Ok(match (act, begun.app_id) {
            (Act::Open, Some(app_id)) => self.undo(&app_id, vec![why]).await,
            (Act::Open, None) => self.unnamed(address, why).await,
            (Act::Close, _) => match self.at(address).await {
                Ok(None) => self.closed(address).await,
                Ok(Some(id)) => Outcome::Alarm {
                    why: vec![why, format!("application {id} still stands at the address")],
                },
                Err(e) => Outcome::Alarm { why: vec![why, e] },
            },
        })
    }

    /// The application at the address, whoever made it.
    async fn at(&self, address: &Address) -> Result<Option<String>, String> {
        let live = within(
            "list applications",
            self.access.access_apps(self.account_id),
        )
        .await?;
        let domain = address.domain();
        Ok(live.into_iter().find(|a| a.domain == domain).map(|a| a.id))
    }

    /// The ending of an opening whose application was never named.
    async fn unnamed(&self, address: &Address, why: String) -> Outcome {
        match self.at(address).await {
            Ok(None) => Outcome::Undone { why: vec![why] },
            Ok(Some(id)) => Outcome::Alarm {
                why: vec![
                    why,
                    format!(
                        "application {id} stands at the address and is not known to be this act's"
                    ),
                ],
            },
            Err(e) => Outcome::Alarm { why: vec![why, e] },
        }
    }

    async fn undo(&self, app_id: &str, mut why: Vec<String>) -> Outcome {
        match self.delete(app_id).await {
            Ok(()) => Outcome::Undone { why },
            Err(more) => {
                why.extend(more);
                Outcome::Alarm { why }
            }
        }
    }

    async fn closed(&self, address: &Address) -> Outcome {
        let why = self.wrong_outside(Act::Close, address, "").await;
        if why.is_empty() {
            Outcome::Done
        } else {
            Outcome::Alarm { why }
        }
    }

    /// Delete one application, and read the account until it is gone: the
    /// list decides, not the answer to the delete.
    async fn delete(&self, app_id: &str) -> Result<(), Vec<String>> {
        let mut why = Vec::new();
        for turn in 0..DELETES {
            if turn > 0 {
                tokio::time::sleep(PAUSE).await;
            }
            let deleted = within(
                "delete the application",
                self.writes.delete_access_app(self.account_id, app_id),
            )
            .await;
            let live = within(
                "list applications",
                self.access.access_apps(self.account_id),
            )
            .await;
            why = match live {
                Ok(live) if live.iter().all(|a| a.id != app_id) => return Ok(()),
                Ok(_) => vec![format!("application {app_id} still stands")],
                Err(e) => vec![format!("application {app_id} may still stand"), e],
            };
            why.extend(deleted.err());
        }
        Err(why)
    }

    /// What reads wrong from outside, once the edge has had time to take
    /// the write; empty is a pass. A page an opening should have left
    /// closed ends the wait at once: it is not getting better.
    async fn wrong_outside(&self, act: Act, address: &Address, body_sha256: &str) -> Vec<String> {
        let mut wrong = Vec::new();
        for turn in 0..CHECKS {
            if turn > 0 {
                tokio::time::sleep(PAUSE).await;
            }
            let asked = outside_paths(address).into_iter().map(|path| async move {
                within(
                    &format!("ask {path} from outside"),
                    self.outside.ask(address.host(), &path),
                )
                .await
            });
            let (mut answers, mut unread) = (Vec::new(), Vec::new());
            for answer in futures::future::join_all(asked).await {
                match answer {
                    Ok(answer) => answers.push(answer),
                    Err(why) => unread.push(why),
                }
            }
            wrong = outside_failures(act, address, body_sha256, &answers);
            if wrong.is_empty() {
                return wrong;
            }
            wrong.extend(unread);
            let exposed = act == Act::Open
                && answers.iter().any(|a| {
                    a.path != address.path()
                        && a.status < 500
                        && wrong
                            .iter()
                            .any(|w| w.starts_with(&format!("{}: wanted", a.path)))
                });
            if exposed {
                return wrong;
            }
        }
        wrong
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;

    use super::super::access_exception::Served;
    use super::super::credential_issuer::{
        AccessApp, AccessAppSpec, AccessPolicy, AccessPolicySpec,
    };
    use super::super::dns_observe::parse_access_declaration;
    use super::*;

    const DOMAIN: &str = "boss.example.dev/names";

    /// One account, its gateway, its edge and one attempt's record. The
    /// edge answers from the account, so an opening is seen from outside
    /// only when the writes were right.
    #[derive(Default)]
    struct World {
        apps: Mutex<Vec<AccessApp>>,
        begun: Mutex<Option<Begun>>,
        /// Every write, in order.
        log: Mutex<Vec<String>>,
        /// Calls that fail, by name; a name ending in `!` acts first and
        /// loses its answer, one ending in `~` never answers.
        broken: Vec<&'static str>,
        /// How many rounds the edge still answers as before.
        lag: Mutex<usize>,
        /// A path that answers this status whatever the account holds.
        leak: Option<(&'static str, u16)>,
        page: &'static str,
        rounds: Mutex<usize>,
    }

    impl World {
        fn new() -> Self {
            let world = Self {
                page: "aa11",
                ..Self::default()
            };
            world.apps.lock().unwrap().push(app(
                "site",
                "boss.example.dev",
                vec![policy(
                    "allow",
                    json!({"email": {"email": "a@example.dev"}}),
                )],
            ));
            world
        }

        fn opened() -> Self {
            let world = Self::new();
            world.apps.lock().unwrap().push(app(
                "x",
                DOMAIN,
                vec![policy("bypass", json!({"everyone": {}}))],
            ));
            world
        }

        async fn call(&self, name: &str, act: impl FnOnce()) -> Result<(), String> {
            let is = |mark: &str| self.broken.contains(&format!("{name}{mark}").as_str());
            if is("") {
                return Err(format!("{name} broke"));
            }
            if is("~") {
                std::future::pending::<()>().await;
            }
            act();
            if is("!") {
                return Err(format!("{name} lost its answer"));
            }
            Ok(())
        }

        fn wrote(&self, what: String) {
            self.log.lock().unwrap().push(what);
        }

        fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }

        fn at_address(&self) -> Option<AccessApp> {
            let apps = self.apps.lock().unwrap();
            apps.iter().find(|a| a.domain == DOMAIN).cloned()
        }

        async fn run_at(&self, act: Act, signed: &str, now: i64) -> Result<Outcome, String> {
            let declared = act == Act::Open;
            SignedAct {
                account_id: "acct",
                access: self,
                writes: self,
                unsigned: self,
                outside: self,
                attempt: self,
            }
            .run(
                act,
                &declaration(declared),
                &Address::parse(DOMAIN).unwrap(),
                signed,
                DateTime::from_timestamp(now, 0).unwrap(),
            )
            .await
        }

        async fn run(&self, act: Act) -> Result<Outcome, String> {
            let signed = signed(act);
            self.run_at(act, &signed, 0).await
        }
    }

    fn app(id: &str, domain: &str, policies: Vec<AccessPolicy>) -> AccessApp {
        AccessApp {
            id: id.to_string(),
            name: id.to_string(),
            domain: domain.to_string(),
            app_type: "self_hosted".to_string(),
            session_duration: "24h".to_string(),
            policies,
        }
    }

    fn policy(decision: &str, include: serde_json::Value) -> AccessPolicy {
        AccessPolicy {
            id: decision.to_string(),
            name: decision.to_string(),
            decision: decision.to_string(),
            include: vec![include],
            precedence: 3,
        }
    }

    fn declaration(declared: bool) -> AccessDeclaration {
        let row = if declared {
            "[[application]]\nname = \"names\"\ndomain = \"boss.example.dev/names\"\n\
             type = \"self_hosted\"\nsession_duration = \"24h\"\nwhy = \"Apple reads it\"\n\
             [[application.policy]]\nname = \"everyone\"\ndecision = \"bypass\"\n\
             include.everyone = true\n"
        } else {
            ""
        };
        parse_access_declaration(
            &format!("account_zone = \"example.dev\"\n{row}"),
            "example.dev",
        )
        .unwrap()
    }

    /// The plan David would have signed for a world nothing happened to.
    fn signed(act: Act) -> String {
        let address = Address::parse(DOMAIN).unwrap();
        let served = |status, body: &str| Served {
            status,
            body_sha256: body.to_string(),
        };
        let plan = match act {
            Act::Open => plan_open(
                &declaration(true),
                &World::new().apps.lock().unwrap(),
                &address,
                &super::super::access_exception::Gateway {
                    at: served(200, "aa11"),
                    beneath: served(401, ""),
                },
            ),
            Act::Close => plan_close(
                &declaration(false),
                &World::opened().apps.lock().unwrap(),
                &address,
            ),
        };
        plan.unwrap().text
    }

    #[async_trait]
    impl AccessApps for World {
        async fn access_apps(&self, account_id: &str) -> Result<Vec<AccessApp>, String> {
            assert_eq!(account_id, "acct");
            // The first list is the plan's; `list` breaks the later ones.
            if self.begun.lock().unwrap().is_some() {
                self.call("list", || ()).await?;
            } else {
                self.call("first list", || ()).await?;
            }
            Ok(self.apps.lock().unwrap().clone())
        }
        async fn create_access_app(&self, _: &str, spec: &AccessAppSpec) -> Result<String, String> {
            self.call("create app", || {
                assert!(self.begun.lock().unwrap().is_some(), "begun first");
                self.wrote(format!("create {}", spec.domain));
                self.apps
                    .lock()
                    .unwrap()
                    .push(app("new", &spec.domain, vec![]));
            })
            .await?;
            Ok("new".to_string())
        }
        async fn create_access_policy(
            &self,
            _: &str,
            _: &str,
            _: &AccessPolicySpec,
        ) -> Result<(), String> {
            unreachable!("the act has its own port for its policy")
        }
        async fn short_lived_ca(&self, _: &str, _: &str) -> Result<Option<String>, String> {
            unreachable!()
        }
        async fn create_short_lived_ca(&self, _: &str, _: &str) -> Result<String, String> {
            unreachable!()
        }
    }

    #[async_trait]
    impl ExceptionWrites for World {
        async fn create_everyone_bypass(
            &self,
            _: &str,
            app_id: &str,
            spec: &AccessPolicySpec,
        ) -> Result<(), String> {
            self.call("create policy", || {
                let named = self.begun.lock().unwrap().clone().unwrap().app_id;
                assert_eq!(named.as_deref(), Some(app_id), "recorded first");
                self.wrote(format!("open {app_id}"));
                let mut apps = self.apps.lock().unwrap();
                let at = apps.iter_mut().find(|a| a.id == app_id).unwrap();
                at.policies
                    .push(policy(&spec.decision, spec.include[0].clone()));
            })
            .await
        }
        async fn delete_access_app(&self, _: &str, app_id: &str) -> Result<(), String> {
            self.call("delete", || {
                self.wrote(format!("delete {app_id}"));
                self.apps.lock().unwrap().retain(|a| a.id != app_id);
            })
            .await
        }
    }

    #[async_trait]
    impl Unsigned for World {
        async fn read(&self, _: &str, path: &str) -> Result<Served, String> {
            self.call("gateway", || ()).await?;
            let (status, body) = if path == "/names" {
                (200, self.page)
            } else {
                (401, "")
            };
            Ok(Served {
                status,
                body_sha256: body.to_string(),
            })
        }
    }

    #[async_trait]
    impl Outside for World {
        async fn ask(&self, host: &str, path: &str) -> Result<Answer, String> {
            assert_eq!(host, "boss.example.dev");
            if path == "/names" {
                *self.rounds.lock().unwrap() += 1;
            }
            self.call("outside", || ()).await?;
            let mut open = self.at_address().is_some_and(|a| !a.policies.is_empty());
            let mut lag = self.lag.lock().unwrap();
            if *lag > 0 && path == "/names" {
                *lag -= 1;
                open = !open;
            }
            let leaked = self.leak.filter(|(at, _)| *at == path).map(|(_, s)| s);
            let shown = path == "/names" && open;
            Ok(Answer {
                path: path.to_string(),
                status: leaked.unwrap_or(if shown { 200 } else { 302 }),
                access_login: leaked.is_none() && !shown,
                body_sha256: if shown { self.page } else { "" }.to_string(),
            })
        }
    }

    #[async_trait]
    impl Attempt for World {
        async fn read(&self) -> Result<Option<Begun>, String> {
            self.call("read attempt", || ()).await?;
            Ok(self.begun.lock().unwrap().clone())
        }
        async fn begin(&self, at: DateTime<Utc>) -> Result<bool, String> {
            if self.broken.contains(&"raced") {
                return Ok(false);
            }
            self.call("begin", || {
                *self.begun.lock().unwrap() = Some(Begun {
                    at,
                    app_id: None,
                    ended: None,
                });
            })
            .await?;
            Ok(true)
        }
        async fn created(&self, app_id: &str) -> Result<(), String> {
            self.call("created", || {
                let mut begun = self.begun.lock().unwrap();
                begun.as_mut().unwrap().app_id = Some(app_id.to_string());
            })
            .await
        }
        async fn ended(&self, outcome: &Outcome) -> Result<(), String> {
            self.call("ended", || {
                self.begun.lock().unwrap().as_mut().unwrap().ended = Some(outcome.clone());
            })
            .await
        }
    }

    fn why(outcome: Result<Outcome, String>) -> (&'static str, String) {
        match outcome {
            Err(e) => ("again", e),
            Ok(Outcome::Refused(e)) => ("refused", e),
            Ok(Outcome::Done) => ("done", String::new()),
            Ok(Outcome::Undone { why }) => ("undone", why.join("\n")),
            Ok(Outcome::Alarm { why }) => ("alarm", why.join("\n")),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_signed_address_is_opened_and_closed() {
        let world = World::new();
        assert_eq!(world.run(Act::Open).await, Ok(Outcome::Done));
        assert_eq!(world.log(), ["create boss.example.dev/names", "open new"]);

        let world = World::opened();
        assert_eq!(world.run(Act::Close).await, Ok(Outcome::Done));
        assert_eq!(world.log(), ["delete x"]);
    }

    /// The edge takes a moment, and a check that asked once would undo a
    /// good opening.
    #[tokio::test(start_paused = true)]
    async fn the_edge_is_given_time() {
        for (act, world) in [(Act::Open, World::new()), (Act::Close, World::opened())] {
            *world.lag.lock().unwrap() = CHECKS - 1;
            assert_eq!(world.run(act).await, Ok(Outcome::Done));
            assert_eq!(*world.rounds.lock().unwrap(), CHECKS);
        }
        let world = World::new();
        *world.lag.lock().unwrap() = CHECKS;
        assert_eq!(why(world.run(Act::Open).await).0, "undone");
        let world = World::opened();
        *world.lag.lock().unwrap() = CHECKS;
        assert_eq!(why(world.run(Act::Close).await).0, "alarm");
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_written_when_the_plan_is_not_the_signed_one() {
        for act in [Act::Open, Act::Close] {
            let fresh = || match act {
                Act::Open => World::new(),
                Act::Close => World::opened(),
            };
            let other = signed(act).replace("boss.example.dev", "boss.example.net");
            for text in ["", other.as_str(), signed(act).trim_end()] {
                let world = fresh();
                let (end, said) = why(world.run_at(act, text, 0).await);
                assert_eq!(end, "refused");
                assert!(said.contains(&signed(act)), "{said}");
                assert_eq!(
                    (world.log().len(), world.begun.into_inner().unwrap()),
                    (0, None)
                );
            }
        }
        // The page changed after the signature.
        let world = World {
            page: "bb22",
            ..World::new()
        };
        assert_eq!(why(world.run(Act::Open).await).0, "refused");
        // The plan itself no longer stands.
        let (end, said) = why(World::opened().run(Act::Open).await);
        assert_eq!(end, "refused");
        assert!(said.contains("it is open"), "{said}");
    }

    /// Before the attempt is recorded a failure leaves it unused.
    #[tokio::test(start_paused = true)]
    async fn a_failure_before_the_first_write_may_be_tried_again() {
        for broken in [
            "read attempt",
            "read attempt~",
            "first list",
            "first list~",
            "gateway",
            "gateway~",
            "begin",
            "begin!",
            "raced",
        ] {
            let world = World {
                broken: vec![broken],
                ..World::new()
            };
            assert_eq!(why(world.run(Act::Open).await).0, "again", "{broken}");
            assert!(world.log().is_empty(), "{broken}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_opening_that_does_not_stand_is_taken_back() {
        for (broken, said) in [
            ("created", "record the application: created broke"),
            ("created~", "no answer in 20 seconds"),
            ("create policy", "create the policy"),
            ("create policy!", "lost its answer"),
            ("create policy~", "no answer in 20 seconds"),
            ("outside", "ask /login from outside: outside broke"),
        ] {
            let world = World {
                broken: vec![broken],
                ..World::new()
            };
            let (end, text) = why(world.run(Act::Open).await);
            assert_eq!(end, "undone", "{broken}: {text}");
            assert!(text.contains(said), "{broken}: {text}");
            assert_eq!(world.log().last().unwrap(), "delete new", "{broken}");
            assert_eq!(world.at_address(), None, "{broken}");
        }
    }

    /// Any other page read without the sign-in ends the opening at once;
    /// a broken answer is asked again first.
    #[tokio::test(start_paused = true)]
    async fn an_opening_that_shows_another_page_is_taken_back_at_once() {
        for (path, status, rounds) in [
            ("/", 200, 1),
            ("/login", 200, 1),
            ("/api/jobs", 401, 1),
            ("/names/boss-access-check", 200, 1),
            ("/", 502, CHECKS),
            ("/names", 404, CHECKS),
        ] {
            let world = World {
                leak: Some((path, status)),
                ..World::new()
            };
            let (end, text) = why(world.run(Act::Open).await);
            assert_eq!(end, "undone", "{path}: {text}");
            assert!(text.contains(&format!("{path}: wanted")), "{text}");
            assert_eq!(*world.rounds.lock().unwrap(), rounds, "{path} {status}");
            assert_eq!(world.at_address(), None);
        }
    }

    /// An application nobody answered for is named, never deleted.
    #[tokio::test(start_paused = true)]
    async fn a_creation_without_an_answer_is_looked_up_and_not_deleted() {
        for (broken, end, said) in [
            (vec!["create app"], "undone", "create app broke"),
            (vec!["create app~"], "undone", "no answer in 20 seconds"),
            (vec!["create app!"], "alarm", "application new stands"),
            (vec!["create app!", "list"], "alarm", "list broke"),
        ] {
            let world = World {
                broken: broken.clone(),
                ..World::new()
            };
            let (ended, text) = why(world.run(Act::Open).await);
            assert_eq!(ended, end, "{broken:?}: {text}");
            assert!(text.contains(said), "{broken:?}: {text}");
            assert!(!world.log().contains(&"delete new".to_string()));
        }
    }

    /// The account's list decides whether an application is gone.
    #[tokio::test(start_paused = true)]
    async fn an_application_that_may_still_stand_is_an_alarm() {
        for (broken, end, said) in [
            (
                vec!["outside", "delete"],
                "alarm",
                "application new still stands",
            ),
            (
                vec!["outside", "delete~"],
                "alarm",
                "application new still stands",
            ),
            (vec!["outside", "delete!"], "undone", "outside broke"),
            (
                vec!["outside", "list"],
                "alarm",
                "application new may still stand",
            ),
        ] {
            let world = World {
                broken: broken.clone(),
                ..World::new()
            };
            let (ended, text) = why(world.run(Act::Open).await);
            assert_eq!(ended, end, "{broken:?}: {text}");
            assert!(text.contains(said), "{broken:?}: {text}");
            assert!(
                text.contains("outside broke"),
                "the first cause stays: {text}"
            );
        }
        let world = World {
            broken: vec!["delete"],
            ..World::opened()
        };
        let (end, text) = why(world.run(Act::Close).await);
        assert_eq!(end, "alarm");
        assert!(text.contains("application x still stands"), "{text}");
        let world = World {
            broken: vec!["outside"],
            ..World::opened()
        };
        assert_eq!(why(world.run(Act::Close).await).0, "alarm");
    }

    /// One signature, one attempt, whoever delivers it again.
    #[tokio::test(start_paused = true)]
    async fn a_second_delivery_writes_nothing_new() {
        let late = SETTLE_AFTER.num_seconds();
        let begun = |app_id: Option<&str>| {
            Mutex::new(Some(Begun {
                at: DateTime::from_timestamp(0, 0).unwrap(),
                app_id: app_id.map(str::to_string),
                ended: None,
            }))
        };
        let open = signed(Act::Open);
        // It may still be running.
        let world = World {
            begun: begun(Some("x")),
            ..World::opened()
        };
        let (end, _) = why(world.run_at(Act::Open, &open, late - 1).await);
        assert_eq!((end, world.log().len()), ("again", 0));
        // Interrupted while it stood open: taken back, by the recorded id.
        let (end, text) = why(world.run_at(Act::Open, &open, late).await);
        assert_eq!((end, world.log()), ("undone", vec!["delete x".to_string()]));
        assert!(text.contains("was interrupted"), "{text}");
        // Interrupted before Cloudflare named anything.
        for (world, want) in [(World::new(), "undone"), (World::opened(), "alarm")] {
            let world = World {
                begun: begun(None),
                ..world
            };
            let (end, _) = why(world.run_at(Act::Open, &open, late).await);
            assert_eq!((end, world.log().len()), (want, 0));
        }
        // A closing is only read, never made a second time.
        for (world, want) in [(World::new(), "done"), (World::opened(), "alarm")] {
            let world = World {
                begun: begun(None),
                ..world
            };
            let (end, _) = why(world.run_at(Act::Close, &signed(Act::Close), late).await);
            assert_eq!((end, world.log().len()), (want, 0));
        }
    }

    /// However late the same signature comes again, a good opening stays.
    #[tokio::test(start_paused = true)]
    async fn an_ending_is_answered_again_and_never_made_again() {
        let late = SETTLE_AFTER.num_seconds() * 10;
        for (act, leak, end) in [
            (Act::Open, None, "done"),
            (Act::Close, None, "done"),
            (Act::Open, Some(("/", 200)), "undone"),
            (Act::Close, Some(("/", 200)), "alarm"),
        ] {
            let fresh = match act {
                Act::Open => World::new(),
                Act::Close => World::opened(),
            };
            let world = World { leak, ..fresh };
            let first = world.run(act).await;
            assert_eq!(why(first.clone()).0, end);
            let log = world.log();
            let again = world.run_at(act, &signed(act), late).await;
            assert_eq!((again, world.log()), (first, log));
        }
        // An ending that was not recorded is not given, and the opening is
        // taken back when the signature is delivered again.
        let mut world = World {
            broken: vec!["ended"],
            ..World::new()
        };
        assert_eq!(why(world.run(Act::Open).await).0, "again");
        world.broken.clear();
        let open = signed(Act::Open);
        let (end, _) = why(world.run_at(Act::Open, &open, late).await);
        assert_eq!((end, world.at_address()), ("undone", None));
    }

    /// The longest act: every call at its limit and every pause taken.
    #[test]
    fn the_time_limits_add_up() {
        let calls = 5 + CHECKS + 2 * DELETES;
        let pauses = CHECKS + DELETES;
        let longest = CALL_LIMIT * calls as u32 + PAUSE * pauses as u32;
        assert!(longest * 2 < SETTLE_AFTER.to_std().unwrap(), "{longest:?}");
        // And the edge is given this long before a good opening is undone.
        assert_eq!(PAUSE * (CHECKS - 1) as u32, Duration::from_secs(25));
    }
}
