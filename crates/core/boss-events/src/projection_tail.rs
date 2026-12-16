//! A bounded committed audit prefix for incremental read projections. Raw JSON
//! reaches its domain decoder before any generic number representation.
use crate::original_group::LONE_GROUP_BYTES;
use chrono::{DateTime, Utc};
use std::collections::BTreeMap;
use uuid::Uuid;

pub const MAX_FACTS: i64 = 1024;
/// What one read holds at most: the batch is cut to the longest prefix of
/// whole original groups that weighs no more. Until backlog 8a808611 a
/// heavier batch was REFUSED, so the caller asked for the same rows from
/// the same cursor again: five station claims of 2.1 MB each inside six
/// minutes stopped `/api/claims` on 2026-12-15 until this was fixed.
pub const MAX_BYTES: i64 = 8 * 1024 * 1024;
#[derive(Debug, Clone)]
pub struct Entry {
    pub seq: i64,
    pub event_id: Uuid,
    pub event_at: DateTime<Utc>,
    pub recorded_at: DateTime<Utc>,
    pub source: String,
    pub kind: String,
    pub payload: String,
    pub original_group: Option<crate::original_group::OriginalGroup>,
}
#[derive(Debug, Clone)]
pub struct Tail {
    pub observed_head: i64,
    pub observed_at: DateTime<Utc>,
    pub through: i64,
    pub through_at: DateTime<Utc>,
    pub facts: Vec<Entry>,
}
pub struct Selection<'a> {
    pub source: &'a str,
    pub kinds: &'a [&'a str],
    pub payload_keys: &'a [&'a str],
    pub metadata_keys: &'a [&'a str],
    /// For unselected kinds retain only the presence of these keys, never values.
    pub witness_keys: &'a [&'a str],
    /// Kinds whose text the reader assembles a second time beside the
    /// facts it was cut from, so their rows weigh twice: the bound is on
    /// what the reader holds, not only on what the read returns.
    pub doubled_kinds: &'a [&'a str],
}
#[derive(sqlx::FromRow)]
struct Wire {
    seq: i64,
    event_id: Uuid,
    event_at: DateTime<Utc>,
    recorded_at: DateTime<Utc>,
    source: String,
    kind: String,
    payload: String,
    original_group: Option<serde_json::Value>,
}

/// One row of the window: what it weighs, before its body is fetched.
#[derive(sqlx::FromRow)]
struct Weighed {
    seq: i64,
    bytes: i64,
    original_group: Option<serde_json::Value>,
}

/// Where an original group sits in the log, and what its roster adds to
/// each fact that carries it.
struct Span {
    lo: i64,
    hi: i64,
    complete: bool,
    evidence: i64,
}

/// The last sequence at or before `through` that leaves no group open.
fn whole_through(mut through: i64, spans: &BTreeMap<Uuid, Span>) -> i64 {
    loop {
        let old = through;
        for span in spans.values() {
            if span.lo <= through && (!span.complete || span.hi > through) {
                through = through.min(span.lo - 1);
            }
        }
        if old == through {
            return through;
        }
    }
}

/// How far this read goes: the longest prefix of `rows` (sequence, weight,
/// group) that weighs at most [`MAX_BYTES`] and ends on a whole group; or,
/// when the first whole group is heavier than that, that group alone. So a
/// read that returns at all returns progress, whatever the log holds.
fn cut(
    after: i64,
    rows: &[(i64, i64, Option<Uuid>)],
    spans: &BTreeMap<Uuid, Span>,
) -> Result<i64, String> {
    let Some((first, _, _)) = rows.first().copied() else {
        return Ok(after);
    };
    if spans.values().any(|s| s.lo <= after && s.hi > after) {
        return Err("projection cursor bisects an original transaction".into());
    }
    let weight = |row: &(i64, i64, Option<Uuid>)| -> i64 {
        let evidence = row
            .2
            .and_then(|id| spans.get(&id))
            .map_or(0, |s| s.evidence);
        row.1.saturating_add(evidence)
    };
    let (mut fits, mut held) = (after, 0i64);
    for row in rows {
        held = held.saturating_add(weight(row));
        if held > MAX_BYTES {
            break;
        }
        fits = row.0;
    }
    let through = whole_through(fits, spans);
    if through > after {
        return Ok(through);
    }
    // Nothing whole fits. The smallest whole prefix starts at the first
    // row and takes every group it runs into.
    let mut end = first;
    loop {
        let old = end;
        for span in spans.values().filter(|s| s.lo <= old) {
            if !span.complete {
                return Err(format!(
                    "no complete original transaction fits the current native prefix/batch bound: the one at sequence {} is not all in the log yet",
                    span.lo
                ));
            }
            end = end.max(span.hi);
        }
        if old == end {
            break;
        }
    }
    if rows.last().is_none_or(|row| row.0 < end) {
        return Err(format!(
            "no complete original transaction fits the current native prefix/batch bound: the one at sequence {first} runs to {end}, past the rows asked for"
        ));
    }
    let alone = rows
        .iter()
        .take_while(|row| row.0 <= end)
        .fold(0i64, |n, row| n.saturating_add(weight(row)));
    if alone > LONE_GROUP_BYTES {
        return Err(format!(
            "the original transaction at sequences {first} to {end} weighs {alone} bytes by itself, over the {LONE_GROUP_BYTES} one group may weigh"
        ));
    }
    Ok(end)
}

// The size check and the fetch consume the SAME projected bytes. Domain
// metadata unrelated to this lens never travels to its worker/service loop.
const PROJECTED: &str = "WITH selected AS MATERIALIZED (SELECT id AS seq,event_id,timestamp AS event_at,created_at AS recorded_at,source,kind,original_group,CASE WHEN source=$4 AND kind=ANY($5::text[]) AND jsonb_typeof(payload)='object' THEN COALESCE((SELECT jsonb_object_agg(p.key,p.value) FROM jsonb_each(payload) p WHERE p.key=ANY($6::text[])),'{}'::jsonb) WHEN source=$4 AND (payload ?| $8::text[] OR (jsonb_typeof(payload->'metadata')='object' AND (payload->'metadata') ?| $8::text[]) OR (jsonb_typeof(payload->'step')='object' AND (payload->'step') ?| $8::text[]) OR (jsonb_typeof(payload->'step'->'metadata')='object' AND (payload->'step'->'metadata') ?| $8::text[])) THEN jsonb_build_object('__projection_witness',true) ELSE '{}'::jsonb END AS body FROM audit_log WHERE id>$1 AND id<=$2 ORDER BY id LIMIT $3), trimmed AS (SELECT *,CASE WHEN jsonb_typeof(body->'metadata')='object' THEN jsonb_set(body,'{metadata}',COALESCE((SELECT jsonb_object_agg(m.key,m.value) FROM jsonb_each(body->'metadata') m WHERE m.key=ANY($7::text[])),'{}'::jsonb)) ELSE body END AS narrowed FROM selected), projected AS (SELECT seq,event_id,event_at,recorded_at,source,kind,original_group,CASE WHEN jsonb_typeof(narrowed->'step'->'metadata')='object' THEN jsonb_set(narrowed,'{step,metadata}',COALESCE((SELECT jsonb_object_agg(m.key,m.value) FROM jsonb_each(narrowed->'step'->'metadata') m WHERE m.key=ANY($7::text[])),'{}'::jsonb)) ELSE narrowed END AS payload FROM trimmed)";

/// `budget` is the caller's, measured from just before the read: the claims
/// source passes its history's (production's 2 s, `PgClaimsHistory::new`),
/// and a fixture states its own. It was a literal 2 s here, so a test that
/// judged what a projection FOLDS lost to a loaded gate drive through this
/// read whatever budget its history was given (backlog ebbf38c6).
pub async fn read(
    pool: &sqlx::PgPool,
    after: i64,
    limit: i64,
    selection: Selection<'_>,
    budget: crate::statement_budget::StatementBudget,
) -> Result<Tail, String> {
    use crate::statement_budget::release_before_commit;
    if after < 0
        || !(1..=MAX_FACTS).contains(&limit)
        || selection.source.is_empty()
        || selection.source.len() > 128
        || selection.kinds.is_empty()
        || selection.kinds.len() > 64
        || selection.payload_keys.is_empty()
        || selection.payload_keys.len() > 64
        || selection.metadata_keys.len() > 64
        || selection.witness_keys.len() > 64
        || selection.doubled_kinds.len() > 64
    {
        return Err("unsupported native projection prefix bounds".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let result=async {
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY").execute(&mut *tx).await.map_err(|e|e.to_string())?;
        budget.refresh(&mut tx).await?;
        let observed_at:DateTime<Utc>=sqlx::query_scalar("SELECT clock_timestamp()").fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
        budget.refresh(&mut tx).await?;
        let head:Option<(i64,DateTime<Utc>)>=sqlx::query_as("SELECT id,created_at FROM audit_log ORDER BY id DESC LIMIT 1").fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
        let (observed_head,head_at)=head.unwrap_or((0,observed_at));
        if after>observed_head {return Err("projection cursor is beyond the observed audit head".into())}
        // Weigh the window's rows first, without their bodies; fetch only
        // the bodies of the prefix that is kept.
        let weight_sql=format!("{PROJECTED} SELECT seq,((octet_length(payload::text)+octet_length(source)+octet_length(kind)+COALESCE(octet_length(original_group::text),0)+128)*CASE WHEN source=$4 AND kind=ANY($9::text[]) THEN 2 ELSE 1 END)::bigint AS bytes,original_group FROM projected ORDER BY seq");
        budget.refresh(&mut tx).await?;
        let window:Vec<Weighed>=sqlx::query_as(&weight_sql).bind(after).bind(observed_head).bind(limit).bind(selection.source).bind(selection.kinds).bind(selection.payload_keys).bind(selection.metadata_keys).bind(selection.witness_keys).bind(selection.doubled_kinds)
            .fetch_all(&mut *tx).await.map_err(|e|e.to_string())?;
        let mut references=BTreeMap::new();
        let mut weighed=Vec::with_capacity(window.len());
        let mut roster_members=0i64;
        for row in window {
            let reference=row.original_group.map(serde_json::from_value::<crate::original_group::GroupReference>).transpose().map_err(|e|e.to_string())?;
            let id=reference.as_ref().map(|r|r.id);
            if let Some(reference)=reference {
                match references.get(&reference.id) {
                    Some(old) if *old!=reference => return Err("audit rows disagree on their original group reference".into()),
                    Some(_) => {},
                    None => {
                        roster_members=roster_members.saturating_add(reference.event_count);
                        // The rosters are bounded memory too, and the window
                        // ends where they are: the first is never over it.
                        if !references.is_empty() && roster_members>MAX_BYTES/256 {break}
                        references.insert(reference.id,reference);
                    },
                }
            }
            weighed.push((row.seq,row.bytes,id));
        }
        let references:Vec<_>=references.into_values().collect();
        let groups=crate::original_groups::read_groups_on_with_budget(&mut tx,&references,observed_head,MAX_FACTS,crate::original_groups::GROUP_READ_BATCH,Some(budget.checked(&||Ok(())))).await?;
        let mut spans=BTreeMap::new();
        for group in &groups {
            let visible=||group.audit_sequences.iter().flatten().copied();
            spans.insert(group.reference.id,Span{
                lo:visible().min().ok_or("original group has no visible member")?,
                hi:visible().max().ok_or("original group has no visible member")?,
                complete:group.complete,
                evidence:serde_json::to_string(group).map_err(|e|e.to_string())?.len() as i64,
            });
        }
        let through=cut(after,&weighed,&spans)?;
        let groups:BTreeMap<_,_>=groups.into_iter().map(|g|(g.reference.id,g)).collect();
        let rows_sql=format!("{PROJECTED} SELECT seq,event_id,event_at,recorded_at,source,kind,payload::text AS payload,original_group FROM projected ORDER BY seq");
        budget.refresh(&mut tx).await?;
        let rows:Vec<Wire>=sqlx::query_as(&rows_sql).bind(after).bind(through).bind(limit).bind(selection.source).bind(selection.kinds).bind(selection.payload_keys).bind(selection.metadata_keys).bind(selection.witness_keys)
            .fetch_all(&mut *tx).await.map_err(|e|e.to_string())?;
        let mut facts=Vec::with_capacity(rows.len());
        for row in rows {
            let group=match row.original_group {
                None=>None,
                Some(reference)=>{
                    let reference:crate::original_group::GroupReference=serde_json::from_value(reference).map_err(|e|e.to_string())?;
                    let group=groups.get(&reference.id).ok_or("original group disappeared from its snapshot")?;
                    if !group.validate(through)? || !group.event_ids.iter().zip(&group.audit_sequences).any(|(id,seq)|*id==row.event_id && *seq==Some(row.seq)) {return Err("native fact differs from its complete original transaction".into())}
                    Some(group.clone())
                },
            };
            facts.push(Entry{seq:row.seq,event_id:row.event_id,event_at:row.event_at,recorded_at:row.recorded_at,source:row.source,kind:row.kind,payload:row.payload,original_group:group});
        }
        let through_at=facts.last().map_or(head_at,|r|r.recorded_at);
        Ok(Tail{observed_head,observed_at,through,through_at,facts})
    }.await;
    match result {
        Ok(tail) => {
            if let Err(error) = release_before_commit(&mut tx).await {
                let rollback = tx.rollback().await;
                return Err(format!("{error}; rollback acknowledgement: {rollback:?}"));
            }
            tx.commit()
                .await
                .map_err(|e| format!("read transaction acknowledgement unavailable: {e}"))?;
            Ok(tail)
        }
        Err(error) => match tx.rollback().await {
            Ok(()) => Err(error),
            Err(rollback) => Err(format!(
                "{error}; rollback acknowledgement unavailable: {rollback}"
            )),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(lo: i64, hi: i64) -> Span {
        Span {
            lo,
            hi,
            complete: true,
            evidence: 0,
        }
    }
    const HALF: i64 = MAX_BYTES / 2;

    /// The whole-group rule under the byte bound, every shape at once:
    /// rows are (sequence, weight, group).
    #[test]
    fn a_cut_is_the_longest_whole_prefix_that_fits_or_the_first_group_alone() {
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let spans = BTreeMap::from([(a, span(11, 12)), (b, span(13, 15))]);
        let light = [(11, 1, Some(a)), (12, 1, Some(a)), (13, 1, Some(b))];
        // `b` runs past the rows read, so it waits for the next read.
        assert_eq!(cut(10, &light, &spans), Ok(12));
        // The bound falls inside `b`: the cut is back at the end of `a`.
        let heavy = [
            (11, HALF, Some(a)),
            (12, 1, Some(a)),
            (13, 1, Some(b)),
            (14, HALF, Some(b)),
            (15, 1, Some(b)),
        ];
        assert_eq!(cut(10, &heavy, &spans), Ok(12));
        // `b` first and over the bound by itself: read alone, whole.
        let alone = [
            (13, HALF, Some(b)),
            (14, HALF, Some(b)),
            (15, 1, Some(b)),
            (16, 1, None),
        ];
        assert_eq!(cut(12, &alone, &spans), Ok(15));
        // Exactly at the bound is inside it.
        assert_eq!(
            cut(
                0,
                &[(1, HALF, None), (2, HALF, None), (3, 1, None)],
                &BTreeMap::new()
            ),
            Ok(2)
        );
        assert_eq!(cut(7, &[], &BTreeMap::new()), Ok(7));
    }

    /// Two groups whose rows interleave have no boundary between them, so
    /// they are one whole prefix.
    #[test]
    fn interleaved_groups_over_the_bound_are_read_together() {
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let spans = BTreeMap::from([(a, span(1, 3)), (b, span(2, 4))]);
        let rows = [
            (1, HALF, Some(a)),
            (2, HALF, Some(b)),
            (3, 1, Some(a)),
            (4, 1, Some(b)),
            (5, 1, None),
        ];
        assert_eq!(cut(0, &rows, &spans), Ok(4));
    }

    #[test]
    fn a_group_over_its_own_ceiling_is_refused_by_its_sequences() {
        let a = Uuid::from_u128(1);
        let spans = BTreeMap::from([(a, span(21, 22))]);
        let rows = [(21, LONE_GROUP_BYTES, Some(a)), (22, 1, Some(a))];
        let why = cut(20, &rows, &spans).expect_err("over the ceiling");
        assert!(
            why.contains("sequences 21 to 22") && why.contains(&(LONE_GROUP_BYTES + 1).to_string()),
            "{why}"
        );
        assert_eq!(
            cut(
                20,
                &[(21, LONE_GROUP_BYTES - 1, Some(a)), (22, 1, Some(a))],
                &spans
            ),
            Ok(22)
        );
    }

    #[test]
    fn a_group_not_all_in_the_log_is_waited_for_by_its_sequence() {
        let a = Uuid::from_u128(1);
        let spans = BTreeMap::from([(
            a,
            Span {
                complete: false,
                ..span(31, 31)
            },
        )]);
        let why = cut(30, &[(31, 1, Some(a))], &spans).expect_err("incomplete");
        assert!(why.contains("sequence 31"), "{why}");
        // And what stands before it is still read.
        assert_eq!(cut(29, &[(30, 1, None), (31, 1, Some(a))], &spans), Ok(30));
    }
}
