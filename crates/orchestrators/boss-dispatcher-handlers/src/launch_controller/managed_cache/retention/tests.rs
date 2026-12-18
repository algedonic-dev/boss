use super::*;

fn nonce(n: u8) -> Uuid {
    Uuid::from_bytes([n; 16])
}
fn id(text: &str) -> Id {
    Id::parse(text).unwrap()
}
fn renewed(n: u8) -> Id {
    id(&nonce(n).to_string())
}
fn print(label: &str) -> Fingerprint {
    Fingerprint::parse(&crate::launch_controller::hash(label.as_bytes())).unwrap()
}
fn copy(place: Place) -> RetainedCopy {
    RetainedCopy {
        sha256: print(&place.file()),
        place,
        bytes: 7,
    }
}
/// Every copy one finished renewal leaves.
fn renewal(n: u8) -> Vec<RetainedCopy> {
    [
        Place::Uploaded,
        Place::RenewalInput,
        Place::RefreshResponse,
        Place::Replacement,
        Place::Collected,
        Place::Published,
    ]
    .into_iter()
    .map(|place| copy(place(nonce(n))))
    .collect()
}
fn login(id: Id, previous: Option<Id>) -> Login {
    Login { id, previous }
}
/// "first" was installed, then renewed by 1, by 2 and by 3. 3 is in use.
fn known() -> Known {
    let mut copies = vec![copy(Place::Installed(id("first")))];
    copies.extend((1..=3).flat_map(renewal));
    Known {
        credential: id("dedicated-managed-login"),
        copies: Ok(copies),
        logins: Ok(vec![
            login(id("first"), None),
            login(renewed(1), Some(id("first"))),
            login(renewed(2), Some(renewed(1))),
            login(renewed(3), Some(renewed(2))),
        ]),
        selected: Ok(renewed(3)),
        in_use: Ok(Some(in_use(3))),
        quarantines: Ok(vec![]),
    }
}
fn in_use(n: u8) -> InUse {
    InUse {
        login: renewed(n),
        copy: print(&Place::Published(nonce(n)).file()),
        acknowledgement: print("acknowledgement"),
    }
}
fn select(known: &mut Known, n: u8) {
    known.selected = Ok(renewed(n));
    known.in_use = Ok(Some(in_use(n)));
}
/// Renewal `n` of `locked` went wrong, leaving the copies a renewal has before
/// anything is collected.
fn lock(known: &mut Known, n: u8, locked: Id, resolution: Option<Resolution>) {
    known
        .copies
        .as_mut()
        .unwrap()
        .extend(renewal(n).into_iter().take(4));
    known.quarantines.as_mut().unwrap().push(Quarantine {
        renewal: nonce(n),
        locked,
        resolution,
    });
}
fn resolved(resumed: Id) -> Option<Resolution> {
    Some(Resolution {
        resumed,
        record: print("resolution"),
    })
}
/// A later renewal, published and confirmed in use.
fn renew(known: &mut Known, n: u8, from: Id) {
    known.copies.as_mut().unwrap().extend(renewal(n));
    known
        .logins
        .as_mut()
        .unwrap()
        .push(login(renewed(n), Some(from)));
    select(known, n);
}
fn judged(known: &Known) -> (BTreeMap<String, KeptBecause>, BTreeMap<String, Retirement>) {
    let Plan::Judged { kept, retired } = judge(known) else {
        panic!("kept everything: {:?}", judge(known))
    };
    let kept: BTreeMap<_, _> = kept.into_iter().collect();
    let retired: BTreeMap<_, _> = retired.into_iter().map(|r| (r.file.clone(), r)).collect();
    // Every copy is answered for exactly once, whatever the case.
    let answered: BTreeSet<_> = kept.keys().chain(retired.keys()).cloned().collect();
    let files: BTreeSet<_> = known
        .copies
        .as_ref()
        .unwrap()
        .iter()
        .map(|c| c.place.file())
        .collect();
    assert_eq!(answered, files);
    assert_eq!(kept.len() + retired.len(), files.len());
    (kept, retired)
}
fn files(places: impl IntoIterator<Item = Place>) -> BTreeSet<String> {
    places.into_iter().map(|p| p.file()).collect()
}
fn names<T>(map: &BTreeMap<String, T>) -> BTreeSet<String> {
    map.keys().cloned().collect()
}

#[test]
fn only_copies_older_than_the_one_before_the_login_in_use_go() {
    let (kept, retired) = judged(&known());
    assert_eq!(
        names(&retired),
        files([
            Place::Installed(id("first")),
            Place::Uploaded(nonce(1)),
            Place::RenewalInput(nonce(1)),
            Place::RefreshResponse(nonce(1)),
            Place::Replacement(nonce(1)),
            Place::Collected(nonce(1)),
            Place::Published(nonce(1)),
            // What renewal 2 was given is still login 1.
            Place::Uploaded(nonce(2)),
            Place::RenewalInput(nonce(2)),
        ])
    );
    // What renewal 3 was given is login 2, the one before.
    assert_eq!(
        kept[&Place::RenewalInput(nonce(3)).file()],
        KeptBecause::OneBeforeIt
    );
    assert_eq!(
        kept[&Place::Published(nonce(2)).file()],
        KeptBecause::OneBeforeIt
    );
    assert_eq!(kept[&Place::Published(nonce(3)).file()], KeptBecause::InUse);
    assert!(
        retired
            .values()
            .all(|r| r.why == WentBecause::OlderThanTheOneBefore)
    );
}

#[test]
fn with_two_logins_both_stay() {
    let mut known = known();
    let first = |c: &RetainedCopy| c.place.renewal().is_none_or(|n| n == nonce(1));
    known.copies.as_mut().unwrap().retain(first);
    known.logins.as_mut().unwrap().truncate(2);
    select(&mut known, 1);
    assert!(judged(&known).1.is_empty());
}

#[test]
fn an_older_copy_waits_for_a_newer_login_to_be_confirmed_in_use() {
    // Nothing acknowledged; then 3 selected while only 2 is acknowledged.
    let mut none = known();
    none.in_use = Ok(None);
    let mut behind = known();
    behind.in_use = Ok(Some(in_use(2)));
    for known in [none, behind] {
        assert_eq!(judge(&known), Plan::KeepEverything(Doubt::Unacknowledged));
    }
}

#[test]
fn a_first_login_has_none_before_it_and_keeps_everything() {
    let mut known = known();
    known.logins.as_mut().unwrap()[3].previous = None;
    assert_eq!(judge(&known), Plan::KeepEverything(Doubt::NoneBefore));
}

#[test]
fn any_part_that_cannot_be_read_keeps_every_copy_and_is_named() {
    let cases: [(&str, fn(&mut Known)); 5] = [
        ("copies", |k| k.copies = Err(CacheError::Unavailable)),
        ("logins", |k| k.logins = Err(CacheError::Unavailable)),
        ("selected login", |k| {
            k.selected = Err(CacheError::Unavailable)
        }),
        ("acknowledgement", |k| {
            k.in_use = Err(CacheError::Unavailable)
        }),
        ("quarantines", |k| {
            k.quarantines = Err(CacheError::Unavailable)
        }),
    ];
    for (part, change) in cases {
        let mut known = known();
        change(&mut known);
        assert_eq!(
            judge(&known),
            Plan::KeepEverything(Doubt::Unreadable(part)),
            "{part}"
        );
    }
}

#[test]
fn an_ambiguous_history_keeps_every_copy() {
    let cases: [(&str, fn(&mut Known)); 8] = [
        ("a login recorded twice", |k| {
            let logins = k.logins.as_mut().unwrap();
            logins.push(logins[1].clone());
        }),
        ("a line that ends in an unrecorded login", |k| {
            k.logins.as_mut().unwrap().remove(0);
        }),
        ("a login in use that was never published", |k| {
            k.logins.as_mut().unwrap().pop();
        }),
        ("a line that returns to itself", |k| {
            k.logins.as_mut().unwrap()[0].previous = Some(renewed(2));
        }),
        ("a file listed twice", |k| {
            let copies = k.copies.as_mut().unwrap();
            copies.push(copies[1].clone());
        }),
        ("a renewal nothing accounts for", |k| {
            k.copies.as_mut().unwrap().extend(renewal(9));
        }),
        ("a renewal locked twice", |k| {
            lock(k, 9, renewed(3), None);
            let quarantines = k.quarantines.as_mut().unwrap();
            quarantines.push(quarantines[0].clone());
        }),
        ("a lock that names another login than its renewal", |k| {
            let locked = renewed(1);
            k.quarantines.as_mut().unwrap().push(Quarantine {
                renewal: nonce(3),
                locked,
                resolution: None,
            });
        }),
    ];
    for (case, change) in cases {
        let mut known = known();
        change(&mut known);
        assert!(
            matches!(judge(&known), Plan::KeepEverything(Doubt::Ambiguous(_))),
            "{case}: {:?}",
            judge(&known)
        );
    }
}

#[test]
fn nothing_goes_unless_both_kept_logins_are_really_held() {
    for n in [2, 3] {
        let mut known = known();
        let published = Place::Published(nonce(n));
        known
            .copies
            .as_mut()
            .unwrap()
            .retain(|c| c.place != published);
        assert!(matches!(
            judge(&known),
            Plan::KeepEverything(Doubt::NotHeld(_))
        ));
    }
    // Held, but not the bytes the acknowledgement confirmed.
    let mut known = known();
    known.in_use.as_mut().unwrap().as_mut().unwrap().copy = print("other bytes");
    assert!(matches!(
        judge(&known),
        Plan::KeepEverything(Doubt::NotHeld(_))
    ));
}

#[test]
fn a_locked_logins_copies_stay_while_other_older_copies_go() {
    // Renewal 4 of login 1 went wrong long ago and was never resolved.
    let mut known = known();
    lock(&mut known, 4, renewed(1), None);
    let (kept, retired) = judged(&known);
    for place in [
        Place::Published(nonce(1)),
        Place::RenewalInput(nonce(2)),
        Place::RenewalInput(nonce(4)),
        Place::RefreshResponse(nonce(4)),
        Place::Replacement(nonce(4)),
    ] {
        assert_eq!(
            kept[&place.file()],
            KeptBecause::LockedLoginUnresolved,
            "{place:?}"
        );
    }
    // Login "first", and what renewal 1 was given, are older and not locked.
    assert_eq!(
        names(&retired),
        files([
            Place::Installed(id("first")),
            Place::Uploaded(nonce(1)),
            Place::RenewalInput(nonce(1)),
        ])
    );
}

#[test]
fn a_resolved_lock_releases_its_copies_once_a_later_login_is_in_use() {
    // Renewal 4 of login 3 went wrong. The stream went on from login 3.
    let mut known = known();
    lock(&mut known, 4, renewed(3), resolved(renewed(3)));
    let (kept, retired) = judged(&known);
    // The refused renewal may hold the only live refresh token until then.
    assert_eq!(
        kept[&Place::Replacement(nonce(4)).file()],
        KeptBecause::NothingNewerSinceResolution
    );
    assert_eq!(retired.len(), 9);

    renew(&mut known, 5, renewed(3));
    let (kept, retired) = judged(&known);
    for place in [
        Place::RefreshResponse(nonce(4)),
        Place::Replacement(nonce(4)),
    ] {
        let went = &retired[&place.file()];
        assert_eq!(went.why, WentBecause::LockedLoginResolved);
        assert_eq!(went.resolution_sha256, vec![print("resolution")]);
    }
    // Login 3 was locked too, but it is now the one before.
    assert_eq!(
        kept[&Place::Published(nonce(3)).file()],
        KeptBecause::OneBeforeIt
    );
    assert_eq!(
        kept[&Place::RenewalInput(nonce(4)).file()],
        KeptBecause::OneBeforeIt
    );

    // An unresolved lock on the same login holds it when it would go.
    renew(&mut known, 6, renewed(5));
    assert!(
        judged(&known)
            .1
            .contains_key(&Place::Published(nonce(3)).file())
    );
    lock(&mut known, 7, renewed(3), None);
    assert_eq!(
        judged(&known).0[&Place::Published(nonce(3)).file()],
        KeptBecause::LockedLoginUnresolved
    );
}

#[test]
fn a_stream_resumed_elsewhere_releases_a_lock_only_after_its_own_renewal() {
    // Login 3 was locked and the stream resumed from the older login 2: in use
    // again, but nothing newer than the locked login is.
    let mut known = known();
    lock(&mut known, 4, renewed(3), resolved(renewed(2)));
    select(&mut known, 2);
    let (kept, _) = judged(&known);
    for place in [Place::Published(nonce(3)), Place::Replacement(nonce(4))] {
        assert_eq!(
            kept[&place.file()],
            KeptBecause::NothingNewerSinceResolution
        );
    }
    renew(&mut known, 5, renewed(2));
    let (_, retired) = judged(&known);
    for place in [Place::Published(nonce(3)), Place::Replacement(nonce(4))] {
        assert_eq!(retired[&place.file()].why, WentBecause::LockedLoginResolved);
    }

    // A resolution naming a login off the line in use settles nothing.
    let mut astray = known;
    astray.quarantines.as_mut().unwrap()[0].resolution = resolved(id("elsewhere"));
    assert_eq!(
        judged(&astray).0[&Place::Replacement(nonce(4)).file()],
        KeptBecause::NothingNewerSinceResolution
    );
}

#[test]
fn a_published_login_off_the_line_in_use_is_not_called_older() {
    // 2 is in use and 3, published from it, waits to be selected.
    let mut known = known();
    select(&mut known, 2);
    let (kept, _) = judged(&known);
    assert_eq!(
        kept[&Place::Published(nonce(3)).file()],
        KeptBecause::NotKnownOlder
    );
}

#[test]
fn a_retirement_record_names_ids_and_fingerprints_and_no_path_or_token() {
    let (_, retired) = judged(&known());
    let record = &retired[&Place::Published(nonce(1)).file()];
    assert_eq!(
        serde_json::to_value(record).unwrap(),
        serde_json::json!({
            "schema":1,
            "credential":"dedicated-managed-login",
            "file":format!("generation-{}.auth",nonce(1)),
            "login":nonce(1).to_string(),
            "renewal":nonce(1),
            "sha256":print(&Place::Published(nonce(1)).file()),
            "bytes":7,
            "why":"older-than-the-one-before",
            "in_use":nonce(3).to_string(),
            "one_before":nonce(2).to_string(),
            "acknowledgement_sha256":print("acknowledgement"),
            "resolution_sha256":[],
        })
    );
    // A token handed over as an id or a fingerprint is refused before it can
    // be written anywhere. These are made up.
    let long = "a".repeat(65);
    for text in [
        "",
        "eyJhbGciOi.synthetic.signature",
        "rt_synthetic_refresh",
        "SYNTHETIC",
        "../installed",
        "two words",
        long.as_str(),
    ] {
        assert_eq!(Id::parse(text), Err(CacheError::InvalidBinding), "{text}");
        assert!(Fingerprint::parse(text).is_err(), "{text}");
    }
}
