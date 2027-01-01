//! `boss car open <branch>` — the car exists from the first minute of
//! the build, not from the moment it succeeds.
//!
//! WHY THIS EXISTS (backlog be025b44). Auto-park filed the
//! `ship-a-change` packet when the gate went GREEN, which is the END of
//! the build. Everything before that left no trace: an agent working for
//! forty minutes, a builder blocked, two agents on the same file. The
//! system of record learned about the work only once it had succeeded.
//!
//! MEASURED, TWICE. On 2026-09-08 three builder sessions died mid-flight
//! and nothing anywhere said so — the only symptom was a twin car
//! appearing on the dock later, filed by a retry loop that outlived its
//! agent. On 2026-09-09 four builders ran for 19, 26, 31 and 47 minutes
//! and the yard showed an empty dock throughout.
//!
//! SO THE BUILDER OPENS THE CAR. This verb files the packet at `opened`,
//! declares the `scope` it was given, CLAIMS the `build` step, and
//! records who is building, on which host, in which worktree, since
//! when. A green then FINISHES that packet — `boss park` and the
//! auto-park handler both adopt a car that is already building rather
//! than filing a second — so a branch has exactly ONE packet from its
//! first minute, which closes the twinning failure mode by construction:
//! there is no window in which "no car" is the right answer.
//!
//! AND IT STATES WHICH ITEM IT IS FOR (backlog 90d291bb). Exactly one of
//! `--backlog-item` (this car IS that item's build — the item closes when
//! the car lands), `--partial-item` (one piece of it — provenance only,
//! the item stays open) or `--no-item <REASON>`. The refusal when none is
//! given is `boss gate`'s own, shared rather than copied: see
//! [`ItemAnswer::check`].
//!
//! Dispatched builders declare an early car with `--started --car-file`.
//! Without that declaration their agent-run records the work, and the
//! gate retains its normal car-filing path. An existing car is adopted.
//!
//! WHAT `--park-*` CONFIRMS. For an explicit early declaration, the item
//! answer must agree before launch. A legacy car has no such record and
//! keeps the existing auto-park `supersede` behavior: its finished diff
//! may state a later answer. No completed legacy scope is rewritten.
//!
//! NOT THE BOARD. This is the fact a board needs, and nothing more
//! (the item's own scope line: *"Not the board itself."*).

use anyhow::{Context, Result, bail};
use boss_jobs::car::{self, BUILD, BUILD_SLUG};
use boss_jobs::testing_frame;
use serde_json::{Value, json};

/// WHICH ITEM THIS CAR IS FOR — exactly one of three answers, stated at
/// BUILD START.
///
/// WHY HERE AND NOT ONLY AT THE GATE (backlog 90d291bb). `boss gate
/// --park-*` already demands one of three answers, but this verb took
/// only `--backlog-item`: the CLOSING edge. A builder opening a car for
/// ONE PIECE of a multi-piece item therefore had to either name the
/// closing edge — which is wrong, because the arrival rule follows that
/// key and would close an item with work outstanding — or say nothing,
/// losing the provenance for the whole build, which is exactly the
/// window the middle third exists to render.
///
/// THE DEEPER REASON IS THAT TWO VERBS COULD CONTRADICT EACH OTHER. An
/// open saying "close item X" and a gate saying "do not close X" were
/// both accepted, an hour apart, with nothing rejecting the pair; the
/// landed defence is `supersede` in the auto-park handler, which resolves
/// the disagreement in the safe direction. The builder who wrote it named
/// the better fix: *not being able to disagree is stronger than a guard
/// that resolves a disagreement.* So the answer is stated ONCE, here, at
/// build start, and `--park-*` merely confirms it.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ItemAnswer {
    /// This car IS that item's build — the one key the arrival rule
    /// follows, so the item CLOSES when the car lands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) backlog_item: Option<String>,
    /// This car is ONE PIECE of that item: repair readers retain the
    /// provenance, while arrival completion leaves the item open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) partial_item: Option<String>,
    /// This car answers no item, and which kind of item-less car it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) no_item: Option<String>,
}

pub(crate) const BUILD_INTENT_KEY: &str = boss_jobs::car::BUILD_INTENT;
pub(crate) const BUILD_INTENT_MAX_BYTES: usize = 65_536;

/// An explicit early boundary, not a guess from the parent's prose
/// (d083394b). The same ItemAnswer is used by open and confirmed at gate.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BuildIntent {
    pub(crate) summary: String,
    pub(crate) excludes: String,
    pub(crate) item: ItemAnswer,
}

impl BuildIntent {
    pub(crate) fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > BUILD_INTENT_MAX_BYTES {
            bail!("--car-file exceeds {BUILD_INTENT_MAX_BYTES} bytes; no early car admitted");
        }
        let mut intent: Self = serde_json::from_slice(bytes).context("reading --car-file JSON")?;
        intent.item.no_item = intent.item.no_item.map(|reason| reason.trim().to_string());
        check_scope(&intent.summary, &intent.excludes).map_err(|_| {
            anyhow::anyhow!("--car-file JSON requires nonblank summary and excludes values")
        })?;
        intent.item.check(&intent.summary, &intent.excludes).map_err(|_| anyhow::anyhow!(
            "--car-file JSON item requires exactly one nonblank key: backlog_item, partial_item, or no_item"))?;
        Ok(intent)
    }

    pub(crate) fn for_packet(&self, packet: &str) -> Result<()> {
        for item in [&self.item.backlog_item, &self.item.partial_item]
            .into_iter()
            .flatten()
        {
            if item != packet {
                bail!(
                    "--car-file names item {item}, but this run builds {packet}; no early car admitted"
                );
            }
        }
        Ok(())
    }

    pub(crate) fn record(&self, packet: &str) -> Value {
        json!({"packet":packet,"intent":self})
    }
}

/// New explicit starts must agree at adoption and gate. Legacy cars
/// carry no such record and retain their existing park/repair behavior.
fn recorded_item_answer(car: &Value) -> ItemAnswer {
    let metadata = car.get("metadata").unwrap_or(&Value::Null);
    ItemAnswer {
        backlog_item: metadata
            .get(car::BACKLOG_ITEM)
            .and_then(Value::as_str)
            .map(str::to_owned),
        partial_item: metadata
            .get(car::PARTIAL_ITEM)
            .and_then(Value::as_str)
            .map(str::to_owned),
        // Green preserves the operator's original prose. Compare the same
        // trimmed reason the explicit declaration and gate already accept.
        no_item: metadata
            .get(car::NO_ITEM_REASON)
            .and_then(Value::as_str)
            .map(str::trim)
            .map(str::to_owned),
    }
}

pub(crate) fn require_build_answer(car: &Value, answer: &ItemAnswer) -> Result<()> {
    let Some(record) = car.pointer(&format!("/metadata/{BUILD_INTENT_KEY}")) else {
        return Ok(());
    };
    let bytes = serde_json::to_vec(&record["intent"])?;
    let intent =
        BuildIntent::from_bytes(&bytes).context("the car's explicit build intent is unreadable")?;
    let packet = record
        .get("packet")
        .and_then(Value::as_str)
        .filter(|p| boss_jobs::car_release::looks_like_uuid(p))
        .context("the car's explicit build packet is unreadable")?;
    intent.for_packet(packet)?;
    let recorded = recorded_item_answer(car);
    if &intent.item != answer || intent.item != recorded {
        bail!(
            "car {}: the explicit build item answer conflicts with the car or gate: declared {:?}, recorded {:?}, requested {:?}; no adoption or gate launch; re-read this car and use its recorded declaration",
            car.get("id").and_then(Value::as_str).unwrap_or("?"),
            intent.item,
            recorded,
            answer
        );
    }
    Ok(())
}

pub(crate) fn check_adoption_answer(car: &Value, answer: Option<&ItemAnswer>) -> Result<()> {
    let recorded = recorded_item_answer(car);
    if answer.is_some_and(|a| a != &recorded) {
        bail!(
            "car {}: the explicit build item answer conflicts with the existing car: recorded {:?}, requested {:?}; no adoption; re-read this car and use its recorded declaration",
            car.get("id").and_then(Value::as_str).unwrap_or("?"),
            recorded,
            answer
        );
    }
    require_build_answer(car, answer.unwrap_or(&recorded))
}

pub(crate) fn check_build_origin(car: &Value, packet: &str) -> Result<()> {
    if car
        .pointer(&format!("/metadata/{BUILD_INTENT_KEY}"))
        .is_some()
        && car::build_packet(car) != Some(packet)
    {
        bail!(
            "car {}: the explicit early car belongs to another or unreadable packet: recorded origin {:?}, requested {packet}; no adoption; re-read this car's originating packet",
            car.get("id").and_then(Value::as_str).unwrap_or("?"),
            car::build_packet(car)
        );
    }
    Ok(())
}

impl ItemAnswer {
    /// REFUSED BY THE GATE'S OWN FUNCTION — one definition of which
    /// answers are legal and what the refusal says (CLAUDE.md §9a).
    ///
    /// `ParkIntent::require_item_answer` is purely SYNTACTIC: it reads
    /// which of the three were given and nothing else — never the branch,
    /// never the diff — which is what makes it safe to share between a
    /// verb that runs before the work and one that runs after it. A
    /// second copy here would be the same fact living twice, and the
    /// copies would drift in the direction that matters most: what the
    /// refusal tells the builder to type.
    ///
    /// THE SCOPE IS PASSED IN because it is what makes the intent
    /// non-empty. `require_item_answer` returns `Ok` for an EMPTY intent
    /// — no `--park-*` flag at all is a plain gate, which does not file a
    /// car and owes no answer. An open always carries its summary and
    /// excludes (both required), so an open's intent is never empty and
    /// the check always runs.
    ///
    /// THE SPELLING IS ADAPTED, AND FLAGS THIS VERB LACKS ARE DROPPED.
    /// The gate spells these `--park-backlog-item`; this verb spells them
    /// `--backlog-item`. The gate ALSO has answers this verb does not —
    /// `--park-design` — and a prefix rewrite alone rendered that as
    /// `--design` at this door, a flag `boss car open --help` has never
    /// listed (backlog 19a2aca3). Both halves are pinned:
    /// `an_open_with_no_item_answer_is_refused_naming_all_three` that the
    /// three real ones are named, and
    /// `a_refusal_names_only_flags_this_verb_accepts` that nothing else
    /// is — the second read off clap, so the next flag added at one door
    /// is covered by construction.
    fn check(&self, summary: &str, excludes: &str) -> Result<()> {
        crate::gate::ParkIntent {
            summary: Some(summary.to_string()),
            excludes: Some(excludes.to_string()),
            backlog_item: self.backlog_item.clone(),
            partial_item: self.partial_item.clone(),
            no_item: self.no_item.clone(),
            ..Default::default()
        }
        .require_item_answer()
        .map_err(|e| anyhow::anyhow!(in_this_verbs_spelling(&e.to_string())))
    }

    /// The provenance keys this answer writes on the car — the core
    /// builder, so the open records them in exactly the shape the gate's
    /// auto-park and `boss park` write (CLAUDE.md §9a). Blank values are
    /// omitted, never nulled.
    fn provenance(&self) -> serde_json::Map<String, Value> {
        car::item_provenance(self.partial_item.as_deref(), self.no_item.as_deref())
    }

    /// Both item ids resolved from a short prefix to the full id, BEFORE
    /// anything is filed — so a typo costs a line of output.
    ///
    /// `backlog_item` is a declared edge the API ref-checks at the POST;
    /// `partial_item` is NOT checked by anything, which is precisely why
    /// it is resolved here. An unresolvable id in the one field nothing
    /// validates would otherwise record provenance pointing at nothing,
    /// and the next reader would have no way to tell that from a real
    /// link (never write an id you did not read).
    async fn resolve_ids(self, http: &crate::machine_http::MachineClient) -> Result<Self> {
        if self.backlog_item.is_none() && self.partial_item.is_none() {
            return Ok(self);
        }
        // Both kinds a car can answer, concatenated so an id matching one
        // of each is reported ambiguous rather than resolved by whichever
        // query ran first (381a4872).
        let mut all = Vec::new();
        for kind in ["backlog-item", "user-feedback"] {
            all.extend(crate::train::rows(
                crate::sor_client::api(
                    http,
                    reqwest::Method::GET,
                    &format!("/api/jobs?kind={kind}&limit=200"),
                    None,
                )
                .await?,
            )?);
        }
        let resolve = |flag: &str, given: Option<String>| -> Result<Option<String>> {
            let Some(given) = given else {
                return Ok(None);
            };
            let full = crate::park::resolve_job_id(&all, &given)?;
            if full != given {
                println!("boss car: {flag} {given} -> {full}");
            }
            Ok(Some(full))
        };
        Ok(Self {
            backlog_item: resolve("--backlog-item", self.backlog_item)?,
            partial_item: resolve("--partial-item", self.partial_item)?,
            no_item: self.no_item,
        })
    }
}

/// The gate's refusal, in this verb's flag spelling: `--park-backlog-item`
/// is `--backlog-item` here. Two mechanical steps over a shared message,
/// rather than a second message to keep in step with it: the prefix is
/// substituted, then any line OFFERING a flag this verb does not accept
/// is dropped.
///
/// WHY THE DROP (backlog 19a2aca3). The two doors do not offer the same
/// set. `boss gate` gained `--park-design`, the shared refusal gained a
/// fourth offer line, and the substitution alone printed `--design` here
/// — a flag `boss car open` has never had, told to a builder who is
/// already stuck. A refusal is a door's last chance to be helpful, and
/// naming an unusable door wastes it exactly as naming none does
/// (2e4d7624). Dropping is the CLASS fix: it holds for the next flag
/// added at one door and not the other, with no list to remember.
///
/// It drops OFFERS, not mentions: see [`offered_flag`].
///
/// The one line of our own says WHEN the answer is being asked for, which
/// the shared text cannot: it was written for a verb that runs after the
/// build, and here the build has not started.
fn in_this_verbs_spelling(refusal: &str) -> String {
    let rewritten = refusal.replace("--park-", "--");
    let accepted = accepted_long_flags();
    let kept: Vec<&str> = rewritten
        .lines()
        .filter(|line| offered_flag(line).is_none_or(|f| accepted.contains(f)))
        .collect();
    format!(
        "a car states which item it is for when its build STARTS — the gate then only \
         has to confirm it.\n{}",
        kept.join("\n")
    )
}

/// The flag an indented line OFFERS — the "type this" lines of a list of
/// answers, which is the only shape a caller-specific drop is safe on.
///
/// A line at column 0 is prose and survives whatever it mentions: the
/// shared refusal for two answers at once STARTS with a flag and carries
/// the whole explanation, so dropping it would delete the refusal.
fn offered_flag(line: &str) -> Option<&str> {
    if !line.starts_with([' ', '\t']) {
        return None;
    }
    let tok = line.split_whitespace().next()?;
    tok.starts_with("--").then_some(tok)
}

/// EVERY LONG FLAG `boss car open` ACCEPTS, read from the verb's own
/// clap definition — the one place that decides it (CLAUDE.md §9a).
///
/// A list typed here would be the same fact living twice, and the copy
/// that drifted would be the one deciding what a refusal tells a builder
/// to type. Reading clap costs one `Command` build on a path that has
/// already failed.
fn accepted_long_flags() -> std::collections::BTreeSet<String> {
    <crate::CarAction as clap::Subcommand>::augment_subcommands(clap::Command::new("car"))
        .find_subcommand("open")
        .map(|open| {
            open.get_arguments()
                .flat_map(|a| {
                    a.get_long()
                        .into_iter()
                        .chain(a.get_all_aliases().unwrap_or_default())
                })
                .map(|l| format!("--{l}"))
                .collect()
        })
        .unwrap_or_default()
}

/// What `boss car open` does about a branch, decided from the system of
/// record alone — so "does it ever file a second car" is a unit test and
/// not a live incident.
#[derive(Debug)]
enum OpenAction<'a> {
    /// The branch already has a live car. Name it; file nothing.
    Already(&'a Value),
    /// The branch already landed. Refuse, with the reason.
    Refuse(String),
    /// No car for this branch: open one.
    File,
}

/// PURE: the whole decision.
///
/// ONE QUESTION, ONE DEFINITION. "Is there a live car for this branch"
/// is `boss_jobs::car::open_car_for` — the same question `boss gate`'s
/// launch guard and the auto-park handler ask, keyed on
/// `metadata.branch` (never the Subject, which `boss rerail` leaves
/// behind) and extended by this car to count a BUILDING car as live.
/// Three measured twins came from three places answering it differently
/// (d052afad, 02165b1d, 6790175e); this verb adds a fourth caller, not a
/// fourth answer (CLAUDE.md §9a).
///
/// The landed test reads the `merged` marker off the OPEN cars — the
/// conductor stamps it before the dispatcher closes the Job — so it
/// costs no extra query. A branch whose car is already CLOSED as merged
/// is not caught here; `boss gate`'s landed guard, which fetches main
/// and the closed cars, still refuses it before any gate is spent.
fn open_action<'a>(cars: &'a [Value], branch: &str) -> OpenAction<'a> {
    if let Some(landed) = car::landed_car_for(cars, branch) {
        let id = landed.get("id").and_then(Value::as_str).unwrap_or("?");
        return OpenAction::Refuse(format!(
            "{branch} already landed on main — car {id} carried it. Opening a car for \
             merged content files a packet for work nobody will do, and at green the same \
             mistake cost a cancelled train and a car abandoned by hand (backlog \
             610537b2). Cut a new branch for the new change."
        ));
    }
    match car::open_car_for(cars, branch) {
        Some(c) => OpenAction::Already(c),
        None => OpenAction::File,
    }
}

/// A branch this verb will open a car for, or the refusal.
///
/// `train/*` is the conductor's namespace — a train branch is a consist,
/// not a change — and the dock already filters it out by prefix when it
/// counts parked cars. Opening a ship-a-change packet for one would put
/// a car where the boarding logic deliberately looks away.
fn check_branch(branch: &str) -> Result<&str> {
    let b = branch.trim();
    if b.is_empty() {
        bail!("name the branch whose build is starting");
    }
    if b.starts_with("train/") {
        bail!(
            "{b} is a train branch, not a change. `train/*` is the conductor's namespace \
             — a consist, not a build — and the dock skips it by prefix when it counts \
             parked cars, so a car filed for one would be invisible to boarding."
        );
    }
    Ok(b)
}

/// PURE: the packet body an open files — the shared car body, plus the
/// build-start facts.
///
/// `delivery_channel` is deliberately absent: it is classified from the
/// diff, and at build start there is no diff yet. The gate stamps it, and
/// the finish (`regate_patch` / the adopt path) carries it onto the car
/// then — which is also how a re-gated car gets a fresh one.
fn open_body(
    branch: &str,
    summary: &str,
    item: &ItemAnswer,
    actor: &str,
    host: &str,
    worktree: &str,
    now: chrono::DateTime<chrono::Utc>,
    owner: &str,
) -> Value {
    let mut body = car::car_body(branch, summary, item.backlog_item.as_deref(), None, owner);
    if let Some(md) = body.get_mut("metadata").and_then(Value::as_object_mut) {
        md.extend(car::build_start(actor, host, worktree, now));
        md.extend(item.provenance());
    }
    body
}

/// `boss car open <branch>` — file the car at the START of the build.
pub(crate) async fn open(
    branch: &str,
    summary: &str,
    excludes: &str,
    item: ItemAnswer,
    dry: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    let branch = check_branch(branch)?;
    check_scope(summary, excludes)?;
    // WHICH ITEM — before the actor, the reads and the POST, so a missing
    // answer costs a line of output rather than a half-filled packet. The
    // refusal is the GATE'S OWN (see `ItemAnswer::check`).
    item.check(summary, excludes)?;
    let http = crate::sor_client::machine_client()?;

    // The actor FIRST, before anything is created: a write nobody names
    // is refused, and the refusal names both fixes (backlog 5083d6f5).
    // Resolved here so the refusal costs a line of output rather than a
    // half-filled packet.
    let actor = crate::identity::sign(&reqwest::Method::POST, "/api/jobs")?;

    // Resolve a short backlog id BEFORE filing, so a bad reference costs
    // a line rather than a rejected POST. Both kinds a car can answer,
    // concatenated so an id matching one of each is reported ambiguous
    // rather than resolved by whichever query ran first (381a4872).
    let item = item.resolve_ids(&http).await?;

    let base = crate::sor_client::resolve_jobs_base(None)?;
    let door = crate::steps::Wire::at(base.clone(), crate::identity::caller())?;
    let worktree = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let owner = if dry {
        String::new()
    } else {
        crate::owner::for_filing_at(&base).await
    };
    let admitted = admit(
        &door,
        &Admission {
            branch,
            summary,
            excludes,
            item: &item,
            actor: &actor,
            host: &crate::prove::host(),
            worktree: &worktree,
            extra: serde_json::Map::new(),
        },
        &owner,
        dry,
        now,
    )
    .await?;

    // THE CAR IS THE ITEM'S BUILD — and saying so at OPEN rather than at
    // green is the point: the item's `build` step opens when the build
    // starts. Last, so a failure here costs the routing and not the car.
    if let Admitted::Filed(id) = &admitted
        && let Some(closes) = item.backlog_item.as_deref()
    {
        crate::park::route_linked_item(&door, closes, id, branch, "car", now).await;
    }
    Ok(())
}

/// The scope a car is opened with — both halves required.
fn check_scope(summary: &str, excludes: &str) -> Result<()> {
    if summary.trim().is_empty() || excludes.trim().is_empty() {
        bail!(
            "--summary and --excludes are both required: the `scope` step asks what the \
             change contains and what it deliberately leaves out, and the registry row \
             says why it is asked BEFORE the work — that is the only moment the decision \
             keeps a PR small."
        );
    }
    Ok(())
}

/// Everything one admission of a car at build start states.
pub(crate) struct Admission<'a> {
    pub(crate) branch: &'a str,
    pub(crate) summary: &'a str,
    pub(crate) excludes: &'a str,
    pub(crate) item: &'a ItemAnswer,
    /// Who is building: recorded as `built_by`, and the signer whose
    /// claim takes the `build` step.
    pub(crate) actor: &'a str,
    pub(crate) host: &'a str,
    pub(crate) worktree: &'a str,
    /// Further car metadata the admitting door records — `boss dispatch
    /// --started` names its run and itself ([`car::ADMITTED_BY`]).
    pub(crate) extra: serde_json::Map<String, Value>,
}

/// What [`admit`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Admitted {
    /// A new car, at build.
    Filed(String),
    /// The branch already had its one live car; nothing was filed.
    Already(String),
    /// `--dry-run`: nothing was written.
    Dry,
}

/// ADMIT THE CAR AT BUILD START — the one body of `boss car open`, and
/// the door `boss dispatch --started` admits a dispatched build's car
/// through (backlog 68a8726e, design 689d1f7f car 1), so the two cannot
/// disagree about what a car at build is (CLAUDE.md §9a).
///
/// Files the packet at `opened`, declares the `scope`, CLAIMS `build`
/// and reads it back — or, when the branch already has its live car
/// (`car::open_car_for`: aboard, parked, or building), files nothing and
/// names it. A landed branch is refused.
pub(crate) async fn admit(
    door: &dyn crate::car_retire::Door,
    a: &Admission<'_>,
    owner: &str,
    dry: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Admitted> {
    let branch = check_branch(a.branch)?;
    check_scope(a.summary, a.excludes)?;

    // EVERY OPEN CAR, PAGED. A limit is not a filter, and the question
    // "does this branch already have a car" must not answer `None`
    // because the car sat past page one — that false negative is what
    // filed three twins (a-limit-is-not-a-filter; 832 ship-a-change
    // packets existed on 2026-09-09).
    let cars = crate::train::list_all_pages(|offset| async move {
        door.send(
            reqwest::Method::GET,
            &format!(
                "/api/jobs?kind=ship-a-change&status=open&full=true&limit={}&offset={offset}",
                crate::train::PAGE_LIMIT
            ),
            None,
        )
        .await
    })
    .await?;
    match open_action(&cars, branch) {
        OpenAction::Refuse(why) => bail!("boss car: REFUSED — {why}"),
        OpenAction::Already(existing) => {
            let id = existing.get("id").and_then(Value::as_str).unwrap_or("?");
            if let Some(record) = a.extra.get(BUILD_INTENT_KEY) {
                let packet = record
                    .get("packet")
                    .and_then(Value::as_str)
                    .context("the proposed explicit build records no originating packet")?;
                check_build_origin(existing, packet)?;
                let run = a
                    .extra
                    .get("agent_run")
                    .and_then(Value::as_str)
                    .filter(|r| !r.is_empty());
                let own = run.is_some()
                    && existing
                        .pointer("/metadata/agent_run")
                        .and_then(Value::as_str)
                        == run;
                if car::build_packet(existing) != Some(packet) && !own {
                    bail!(
                        "car {id} appeared during admission with a different or unknown origin: recorded {:?}, requested {packet}; no adoption; re-read this car's originating packet",
                        car::build_packet(existing)
                    );
                }
                check_adoption_answer(existing, Some(a.item))?;
            }
            let state = if car::is_boarded(existing) {
                "aboard a train"
            } else if car::is_parked(existing) {
                "parked at the dock"
            } else {
                "already building"
            };
            let by = existing
                .pointer("/metadata/built_by")
                .and_then(Value::as_str)
                .unwrap_or("someone unrecorded");
            let since = existing
                .pointer("/metadata/build_started_at")
                .and_then(Value::as_str)
                .unwrap_or("an unrecorded time");
            println!(
                "boss car: car {} is {state} for {branch} — no second car filed.\n  \
                 opened by {by} at {since}.\n  \
                 A branch has exactly ONE packet; if that build is yours, carry on and \
                 gate it. If it is not, you are about to work on a branch someone else \
                 holds.",
                &id[..8.min(id.len())]
            );
            return Ok(Admitted::Already(id.to_string()));
        }
        OpenAction::File => {}
    }

    if dry {
        println!(
            "boss car: DRY would open a car for {branch} as {} on {} ({}), scope declared \
             and build claimed",
            a.actor, a.host, a.worktree
        );
        return Ok(Admitted::Dry);
    }

    let mut body = open_body(
        branch, a.summary, a.item, a.actor, a.host, a.worktree, now, owner,
    );
    if let Some(md) = body.get_mut("metadata").and_then(Value::as_object_mut) {
        md.extend(a.extra.clone());
    }
    let created = door
        .send(reqwest::Method::POST, "/api/jobs", Some(body))
        .await?;
    let id = created
        .as_ref()
        .and_then(|c| c.get("data").unwrap_or(c).get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("the create returned no id — refusing to call that a car"))?
        .to_string();

    // A 201 IS A CLAIM; THE READ-BACK IS THE FACT — and the read is
    // needed anyway, because the step ids only exist once the packet
    // does (`boss job file` encodes the same rule).
    let car_json = crate::car_retire::read_via(door, &id).await?;

    // DECLARE THE SCOPE. The writes are decided in core, shared with the
    // two finishers, and skip anything already done. Each is the
    // evidence through the step merge door, THEN a status-only PUT — a
    // PUT carrying metadata replaces the step's stored keys wholesale
    // (backlog e39a9d2a; `car::StepWrite` says why the order matters).
    for w in car::open_writes(&car_json, a.summary, a.excludes, now).map_err(anyhow::Error::msg)? {
        door.send(
            reqwest::Method::PATCH,
            &w.merge_path(&id),
            Some(w.metadata.clone()),
        )
        .await?;
        door.send(
            reqwest::Method::PUT,
            &w.status_path(&id),
            Some(w.status_body),
        )
        .await?;
    }

    // CLAIM THE BUILD. Through the claim door, not a status PUT: it is a
    // Ready→Active compare-and-set that records the claimant and answers
    // 409 with the holder, so "two agents on the same branch" is a
    // refusal naming the other one instead of a second car.
    let build_id = car::step_id_for(&car_json, BUILD_SLUG, BUILD)
        .ok_or_else(|| anyhow::anyhow!("car {id} has no `{BUILD_SLUG}` step to claim"))?;
    let claimed = door
        .send(
            reqwest::Method::POST,
            &format!("/api/jobs/{id}/steps/{build_id}/claim"),
            None,
        )
        .await;
    if let Err(e) = claimed {
        println!(
            "boss car: car {} is open but its `build` step would not claim ({e}) — \
             the packet exists and records the build; claim it from the step surface, \
             or carry on and gate, which completes it either way.",
            &id[..8.min(id.len())]
        );
    }

    // CONFIRM BY READING IT BACK, not by the status codes above: a step
    // PUT carrying an unknown field is a silent 204 no-op, and a claim
    // that lost its race is a 409 we chose not to fail on.
    let after = crate::car_retire::read_via(door, &id).await?;
    let step_state = |slug: &str, title: &str| {
        car::find_step(&after, slug, title)
            .and_then(|s| s.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_string()
    };
    println!(
        "boss car: car {} open for {branch} — scope {}, build {} — confirmed by reading \
         it back",
        &id[..8.min(id.len())],
        step_state(car::SCOPE_SLUG, car::SCOPE),
        step_state(BUILD_SLUG, BUILD),
    );
    println!(
        "  built by {} on {} ({}) — the green will FINISH this packet, not file a second.",
        a.actor, a.host, a.worktree
    );
    Ok(Admitted::Filed(id))
}

/// A GATE LAUNCH MOVES THE BRANCH'S CAR INTO THE GATE (backlog
/// 68a8726e, design 689d1f7f car 1): `build` handed in, `gate` stamped
/// with the gate-run and claimed, so the car stands at `gate` while the
/// gate holds it — the state the engineering station's ship-a-change
/// line could never show while cars were filed at green.
///
/// The car is found by the launching RUN first, then by the branch
/// (`car::run_car_for`, Codex review of car 0d04ee3e R1): the run's own
/// building car, re-pointed to this branch when the builder renamed it
/// (the twin 4547c8bc), else the branch's building car — refused when
/// another run of another change admitted it, rather than stamping some
/// other build's gate. A parked or boarded car is past its gate and is
/// left alone. `None` when there is no car to move.
///
/// The caller treats every error as a warning: the gate is the work,
/// and the car's position is its record.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn into_gate(
    door: &dyn crate::car_retire::Door,
    branch: &str,
    gate_run: &str,
    head: &str,
    test: &str,
    agent_run: Option<&str>,
    item: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<String>> {
    let cars = open_cars_via(door).await?;
    if let Some(id) = into_testing_frame(door, &cars, branch, gate_run, head, now).await? {
        return Ok(Some(id));
    }
    let found = match car::run_car_for(&cars, agent_run, item, branch)
        .map_err(|why| anyhow::anyhow!("boss gate: the car was not moved — {why}"))?
    {
        car::RunCar::Run(c) => {
            repoint(door, c, branch).await?;
            c
        }
        car::RunCar::Branch(c) => c,
        car::RunCar::Neither => return Ok(None),
    };
    let id = found
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("the car at build has no id"))?
        .to_string();
    if car::ending_of(found).is_some() {
        return Err(ended_under_launch(door, &id).await);
    }
    let Some(plan) =
        car::gate_launch(found, gate_run, head, test, now).map_err(anyhow::Error::msg)?
    else {
        return Ok(None);
    };
    // THE STAMP IS THE FENCE, AND IT GOES FIRST (backlog 366c9fb1, Codex
    // review of car 0d04ee3e R4b). A car whose run or item ended before
    // any gate is claimed on this same step, judged on `gate_run` absent;
    // this stamp is judged on that claim absent. Exactly one lands. Lost,
    // this launch writes nothing — not the build, not the claim — and
    // finishes the ending it lost to.
    if crate::car_retire::patch_step_metadata_expecting(
        door,
        &id,
        &plan.gate_step,
        plan.gate_merge.clone(),
        &plan.fence,
    )
    .await?
        == crate::car_retire::Judged::Moved
    {
        return Err(ended_under_launch(door, &id).await);
    }
    if let Some(w) = &plan.build {
        door.send(
            reqwest::Method::PATCH,
            &w.merge_path(&id),
            Some(w.metadata.clone()),
        )
        .await?;
        door.send(
            reqwest::Method::PUT,
            &w.status_path(&id),
            Some(w.status_body.clone()),
        )
        .await?;
    }
    // CLAIM WHEN THE STEP IS NOT ACTIVE NOW, not when it was not active
    // at the read: an older gate's red may have handed the step back to
    // READY between that read and the restamp above (its writes are
    // judged on its own gate-run, which still held the step then), and a
    // gate that ran in a READY step would be invisible at the station.
    let claim = plan.claim || {
        let now_car = crate::car_retire::read_via(door, &id).await?;
        car::find_step(&now_car, car::GATE_SLUG, car::GATE)
            .and_then(|s| s.get("status"))
            .and_then(Value::as_str)
            != Some("active")
    };
    if claim {
        door.send(
            reqwest::Method::POST,
            &format!("/api/jobs/{id}/steps/{}/claim", plan.gate_step),
            None,
        )
        .await?;
    }
    Ok(Some(id))
}

/// A CAR AT THE TESTING STATION IS TESTED THERE (backlog 4d416279): the
/// launch stamps the frame's `test` step with its gate-run and head
/// ([`testing_frame::launch`]), and the verdict completes the frame. The
/// car's own `gate` step it leaves alone, unless the car is marked for
/// Engineering's line, whose green finishes that step too. `None` when the branch has no car at the
/// station, which is every car until Engineering's routes are published.
/// One whose intake is unfinished is an error and never `None`: the caller
/// would go on to the car's own gate.
async fn into_testing_frame(
    door: &dyn crate::car_retire::Door,
    cars: &[Value],
    branch: &str,
    gate_run: &str,
    head: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<String>> {
    let at_testing: Vec<&Value> = cars
        .iter()
        .filter(|c| c.pointer("/metadata/branch").and_then(Value::as_str) == Some(branch))
        .filter(|c| testing_frame::open_test_step(c).is_some() || testing_frame::waits(c).is_some())
        .collect();
    let found = match at_testing.as_slice() {
        [] => return Ok(None),
        [one] => *one,
        more => bail!(
            "{} open cars on {branch} stand at the Testing station, and a gate-run tests one",
            more.len()
        ),
    };
    let id = found
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("the car at the Testing station has no id"))?;
    let Some(plan) =
        testing_frame::launch(found, gate_run, head, now).map_err(anyhow::Error::msg)?
    else {
        return Ok(None);
    };
    if crate::car_retire::patch_step_metadata_expecting(
        door,
        id,
        &plan.step,
        plan.merge,
        &plan.expect,
    )
    .await?
        == crate::car_retire::Judged::Moved
    {
        bail!(
            "car {id}'s Testing frame took another launch after it was read, so gate-run \
             {gate_run} does not hold it"
        );
    }
    Ok(Some(id.to_string()))
}

/// PURE: the refusal `boss gate` gives before it files or submits a
/// gate-run, when a car on `branch` stands at the Testing station with its
/// intake unfinished (design 79a93644: the intake ends before a gate
/// starts), or is marked for Engineering's line and is not there yet. The move above refuses the same car, but only after the
/// gate-run is submitted, and there an error is a warning.
pub(crate) fn intake_refusal(cars: &[Value], branch: &str) -> Option<String> {
    cars.iter()
        .filter(|c| c.pointer("/metadata/branch").and_then(Value::as_str) == Some(branch))
        .find_map(testing_frame::waits)
        .map(|why| {
            format!(
                "boss gate: REFUSED — {why}. Complete the open step this names and gate \
                 {branch} again if it is admitted"
            )
        })
}

/// PURE: the refusal `boss gate` gives before it files or submits a
/// gate-run that states no park intent, when the car on `branch` waits to
/// be tested at the Testing station (review cacf4b3c F1): the green would
/// be refused there after a whole gate ([`testing_frame::owes_park_intent`]).
/// `None` for a branch with no such car, which is gated bare as before.
pub(crate) fn bare_test_refusal(cars: &[Value], branch: &str) -> Option<String> {
    cars.iter()
        .filter(|c| c.pointer("/metadata/branch").and_then(Value::as_str) == Some(branch))
        .find_map(testing_frame::owes_park_intent)
        .map(|why| format!("boss gate: REFUSED before a gate slot was taken — {why}"))
}

/// THE SAME LAUNCH, BY THE CONDUCTOR, OF A GATE LOST THERE: `car` waits at
/// a frame its parent pushed after the loss
/// ([`testing_frame::waiting_after_loss`]). The edge goes first
/// ([`testing_frame::open_edge`]); the stamp is judged on the step as it
/// was read, so a launch made since keeps it. Returns the car.
pub(crate) async fn relaunch_into_frame(
    door: &dyn crate::car_retire::Door,
    car: &Value,
    branch: &str,
    relaunch: &str,
    head: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<String> {
    let edge = testing_frame::open_edge(car)
        .ok_or_else(|| anyhow::anyhow!("the car's Testing frame has no open `test` step"))?;
    door.send(
        reqwest::Method::PATCH,
        &format!("/api/jobs/{relaunch}/metadata"),
        Some(edge),
    )
    .await?;
    into_testing_frame(door, std::slice::from_ref(car), branch, relaunch, head, now)
        .await?
        .ok_or_else(|| anyhow::anyhow!("no car on {branch} waits at the Testing station"))
}

/// A MACHINE RELAUNCH HOLDS THE GATE ITS LOST RUN HELD (backlog 37111b65
/// car (a), design 689d1f7f). The conductor's relaunch of a lost car gate
/// takes the car's `gate` step over — `car::relaunch_takeover`'s judged
/// stamp, landing only while the lost run still holds the step at its
/// head and no ending has claimed the car. It claims nothing: the step
/// keeps the status the loss left it in (see `car::relaunch_takeover`).
/// The caller then writes the relaunch's R8 edge read back off the car
/// ([`fulfils_from_read_back`]), so its green finishes the step by edge
/// instead of by the branch scan. Returns the car taken over.
///
/// `cars` is the branch's packets as the caller read them; the stamp's
/// expectation is the fence, so a car that changed since lands nothing.
/// `None` when the lost run holds no open gate step on the branch.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn relaunch_into_gate(
    door: &dyn crate::car_retire::Door,
    cars: &[Value],
    branch: &str,
    lost: &str,
    relaunch: &str,
    head: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<String>> {
    let Some(found) = car::car_held_by(cars, branch, lost) else {
        return Ok(None);
    };
    let id = found
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("the car the lost run holds has no id"))?
        .to_string();
    let Some(plan) = car::relaunch_takeover(found, lost, relaunch, head, now)
        .map_err(|why| anyhow::anyhow!("relaunch {relaunch} took nothing over — {why}"))?
    else {
        return Ok(None);
    };
    if crate::car_retire::patch_step_metadata_expecting(
        door,
        &id,
        &plan.gate_step,
        plan.gate_merge.clone(),
        &plan.fence,
    )
    .await?
        == crate::car_retire::Judged::Moved
    {
        bail!(
            "car {id}'s gate step changed hands after it was read (a newer launch or an ending \
             holds it), so relaunch {relaunch} took nothing over"
        );
    }
    Ok(Some(id))
}

/// THE GATE-RUN'S R8 EDGE, READ BACK OFF THE CAR (design 689d1f7f car 2,
/// backlog a3a367e4): once `car` reads as held by `gate_run`, the
/// gate-run records the edge to that car's `gate` step
/// (`boss_jobs::fulfils`) and its verdict follows it. A car at the
/// Testing station is read off its frame's `test` step first, as the
/// launch stamped it ([`testing_frame::edge_patch`]). `false` when the
/// car no longer reads as held by it — a stamp that lost to an ending or
/// a newer launch writes no edge. One writer for both doors that hold a
/// gate: `boss gate`'s launch and the conductor's relaunch.
pub(crate) async fn fulfils_from_read_back(
    door: &dyn crate::car_retire::Door,
    car: &str,
    gate_run: &str,
) -> Result<bool> {
    let read = crate::car_retire::read_via(door, car).await?;
    let read = read.get("data").cloned().unwrap_or(read);
    let edge = testing_frame::edge_patch(&read, gate_run)
        .or_else(|| car::gate_edge(&read, gate_run).map(|edge| edge.patch()));
    let Some(edge) = edge else {
        return Ok(false);
    };
    door.send(
        reqwest::Method::PATCH,
        &format!("/api/jobs/{gate_run}/metadata"),
        Some(edge),
    )
    .await?;
    Ok(true)
}

/// The refusal a launch gives when the car's ending holds the fence —
/// after finishing that ending, so the car does not stand claimed and
/// open on this launch's account. The gate still runs, and its green
/// files the branch a fresh car.
async fn ended_under_launch(door: &dyn crate::car_retire::Door, id: &str) -> anyhow::Error {
    match finish_ending(door, id).await {
        Ok(why) => anyhow::anyhow!(
            "car {id} was ended before this gate reached it ({why}) — nothing of this launch \
             was written on it; the green files the branch a fresh car"
        ),
        Err(e) => anyhow::anyhow!(
            "car {id} is claimed by an ending, so nothing of this launch was written on it; \
             finishing that ending failed ({e:#}) and its next reader resumes it"
        ),
    }
}

/// FINISH A CLAIMED ENDING (backlog 366c9fb1, Codex review of car
/// 0d04ee3e R4a): read the car, send what its claim still owes
/// (`car::ending_rest`, derived from the claim alone, so any reader sends
/// the same bytes), and read it back. Every door that finds a claim —
/// a gate launch whose stamp lost, a repair whose adoption lost — calls
/// this, so an ending whose own writer died part-way is never left
/// claimed and open. Returns the recorded why.
pub(crate) async fn finish_ending(door: &dyn crate::car_retire::Door, id: &str) -> Result<String> {
    let read = crate::car_retire::read_via(door, id).await?;
    let read = read.get("data").cloned().unwrap_or(read);
    for w in car::ending_rest(&read).map_err(anyhow::Error::msg)? {
        let method = if w.method == "PUT" {
            reqwest::Method::PUT
        } else {
            reqwest::Method::PATCH
        };
        door.send(method, &w.path, Some(w.body)).await?;
    }
    let back = crate::car_retire::read_via(door, id).await?;
    let back = back.get("data").cloned().unwrap_or(back);
    let done = car::find_step(
        &back,
        boss_jobs::car_retire::ABANDONED_SLUG,
        boss_jobs::car_retire::ABANDONED,
    )
    .and_then(|s| s.get("status"))
    .and_then(Value::as_str)
        == Some("completed");
    if !done {
        bail!("car {id}'s `abandoned` terminal did not read back completed");
    }
    Ok(back
        .pointer(&format!("/metadata/{}", car::ABANDONED_WHY))
        .and_then(Value::as_str)
        .unwrap_or("its ending is recorded on its gate step")
        .to_string())
}

/// Every open car, paged — with each step's metadata (`full=true`), which
/// the gate binding is read off.
async fn open_cars_via(door: &dyn crate::car_retire::Door) -> Result<Vec<Value>> {
    crate::train::list_all_pages(|offset| async move {
        door.send(
            reqwest::Method::GET,
            &format!(
                "/api/jobs?kind=ship-a-change&status=open&full=true&limit={}&offset={offset}",
                crate::train::PAGE_LIMIT
            ),
            None,
        )
        .await
    })
    .await
}

/// Re-point a run's car to the branch its builder renamed it to, saying
/// where it came from.
async fn repoint(door: &dyn crate::car_retire::Door, car: &Value, branch: &str) -> Result<()> {
    let id = car
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("the run's car has no id"))?;
    let carried = car
        .pointer("/metadata/branch")
        .and_then(Value::as_str)
        .unwrap_or_default();
    door.send(
        reqwest::Method::PATCH,
        &format!("/api/jobs/{id}/metadata"),
        Some(serde_json::json!({ "branch": branch, "branch_renamed_from": carried })),
    )
    .await?;
    Ok(())
}

/// Whether `branch`'s live car ([`car::open_car_for`]) is THIS change's:
/// admitted by `run`, or answering `item`. The record's answer to "is the
/// forge branch this worktree tracks the build's own car?" — which git's
/// config cannot give, because a stacked child tracks its parent's car
/// branch exactly as a renamed repair tracks its own (review dce2840b F1).
/// `false` when the branch has no live car at all.
pub(crate) async fn live_car_is_this_change(
    door: &dyn crate::car_retire::Door,
    branch: &str,
    run: &str,
    item: &str,
) -> Result<bool> {
    let cars = open_cars_via(door).await?;
    Ok(car::open_car_for(&cars, branch).is_some_and(|c| {
        let md = |k: &str| c.pointer(&format!("/metadata/{k}")).and_then(Value::as_str);
        md("agent_run") == Some(run) || car::build_packet(c) == Some(item)
    }))
}

/// R1 (Codex review of car 0d04ee3e): a dispatched run's car resolved by
/// the RUN before the branch — `Some(message)` when the run or the branch
/// already has the car (re-pointed to `branch` when the builder renamed
/// it, and stamped with `run` when an earlier run of the same change
/// admitted it, so a later rename by THIS run still finds it); `None`
/// when neither has one and the caller admits through [`admit`]. An
/// ambiguous or foreign car is an error naming it.
pub(crate) async fn resolve_run_car(
    door: &dyn crate::car_retire::Door,
    run: &str,
    item: &str,
    branch: &str,
    answer: Option<&ItemAnswer>,
) -> Result<Option<String>> {
    let cars = open_cars_via(door).await?;
    let id_of = |c: &Value| {
        c.get("id")
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_string()
    };
    let check = |c: &Value| -> Result<()> {
        check_build_origin(c, item)?;
        check_adoption_answer(c, answer)
    };
    match car::run_car_for(&cars, Some(run), Some(item), branch)
        .map_err(|why| anyhow::anyhow!("REFUSED — {why}"))?
    {
        car::RunCar::Run(c) => {
            check(c)?;
            let from = c
                .pointer("/metadata/branch")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string();
            repoint(door, c, branch).await?;
            Ok(Some(format!(
                "run {run}'s car {} re-pointed from {from} to {branch} — adopted, no second car \
                 filed",
                id_of(c)
            )))
        }
        car::RunCar::Branch(c) => {
            check(c)?;
            if c.pointer("/metadata/agent_run").and_then(Value::as_str) != Some(run) {
                // THE ADOPTION IS FENCED FIRST, ON THE GATE STEP (backlog
                // 366c9fb1). The run that admitted this car may be ending
                // without a gate, and its ending claims the same step
                // judged on the run binding it read; whichever lands first
                // wins. An ending that won is FINISHED here rather than
                // waited on — so an ending whose writer died part-way never
                // leaves a repair with a car it can neither adopt nor
                // replace — and this run then admits its own car.
                let ended = match car::adoption(c, run) {
                    _ if car::ending_of(c).is_some() => true,
                    Some((step, body, expect)) => {
                        crate::car_retire::patch_step_metadata_expecting(
                            door,
                            &id_of(c),
                            &step,
                            body,
                            &expect,
                        )
                        .await?
                            == crate::car_retire::Judged::Moved
                    }
                    None => bail!(
                        "car {} has no `{}` step to bind this run on",
                        id_of(c),
                        car::GATE_SLUG
                    ),
                };
                if ended {
                    let why = finish_ending(door, &id_of(c)).await?;
                    println!(
                        "boss dispatch --started: car {} was ended before any gate ({why}) — \
                         this run admits its own",
                        id_of(c)
                    );
                    return Ok(None);
                }
                door.send(
                    reqwest::Method::PATCH,
                    &format!("/api/jobs/{}/metadata", id_of(c)),
                    Some(serde_json::json!({ "agent_run": run })),
                )
                .await?;
            }
            Ok(Some(format!(
                "{branch} already has its car {} — adopted, no second car filed",
                id_of(c)
            )))
        }
        car::RunCar::Neither => Ok(None),
    }
}

/// `boss car waits-on <car>` — say what an open car's proof waits on
/// (backlog b461341d).
///
/// WHY A VERB. adef5ddf names a probe that has said not-yet for 72h
/// without a break as ours to read, and all six cars it measured were
/// honest waits on the world. The car has to be able to say so, and six
/// already-landed cars have to be able to say so AFTER their park — so
/// this is the metadata PATCH (`boss_jobs::car::WAITS_ON`), with the
/// declaration built in the one shape the shed reads and a `seen` check
/// held to the rules the forge will run it under, BEFORE it is written.
///
/// IT MERGES (backlog e9b164a1 piece 3). The declaration grew an `owner`
/// and a `max_wait_hours` (3881f5c9), and the metadata door merges
/// top-level keys only, so a verb that PATCHed the whole object from its
/// own flags dropped whatever it was not given — an owner added by hand
/// was lost to the next `--seen`. So the verb reads the car's declaration
/// first and writes it back with only the given fields replaced.
pub(crate) async fn waits_on(
    given: &str,
    fields: &WaitsOnFields,
    clear: bool,
    dry_run: bool,
) -> Result<()> {
    // Refuse a bad flag before the read: the rules need no car.
    if !clear {
        fields.update()?;
    }
    let http = crate::sor_client::machine_client()?;
    let (found, branch) = crate::rerail::find_car(&http, given).await?;
    let id = found
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("car {branch} carries no id"))?;
    let recorded = found.pointer(&format!("/metadata/{}", car::WAITS_ON));
    let body = waits_on_body(recorded, fields, clear)?;
    if dry_run {
        println!("boss car waits-on: DRY — would PATCH /api/jobs/{id}/metadata with {body}");
        return Ok(());
    }
    crate::sor_client::api(
        &http,
        reqwest::Method::PATCH,
        &format!("/api/jobs/{id}/metadata"),
        Some(body.clone()),
    )
    .await?;
    println!("boss car waits-on: {branch} ({id}) now carries {body}");
    Ok(())
}

/// `boss car editor-from-gate <car>` — ask the server to supply the car's
/// missing editor from its own gate-run (backlog fd463d62). Thin by
/// design: the rule, the reads and the write are the server's
/// (`POST /api/jobs/{car}/editor-from-gate`, `boss_jobs::car_editor`), so
/// the write is judged where it lands; this resolves the car and prints
/// the answer, or the door's refusal as it came. It names no gate-run:
/// the server reads only the one the car records (review a8abd76a F1).
pub(crate) async fn editor_from_gate(given: &str, dry_run: bool) -> Result<()> {
    let http = crate::sor_client::machine_client()?;
    let (found, branch) = crate::rerail::find_car(&http, given).await?;
    let id = found
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("car {branch} carries no id"))?;
    let body = json!({});
    let path = format!("/api/jobs/{id}/editor-from-gate");
    if dry_run {
        println!("boss car editor-from-gate: DRY — would POST {path} with {body}");
        return Ok(());
    }
    let answer = crate::sor_client::api(&http, reqwest::Method::POST, &path, Some(body))
        .await?
        .unwrap_or_default();
    println!(
        "boss car editor-from-gate: {branch} ({id}) now records built_by {} from gate-run {} (event {})",
        answer["built_by"],
        answer
            .pointer("/built_by_source/gate_run")
            .cloned()
            .unwrap_or_default(),
        answer["event_id"],
    );
    Ok(())
}

/// The fields of a declared wait as a writer was GIVEN them — by `boss
/// car waits-on`'s flags, by `boss gate --park-waits-on*`, or by the
/// `[waits_on]` table of a park file. Each is the `boss_jobs::car` key
/// of the same name; one absent is one not stated, which a merge keeps.
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WaitsOnFields {
    pub on: Option<String>,
    pub seen: Option<String>,
    pub owner: Option<String>,
    pub max_wait_hours: Option<u32>,
    pub next_check_at: Option<String>,
    pub clean_window: Option<CleanWindowFields>,
    /// The close the probe waits on, as a machine can match it —
    /// `boss_jobs::car::WAITS_ON_EVENT`. When a packet of that kind
    /// closes, the dispatcher re-runs the car's probe at once rather
    /// than at the next hourly recheck (backlog 9e9db2ea).
    pub event: Option<WaitEventFields>,
}

/// `waits_on.event`: the kind of packet whose close is the event, and
/// optionally the start of its title — the fields
/// `boss_jobs::car::WaitEvent` reads back.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WaitEventFields {
    pub closes: String,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CleanWindowFields {
    pub begin_at: String,
    pub duration_seconds: i64,
}

impl WaitsOnFields {
    pub(crate) fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The fields given, as the object [`car::merge_waits_on`] overlays —
    /// or the refusal, naming the flag. A blank `on` or `seen` is
    /// refused (a blank `on` declares nothing, and a blank `seen` is an
    /// observer that never runs), and so is a `seen` check the recording
    /// door would refuse to run: a check that never runs is a wait
    /// nothing can ever contradict, which is the silence this field
    /// exists to end. An owner is `world` or an actor's id — ONE token,
    /// because the reader takes any other string as the actor it names,
    /// and prose there would be a wait on nobody. Patience is positive:
    /// the reader ignores a zero, so writing one would record a limit
    /// that is not one.
    pub(crate) fn update(&self) -> Result<Value> {
        if self.is_empty() {
            bail!(
                "nothing to declare: give --on, --seen, --owner, --max-wait-hours, --next-check-at \
                 or --event-closes (or --clear to remove the declaration)"
            );
        }
        let blank = |flag: &str, v: &Option<String>| -> Result<Option<String>> {
            match v.as_deref().map(str::trim) {
                Some("") => bail!("{flag} is empty — leave it out, or give it the text"),
                other => Ok(other.map(str::to_string)),
            }
        };
        if self.on.as_deref().is_some_and(|o| o.trim().is_empty()) {
            bail!("--on names nothing: say which event or actor the proof waits on");
        }
        let on = blank("--on", &self.on)?;
        let seen = blank("--seen", &self.seen)?;
        let owner = blank("--owner", &self.owner)?;
        let next_check_at = blank("--next-check-at", &self.next_check_at)?;
        if let Some(at) = next_check_at.as_deref() {
            chrono::DateTime::parse_from_rfc3339(at)
                .map_err(|_| anyhow::anyhow!("--next-check-at must be an RFC3339 time"))?;
        }
        if let Some(s) = seen.as_deref()
            && let Some(r) = crate::prove::admit(s, true).refusal
        {
            bail!("--seen is refused under the rules the forge runs it by — {r}");
        }
        // The recording door admits a car's text without the queue rule,
        // because a LANDED probe cannot be re-parked — so a `seen` check
        // that reads the caller's own queue passed here while the forge
        // runs it as nobody (backlog 5c7ff14f, N2). This is the door
        // where it is written and rewording is free, as `--park-probe`
        // is for the probe.
        if let Some(s) = seen.as_deref()
            && let Some(marker) = boss_jobs::probe::reads_the_callers_own_queue(s)
        {
            bail!(
                "--seen reads `{marker}` — the queue of whoever runs it, and the forge runs a \
                 seen check with NO actor (a `boss` read goes out as {unidentified}), so its \
                 answer depends on who runs it, not on the event.\n\n{evidence}\n\n\
                 The rule is boss_jobs::probe::reads_the_callers_own_queue (`{rule}`).",
                unidentified = crate::identity::UNIDENTIFIED,
                evidence = boss_jobs::probe::CALLERS_OWN_QUEUE_EVIDENCE,
                rule = boss_jobs::probe::CALLERS_OWN_QUEUE_RULE,
            );
        }
        if let Some(o) = owner.as_deref()
            && o.contains(char::is_whitespace)
        {
            bail!(
                "--owner '{o}' is not an id: it is `world` for an event nobody here can \
                 cause, or the one-word id of the actor whose act it is — the shed \
                 reads it as that actor, so prose there is a wait on nobody"
            );
        }
        if let Some(window) = &self.clean_window {
            let begin = chrono::DateTime::parse_from_rfc3339(&window.begin_at)
                .map_err(|_| anyhow::anyhow!("clean-window begin_at must be an RFC3339 time"))?;
            if window.duration_seconds <= 0
                || chrono::Duration::try_seconds(window.duration_seconds)
                    .and_then(|duration| begin.checked_add_signed(duration))
                    .is_none()
            {
                bail!("clean-window duration_seconds must give a positive, representable deadline");
            }
        }
        if self.max_wait_hours == Some(0) {
            bail!("--max-wait-hours 0 is no patience at all: give a positive number of hours");
        }
        // A blank `closes` keys the car to no close at all while reading
        // as declared, so it is refused rather than written. A blank
        // `title` is refused through `blank` like every other flag: it was
        // dropped in silence, leaving a declaration every close of that
        // kind fires (backlog 7838df7d, review 4890fdfd N1).
        let event = match &self.event {
            None => None,
            Some(e) if e.closes.trim().is_empty() => bail!(
                "--event-closes is empty: name the kind of packet whose close the probe waits \
                 on (gate-run, ops-request, ...)"
            ),
            Some(e) => {
                let title = blank("--event-title", &e.title)?;
                Some(car::waits_on_event_value(e.closes.trim(), title.as_deref()))
            }
        };
        let mut m = serde_json::Map::new();
        let mut put = |k: &str, v: Option<Value>| {
            if let Some(v) = v {
                m.insert(k.to_string(), v);
            }
        };
        put("on", on.map(Value::from));
        put("seen", seen.map(Value::from));
        put(car::WAITS_ON_OWNER, owner.map(Value::from));
        put("next_check_at", next_check_at.map(Value::from));
        put(
            "clean_window",
            self.clean_window
                .as_ref()
                .map(serde_json::to_value)
                .transpose()?,
        );
        put(
            car::WAITS_ON_MAX_WAIT_HOURS,
            self.max_wait_hours.map(Value::from),
        );
        put(car::WAITS_ON_EVENT, event);
        Ok(Value::Object(m))
    }
}

/// The PATCH body, or the refusal — pure, so the rules are testable.
/// `recorded` is the car's own `waits_on`; the given fields are merged
/// into it, and a result naming no `on` is refused.
pub(crate) fn waits_on_body(
    recorded: Option<&Value>,
    fields: &WaitsOnFields,
    clear: bool,
) -> Result<Value> {
    if clear {
        return Ok(serde_json::json!({ (car::WAITS_ON): Value::Null }));
    }
    let merged = car::merge_waits_on(recorded, &fields.update()?).ok_or_else(|| {
        anyhow::anyhow!(
            "--on names nothing, and the car declares no event to attach these to: say \
             which event or actor the proof waits on"
        )
    })?;
    Ok(serde_json::json!({ (car::WAITS_ON): merged }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One car in the jobs API, its step metadata written only as judged.
    struct OneCar(std::sync::Mutex<Value>, std::sync::Mutex<Vec<String>>);

    #[async_trait::async_trait]
    impl crate::car_retire::Door for OneCar {
        async fn send(
            &self,
            method: reqwest::Method,
            path: &str,
            body: Option<Value>,
        ) -> Result<Option<Value>> {
            if method == reqwest::Method::GET {
                let car = self.0.lock().unwrap().clone();
                return Ok(Some(if path.starts_with("/api/jobs?") {
                    json!({"data": [car], "total": 1})
                } else {
                    car
                }));
            }
            let said = format!("{method} {path} {}", body.unwrap_or_default());
            self.1.lock().unwrap().push(said);
            Ok(None)
        }

        async fn send_expecting(
            &self,
            method: reqwest::Method,
            path: &str,
            body: Option<Value>,
            expect: &serde_json::Map<String, Value>,
        ) -> Result<Option<Value>> {
            assert_eq!(method, reqwest::Method::PATCH);
            let id = path.split('/').nth(5).unwrap();
            let mut car = self.0.lock().unwrap();
            let steps = car["steps"].as_array_mut().unwrap();
            let step = steps.iter_mut().find(|s| s["id"] == id).unwrap();
            for (key, read) in expect {
                assert_eq!(&step["metadata"][key.as_str()], read, "{key}");
            }
            for (key, value) in body.unwrap().as_object().unwrap() {
                step["metadata"][key] = value.clone();
            }
            Ok(None)
        }
    }

    /// A CAR AT THE TESTING STATION IS TESTED THERE (backlog 4d416279):
    /// the launch stamps its frame's `test` step, not the car's own
    /// `gate` step, and the gate-run's edge leads to the frame. A car with
    /// no open frame is launched on its `gate` step as before.
    #[tokio::test]
    async fn a_launch_takes_the_test_step_of_a_car_at_the_testing_station() {
        let step = |id: &str, slug: &str, status: &str| {
            json!({"id": id, "spec_slug": slug, "status": status,
                   "metadata": {"fulfilled_by": "gate-run"}})
        };
        let head = "c90876d34a8d0f1e";
        for (status, held, waits) in [("ready", "t", "g"), ("completed", "g", "t")] {
            let door = OneCar(
                json!({"id": "car", "kind": "ship-a-change", "status": "open",
                       "metadata": {"branch": "feat/tested"},
                       "steps": [step("b", "build", "completed"), step("g", "gate", "ready"),
                                 step("t", "test", status)]})
                .into(),
                Default::default(),
            );
            let now = chrono::Utc::now();
            let moved = into_gate(&door, "feat/tested", "run", head, "t", None, None, now)
                .await
                .unwrap();
            assert_eq!(moved.as_deref(), Some("car"));
            let car = door.0.lock().unwrap().clone();
            let stamped = |id: &str| {
                let steps = car["steps"].as_array().unwrap();
                let step = steps.iter().find(|s| s["id"] == id).unwrap();
                step["metadata"].get(car::GATE_RUN).cloned()
            };
            assert_eq!(stamped(held), Some(json!("run")), "{status}");
            assert_eq!(stamped(waits), None, "{status}");

            assert!(fulfils_from_read_back(&door, "car", "run").await.unwrap());
            let writes = door.1.lock().unwrap();
            let edge = writes.last().unwrap();
            assert!(edge.starts_with("PATCH /api/jobs/run/metadata "), "{edge}");
            assert!(edge.contains(&format!("\"step\":\"{held}\"")), "{edge}");
            assert_eq!(edge.contains("answers"), held == "t", "{edge}");
        }
    }

    /// NO GATE STARTS BEFORE THE INTAKE ENDS (79a93644, 631e65d8). `boss
    /// gate` refuses on the cars it read, and a launch that got past that
    /// read writes nothing: it never falls back to the car's own `gate`
    /// step, which is ready here to be taken.
    #[tokio::test]
    async fn a_car_whose_testing_intake_is_unfinished_is_not_launched() {
        let car = |test: &str, refused: &str| {
            json!({"id": "car", "kind": "ship-a-change", "status": "open",
            "metadata": {"branch": "feat/tested"},
            "steps": [
                {"id": "b", "spec_slug": "build", "status": "completed", "sort_order": 1},
                {"id": "g", "spec_slug": "gate", "status": "ready", "sort_order": 2},
                {"id": "t", "spec_slug": "test", "status": test, "sort_order": 9,
                 "metadata": {"fulfilled_by": "gate-run"}},
                {"id": "r", "spec_slug": "refused", "status": refused, "sort_order": 14},
            ]})
        };
        for (test, refused) in [("pending", "pending"), ("skipped", "ready")] {
            let waiting = car(test, refused);
            let why = intake_refusal(std::slice::from_ref(&waiting), "feat/tested")
                .expect("the gate is refused");
            assert!(why.contains("Testing station"), "{why}");
            assert_eq!(
                intake_refusal(std::slice::from_ref(&waiting), "feat/other"),
                None
            );
            let door = OneCar(waiting.clone().into(), Default::default());
            let now = chrono::Utc::now();
            let moved = into_gate(
                &door,
                "feat/tested",
                "run",
                "c90876d3",
                "t",
                None,
                None,
                now,
            );
            let why = moved.await.expect_err("nothing is launched").to_string();
            assert!(why.contains("no gate starts for it"), "{why}");
            assert_eq!(*door.0.lock().unwrap(), waiting, "{test}: nothing stamped");
            assert!(door.1.lock().unwrap().is_empty(), "{test}: nothing written");
        }
        for (test, refused) in [("ready", "pending"), ("skipped", "completed")] {
            assert_eq!(intake_refusal(&[car(test, refused)], "feat/tested"), None);
        }
    }

    /// A CAR MARKED FOR ENGINEERING'S LINE IS NOT GATED ON ITS OWN STEP
    /// (backlog 4d416279). Its frame stands and its intake has not begun,
    /// or it has not been handed over: refused at the verb, and a launch
    /// that got past it writes nothing on the car's ready `gate`.
    #[tokio::test]
    async fn a_car_marked_for_the_line_is_not_gated_on_its_own_step() {
        let car = |line: &str, mark: Option<&str>| {
            json!({"id": "car", "kind": "ship-a-change", "status": "open",
            "metadata": {"branch": "feat/marked", "station_line": mark},
            "steps": [
                {"id": "b", "spec_slug": "build", "status": "completed", "sort_order": 1},
                {"id": "g", "spec_slug": "gate", "status": "ready", "sort_order": 2},
                {"id": "l", "spec_slug": "line", "status": line, "sort_order": 3},
            ]})
        };
        for line in ["pending", "ready", "active"] {
            let marked = car(line, Some("true"));
            assert!(intake_refusal(std::slice::from_ref(&marked), "feat/marked").is_some());
            let door = OneCar(marked.clone().into(), Default::default());
            let now = chrono::Utc::now();
            let moved = into_gate(
                &door,
                "feat/marked",
                "run",
                "c90876d3",
                "t",
                None,
                None,
                now,
            );
            let why = moved.await.expect_err("nothing is launched").to_string();
            assert!(why.contains("Engineering's line"), "{why}");
            assert!(door.1.lock().unwrap().is_empty(), "{line}: nothing written");
        }
        assert_eq!(intake_refusal(&[car("pending", None)], "feat/marked"), None);
    }

    /// A CAR AT ITS `test` STEP IS NOT GATED BARE (review cacf4b3c F1):
    /// marked for the line or not, its green would be refused for the
    /// intent it did not bring. Every other branch is gated bare as before.
    #[test]
    fn a_car_waiting_to_be_tested_is_not_gated_without_park_intent() {
        let car = |kind: &str, test: &str, mark: Option<&str>| {
            json!({"id": "car", "kind": kind, "status": "open",
            "metadata": {"branch": "feat/tested", "station_line": mark},
            "steps": [
                {"id": "g", "spec_slug": "gate", "status": "ready", "sort_order": 2},
                {"id": "l", "spec_slug": "line", "status": "active", "sort_order": 3},
                {"id": "t", "spec_slug": "test", "status": test, "sort_order": 9,
                 "metadata": {"fulfilled_by": "gate-run"}},
            ]})
        };
        for mark in [Some("true"), None] {
            for test in ["ready", "active"] {
                let waiting = [car("ship-a-change", test, mark)];
                let why = bare_test_refusal(&waiting, "feat/tested").expect("refused");
                assert!(why.contains("--park-file"), "{why}");
                assert_eq!(intake_refusal(&waiting, "feat/tested"), None);
                assert_eq!(bare_test_refusal(&waiting, "feat/other"), None);
            }
            let tested = [car("ship-a-change", "completed", mark)];
            assert_eq!(bare_test_refusal(&tested, "feat/tested"), None);
        }
        let no_car = [car("backlog-item", "ready", None)];
        assert_eq!(bare_test_refusal(&no_car, "feat/tested"), None);
        assert_eq!(bare_test_refusal(&[], "feat/tested"), None);
    }

    /// The refusal is given before the launch writes anything: ahead of
    /// the reused packet's stamp and of the submission.
    #[test]
    fn the_gate_verb_refuses_an_unfinished_intake_before_its_first_write() {
        let src = include_str!("gate.rs");
        let at = |text: &str| src.find(text).unwrap_or_else(|| panic!("{text}"));
        let refused = at("crate::car::intake_refusal(&open_cars, branch)");
        assert!(at("let open_cars = all_open_cars(&http).await?;") < refused);
        let bare = at("unstated_test_refusal(&park, &open_cars, branch)");
        assert!(refused < bare && bare < at("Some(launching_patch(at))"));
        assert!(bare < at("reservation::capability(&http).await?"));
        assert!(refused < at("Some(launching_patch(at))"));
        assert!(refused < at("let receipt = reservation::submit(&http, &intent"));
    }

    #[test]
    fn a_padded_no_item_reason_survives_its_own_green_and_regate() {
        let packet = "88147400-0000-4000-8000-000000000001";
        let branch = "fix/padded-itemless-answer";
        let intent = BuildIntent::from_bytes(
            &serde_json::to_vec(&json!({
                "summary":"Source", "excludes":"Runtime", "item":{"no_item":"Standalone"}
            }))
            .unwrap(),
        )
        .unwrap();
        for reason in [" Standalone ", "\tStandalone\n"] {
            let mut car = json!({"id":"88147400-0000-4000-8000-000000000002",
                "kind":"ship-a-change","status":"open",
                "metadata":{"branch":branch,"no_item_reason":"Standalone",
                    (BUILD_INTENT_KEY):intent.record(packet)},
                "steps":[{"spec_slug":"build","status":"active"},
                    {"spec_slug":"gate","status":"pending"}]});
            let park = crate::gate::ParkIntent {
                no_item: Some(reason.into()),
                summary: Some("Source".into()),
                ..Default::default()
            };
            park.require_build_answer(std::slice::from_ref(&car), branch)
                .unwrap();
            // The actual green writer preserves park_no_item verbatim.
            let provenance = boss_jobs::car::item_provenance(None, park.no_item.as_deref());
            car["metadata"].as_object_mut().unwrap().extend(provenance);
            assert_eq!(car["metadata"]["no_item_reason"], reason);
            let regate = park.require_build_answer(std::slice::from_ref(&car), branch);
            let adoption = check_adoption_answer(&car, None);
            assert!(
                regate.is_ok() && adoption.is_ok(),
                "re-gate: {regate:?}; repair adoption: {adoption:?}"
            );
            check_adoption_answer(&car, Some(&intent.item)).unwrap();
            assert!(
                check_adoption_answer(
                    &car,
                    Some(&ItemAnswer {
                        no_item: Some("A different change".into()),
                        ..Default::default()
                    })
                )
                .is_err(),
                "a genuinely different reason still refuses"
            );
        }
    }

    #[test]
    fn explicit_answer_refusals_name_the_car_and_competing_answers() {
        let packet = "88147400-0000-4000-8000-000000000001";
        let id = "88147400-0000-4000-8000-000000000002";
        let other = "88147400-0000-4000-8000-000000000003";
        let intent = BuildIntent {
            summary: "Source".into(),
            excludes: "Runtime".into(),
            item: ItemAnswer {
                partial_item: Some(packet.into()),
                ..Default::default()
            },
        };
        let car = json!({"id":id,"metadata":{"partial_item":packet,
            (BUILD_INTENT_KEY):intent.record(packet)}});
        let whole = ItemAnswer {
            backlog_item: Some(packet.into()),
            ..Default::default()
        };
        for result in [
            require_build_answer(&car, &whole),
            check_adoption_answer(&car, Some(&whole)),
        ] {
            let error = result.unwrap_err().to_string();
            for value in [id, packet, "partial_item", "backlog_item"] {
                assert!(error.contains(value), "missing {value}: {error}");
            }
        }
        let error = check_build_origin(&car, other).unwrap_err().to_string();
        for value in [id, packet, other] {
            assert!(error.contains(value), "missing {value}: {error}");
        }
    }

    #[test]
    fn a_landed_car_does_not_constrain_a_reused_branch_answer() {
        let packet = "88147400-0000-4000-8000-000000000001";
        let branch = "fix/reused-explicit-branch";
        let intent = BuildIntent {
            summary: "Source".into(),
            excludes: "Runtime".into(),
            item: ItemAnswer {
                backlog_item: Some(packet.into()),
                ..Default::default()
            },
        };
        let mut car = json!({"id":"88147400-0000-4000-8000-000000000002",
            "kind":"ship-a-change","status":"open",
            "metadata":{"branch":branch,"backlog_item":packet,"merged":"true",
                (BUILD_INTENT_KEY):intent.record(packet)},
            "steps":[{"spec_slug":"build","status":"completed"},
                {"spec_slug":"gate","status":"completed"},
                {"spec_slug":"proven","status":"ready"}]});
        let park = crate::gate::ParkIntent {
            summary: Some("A new piece".into()),
            partial_item: Some(packet.into()),
            ..Default::default()
        };
        assert!(boss_jobs::car::is_landed(&car));
        park.require_build_answer(std::slice::from_ref(&car), branch)
            .expect("a landed predecessor is not this new build's declaration");
        car["metadata"].as_object_mut().unwrap().remove("merged");
        assert!(
            park.require_build_answer(&[car], branch).is_err(),
            "an unlanded declaration still constrains its live change"
        );
    }

    #[test]
    fn explicit_build_intent_errors_name_json_keys_not_car_open_flags() {
        let item = "88147400-0000-4000-8000-000000000001";
        for body in [
            json!({"summary":"", "excludes":"Boundary", "item":{"partial_item":item}}),
            json!({"summary":"Scope", "excludes":"", "item":{"partial_item":item}}),
            json!({"summary":"Scope", "excludes":"Boundary", "item":{}}),
            json!({"summary":"Scope", "excludes":"Boundary", "item":{"partial_item":item,"backlog_item":item}}),
        ] {
            let error = BuildIntent::from_bytes(&serde_json::to_vec(&body).unwrap())
                .unwrap_err()
                .to_string();
            assert!(error.contains("--car-file JSON"), "{error}");
            for unsupported in [
                "--backlog-item",
                "--partial-item",
                "--no-item",
                "--summary",
                "--excludes",
            ] {
                assert!(!error.contains(unsupported), "{error}");
            }
        }
    }

    #[test]
    fn explicit_gate_checks_every_matching_branch_record_and_normalizes_itemless_reason() {
        let item = "88147400-0000-4000-8000-000000000001";
        let branch = "fix/explicit-build";
        let partial = BuildIntent {
            summary: "Source".into(),
            excludes: "Runtime".into(),
            item: ItemAnswer {
                partial_item: Some(item.into()),
                ..Default::default()
            },
        };
        let mut whole = partial.clone();
        whole.item = ItemAnswer {
            backlog_item: Some(item.into()),
            ..Default::default()
        };
        let first = json!({"id":"first","kind":"ship-a-change","status":"open",
            "metadata":{"branch":branch,"partial_item":item,(BUILD_INTENT_KEY):partial.record(item)},
            "steps":[{"spec_slug":"build","status":"active"},{"spec_slug":"gate","status":"pending"}]});
        let other = json!({"id":"other","kind":"ship-a-change","status":"open",
            "metadata":{"branch":branch,"backlog_item":item,(BUILD_INTENT_KEY):whole.record(item)},
            "steps":[{"spec_slug":"build","status":"active"},{"spec_slug":"gate","status":"pending"}]});
        let park = crate::gate::ParkIntent {
            partial_item: Some(item.into()),
            summary: Some("Source".into()),
            ..Default::default()
        };
        park.require_build_answer(std::slice::from_ref(&first), branch)
            .unwrap();
        assert!(
            park.require_build_answer(&[first.clone(), other.clone()], branch)
                .is_err()
        );
        assert!(park.require_build_answer(&[other, first], branch).is_err());
        let no_item = BuildIntent {
            summary: "Source".into(),
            excludes: "Runtime".into(),
            item: ItemAnswer {
                no_item: Some("Standalone".into()),
                ..Default::default()
            },
        };
        let car = json!({"kind":"ship-a-change","status":"open","metadata":{
            "branch":branch,"no_item_reason":"Standalone",(BUILD_INTENT_KEY):no_item.record(item)},
            "steps":[{"spec_slug":"build","status":"active"},{"spec_slug":"gate","status":"pending"}]});
        let park = crate::gate::ParkIntent {
            no_item: Some(" Standalone ".into()),
            summary: Some("Source".into()),
            ..Default::default()
        };
        park.require_build_answer(&[car], branch).unwrap();
    }

    #[test]
    fn explicit_build_intent_keeps_partial_whole_and_no_item_distinct() {
        let item = "88147400-0000-4000-8000-000000000001";
        for answer in [
            json!({"partial_item": item}),
            json!({"backlog_item": item}),
            json!({"no_item": "A source-only diagnostic"}),
        ] {
            let bytes = serde_json::to_vec(&json!({"summary": "A bounded change",
                "excludes": "No runtime activation", "item": answer}))
            .unwrap();
            let intent = BuildIntent::from_bytes(&bytes).unwrap();
            intent.for_packet(item).unwrap();
            assert_eq!(serde_json::to_value(&intent.item).unwrap(), answer);
        }
        assert!(BuildIntent::from_bytes(&vec![b' '; BUILD_INTENT_MAX_BYTES + 1]).is_err());
        for bad in [
            json!({}),
            json!({"partial_item": item, "backlog_item": item}),
            json!({"partial_item": " "}),
            json!({"partial_item": item, "unexpected": true}),
        ] {
            let bytes = serde_json::to_vec(&json!({"summary": "Bounded",
                "excludes": "No activation", "item": bad}))
            .unwrap();
            assert!(BuildIntent::from_bytes(&bytes).is_err());
        }
        let wrong = BuildIntent::from_bytes(
            &serde_json::to_vec(&json!({
                "summary": "Bounded", "excludes": "No activation", "item": {"partial_item": item}
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(
            wrong
                .for_packet("88147400-0000-4000-8000-000000000002")
                .is_err()
        );
    }

    #[test]
    fn an_explicit_partial_build_cannot_be_adopted_or_gated_as_whole() {
        let item = "88147400-0000-4000-8000-000000000001";
        let intent = BuildIntent::from_bytes(
            &serde_json::to_vec(&json!({
                "summary": "A prerequisite", "excludes": "The parent acceptance remains owed",
                "item": {"partial_item": item}
            }))
            .unwrap(),
        )
        .unwrap();
        let car =
            json!({"metadata": {"partial_item": item, (BUILD_INTENT_KEY): intent.record(item)}});
        let partial = ItemAnswer {
            partial_item: Some(item.into()),
            ..Default::default()
        };
        let whole = ItemAnswer {
            backlog_item: Some(item.into()),
            ..Default::default()
        };
        require_build_answer(&car, &partial).unwrap();
        assert!(require_build_answer(&car, &whole).is_err());
        let mut contradictory = car.clone();
        contradictory["metadata"]["backlog_item"] = json!(item);
        assert!(require_build_answer(&contradictory, &partial).is_err());
        // Legacy cars with no explicit record retain their existing gate semantics.
        require_build_answer(&json!({"metadata": {"backlog_item": item}}), &whole).unwrap();
    }
    use serde_json::json;

    /// THE DECLARATION IS WRITTEN IN THE SHAPE THE SHED READS
    /// (b461341d): whatever the verb PATCHes, `boss_jobs::car::waits_on`
    /// reads back; a blank `on` is refused; `--clear` deletes the key
    /// (the metadata door deletes a null).
    #[test]
    fn a_waits_on_body_reads_back_as_the_declaration_the_shed_reads() {
        let body =
            waits_on_body(None, &given(Some(" a red crawl "), Some("exit 0")), false).unwrap();
        assert_eq!(
            car::waits_on(&body),
            Some(car::WaitsOn {
                on: "a red crawl".into(),
                seen: Some("exit 0".into())
            })
        );
        let body = waits_on_body(None, &given(Some("an operator publish"), None), false).unwrap();
        assert_eq!(car::waits_on(&body).unwrap().seen, None);
        assert!(waits_on_body(None, &given(Some("  "), None), false).is_err());
        assert!(waits_on_body(None, &given(None, None), false).is_err());
        assert_eq!(
            waits_on_body(None, &given(None, None), true).unwrap(),
            json!({"waits_on": null})
        );
    }

    /// THE EVENT A PROBE WAITS ON IS DECLARABLE (backlog 9e9db2ea). A
    /// park file's `[waits_on.event]` table, or `boss car waits-on
    /// --event-closes`, writes `waits_on.event` in the one shape
    /// `boss_jobs::car::wait_event` reads — the shape the dispatcher's
    /// declared-close rule matches a close against. Until then only a hand
    /// metadata PATCH could write it, and no landed car carried one. A
    /// blank `closes` is refused: an empty event would key the car to no
    /// close at all while reading as declared.
    #[test]
    fn a_declared_event_is_written_in_the_shape_the_dispatcher_matches() {
        let fields: WaitsOnFields = toml::from_str(
            "on = 'a full gate closing after the converge'\nseen = 'true'\n\
             [event]\ncloses = 'gate-run'\ntitle = 'gate main'\n",
        )
        .unwrap();
        let body = waits_on_body(None, &fields, false).unwrap();
        assert_eq!(
            car::wait_event(&body),
            Some(car::WaitEvent {
                closes: "gate-run".into(),
                title: Some("gate main".into())
            })
        );
        let bare = WaitsOnFields {
            event: Some(WaitEventFields {
                closes: " ".into(),
                title: None,
            }),
            ..given(Some("x"), Some("true"))
        };
        let err = waits_on_body(None, &bare, false).unwrap_err();
        assert!(err.to_string().contains("closes"), "{err}");
        // A blank title is refused like every other blank flag (backlog
        // 7838df7d, review 4890fdfd N1): dropped in silence, it left a
        // declaration that every close of that kind fires.
        let blank_title = WaitsOnFields {
            event: Some(WaitEventFields {
                closes: "gate-run".into(),
                title: Some("  ".into()),
            }),
            ..given(Some("x"), Some("true"))
        };
        let err = waits_on_body(None, &blank_title, false).unwrap_err();
        assert!(err.to_string().contains("--event-title"), "{err}");
    }

    /// The fields a test hands the verb: `on` and `seen` as given.
    fn given(on: Option<&str>, seen: Option<&str>) -> WaitsOnFields {
        WaitsOnFields {
            on: on.map(str::to_string),
            seen: seen.map(str::to_string),
            ..WaitsOnFields::default()
        }
    }

    /// A `seen` check the recording door would refuse is refused HERE,
    /// at the operator's terminal, rather than silently never running.
    #[test]
    fn a_seen_check_the_forge_would_refuse_is_refused_at_the_verb() {
        // An unidentified read of the jobs API's own port: the forge's
        // door refuses it, because it answers a narrowed world.
        let refused = "curl -s \"$BOSS_JOBS_URL/api/jobs?kind=x\" | grep -q x";
        let err = waits_on_body(None, &given(Some("x"), Some(refused)), false).unwrap_err();
        assert!(err.to_string().contains("--seen is refused"), "{err}");
        assert!(waits_on_body(None, &given(Some("x"), Some("true")), false).is_ok());
    }

    /// A `seen` CHECK RUNS AS NOBODY TOO (backlog 5c7ff14f, N2). The
    /// forge runs it beside the car's probe, with no actor, so one that
    /// greps the caller's own queue rehearses as its author and answers
    /// as nobody. The recording door admits a car's text without the
    /// queue rule (a landed probe cannot be re-parked), so the rule is
    /// asked HERE, where the check is written and rewording is free.
    #[test]
    fn a_seen_check_that_reads_the_callers_own_queue_is_refused_at_the_verb() {
        let mine = "boss orient | grep -A3 'MY WORK' | grep -c ready";
        let err = waits_on_body(None, &given(Some("x"), Some(mine)), false).unwrap_err();
        let err = err.to_string();
        assert!(err.contains("--seen"), "{err}");
        assert!(err.contains("MY WORK"), "{err}");
        assert!(
            err.contains(boss_jobs::probe::CALLERS_OWN_QUEUE_RULE),
            "{err}"
        );
        let every_reader = "boss-sor-read /api/jobs/x | jq -r '.status' | grep -qx closed";
        assert!(waits_on_body(None, &given(Some("x"), Some(every_reader)), false).is_ok());
    }

    /// THE VERB MERGES (backlog e9b164a1 piece 3). It used to PATCH the
    /// whole object, so re-stating `on` and `seen` dropped the `owner` an
    /// operator had added by hand — and a wait without an owner reads as
    /// ours. Now each flag given replaces its field and nothing else is
    /// touched, so `--owner` alone can be added to a car that already
    /// declares its `on`.
    #[test]
    fn the_verb_merges_into_the_declaration_the_car_carries() {
        let recorded =
            json!({"on": "a release", "seen": "true", "owner": "emp-david", "max_wait_hours": 48});
        let fields = given(Some("a tagged release"), Some("exit 0"));
        let body = waits_on_body(Some(&recorded), &fields, false).unwrap();
        assert_eq!(body["waits_on"]["owner"], "emp-david");
        assert_eq!(body["waits_on"]["max_wait_hours"], 48);
        assert_eq!(body["waits_on"]["on"], "a tagged release");

        let owner_only = WaitsOnFields {
            owner: Some("world".into()),
            max_wait_hours: Some(336),
            ..WaitsOnFields::default()
        };
        let seeded = car::waits_on_value("a Stripe charge", Some("true"));
        let body = waits_on_body(Some(&seeded), &owner_only, false).unwrap();
        assert_eq!(car::wait_owner(&body), Some(car::WaitOwner::World));
        assert_eq!(body["waits_on"][car::WAITS_ON_MAX_WAIT_HOURS], 336);
        assert_eq!(car::waits_on(&body).unwrap().seen.as_deref(), Some("true"));
        // An owner with nothing to attach it to declares nothing.
        let err = waits_on_body(None, &owner_only, false).unwrap_err();
        assert!(err.to_string().contains("--on"), "{err}");
    }

    /// AN OWNER IS AN ID, AND PATIENCE IS POSITIVE. The reader takes any
    /// non-blank owner other than `world` as the actor it names, so prose
    /// ("David opens it") written there would be a wait on an actor who
    /// does not exist; and a zero patience is no declaration at all.
    #[test]
    fn an_owner_is_one_token_and_a_max_wait_is_positive() {
        let with = |owner: &str, max: Option<u32>| WaitsOnFields {
            on: Some("x".into()),
            owner: Some(owner.into()),
            max_wait_hours: max,
            ..WaitsOnFields::default()
        };
        assert!(waits_on_body(None, &with("emp-david", Some(1)), false).is_ok());
        let err = waits_on_body(None, &with("David opens it", None), false).unwrap_err();
        assert!(err.to_string().contains("--owner"), "{err}");
        assert!(waits_on_body(None, &with("  ", None), false).is_err());
        let err = waits_on_body(None, &with("world", Some(0)), false).unwrap_err();
        assert!(err.to_string().contains("--max-wait-hours"), "{err}");
    }

    #[test]
    fn a_parked_clean_window_keeps_its_beginning_and_positive_duration() {
        let fields: WaitsOnFields = serde_json::from_value(json!({"clean_window": {
            "begin_at": "2026-10-15T01:00:00Z", "duration_seconds": 14400
        }}))
        .expect("park declarations must carry clean-window data");
        let body = waits_on_body(
            Some(&json!({"on": "the clean window", "owner": "world", "seen": "false"})),
            &fields,
            false,
        )
        .unwrap();
        assert_eq!(body["waits_on"]["clean_window"]["duration_seconds"], 14400);
        for window in [
            json!({"begin_at": "after lunch", "duration_seconds": 10}),
            json!({"begin_at": "2026-10-15T01:00:00Z", "duration_seconds": 0}),
        ] {
            let fields: WaitsOnFields =
                serde_json::from_value(json!({"clean_window": window})).unwrap();
            assert!(fields.update().is_err());
        }
    }

    #[test]
    fn a_next_observation_is_recorded_as_a_typed_time_without_replacing_the_wait() {
        let fields: WaitsOnFields = serde_json::from_value(json!({
            "next_check_at": "2026-10-15T01:00:00Z"
        }))
        .expect("the supported declaration door must carry a next check");
        let body = waits_on_body(
            Some(&json!({"on": "the ordinary batch", "owner": "world", "seen": "false"})),
            &fields,
            false,
        )
        .unwrap();
        assert_eq!(body["waits_on"]["next_check_at"], "2026-10-15T01:00:00Z");
        assert_eq!(body["waits_on"]["owner"], "world");
        assert_eq!(body["waits_on"]["seen"], "false");
        let invalid: WaitsOnFields =
            serde_json::from_value(json!({"next_check_at": "after lunch"})).unwrap();
        assert!(invalid.update().is_err());
    }

    const BRANCH: &str = "feat/a-car-opens-when-the-build-starts";

    fn at(s: &str) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339(s).unwrap().into()
    }

    /// The three answers, each on its own — the shape the CLI hands in.
    fn closes(id: &str) -> ItemAnswer {
        ItemAnswer {
            backlog_item: Some(id.into()),
            ..Default::default()
        }
    }
    fn partial(id: &str) -> ItemAnswer {
        ItemAnswer {
            partial_item: Some(id.into()),
            ..Default::default()
        }
    }
    fn no_item(reason: &str) -> ItemAnswer {
        ItemAnswer {
            no_item: Some(reason.into()),
            ..Default::default()
        }
    }
    /// The scope every open carries — what makes an open's intent never
    /// empty, which is why the gate's refusal runs on it.
    const SUMMARY: &str = "A car states its item at build start";
    const EXCLUDES: &str = "Not the gate's own refusal, which is reused";
    fn check(a: &ItemAnswer) -> Result<()> {
        a.check(SUMMARY, EXCLUDES)
    }

    /// A car as this verb leaves it: scope declared, build claimed, gate
    /// and review still ahead.
    fn building(id: &str, branch: &str) -> Value {
        json!({
            "id": id,
            "kind": "ship-a-change",
            "status": "open",
            "metadata": {"branch": branch},
            "steps": [
                {"id": "s-scope", "spec_slug": "scope", "title": car::SCOPE,
                 "status": "completed"},
                {"id": "s-build", "spec_slug": "build", "title": BUILD, "status": "active"},
                {"id": "s-gate", "spec_slug": "gate", "title": car::GATE, "status": "pending"},
                {"id": "s-review", "spec_slug": "review", "title": car::REVIEW,
                 "status": "pending"},
            ],
        })
    }

    /// A car at the dock: gated, waiting for a train.
    fn parked(id: &str, branch: &str) -> Value {
        let mut c = building(id, branch);
        c["steps"][2]["status"] = json!("completed");
        c["steps"][3]["status"] = json!("ready");
        c
    }

    /// EXACTLY ONE PACKET PER BRANCH, FROM THE FIRST MINUTE. A second
    /// `boss car open` on a branch that already has a live car names it
    /// and files nothing — the whole argument for this car is that a
    /// branch never has two.
    #[test]
    fn a_branch_that_already_has_a_live_car_gets_no_second_one() {
        for existing in [building("b1", BRANCH), parked("p1", BRANCH)] {
            let id = existing["id"].as_str().unwrap().to_string();
            match open_action(std::slice::from_ref(&existing), BRANCH) {
                OpenAction::Already(c) => assert_eq!(c["id"], id.as_str()),
                other => panic!("{id} is live; expected Already, got {other:?}"),
            }
        }
        // Aboard a train is live too: the build is over, and re-opening
        // would put a second packet on a branch in transit (02165b1d).
        let mut aboard = parked("a1", BRANCH);
        aboard["metadata"]["train"] = json!("train-9");
        match open_action(&[aboard], BRANCH) {
            OpenAction::Already(c) => assert_eq!(c["id"], "a1"),
            other => panic!("expected Already, got {other:?}"),
        }
    }

    /// A branch with no car files one — and another branch's car is not
    /// this branch's.
    #[test]
    fn a_branch_with_no_car_opens_one() {
        assert!(matches!(open_action(&[], BRANCH), OpenAction::File));
        assert!(matches!(
            open_action(&[building("b1", "feat/other")], BRANCH),
            OpenAction::File
        ));
        // Spent history is not a live car: a car past review, with no
        // train, has had its life.
        let mut spent = parked("s1", BRANCH);
        spent["steps"][3]["status"] = json!("completed");
        assert!(matches!(open_action(&[spent], BRANCH), OpenAction::File));
    }

    /// A BRANCH THAT ALREADY LANDED IS NOT A BUILD. Opening a car for
    /// content already on main files a packet for work nobody will do,
    /// and the same mistake at green cost a cancelled train and a car
    /// abandoned by hand (backlog 610537b2).
    #[test]
    fn a_landed_branch_is_refused() {
        let mut landed = parked("l1", BRANCH);
        landed["metadata"]["merged"] = json!("true");
        landed["metadata"]["merge_ref"] = json!("b641f3adcf47");
        match open_action(&[landed], BRANCH) {
            OpenAction::Refuse(why) => {
                assert!(why.contains("already"), "{why}");
                assert!(why.contains("l1"), "the refusal names the car: {why}");
            }
            other => panic!("expected Refuse, got {other:?}"),
        }
    }

    /// THE PACKET SAYS WHO, WHERE AND SINCE WHEN. That is the fact the
    /// middle third renders; without it a board has an absence to draw.
    #[test]
    fn the_opened_packet_records_the_actor_the_host_and_the_worktree() {
        let body = open_body(
            BRANCH,
            "A car opens when the build starts. And more.",
            &no_item("asked for in conversation"),
            "claude@algedonic.dev",
            "boss-dev-0",
            "/work/boss/.claude/worktrees/agent-a23",
            at("2026-09-10T18:00:00Z"),
            "emp-owner",
        );
        // The shared car body, unchanged: one definition of what a
        // ship-a-change packet is (CLAUDE.md §9a).
        assert_eq!(body["kind"], "ship-a-change");
        assert_eq!(body["metadata"]["branch"], BRANCH);
        assert_eq!(body["subject"]["id"], BRANCH);
        assert_eq!(
            body["title"], "A car opens when the build starts",
            "the title is the summary's first sentence, as it is at park"
        );
        // ...plus the build-start facts.
        assert_eq!(body["metadata"]["built_by"], "claude@algedonic.dev");
        assert_eq!(body["metadata"]["build_host"], "boss-dev-0");
        assert_eq!(
            body["metadata"]["build_worktree"],
            "/work/boss/.claude/worktrees/agent-a23"
        );
        assert_eq!(body["metadata"]["build_started_at"], "2026-09-10T18:00:00Z");
        assert!(body["metadata"].get("backlog_item").is_none());
    }

    /// The backlog edge rides from the first minute, not from green — so
    /// a reader of the item can see its build is under way.
    #[test]
    fn the_backlog_edge_is_carried_from_the_first_minute() {
        let body = open_body(
            BRANCH,
            "s",
            &closes("be025b44-2725-4db5-90d9-f16aba3844c6"),
            "claude@algedonic.dev",
            "",
            "",
            at("2026-09-10T18:00:00Z"),
            "emp-owner",
        );
        assert_eq!(
            body["metadata"]["backlog_item"],
            "be025b44-2725-4db5-90d9-f16aba3844c6"
        );
        // Unknown host/worktree are OMITTED, never nulled: the metadata
        // door deletes a null key.
        assert!(body["metadata"].get("build_host").is_none());
        assert!(body["metadata"].get("build_worktree").is_none());
    }

    /// A `train/` branch is the conductor's, not a build's. Opening a
    /// car for one would put a ship-a-change packet on a train branch,
    /// which the dock already has to filter out by prefix.
    #[test]
    fn a_train_branch_is_not_a_car() {
        let e = check_branch("train/2026-09-10-1800")
            .unwrap_err()
            .to_string();
        assert!(e.contains("train/"), "{e}");
        let e = check_branch("  ").unwrap_err().to_string();
        assert!(e.contains("branch"), "{e}");
        assert!(check_branch(BRANCH).is_ok());
    }

    /// A CAR WITH NO ITEM ANSWER IS REFUSED, AND THE REFUSAL NAMES ALL
    /// THREE — in THIS verb's flag spelling.
    ///
    /// The refusal itself is `boss gate`'s: one definition of which
    /// answers are legal and what the refusal says (CLAUDE.md §9a). What
    /// is adapted here is only the flag prefix, and this test is the pin
    /// on that adaptation — a reworded gate refusal that stopped naming
    /// the flags would red here rather than silently printing the wrong
    /// ones.
    #[test]
    fn an_open_with_no_item_answer_is_refused_naming_all_three() {
        let e = check(&ItemAnswer::default()).unwrap_err().to_string();
        for flag in ["--backlog-item", "--partial-item", "--no-item"] {
            assert!(e.contains(flag), "the refusal names {flag}: {e}");
        }
        assert!(
            !e.contains("--park-"),
            "this verb's flags have no `park` in them — the gate's spelling must not leak \
             into a refusal printed by `boss car open`: {e}"
        );
    }

    /// EVERY FLAG A REFUSAL NAMES IS ONE THIS VERB ACCEPTS — read from
    /// `boss car open`'s OWN clap definition, never a list typed here
    /// (CLAUDE.md §9a: prefer collapsing to one definition).
    ///
    /// WHY THE TEST ABOVE COULD NOT SEE THIS (backlog 19a2aca3). It
    /// asserts the presence of the three flags that DO exist plus the
    /// absence of one known-wrong prefix. Both stayed true when the gate
    /// gained `--park-design`: the shared refusal grew a FOURTH offer
    /// line, which the prefix rewrite rendered as `--design` — a flag
    /// this verb has never had. A test that checks presence-of-expected
    /// and absence-of-one-known-wrong cannot see a line naming something
    /// that does not exist. This one asks the opposite question, so the
    /// NEXT flag added at one door and not the other is covered without
    /// anyone remembering to come back here.
    #[test]
    fn a_refusal_names_only_flags_this_verb_accepts() {
        let accepted = accepted_long_flags();
        // The clap read must not answer emptily — an empty set would
        // make every assertion below vacuously true, which is how a
        // renamed subcommand would slip past silently.
        assert!(
            accepted.contains("--backlog-item"),
            "the clap read finds this verb's own flags: {accepted:?}"
        );
        let e = check(&ItemAnswer::default()).unwrap_err().to_string();
        for flag in flags_named(&e) {
            assert!(
                accepted.contains(&flag),
                "the refusal names {flag}, which `boss car open` does not accept \
                 (it accepts {accepted:?}): {e}"
            );
        }
    }

    /// AND THE DROP IS MECHANICAL — a shared refusal offering a flag
    /// this verb lacks loses that LINE and keeps everything else,
    /// including the prose around it. Written against a synthetic
    /// refusal because the live one is the instance under repair: when
    /// the gate next gains a flag, this still says what the rewriter
    /// does with it.
    #[test]
    fn the_rewriter_drops_an_offer_line_for_a_flag_this_verb_lacks() {
        let out = in_this_verbs_spelling(
            "pass exactly one of:\n  --park-backlog-item <id>    the closing edge\n  \
             --park-design <id>          a flag only the gate has\n\nMeasured 2026-09-10.",
        );
        assert!(out.contains("--backlog-item <id>"), "{out}");
        assert!(!out.contains("--design"), "{out}");
        assert!(!out.contains("a flag only the gate has"), "{out}");
        assert!(out.contains("Measured 2026-09-10."), "{out}");
        assert!(out.contains("pass exactly one of:"), "{out}");
    }

    /// The flags a piece of refusal text names, as a reader reads them.
    /// The trim keeps `-` so a leading `--` survives, and drops the
    /// quotes, brackets and sentence punctuation around a flag.
    fn flags_named(text: &str) -> Vec<String> {
        text.split_whitespace()
            .map(|t| t.trim_matches(|c: char| !(c.is_alphanumeric() || c == '-')))
            .filter(|t| t.starts_with("--") && t.len() > 2)
            .map(str::to_string)
            .collect()
    }

    /// EACH ANSWER, ALONE, IS ACCEPTED — and lands on the packet under
    /// the key its semantics demand. The closing edge is the ONLY key the
    /// arrival rule follows, so the other two must never write it.
    #[test]
    fn each_of_the_three_answers_is_recorded_under_its_own_key() {
        let body = |a: &ItemAnswer| {
            check(a).expect("one answer is enough");
            open_body(
                BRANCH,
                SUMMARY,
                a,
                "claude@algedonic.dev",
                "boss-dev-0",
                "/w",
                at("2026-09-11T09:00:00Z"),
                "emp-owner",
            )
        };

        let closing = body(&closes("90d291bb-9772-4ccb-b520-6d934f0860b8"));
        assert_eq!(
            closing["metadata"]["backlog_item"],
            "90d291bb-9772-4ccb-b520-6d934f0860b8"
        );
        for k in [car::PARTIAL_ITEM, car::NO_ITEM_REASON] {
            assert!(closing["metadata"].get(k).is_none(), "{closing}");
        }

        let piece = body(&partial("cf0f5e2d-0000-0000-0000-000000000000"));
        assert_eq!(
            piece["metadata"][car::PARTIAL_ITEM],
            "cf0f5e2d-0000-0000-0000-000000000000"
        );
        assert!(
            piece["metadata"].get("backlog_item").is_none(),
            "ONE PIECE must never write the key that closes the item: {piece}"
        );
        assert!(piece["metadata"].get(car::NO_ITEM_REASON).is_none());

        let none = body(&no_item("David asked for this in conversation"));
        assert_eq!(
            none["metadata"][car::NO_ITEM_REASON],
            "David asked for this in conversation"
        );
        assert!(none["metadata"].get("backlog_item").is_none());
        assert!(none["metadata"].get(car::PARTIAL_ITEM).is_none());
    }

    /// TWO ANSWERS AT ONCE ARE REFUSED RATHER THAN RANKED. Which one is
    /// given decides whether the item CLOSES when the car lands, so
    /// there is nothing to rank.
    #[test]
    fn two_answers_at_once_are_refused_rather_than_ranked() {
        let id = "cf0f5e2d-0000-0000-0000-000000000000";
        let pairs = [
            (Some(id), Some(id), None),
            (Some(id), None, Some("asked in chat")),
            (None, Some(id), Some("asked in chat")),
            (Some(id), Some(id), Some("asked in chat")),
        ];
        for (b, p, n) in pairs {
            let a = ItemAnswer {
                backlog_item: b.map(str::to_string),
                partial_item: p.map(str::to_string),
                no_item: n.map(str::to_string),
            };
            let e = check(&a).unwrap_err().to_string();
            assert!(
                e.contains("exactly one"),
                "{b:?}/{p:?}/{n:?} must be refused, not ranked: {e}"
            );
            assert!(!e.contains("--park-"), "{e}");
        }
    }

    /// A BLANK ANSWER IS NOT AN ANSWER. A blank id records nothing and
    /// passes the ref check as "no claim to check"; a blank reason is the
    /// silent omission again with a flag in front of it.
    #[test]
    fn a_blank_id_or_a_blank_reason_is_refused() {
        for a in [closes("   "), partial("  "), no_item("   "), no_item("")] {
            let e = check(&a).unwrap_err().to_string();
            assert!(
                e.contains("--no-item"),
                "the refusal points at the escape: {e}"
            );
            assert!(!e.contains("--park-"), "{e}");
        }
    }
}
