//! What the claims history lets go of, and how (backlog b8622460).
//!
//! Until 2026-12-14 one transaction deleted from four tables under one 2 s
//! budget. The delete on `jobs_claim_history_current` could not finish in
//! it, so every pass rolled back all four tables' work and the projection
//! kept its expired rows. Each rule below now commits by itself, so a rule
//! that is refused costs only its own work, and each reads an index in
//! proportion to what has expired, never to what is retained.
use super::postgres::{PgClaimsHistory, finish, unavailable};
use super::*;
use boss_events::statement_budget::StatementBudget;
use sqlx::{Postgres, Transaction};

/// Row versions one stretch of the superseded walk reads before it commits
/// its place.
const WALK: i64 = 1024;
/// How far behind the projection's own head the walk records its place. A
/// fact's recorded time is its transaction's start, so a later batch may
/// carry one older than the head; while the projection is still catching up
/// on expired history, that fact could fall behind the recorded place.
const WALK_MARGIN: &str = "1 hour";
/// How much of a refusal the head row keeps; the log line has all of it.
const REFUSAL_CHARS: usize = 300;

/// Which instant a rule's `$3` is.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Cut {
    /// The rule reads no clock: a superseded generation, or the watermark.
    None,
    /// The retention floor.
    Floor,
    /// The floor less the longest metrics window.
    Metrics,
}
/// One rule: $1 the generation, $2 how many rows the pass may still delete,
/// $3 the cut. It answers how many rows it deleted, and runs again until it
/// deletes none or the pass has spent its rows.
pub(super) struct Rule {
    pub name: &'static str,
    pub sql: &'static str,
    pub cut: Cut,
}

// `ctid=ANY(ARRAY(..))` throughout, not `ctid IN(..)`: the array is read
// first and the delete is then a TID scan, whatever the planner estimates.
macro_rules! superseded_generation {
    ($table:literal) => {
        concat!(
            "WITH gone AS(DELETE FROM ",
            $table,
            " WHERE ctid=ANY(ARRAY(SELECT ctid FROM ",
            $table,
            " WHERE generation<$1 ORDER BY generation LIMIT $2)) RETURNING 1)
            SELECT COUNT(*) FROM gone"
        )
    };
}
macro_rules! outcomes {
    ($table:literal) => {
        concat!(
            "WITH gone AS(DELETE FROM ",
            $table,
            " WHERE ctid=ANY(ARRAY(SELECT r.at_row FROM(VALUES('refusal'),('release')) k(kind)
                CROSS JOIN LATERAL(SELECT ctid AS at_row FROM ",
            $table,
            " WHERE generation=$1 AND kind=k.kind AND at<$3 ORDER BY at LIMIT $2) r
                LIMIT $2)) RETURNING 1)
            SELECT COUNT(*) FROM gone"
        )
    };
}

/// Facts go as a PREFIX by sequence, up to the first one retained, so the
/// primary key serves them and the watermark means what its name says:
/// every fact at or below it is gone.
const FACTS: &str = "WITH oldest AS MATERIALIZED(
        SELECT ctid AS at_row,seq,at FROM jobs_claim_history_facts
        WHERE generation=$1 ORDER BY seq LIMIT $2
    ), gone AS(
        DELETE FROM jobs_claim_history_facts WHERE ctid=ANY(ARRAY(
            SELECT at_row FROM oldest WHERE seq<COALESCE(
                (SELECT MIN(seq) FROM oldest WHERE at>=$3),9223372036854775807)))
        RETURNING seq
    ), marked AS(
        UPDATE jobs_claim_history_head
        SET pruned_through=GREATEST(pruned_through,(SELECT MAX(seq) FROM gone))
        WHERE singleton AND EXISTS(SELECT 1 FROM gone)
    ) SELECT COUNT(*) FROM gone";
/// A transaction's group goes once its last fact has.
const GROUPS: &str = "WITH gone AS(
        DELETE FROM jobs_claim_history_groups WHERE ctid=ANY(ARRAY(
            SELECT ctid FROM jobs_claim_history_groups
            WHERE generation=$1
                AND hi<=(SELECT pruned_through FROM jobs_claim_history_head WHERE singleton)
            ORDER BY hi LIMIT $2))
        RETURNING 1
    ) SELECT COUNT(*) FROM gone";
/// An acquisition released before the floor, owing no stock.
const RELEASED_ACQUISITIONS: &str = "WITH released AS MATERIALIZED(
        SELECT ctid AS at_row,key,at FROM jobs_claim_history_current
        WHERE generation=$1 AND kind='acquisition' AND at<$3
            AND body->'active'='false'::jsonb
            AND NOT jsonb_path_exists(body,'$.stock_obligations[*] ? (@.returned_by == null)')
        ORDER BY at LIMIT 512
    ), doomed AS MATERIALIZED(
        SELECT a.at,a.key,1 AS stage,r.at_row FROM released a
        CROSS JOIN LATERAL(SELECT ctid AS at_row FROM jobs_claim_history_rows
            WHERE generation=$1 AND kind='acquisition' AND key=a.key OFFSET 0) r
        UNION ALL SELECT at,key,2,at_row FROM released
        ORDER BY at,key,stage LIMIT $2
    ), rows_gone AS(
        DELETE FROM jobs_claim_history_rows
        WHERE ctid=ANY(ARRAY(SELECT at_row FROM doomed WHERE stage=1))
    ), current_gone AS(
        DELETE FROM jobs_claim_history_current
        WHERE ctid=ANY(ARRAY(SELECT at_row FROM doomed WHERE stage=2))
    ) SELECT COUNT(*) FROM doomed";
/// A job closed before the floor whose steps and station claims were all
/// last recorded before it too, with those steps and claims. The oldest
/// come first through a fence (`OFFSET 0`), and the children of each are
/// asked for only until 64 jobs are found: planned as one anti-join, this
/// read every child of every finished job to keep 64 of them.
const FINISHED_JOBS: &str = "WITH finished AS MATERIALIZED(
        SELECT j.at_row,j.key,j.at FROM(
            SELECT ctid AS at_row,key,at FROM jobs_claim_history_current
            WHERE generation=$1 AND kind='job' AND at<$3
                AND body->>'status' IN('closed','cancelled')
            ORDER BY at OFFSET 0) j
        WHERE NOT EXISTS(SELECT 1 FROM jobs_claim_history_current s
            WHERE s.generation=$1 AND s.kind IN('step','station-claim')
                AND s.body->>'job_id'=j.key AND s.at>=$3 OFFSET 0)
        LIMIT 64
    ), child AS MATERIALIZED(
        SELECT f.at,f.key AS job,s.at_row,s.kind,s.key FROM finished f
        CROSS JOIN LATERAL(SELECT ctid AS at_row,kind,key FROM jobs_claim_history_current
            WHERE generation=$1 AND kind IN('step','station-claim')
                AND body->>'job_id'=f.key OFFSET 0) s
    ), doomed AS MATERIALIZED(
        SELECT c.at,c.job,1 AS stage,r.at_row FROM child c
        CROSS JOIN LATERAL(SELECT ctid AS at_row FROM jobs_claim_history_rows
            WHERE generation=$1 AND kind=c.kind AND key=c.key OFFSET 0) r
        UNION ALL SELECT at,job,2,at_row FROM child
        UNION ALL SELECT f.at,f.key,3,r.at_row FROM finished f
        CROSS JOIN LATERAL(SELECT ctid AS at_row FROM jobs_claim_history_rows
            WHERE generation=$1 AND kind='job' AND key=f.key OFFSET 0) r
        UNION ALL SELECT at,key,4,at_row FROM finished
        ORDER BY at,job,stage LIMIT $2
    ), rows_gone AS(
        DELETE FROM jobs_claim_history_rows
        WHERE ctid=ANY(ARRAY(SELECT at_row FROM doomed WHERE stage IN(1,3)))
    ), current_gone AS(
        DELETE FROM jobs_claim_history_current
        WHERE ctid=ANY(ARRAY(SELECT at_row FROM doomed WHERE stage IN(2,4)))
    ) SELECT COUNT(*) FROM doomed";

/// The rules a pass runs before the superseded walk, in order. Facts go
/// before groups, because the newest pruned fact is the watermark a group
/// is reclaimed under.
pub(super) const BEFORE_WALK: &[Rule] = &[
    Rule {
        name: "facts of a superseded generation",
        sql: superseded_generation!("jobs_claim_history_facts"),
        cut: Cut::None,
    },
    Rule {
        name: "groups of a superseded generation",
        sql: superseded_generation!("jobs_claim_history_groups"),
        cut: Cut::None,
    },
    Rule {
        name: "rows of a superseded generation",
        sql: superseded_generation!("jobs_claim_history_rows"),
        cut: Cut::None,
    },
    Rule {
        name: "current rows of a superseded generation",
        sql: superseded_generation!("jobs_claim_history_current"),
        cut: Cut::None,
    },
    Rule {
        name: "facts",
        sql: FACTS,
        cut: Cut::Floor,
    },
    Rule {
        name: "groups",
        sql: GROUPS,
        cut: Cut::None,
    },
    Rule {
        name: "release and refusal rows",
        sql: outcomes!("jobs_claim_history_rows"),
        cut: Cut::Metrics,
    },
    Rule {
        name: "current releases and refusals",
        sql: outcomes!("jobs_claim_history_current"),
        cut: Cut::Metrics,
    },
];
/// The rules it runs after, when every entity older than the floor is down
/// to one version. An entity goes whole: its rows first and last the current
/// row it is found by, so a pass that runs out of rows part-way leaves the
/// rest findable. Each run takes the oldest few, never all of them.
pub(super) const AFTER_WALK: &[Rule] = &[
    Rule {
        name: "released acquisitions",
        sql: RELEASED_ACQUISITIONS,
        cut: Cut::Floor,
    },
    Rule {
        name: "finished jobs",
        sql: FINISHED_JOBS,
        cut: Cut::Floor,
    },
];
/// A row version is let go once a newer one of the same entity was recorded
/// at or before the floor. Asked of every retained old version, that was a
/// primary-key probe for each step the open jobs had not touched in a week:
/// 1.3 to 1.6 s with nothing to delete. So the walk follows the NEWER
/// versions in recorded order, from the place ($4, $5) the head row keeps,
/// $6 at a time, and deletes what each supersedes. `kinds` is a skip scan
/// over the kinds present, so a new kind needs no list here.
pub(super) const SUPERSEDED: &str = "WITH RECURSIVE kinds(kind) AS(
        SELECT MIN(kind) FROM jobs_claim_history_rows WHERE generation=$1
        UNION ALL SELECT(SELECT MIN(r.kind) FROM jobs_claim_history_rows r
            WHERE r.generation=$1 AND r.kind>k.kind) FROM kinds k WHERE k.kind IS NOT NULL
    ), walked AS MATERIALIZED(
        SELECT n.kind,n.key,n.seq,n.at FROM kinds k
        CROSS JOIN LATERAL(SELECT kind,key,seq,at FROM jobs_claim_history_rows
            WHERE generation=$1 AND kind=k.kind AND(at,seq)>($4,$5) AND at<=$3
            ORDER BY at,seq FETCH FIRST($6::bigint)ROWS WITH TIES) n
        WHERE k.kind NOT IN('release','refusal')
        ORDER BY n.at,n.seq FETCH FIRST($6::bigint)ROWS WITH TIES
    ), doomed AS MATERIALIZED(
        SELECT DISTINCT o.at_row FROM walked w
        CROSS JOIN LATERAL(SELECT ctid AS at_row FROM jobs_claim_history_rows
            WHERE generation=$1 AND kind=w.kind AND key=w.key AND seq<w.seq OFFSET 0) o
        LIMIT $2
    ), gone AS(
        DELETE FROM jobs_claim_history_rows
        WHERE ctid=ANY(ARRAY(SELECT at_row FROM doomed)) RETURNING 1
    ) SELECT(SELECT COUNT(*) FROM gone),(SELECT COUNT(*) FROM walked),
        (SELECT at FROM walked ORDER BY at DESC,seq DESC LIMIT 1),
        (SELECT seq FROM walked ORDER BY at DESC,seq DESC LIMIT 1)";

/// A place in the superseded walk: a row version's recorded time and seq.
type Place = (DateTime<Utc>, i64);
/// One pass's fixed inputs and what it has done so far.
struct Pass {
    expected: ProjectionCursor,
    floor: DateTime<Utc>,
    metrics_floor: DateTime<Utc>,
    limit: i64,
    deleted: i64,
    refused: Vec<String>,
}
impl Pass {
    fn left(&self) -> i64 {
        self.limit - self.deleted
    }
    /// A refused rule is named and the pass goes on to the next one; a
    /// cursor that moved under the pass ends it, since no rule of it holds.
    fn refuse(&mut self, rule: &str, error: ClaimsError) -> Result<(), ClaimsError> {
        if matches!(error, ClaimsError::Invalid(_)) {
            return Err(error);
        }
        self.refused.push(format!("{rule}: {error}"));
        Ok(())
    }
}

impl PgClaimsHistory {
    /// Up to `limit` expired rows, each rule run in its own transaction
    /// under its own budget. A refusal is answered after the other rules
    /// have run, and what they deleted stays deleted.
    pub(super) async fn prune_expired(
        &self,
        expected: ProjectionCursor,
        now: DateTime<Utc>,
        limit: usize,
    ) -> Result<usize, ClaimsError> {
        if !(1..=1024).contains(&limit) {
            return Err(ClaimsError::Invalid(
                "retention pass must delete1..1024rows".into(),
            ));
        }
        let floor = now - chrono::Duration::hours(memory::RETENTION_HOURS);
        let mut pass = Pass {
            expected,
            floor,
            metrics_floor: floor - chrono::Duration::hours(crate::regions::MAX_WINDOW_HOURS),
            limit: limit as i64,
            deleted: 0,
            refused: Vec::new(),
        };
        for rule in BEFORE_WALK {
            self.run_rule(rule, &mut pass).await?;
        }
        self.walk_superseded(&mut pass).await?;
        for rule in AFTER_WALK {
            self.run_rule(rule, &mut pass).await?;
        }
        let refusal = (!pass.refused.is_empty()).then(|| {
            format!(
                "{}; the other rules deleted {} expired rows, which stay deleted",
                pass.refused.join("; "),
                pass.deleted
            )
        });
        // A pass that spent its rows did not reach every rule, so it says
        // neither that nothing is expired nor that a refusal has ended.
        if refusal.is_some() || pass.left() > 0 {
            self.record_retention(expected, now, refusal.as_deref())
                .await?;
        }
        match refusal {
            Some(why) => Err(unavailable(why)),
            None => Ok(pass.deleted as usize),
        }
    }

    async fn run_rule(&self, rule: &Rule, pass: &mut Pass) -> Result<(), ClaimsError> {
        while pass.left() > 0 {
            match self.expire(rule, pass).await {
                Ok(0) => break,
                Ok(n) => pass.deleted += n,
                Err(error) => return pass.refuse(rule.name, error),
            }
        }
        Ok(())
    }

    async fn walk_superseded(&self, pass: &mut Pass) -> Result<(), ClaimsError> {
        let mut place = None;
        while pass.left() > 0 {
            match self.supersede(pass, place).await {
                Ok((n, next)) => {
                    pass.deleted += n;
                    place = next;
                    if next.is_none() {
                        break;
                    }
                }
                Err(error) => return pass.refuse("superseded row versions", error),
            }
        }
        Ok(())
    }

    /// The head row, locked and still at the cursor the pass was given, so
    /// no rebuild changes the generation under a delete. Answers the place
    /// the superseded walk last recorded. JIT is off for the rest of the
    /// transaction: these statements read a few thousand rows at most, and
    /// compiling one was measured at 170 ms against 0.2 ms running it.
    async fn hold(
        tx: &mut Transaction<'_, Postgres>,
        budget: &StatementBudget,
        expected: ProjectionCursor,
    ) -> Result<Place, ClaimsError> {
        budget.refresh(tx).await.map_err(unavailable)?;
        let known: Option<(i64, i64, DateTime<Utc>, i64, String)> = sqlx::query_as(
            "SELECT generation,seq,superseded_at,superseded_seq,set_config('jit','off',true)
            FROM jobs_claim_history_head WHERE singleton FOR UPDATE",
        )
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
        let (generation, through, at, seq, _) =
            known.ok_or_else(|| unavailable("no observed projection to prune"))?;
        if expected
            != (ProjectionCursor {
                generation,
                through,
            })
        {
            return Err(ClaimsError::Invalid("prune cursor changed".into()));
        }
        budget.refresh(tx).await.map_err(unavailable)?;
        Ok((at, seq))
    }

    async fn expire(&self, rule: &Rule, pass: &Pass) -> Result<i64, ClaimsError> {
        let budget = self.budget();
        let mut tx = self.pool.begin().await.map_err(unavailable)?;
        let result = async {
            Self::hold(&mut tx, &budget, pass.expected).await?;
            let query = sqlx::query_scalar(rule.sql)
                .bind(pass.expected.generation)
                .bind(pass.left());
            match rule.cut {
                Cut::None => query,
                Cut::Floor => query.bind(pass.floor),
                Cut::Metrics => query.bind(pass.metrics_floor),
            }
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)
        }
        .await;
        finish(tx, result).await
    }

    /// One stretch of the superseded walk: how many versions it deleted, and
    /// the place to go on from when there is more to walk.
    async fn supersede(
        &self,
        pass: &Pass,
        from: Option<Place>,
    ) -> Result<(i64, Option<Place>), ClaimsError> {
        let budget = self.budget();
        let mut tx = self.pool.begin().await.map_err(unavailable)?;
        let result = async {
            let recorded = Self::hold(&mut tx, &budget, pass.expected).await?;
            let (at, seq) = from.unwrap_or(recorded);
            let (deleted, walked, at, seq): (i64, i64, Option<DateTime<Utc>>, Option<i64>) =
                sqlx::query_as(SUPERSEDED)
                    .bind(pass.expected.generation)
                    .bind(pass.left())
                    .bind(pass.floor)
                    .bind(at)
                    .bind(seq)
                    .bind(WALK)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(unavailable)?;
            // A stretch that spent the pass's rows may have left versions
            // behind, so it keeps its old place and is walked again.
            let Some(place) = at.zip(seq).filter(|_| deleted < pass.left()) else {
                return Ok((deleted, None));
            };
            budget.refresh(&mut tx).await.map_err(unavailable)?;
            sqlx::query(
                "UPDATE jobs_claim_history_head SET superseded_at=$1,superseded_seq=$2
                WHERE singleton AND $1<=at-$3::text::interval",
            )
            .bind(place.0)
            .bind(place.1)
            .bind(WALK_MARGIN)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            Ok((deleted, (walked >= WALK).then_some(place)))
        }
        .await;
        finish(tx, result).await
    }

    /// What this pass found, on the head row GET /api/claims reads.
    async fn record_retention(
        &self,
        expected: ProjectionCursor,
        now: DateTime<Utc>,
        refusal: Option<&str>,
    ) -> Result<(), ClaimsError> {
        let budget = self.budget();
        let mut tx = self.pool.begin().await.map_err(unavailable)?;
        let result = async {
            Self::hold(&mut tx, &budget, expected).await?;
            match refusal {
                None => sqlx::query(
                    "UPDATE jobs_claim_history_head SET retention_drained_at=$1,
                    retention_refused_since=NULL,retention_refusals=0,retention_refusal=NULL
                    WHERE singleton",
                )
                .bind(now),
                Some(why) => sqlx::query(
                    "UPDATE jobs_claim_history_head SET
                    retention_refused_since=COALESCE(retention_refused_since,$1),
                    retention_refusals=retention_refusals+1,retention_refusal=$2
                    WHERE singleton",
                )
                .bind(now)
                .bind(why.chars().take(REFUSAL_CHARS).collect::<String>()),
            }
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            Ok(())
        }
        .await;
        finish(tx, result).await
    }
}

#[cfg(test)]
mod tests {
    use super::super::postgres::read_plan_tests::rows_scanned;
    use super::*;

    /// The delete main ran on `jobs_claim_history_current` until backlog
    /// b8622460, for one finished job at a time. Kept only as this test's
    /// negative control: the fixture must be large enough to show it.
    const FINISHED_JOB_UNTIL_B8622460: &str = "SELECT COUNT(*) FROM jobs_claim_history_current t WHERE t.generation=$1 AND t.kind='job' AND t.at<$2 AND t.body->>'status' IN('closed','cancelled') AND NOT EXISTS(SELECT 1 FROM jobs_claim_history_current s WHERE s.generation=$1 AND s.kind IN('step','station-claim') AND s.body->>'job_id'=t.key) AND t.key IN('done-1','done-2','done-3','done-4')";

    /// Backlog b8622460, at the live system's size on 2026-12-14: about
    /// 1,600 open jobs and 48,000 steps. Every open job is older than the
    /// floor with its steps untouched since, which is the pile that an idle
    /// pass must not read; 1,600 finished jobs of 14 steps have expired and
    /// as many have not. What this pins is the shape, never a time
    /// (97a5a57d): each rule reads rows in proportion to the rows it may
    /// delete, with the backlog standing and after it has drained, under
    /// the custom and the generic plan a prepared statement settles on.
    #[tokio::test]
    async fn every_retention_rule_reads_what_expired_not_what_is_retained() {
        let db = boss_testing::TestDb::new().await;
        let now = Utc::now();
        for sql in [
            "INSERT INTO jobs_claim_history_head(singleton,seq,at,observed) VALUES(true,200000,$1,true)",
            // One fact every ten seconds or so; a third have expired.
            "INSERT INTO jobs_claim_history_facts SELECT 0,n,md5('e'||n)::uuid,repeat(md5('f'||n),8),$1-make_interval(hours=>252)*(1-n/60000.0) FROM generate_series(1,60000) n",
            "INSERT INTO jobs_claim_history_groups SELECT 0,md5('g'||n)::uuid,n,n+1,'original' FROM generate_series(1,59999,2) n",
            "INSERT INTO jobs_claim_history_rows SELECT 0,j.kind,j.key,j.seq,j.at,j.body FROM(
                SELECT 'job' AS kind,c.name||'-'||n AS key,c.base+n AS seq,$1-c.age+make_interval(secs=>n) AS at,jsonb_build_object('status',c.status) AS body
                    FROM(VALUES('open',60000,interval '400 h','open'),('done',70000,interval '300 h','closed'),('late',80000,interval '20 h','closed')) c(name,base,age,status),generate_series(1,1600) n
                UNION ALL SELECT 'step',c.name||'-'||n||'-'||s,c.base+n*10+v,$1-c.age+make_interval(secs=>n+v),jsonb_build_object('status',c.status,'job_id',c.name||'-'||n,'waiting_on',NULL,'pad',repeat('p',200))
                    FROM(VALUES('open',90000,interval '390 h','pending'),('done',110000,interval '310 h','completed'),('late',130000,interval '30 h','completed')) c(name,base,age,status),generate_series(1,1600) n,generate_series(1,14) s,generate_series(0,1) v
                UNION ALL SELECT 'station-claim',c.name||'-'||n||'-1',c.base+n,$1-c.age,jsonb_build_object('job_id',c.name||'-'||n)
                    FROM(VALUES('done',150000,interval '310 h'),('late',160000,interval '30 h')) c(name,base,age),generate_series(1,1600) n
                UNION ALL SELECT 'acquisition','acq-'||n,170000+n,$1-make_interval(hours=>n/10),jsonb_build_object('active',false,'stock_obligations','[]'::jsonb) FROM generate_series(1,4000) n
                UNION ALL SELECT 'refusal','ref-'||n,180000+n,$1-make_interval(hours=>n/10),'{}'::jsonb FROM generate_series(1,4000) n) j",
            "INSERT INTO jobs_claim_history_current SELECT DISTINCT ON(kind,key) * FROM jobs_claim_history_rows WHERE $1::timestamptz IS NOT NULL ORDER BY kind,key,seq DESC",
        ] {
            sqlx::query(sql).bind(now).execute(&db.pool).await.unwrap();
        }
        for table in ["facts", "groups", "rows", "current"] {
            sqlx::query(&format!("ANALYZE jobs_claim_history_{table}"))
                .execute(&db.pool)
                .await
                .unwrap();
        }
        let history = PgClaimsHistory::for_fold_fixture(db.pool.clone());
        let cursor = history.cursor().await.unwrap();
        // The control, without the index this rule was missing, reads every
        // retained step and claim to judge four jobs.
        let mut tx = db.pool.begin().await.unwrap();
        sqlx::query("DROP INDEX jobs_claim_history_current_of_a_job")
            .execute(&mut *tx)
            .await
            .unwrap();
        let plan: serde_json::Value = sqlx::query_scalar(&format!(
            "EXPLAIN(ANALYZE,FORMAT JSON) {FINISHED_JOB_UNTIL_B8622460}"
        ))
        .bind(0_i64)
        .bind(now)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        let control = rows_scanned(&plan);
        tx.rollback().await.unwrap();
        println!("RETENTION_PLAN control rows_scanned={control}");
        // A rule may read a few rows for each it deletes, and the open jobs
        // older than the floor once; a pass over any table is 30,000 rows.
        let mut read_everywhere = Vec::new();
        for state in ["backlog", "drained"] {
            for rule in BEFORE_WALK.iter().chain(AFTER_WALK) {
                let cut = match rule.cut {
                    Cut::None => "",
                    Cut::Floor => ",now()-interval '168 h'",
                    Cut::Metrics => ",now()-interval '336 h'",
                };
                let types = if cut.is_empty() { "" } else { ",timestamptz" };
                read_everywhere.push((state, rule.name, rule.sql, types, cut.to_owned()));
            }
            read_everywhere.push((
                state,
                "superseded row versions",
                SUPERSEDED,
                ",timestamptz,timestamptz,bigint,bigint",
                ",now()-interval '168 h',PLACE,1024".to_owned(),
            ));
        }
        for (state, name, sql, types, args) in read_everywhere {
            if state == "drained" {
                while history.prune(cursor, now, 1024).await.unwrap() == 1024 {}
            }
            let (at, seq): (DateTime<Utc>, i64) =
                sqlx::query_as("SELECT superseded_at,superseded_seq FROM jobs_claim_history_head")
                    .fetch_one(&db.pool)
                    .await
                    .unwrap();
            let args = args.replace("PLACE", &format!("'{}',{seq}", at.to_rfc3339()));
            let mut tx = db.pool.begin().await.unwrap();
            sqlx::query(&format!("PREPARE retention(bigint,bigint{types}) AS {sql}"))
                .execute(&mut *tx)
                .await
                .unwrap();
            for mode in ["force_custom_plan", "force_generic_plan"] {
                sqlx::query(&format!("SET LOCAL plan_cache_mode={mode}"))
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                sqlx::query("SAVEPOINT standing")
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                let plan: serde_json::Value = sqlx::query_scalar(&format!(
                    "EXPLAIN(ANALYZE,FORMAT JSON) EXECUTE retention(0,1024{args})"
                ))
                .fetch_one(&mut *tx)
                .await
                .unwrap();
                sqlx::query("ROLLBACK TO standing")
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                let read = rows_scanned(&plan);
                println!(
                    "RETENTION_PLAN {state} {name} mode={mode} rows_scanned={read} ms={}",
                    plan[0]["Execution Time"]
                );
                let bound = if state == "backlog" {
                    15_000.0
                } else {
                    5_000.0
                };
                assert!(
                    read < bound,
                    "{name} under {mode} with the backlog {state} read {read} rows: {plan}"
                );
            }
            sqlx::query("DEALLOCATE retention")
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.rollback().await.unwrap();
        }
        assert!(
            control > 40_000.0,
            "the fixture no longer shows the old shape's cost: {control}"
        );
        // What is left is what was not expired, and nothing else.
        let left: Vec<(String, String, i64)> = sqlx::query_as("SELECT kind,split_part(key,'-',1),COUNT(*) FROM jobs_claim_history_current WHERE kind IN('job','step') GROUP BY 1,2 ORDER BY 1,2")
            .fetch_all(&db.pool).await.unwrap();
        let expect = |kind: &str, name: &str, n| (kind.to_owned(), name.to_owned(), n);
        assert_eq!(
            left,
            [
                expect("job", "late", 1600),
                expect("job", "open", 1600),
                expect("step", "late", 22_400),
                expect("step", "open", 22_400),
            ]
        );
    }
}
