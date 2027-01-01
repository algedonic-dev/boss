//! The login store's half of an acknowledgement (68e53553 S4), on the real
//! files of a synthetic login. Whose lease it is and who may ask is the other
//! half's (launch_group/inputs/tests/acknowledge.rs).
use super::super::selection::acknowledge::{Acknowledged, Asked, Unacknowledged};
use super::*;
use serde_json::{Value, json};
use std::path::PathBuf;

const NOBODY: Asked = Asked {
    admission: String::new(),
    sha256: String::new(),
};
fn asked(by: &str) -> Asked {
    Asked {
        admission: format!("launch-admission-{by}.private"),
        sha256: crate::launch_controller::hash(by.as_bytes()),
    }
}
/// A store holding one published login, still Collected.
struct Published {
    root: PathBuf,
    store: FileStore<FixtureVerifier>,
    lease: Lease,
    receipt: Receipt,
}
type Answer = Result<Acknowledged, Unacknowledged>;
fn ask<V: PrivateVerifier + 'static>(
    store: &mut FileStore<V>,
    lease: &Lease,
    receipt: &Receipt,
    by: Asked,
) -> Answer {
    let (_, binding, _, _) = super::super::super::tests::fixture();
    store.acknowledge_published(&binding, lease, receipt, by, || true)
}
/// Nobody is given a login: neither the one selected nor the one replaced.
fn leases_nothing(store: &mut FileStore<FixtureVerifier>, why: &str) {
    let (prepared, binding, _, _) = super::super::super::tests::fixture();
    let nonce = uuid::Uuid::new_v4();
    let taken = store.acquire_enrolled(&prepared, &binding, nonce);
    assert!(taken.is_err(), "{why}: leased");
}
impl Published {
    fn new() -> Self {
        let (root, mut store, lease, _) = collected_store();
        let receipt = store.publish_collected(&lease, || true).unwrap();
        Self {
            root,
            store,
            lease,
            receipt,
        }
    }
    fn acknowledge(&mut self) -> Answer {
        ask(&mut self.store, &self.lease, &self.receipt, asked("first"))
    }
    fn part(&self, name: &str) -> PathBuf {
        self.root
            .join(name.replace("{}", &self.lease.nonce.to_string()))
    }
    fn stands(&self) -> Standing<Acknowledged> {
        self.store.acknowledgement_of(&self.lease).unwrap()
    }
    /// Refused as `answer`, with every file as it was.
    fn refused(&mut self, answer: Unacknowledged, why: &str) {
        let before = whole_store(&self.root);
        assert_eq!(self.acknowledge(), Err(answer), "{why}");
        assert_eq!(whole_store(&self.root), before, "{why}");
    }
}
fn write(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap();
    // mode-bits-ok: private broker fixture files, never executable
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}
/// The store as `files` had it, and nothing else in it.
fn restore(root: &Path, files: &std::collections::BTreeMap<String, Vec<u8>>) {
    for name in names(root) {
        if !files.contains_key(&name) {
            std::fs::remove_file(root.join(name)).unwrap();
        }
    }
    for (name, bytes) in files {
        // The lock is held by its inode, and holds nothing to put back.
        if name != "lease.lock" {
            write(&root.join(name), bytes);
        }
    }
}
fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// One acknowledgement: two records and the two effects between them, every
/// original as it was, and the renewed login is what the next run is given.
#[test]
fn a_published_login_is_acknowledged_once_and_is_then_the_one_leased() {
    let mut published = Published::new();
    let (nonce, root) = (published.lease.nonce, published.root.clone());
    let before = whole_store(&root);
    assert_eq!(published.stands(), Standing::Nothing);
    leases_nothing(&mut published.store, "published and not acknowledged");
    let receipt = published.acknowledge().unwrap();
    assert_eq!(published.stands(), Standing::Whole(receipt.clone()));

    let after = whole_store(&root);
    let intent = format!("acknowledgement-{nonce}.json");
    let kept = format!("acknowledgement-{nonce}-receipt.json");
    for (name, bytes) in &after {
        match name.as_str() {
            "selected.json" | "state.json" => assert_ne!(bytes, &before[name]),
            name if name == intent || name == kept => assert!(!before.contains_key(name)),
            name => assert_eq!(bytes, &before[name], "{name}"),
        }
    }
    assert_eq!(after.len(), before.len() + 2);
    let hash = |name: &str| crate::launch_controller::hash(&after[name]);
    assert_eq!(
        serde_json::from_slice::<Value>(&after[&kept]).unwrap(),
        json!({"schema":1,"run":published.lease.run,"nonce":nonce,
            "generation":nonce.to_string(),
            "publication_sha256":hash(&format!("publication-{nonce}-receipt.json")),
            "intent_sha256":hash(&intent),
            "selected_sha256":hash("selected.json"),
            "ready_sha256":hash("state.json")})
    );
    assert_eq!(after[&kept], serde_json::to_vec(&receipt).unwrap());
    let written: Value = serde_json::from_slice(&after[&intent]).unwrap();
    assert_eq!(written["asked"], json!(asked("first")));
    assert_eq!(
        written["before"],
        serde_json::from_slice::<Value>(&before["selected.json"]).unwrap(),
        "the selection it replaced is not kept"
    );
    for name in [&intent, &kept, "selected.json", "state.json"] {
        assert!(!String::from_utf8_lossy(&after[name]).contains("synthetic private"));
    }

    // Asked again, by whoever: the same receipt, and not a byte written.
    let again = ask(
        &mut published.store,
        &published.lease,
        &published.receipt,
        asked("second"),
    );
    assert_eq!(again.as_ref(), Ok(&receipt));
    assert_eq!(whole_store(&root), after);

    // The next run is leased the renewed login. That login renews in its
    // turn, and the first receipt still answers for the first.
    let next = collected(&mut published.store);
    assert_eq!(next.installed.generation, nonce.to_string());
    assert_eq!(published.acknowledge().as_ref(), Ok(&receipt));
    super::super::super::finish(&next, &terminal(), &mut published.store).unwrap();
    let later = published.store.publish_collected(&next, || true).unwrap();
    let by = asked("third");
    let second = ask(&mut published.store, &next, &later, by).unwrap();
    assert_ne!(second, receipt);
    let whole = whole_store(&root);
    let Published {
        store,
        lease,
        receipt: first,
        ..
    } = published;
    drop(store);
    // A broker that restarted holds no proof, and is told of both.
    let mut store = FileStore::open(&root, owner(), AwaitingVerification).unwrap();
    assert_eq!(ask(&mut store, &lease, &first, NOBODY), Ok(receipt));
    assert_eq!(ask(&mut store, &next, &later, NOBODY), Ok(second));
    assert_eq!(whole_store(&root), whole);
    let (_, binding, _, _) = super::super::super::tests::fixture();
    assert_eq!(
        store.installed_under(&binding).unwrap().generation,
        next.nonce.to_string()
    );
}

/// A caller's receipt is compared byte for byte with the kept one, before and
/// after the acknowledgement: well formed is not enough (review 2f42ee8d F1).
#[test]
fn a_receipt_one_byte_from_the_kept_one_acknowledges_nothing() {
    let mut published = Published::new();
    let kept = published.part("publication-{}-receipt.json");
    let whole: Value = read_json(&kept);
    assert_eq!(whole, json!(published.receipt));
    let run = uuid::Uuid::parse_str(&published.lease.run).unwrap();
    let mut others = Vec::new();
    for (field, value) in whole.as_object().unwrap() {
        let mut other = whole.clone();
        other[field] = match value.as_str() {
            None => json!(2),
            Some(text) => {
                let (rest, last) = text.split_at(text.len() - 1);
                json!(format!("{rest}{}", if last == "0" { "1" } else { "0" }))
            }
        };
        others.push((
            field.clone(),
            serde_json::from_value::<Receipt>(other).unwrap(),
        ));
    }
    assert_eq!(others.len(), 7);
    assert!(
        others
            .iter()
            .any(|(_, other)| other.well_formed(run, published.lease.nonce)),
        "no other receipt here is well formed"
    );
    for acknowledged in [false, true] {
        for (field, other) in &others {
            let before = whole_store(&published.root);
            assert_eq!(
                ask(&mut published.store, &published.lease, other, asked("x")),
                Err(Unacknowledged::OtherReceipt),
                "{field}, acknowledged: {acknowledged}"
            );
            assert_eq!(whole_store(&published.root), before, "{field}");
        }
        published.acknowledge().unwrap();
    }
}

/// Stopped after each write, the login is in nobody's use, every original is
/// kept, a broker with no proof adds nothing, and the one whose proof still
/// vouches for it finishes to the bytes it would have had.
#[test]
fn an_acknowledgement_stopped_between_writes_never_reads_as_one() {
    let mut published = Published::new();
    let held = whole_store(&published.root);
    // Two real stops, each right after a rename whose answer was lost.
    published.store.fail_after_rename = true;
    let mut stops = Vec::new();
    for part in ["selection", "ready"] {
        assert_eq!(
            published.acknowledge(),
            Err(Unacknowledged::Stopped(Some(Box::new(Standing::Part(
                part
            )))))
        );
        stops.push((part, whole_store(&published.root)));
    }
    published.store.fail_after_rename = false;
    let receipt = published.acknowledge().unwrap();
    let whole = whole_store(&published.root);
    // And the stop after the intent alone.
    let intent = format!("acknowledgement-{}.json", published.lease.nonce);
    let mut begun = held.clone();
    begun.insert(intent.clone(), whole[&intent].clone());
    stops.push(("intent", begun));

    let (_, binding, _, _) = super::super::super::tests::fixture();
    for (part, left) in stops {
        restore(&published.root, &left);
        assert_eq!(published.stands(), Standing::Part(part));
        for (name, bytes) in &held {
            assert!(
                &left[name] == bytes || matches!(name.as_str(), "selected.json" | "state.json"),
                "{part}: {name}"
            );
        }
        leases_nothing(&mut published.store, part);
        if part != "intent" {
            assert!(
                published.store.installed_under(&binding).is_err(),
                "{part}: a selection with no receipt was read"
            );
        }
        assert_eq!(whole_store(&published.root), left, "{part}: asking wrote");
        published.store = {
            let mut store = published.store.with_verifier(AwaitingVerification);
            assert_eq!(
                ask(
                    &mut store,
                    &published.lease,
                    &published.receipt,
                    asked("first")
                ),
                Err(Unacknowledged::Login(Withheld::Unverified)),
                "{part}"
            );
            store.with_verifier(FixtureVerifier)
        };
        assert_eq!(whole_store(&published.root), left, "{part}: unverified");
        // Finished under another admission, it still names the one that
        // began it.
        assert_eq!(
            ask(
                &mut published.store,
                &published.lease,
                &published.receipt,
                asked("later")
            ),
            Ok(receipt.clone()),
            "{part}"
        );
        assert_eq!(whole_store(&published.root), whole, "{part}");
    }
}

/// A part cut short, changed, or undone beneath the receipt is named, left as
/// found, and puts no login in use.
#[test]
fn a_part_that_is_not_the_acknowledgements_is_named_and_never_replaced() {
    let mut published = Published::new();
    let held = whole_store(&published.root);
    published.acknowledge().unwrap();
    let whole = whole_store(&published.root);
    let nonce = published.lease.nonce;
    let intent = format!("acknowledgement-{nonce}.json");
    let receipt = format!("acknowledgement-{nonce}-receipt.json");
    let (_, binding, _, _) = super::super::super::tests::fixture();

    let text = |name: &str| String::from_utf8(whole[name].clone()).unwrap();
    let other_admission = text(&intent).replace("launch-admission-first", "launch-admission-other");
    // What the intent says it replaces, changed one word at a time, in the
    // order the store writes it, so that only the word tells.
    let (head, replaces) = text(&intent)
        .split_once("\"before\":")
        .map(|(head, tail)| (head.to_string(), tail.to_string()))
        .unwrap();
    let changed = |from: &str, to: &str, times: usize| {
        let other = replaces.replacen(from, to, times);
        assert_ne!(other, replaces, "{from}");
        format!("{head}\"before\":{other}").into_bytes()
    };
    let first = read_json(&published.root.join("issuer-original.json"));
    let enrollment = crate::launch_controller::hash(&whole["issuer-original.json"]);
    let digest = first["sha256"].as_str().unwrap();
    let length = format!("\"bytes\":{}", first["bytes"]);
    let first_login = format!(
        "generation-{}.auth",
        first["enrollment"]["enrollment_operation"]
            .as_str()
            .unwrap()
    );
    let none = "0".repeat(64);
    let quarantined = serde_json::to_vec(&State::Quarantined(Lease {
        nonce: uuid::Uuid::new_v4(),
        ..published.lease.clone()
    }))
    .unwrap();
    assert_ne!(other_admission, text(&intent));
    let cut = |name: &str, at: usize| whole[name][..at].to_vec();
    // What is changed from the whole of it, whether its receipt is there, and
    // the part that is then named.
    let cases = [
        (&intent, Some(cut(&intent, 0)), true, "intent"),
        (&intent, Some(cut(&intent, 0)), false, "intent"),
        (
            &intent,
            Some(cut(&intent, whole[&intent].len() - 1)),
            false,
            "intent",
        ),
        (&intent, None, true, "intent"),
        (
            &intent,
            Some(changed("\"schema\":1", "\"schema\":2", 1)),
            false,
            "intent",
        ),
        (
            &intent,
            Some(changed(&enrollment, &none, 9)),
            false,
            "intent",
        ),
        (
            &intent,
            Some(changed("trusted-broker", "another-broker", 1)),
            false,
            "intent",
        ),
        (
            &intent,
            Some(changed(&first_login, "installed.auth", 1)),
            false,
            "intent",
        ),
        // What it says it does, changed beside a true account of what it
        // replaces.
        (
            &intent,
            Some(changed(
                &format!("generation-{nonce}.auth"),
                "installed.auth",
                1,
            )),
            false,
            "intent",
        ),
        // The login it replaces is not the one it names, or is gone.
        (
            &intent,
            Some(changed(&length, "\"bytes\":1", 1)),
            false,
            "replaced login",
        ),
        (
            &intent,
            Some(changed(digest, &none, 1)),
            false,
            "replaced login",
        ),
        (&first_login, None, false, "replaced login"),
        // Whole in itself, and not what the receipt was given for.
        (&intent, Some(other_admission.into_bytes()), true, "receipt"),
        (&receipt, Some(cut(&receipt, 0)), true, "receipt"),
        (
            &receipt,
            Some(cut(&receipt, whole[&receipt].len() - 1)),
            true,
            "receipt",
        ),
    ];
    let selected = "selected.json".to_string();
    let state = "state.json".to_string();
    let effects = [
        (
            &selected,
            Some(held["selected.json"].clone()),
            true,
            "selection",
        ),
        (
            &selected,
            Some(held["selected.json"].clone()),
            false,
            "selection",
        ),
        (&selected, Some(b"{}".to_vec()), false, "selection"),
        (&state, Some(held["state.json"].clone()), true, "ready"),
        (&state, Some(quarantined), false, "ready"),
    ];
    for (name, bytes, receipted, part) in cases.into_iter().chain(effects) {
        let why = format!("{name} beneath a receipt: {receipted}, {part}");
        restore(&published.root, &whole);
        if !receipted {
            std::fs::remove_file(published.root.join(&receipt)).unwrap();
        }
        match bytes {
            Some(bytes) => write(&published.root.join(name), &bytes),
            None => std::fs::remove_file(published.root.join(name)).unwrap(),
        }
        assert_eq!(published.stands(), Standing::Broken(part), "{why}");
        published.refused(Unacknowledged::Broken(part), &why);
        // With the first selection back, the first login is named again, and
        // the state says it is not the one that is ready.
        leases_nothing(&mut published.store, &why);
        if whole_store(&published.root)["selected.json"] != held["selected.json"] {
            assert!(published.store.installed_under(&binding).is_err(), "{why}");
        }
    }
    // There and not readable is neither lost nor changed.
    for name in [&intent, &receipt] {
        restore(&published.root, &whole);
        let open = std::fs::Permissions::from_mode(0o644);
        std::fs::set_permissions(published.root.join(name), open).unwrap();
        assert_eq!(
            published.store.acknowledgement_of(&published.lease),
            Err(Withheld::Unread)
        );
        published.refused(Unacknowledged::Login(Withheld::Unread), name);
    }
}

/// The selected login is read only beside every record that put it there.
#[test]
fn a_later_selection_is_nothing_without_each_record_beneath_it() {
    let mut published = Published::new();
    published.acknowledge().unwrap();
    let whole = whole_store(&published.root);
    let (_, binding, _, _) = super::super::super::tests::fixture();
    let nonce = published.lease.nonce;
    assert_eq!(
        published.store.installed_under(&binding).unwrap(),
        super::super::super::Installed {
            generation: nonce.to_string(),
            ..published.lease.installed.clone()
        }
    );
    for name in [
        "acknowledgement-{}.json",
        "acknowledgement-{}-receipt.json",
        "publication-{}.json",
        "publication-{}-effect.json",
        "publication-{}-receipt.json",
        "generation-{}.auth",
        "collected-{}.json",
        "collected-{}.auth",
        "issuer-original.json",
    ] {
        let path = published.part(name);
        std::fs::remove_file(&path).unwrap();
        assert!(
            published.store.installed_under(&binding).is_err(),
            "{name} is lost, and the login was still named"
        );
        leases_nothing(&mut published.store, name);
        restore(&published.root, &whole);
    }
    // Another selection than the acknowledged one, however little.
    let mut selected = read_json(&published.root.join("selected.json"));
    selected["bytes"] = json!(1);
    write(
        &published.root.join("selected.json"),
        &serde_json::to_vec(&selected).unwrap(),
    );
    assert!(published.store.installed_under(&binding).is_err());
    restore(&published.root, &whole);
    let (prepared, _, _, _) = super::super::super::tests::fixture();
    published
        .store
        .acquire_enrolled(&prepared, &binding, uuid::Uuid::new_v4())
        .unwrap();
}

/// Only a whole publication of a login that is collected now is put in use,
/// by a broker whose proof vouches for exactly its bytes.
#[test]
fn what_is_not_a_published_and_collected_login_is_not_acknowledged() {
    let mut published = Published::new();
    let whole = whole_store(&published.root);
    let intent = published.part("acknowledgement-{}.json");

    // Its publication lost, or stopped, or changed.
    for (lost, stands) in [
        (vec!["-receipt"], Standing::Part("effect")),
        (vec!["-receipt", "-effect"], Standing::Part("login")),
        (vec!["-effect"], Standing::Broken("effect")),
    ] {
        for part in &lost {
            std::fs::remove_file(published.part(&format!("publication-{{}}{part}.json"))).unwrap();
        }
        published.refused(
            Unacknowledged::Unpublished(Box::new(stands)),
            &format!("{lost:?}"),
        );
        restore(&published.root, &whole);
    }

    // The state is judged, not only the lease in it. Asking unlocks nothing.
    let state = published.root.join("state.json");
    let lease = published.lease.clone();
    for (held, answer) in [
        (State::Quarantined(lease.clone()), Withheld::Quarantined),
        (State::Leased(lease.clone()), Withheld::NotCollected),
        (
            State::Ready(lease.installed.clone()),
            Withheld::NotCollected,
        ),
    ] {
        write(&state, &serde_json::to_vec(&held).unwrap());
        published.refused(Unacknowledged::Login(answer), &format!("{held:?}"));
        assert_eq!(published.store.state().unwrap(), held);
    }
    restore(&published.root, &whole);

    // Another login selected since.
    let selected = published.root.join("selected.json");
    let mut other = read_json(&selected);
    other["installed"]["generation"] = json!(uuid::Uuid::new_v4());
    write(&selected, &serde_json::to_vec(&other).unwrap());
    published.refused(
        Unacknowledged::Login(Withheld::Disagrees("enrollment")),
        "another selection",
    );
    restore(&published.root, &whole);
    // Nobody vouches for the login now, or somebody does for another.
    let Published {
        root,
        store,
        lease,
        receipt,
    } = published;
    let mut store = store.with_verifier(AwaitingVerification);
    let unverified = Err(Unacknowledged::Login(Withheld::Unverified));
    assert_eq!(ask(&mut store, &lease, &receipt, NOBODY), unverified);
    let mut store = store.with_verifier(ReplacementVerifier);
    assert_eq!(ask(&mut store, &lease, &receipt, NOBODY), unverified);
    assert_eq!(whole_store(&root), whole);
    assert!(!intent.exists());
}

/// A group recorded under other bindings than the enrollment's is told
/// nothing of this login, before its acknowledgement or after it.
#[test]
fn other_bindings_acknowledge_nothing_and_are_given_no_receipt() {
    let mut published = Published::new();
    let (_, mut other, _, _) = super::super::super::tests::fixture();
    other.binary_version = "installed since the enrollment".into();
    for acknowledged in [false, true] {
        let before = whole_store(&published.root);
        assert_eq!(
            published.store.acknowledge_published(
                &other,
                &published.lease,
                &published.receipt,
                asked("x"),
                || true
            ),
            Err(Unacknowledged::Login(Withheld::Disagrees("lease"))),
            "acknowledged: {acknowledged}"
        );
        assert_eq!(whole_store(&published.root), before);
        published.acknowledge().unwrap();
    }
}

/// The caller's time is asked about after the verifier has answered and
/// before the first write. Late, it puts nothing in use, and a receipt already
/// kept is answered without asking.
#[test]
fn a_caller_whose_time_ran_out_while_the_login_was_judged_acknowledges_nothing() {
    let published = Published::new();
    let (_, binding, _, _) = super::super::super::tests::fixture();
    let whole = whole_store(&published.root);
    let judged = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let word = judged.clone();
    let mut store = published.store.with_verifier(Interrupted {
        asked: 1,
        act: move || word.store(true, std::sync::atomic::Ordering::SeqCst),
    });
    let (lease, receipt) = (&published.lease, &published.receipt);
    let late = store.acknowledge_published(&binding, lease, receipt, asked("late"), || {
        let answered = judged.load(std::sync::atomic::Ordering::SeqCst);
        assert!(answered, "asked before the verifier had answered");
        false
    });
    assert_eq!(late, Err(Unacknowledged::Login(Withheld::Expired)));
    assert_eq!(whole_store(&published.root), whole);

    let mut store = store.with_verifier(FixtureVerifier);
    let acknowledged = ask(&mut store, lease, receipt, asked("in time")).unwrap();
    let whole = whole_store(&published.root);
    let kept = store.acknowledge_published(&binding, lease, receipt, asked("again"), || {
        panic!("asked for a kept receipt")
    });
    assert_eq!(kept, Ok(acknowledged));
    assert_eq!(whole_store(&published.root), whole);
}

/// The lock lost while the login is judged stops it before the first write,
/// and the answer says that how far it got cannot be read.
#[test]
fn an_owner_that_lost_its_lock_acknowledges_nothing() {
    let published = Published::new();
    let whole = whole_store(&published.root);
    let lock = published.root.join("lease.lock");
    let removed = lock.clone();
    let mut store = published.store.with_verifier(Interrupted {
        asked: 1,
        act: move || std::fs::remove_file(&removed).unwrap(),
    });
    assert_eq!(
        ask(
            &mut store,
            &published.lease,
            &published.receipt,
            asked("first")
        ),
        Err(Unacknowledged::Stopped(None))
    );
    write(&lock, b"");
    assert_eq!(whole_store(&published.root), whole);
}

/// The lease a login was collected under is found by its nonce after the
/// state has moved on, and only its own witness names it.
#[test]
fn a_collection_is_found_by_its_own_nonce_and_by_nothing_else() {
    let published = Published::new();
    let nonce = published.lease.nonce;
    let found = published.store.collected_under(nonce);
    assert_eq!(found.as_ref(), Ok(&published.lease));
    let other = uuid::Uuid::new_v4();
    let under = |nonce| published.store.collected_under(nonce);
    assert_eq!(under(other), Err(Withheld::NotCollected));
    let witness = std::fs::read(published.part("collected-{}.json")).unwrap();
    let path = published.root.join(format!("collected-{other}.json"));
    write(&path, &witness);
    assert_eq!(under(other), Err(Withheld::Disagrees("collection")));
    write(&path, &witness[..witness.len() - 1]);
    assert_eq!(under(other), Err(Withheld::Unread));
}
