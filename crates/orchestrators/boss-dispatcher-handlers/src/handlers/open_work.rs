//! What a ready step stands behind that somebody else is moving: an open
//! packet its own packet waits on, or an open car that carries its fix
//! (backlog e83a95c6). Read by `jobs.idle_actor_watch`, which leaves such
//! a step out of an actor's idle work, and by `jobs.urgent_pin_watch`,
//! which names the car and leaves the step out of the set a closed alarm
//! answered for.
//!
//! ONE READING, TWO WATCHES, because the two alarms are read side by side
//! and disagreed with the dispatch: both told a seat to start builds that
//! `boss dispatch` refuses (2026-12-01, 2026-12-14).
//!
//! ONLY A READ THAT SHOWS IT SETS A STEP ASIDE. An alarm that goes quiet
//! wrongly is worse than one that repeats, so a blocker that is closed,
//! unread or not the row asked for is no wait, and cars that could not be
//! read carry nothing.

use serde_json::Value as Json;

use super::common::{get_row, jobs_where_slim};
use super::jobs_changes_return_the_build::{NOTE_KEY, short, text};
use boss_jobs::{block, car};

/// The kind a wait on which is no wait: an actor waiting on a session
/// waits on itself.
const SESSION_KIND: &str = "work-session";

/// The item step a car is the work of. An item's other steps (its triage,
/// its delivery read-back) are owed whatever its car is doing.
const BUILD: &str = "build";

/// How the open cars stand to one ready build.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Carried {
    /// An open car answers the whole item, passed its gate, and is owed
    /// no repair: there is nothing here to start.
    InHand(String),
    /// An open car carries the item and work on it is still owed: a
    /// repair, a gate, or the rest of an item the car is one piece of.
    Owed(String),
    /// The open cars could not be read, so nothing is known.
    Unread,
}

/// One firing's reading. The open cars are listed once, and only when a
/// step asks.
pub(crate) struct OpenWork<'a> {
    client: &'a boss_core::machine_token::Client,
    base: &'a str,
    rule: &'a str,
    cars: tokio::sync::OnceCell<Option<Vec<Json>>>,
}

impl<'a> OpenWork<'a> {
    pub(crate) fn new(
        client: &'a boss_core::machine_token::Client,
        jobs_base: &'a str,
        rule: &'a str,
    ) -> Self {
        Self {
            client,
            base: jobs_base.trim_end_matches('/'),
            rule,
            cars: tokio::sync::OnceCell::new(),
        }
    }

    /// The packet `id` names, when it was read and is open. `id` is the
    /// full id or the 8+ character prefix a hand-written block may hold.
    pub(crate) async fn open_packet(&self, id: &str) -> Option<Json> {
        // One encoded path segment, never a caller-supplied URL.
        let mut url = reqwest::Url::parse(&format!("{}/api/jobs/", self.base)).ok()?;
        url.path_segments_mut().ok()?.pop_if_empty().push(id);
        match get_row(self.client, url.as_str(), self.rule).await {
            Ok(row) => (names(id, text(&row, "/id"))
                && text(&row, "/status") == "open"
                && !matches!(text(&row, "/kind"), "" | SESSION_KIND))
            .then_some(row),
            Err(error) => {
                tracing::warn!(rule = self.rule, packet = %id, %error,
                    "a packet waited on was not read; the wait sets nothing aside");
                None
            }
        }
    }

    /// Does `packet` wait, by its own `waiting_on` block (`boss_jobs::block`),
    /// on a packet that is open — and, for a block on one step, whose step
    /// is still to finish? The block carries no bound of its own here: the
    /// dispatcher clears it when the blocker ends, and the pin watch lists
    /// the step with its blocker however long it stands.
    pub(crate) async fn blocked(&self, packet: &Json) -> bool {
        let Some(metadata) = packet.get("metadata") else {
            return false;
        };
        let Some(on) = block::waits_on(metadata).filter(|on| !names(on, text(packet, "/id")))
        else {
            return false;
        };
        let Some(blocker) = self.open_packet(on).await else {
            return false;
        };
        block::waits_on_step(metadata).is_none_or(|slug| {
            steps(&blocker).any(|s| {
                text(s, "/spec_slug") == slug
                    && matches!(text(s, "/status"), "pending" | "ready" | "active")
            })
        })
    }

    /// [`OpenWork::blocked`] for a caller holding only the packet's id.
    pub(crate) async fn blocked_id(&self, id: &str) -> bool {
        match get_row(
            self.client,
            &format!("{}/api/jobs/{id}", self.base),
            self.rule,
        )
        .await
        {
            Ok(packet) => text(&packet, "/id") == id && self.blocked(&packet).await,
            Err(error) => {
                tracing::warn!(rule = self.rule, packet = %id, %error,
                    "a nominated packet was not read; its step stays counted");
                false
            }
        }
    }

    /// How the open cars stand to the ready step `slug` of `packet`, or
    /// `None` when none names it. `changes` is the step's
    /// `returned_for_changes` note ([`NOTE_KEY`]), null when it has none.
    pub(crate) async fn carried(
        &self,
        packet: &str,
        slug: &str,
        changes: &Json,
    ) -> Option<Carried> {
        if slug != BUILD || packet.is_empty() {
            return None;
        }
        let cars = self
            .cars
            .get_or_init(|| async {
                jobs_where_slim(
                    self.client,
                    self.base,
                    "kind=ship-a-change&status=open",
                    self.rule,
                )
                .await
                .inspect_err(|error| {
                    tracing::warn!(rule = self.rule, %error,
                        "the open cars were not read; no build counts as carried");
                })
                .ok()
            })
            .await;
        let Some(cars) = cars else {
            return Some(Carried::Unread);
        };
        let mut owed = Vec::new();
        for row in cars
            .iter()
            .filter(|c| text(c, "/status") == "open" && car::carries(c, packet))
        {
            let why = if !answers_whole(row, packet) {
                "carries part of it".to_string()
            } else if car::is_landed(row) {
                return Some(Carried::InHand(named(row, "carries its fix, landed")));
            } else if !gated(row) {
                "carries its fix and has not passed its gate".into()
            } else if super::jobs_dock_red_returns_the_build::returned_red(row).is_some()
                || self.changes_owed(row, changes).await
            {
                "carries its fix and is owed a repair".into()
            } else {
                let at = steps(row)
                    .find(|s| matches!(text(s, "/status"), "ready" | "active"))
                    .map_or("", |s| text(s, "/spec_slug"));
                return Some(Carried::InHand(named(
                    row,
                    &format!("carries its fix, at `{at}`"),
                )));
            };
            owed.push(named(row, &why));
        }
        let more = owed.len().checked_sub(1)?;
        let first = owed.swap_remove(0);
        Some(Carried::Owed(match more {
            0 => first,
            n => format!("{first}, and {n} more open car(s) name it"),
        }))
    }

    /// Does `changes`, the note a CHANGES verdict left on the item's build,
    /// still stand against `row`? It does until the car's hold moves to
    /// another head or its review is released. The listing carries no step
    /// metadata, so the car is read whole; one that cannot be is owed.
    async fn changes_owed(&self, row: &Json, changes: &Json) -> bool {
        let id = text(row, "/id");
        if text(changes, "/car") != id {
            return false;
        }
        let url = format!("{}/api/jobs/{id}", self.base);
        match get_row(self.client, &url, self.rule).await {
            Ok(whole) => {
                car::released_review(&whole).is_none()
                    && match car::repair_head(&whole) {
                        car::RepairHead::Held(head) => head == text(changes, "/head"),
                        car::RepairHead::NeedsForge => true,
                    }
            }
            Err(error) => {
                tracing::warn!(rule = self.rule, car = %id, %error,
                    "a car returned for changes was not read; its repair counts as owed");
                true
            }
        }
    }
}

/// The `returned_for_changes` note on `step`, null when it carries none.
pub(crate) fn changes_note(step: &Json) -> Json {
    step.pointer(&format!("/metadata/{NOTE_KEY}"))
        .cloned()
        .unwrap_or_default()
}

/// Does `asked`, a full id or a prefix of 8 characters or more, name `id`?
pub(crate) fn names(asked: &str, id: &str) -> bool {
    asked == id || (asked.len() >= 8 && id.starts_with(asked))
}

fn steps(job: &Json) -> impl Iterator<Item = &Json> {
    job.get("steps")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
}

/// Does `row` answer the whole of `packet`: the item it closes, or a
/// member of its bundle? A `partial_item` car is one piece, and a build
/// intent authorises no close.
fn answers_whole(row: &Json, packet: &str) -> bool {
    text(row, &format!("/metadata/{}", car::BACKLOG_ITEM)) == packet
        || car::additional_answers(row).any(|id| id == packet)
}

fn gated(row: &Json) -> bool {
    car::find_step(row, car::GATE_SLUG, car::GATE)
        .is_some_and(|gate| text(gate, "/status") == "completed")
}

fn named(row: &Json, what: &str) -> String {
    format!(
        "open car {} ({}) {what}",
        short(text(row, "/id")),
        super::alarm_item::clip(text(row, "/metadata/branch"), 80),
    )
}
