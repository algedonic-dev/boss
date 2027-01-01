//! The records over real directories: what [`start`] creates, and the two
//! losses it must not paper over.

use super::*;
use crate::build_pool_runner::{JournalStore, parse_rows};

const INSTANCE: &str = "http://jobs.example.invalid";

fn rows() -> Vec<RunnerRow> {
    parse_rows(
        "robots:a fixture-a@example.invalid fixture-agent-a codex /fixture/a off\n\
         robots:b fixture-b@example.invalid fixture-agent-b claude /fixture/b off\n",
    )
    .unwrap()
}

/// A volume with nothing on it, and the records' place there.
fn volume() -> (tempfile::TempDir, PathBuf) {
    let volume = tempfile::tempdir().unwrap();
    let records = volume.path().join("pool-runners");
    (volume, records)
}

/// Name `row`'s pool in the journal, as its first reservation would.
fn journalled(records: &Path, row: &RunnerRow) {
    let mut door = FileJournalStore::new(records, INSTANCE, row.identity());
    assert_eq!(door.load(), Ok(None));
    let journal = PullJournal::new(row.identity());
    assert_eq!(door.compare_and_set(None, &journal), Ok(true));
}

/// Put a start in `row`'s ledger, as a robot's would.
fn started(records: &Path, row: &RunnerRow, attempt: u64) {
    let robots = ledger(records, &row.pool).join("robots");
    std::fs::create_dir(robots.join(format!("{attempt}-1"))).unwrap();
}

#[test]
fn one_act_starts_every_record_and_asking_again_starts_none() {
    let (_volume, records) = volume();
    let rows = rows();
    let nothing = held(&records, INSTANCE, rows[0].identity()).unwrap();
    assert_eq!((nothing.journal, nothing.starts), (None, None));
    assert!(!records.exists(), "a read created the records");

    let created = start(&records, INSTANCE, &rows).unwrap();
    assert_eq!(
        created,
        [
            records.join("robots+a"),
            records.join("robots+b"),
            records.clone()
        ]
    );
    for row in &rows {
        let held = held(&records, INSTANCE, row.identity()).unwrap();
        assert_eq!(held.journal, Some(None));
        assert_eq!(held.starts, Some(BTreeSet::new()));
    }
    assert_eq!(start(&records, INSTANCE, &rows), Ok(vec![]));
}

#[test]
fn a_row_added_later_gets_its_ledger_beside_the_journal_that_stands() {
    let (_volume, records) = volume();
    let rows = rows();
    start(&records, INSTANCE, &rows[..1]).unwrap();
    journalled(&records, &rows[0]);
    started(&records, &rows[0], 1);
    assert_eq!(
        start(&records, INSTANCE, &rows),
        Ok(vec![records.join("robots+b")])
    );
    let held = held(&records, INSTANCE, rows[0].identity()).unwrap();
    assert_eq!(
        held.journal,
        Some(Some(PullJournal::new(rows[0].identity())))
    );
    assert_eq!(held.starts, Some(BTreeSet::from([1])));
}

#[test]
fn a_ledger_with_starts_beside_no_journal_is_a_lost_journal() {
    let (_volume, records) = volume();
    let rows = rows();
    start(&records, INSTANCE, &rows[1..]).unwrap();
    started(&records, &rows[1], 3);
    std::fs::remove_file(records.join("pull-journals.json")).unwrap();
    let why = start(&records, INSTANCE, &rows).unwrap_err();
    assert!(why.contains("the journal was lost"), "{why}");
    // The first row's ledger was missing too, and nothing was created.
    assert!(!records.join("robots+a").exists());
    assert!(!records.join("pull-journals.json").exists());
}

#[test]
fn a_journal_that_names_a_pool_with_no_ledger_is_a_lost_ledger() {
    let (_volume, records) = volume();
    let rows = rows();
    start(&records, INSTANCE, &rows[1..]).unwrap();
    journalled(&records, &rows[1]);
    std::fs::rename(records.join("robots+b"), records.join("elsewhere")).unwrap();
    let why = start(&records, INSTANCE, &rows).unwrap_err();
    assert!(why.contains("the ledger was lost"), "{why}");
    assert!(!records.join("robots+a").exists());
}

#[test]
fn a_ledger_or_a_journal_of_another_is_refused() {
    let (_volume, records) = volume();
    let rows = rows();
    start(&records, INSTANCE, &rows).unwrap();
    let why = held(&records, "http://other.example.invalid", rows[0].identity()).unwrap_err();
    assert!(why.contains(INSTANCE), "{why}");
    let mut moved = rows[0].clone();
    moved.account = "fixture-c@example.invalid".into();
    let why = held(&records, INSTANCE, moved.identity()).unwrap_err();
    assert!(why.contains("is the ledger of"), "{why}");
}

/// A reader never holds the locks a runner takes and refuses without.
#[test]
fn a_read_goes_on_beside_a_runner_that_holds_the_locks() {
    let (_volume, records) = volume();
    let rows = rows();
    start(&records, INSTANCE, &rows).unwrap();
    let locks: Vec<std::fs::File> = [
        records.join("pull-journals.lock"),
        records.join("robots+a/ledger.lock"),
    ]
    .iter()
    .map(|path| std::fs::File::open(path).unwrap_or_else(|why| panic!("{path:?}: {why}")))
    .collect();
    for lock in &locks {
        lock.try_lock().unwrap();
    }
    assert!(held(&records, INSTANCE, rows[0].identity()).is_ok());
    let mut door = FileJournalStore::new(&records, INSTANCE, rows[0].identity());
    assert!(door.load().is_err(), "the lock was not held");
}
