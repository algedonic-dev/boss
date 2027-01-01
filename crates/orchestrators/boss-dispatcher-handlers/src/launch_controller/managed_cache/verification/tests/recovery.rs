//! The judgement of a renewal's kept originals (68e53553 S4), with no store.
//! What a store does with it is tested where a group recovers one
//! (launch_group/inputs/tests/recover.rs).
use super::super::super::files::selection::recovery::Why;
use super::super::recovery::{Judged, Originals, accessed, proof};
use super::*;

type Kept = [Vec<u8>; 8];
fn at(phase: &str) -> usize {
    RENEWAL.iter().position(|name| *name == phase).unwrap()
}
/// The issuer's key, and somebody else's.
fn issuer(which: usize) -> rsa::RsaPrivateKey {
    static KEYS: std::sync::OnceLock<[rsa::RsaPrivateKey; 2]> = std::sync::OnceLock::new();
    let new = || rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).unwrap();
    KEYS.get_or_init(|| [new(), new()])[which].clone()
}
fn answer(status: u16, complete: bool, body: &Value) -> PrivateResponse {
    PrivateResponse {
        status,
        complete,
        body: serde_json::to_vec(body).unwrap(),
    }
}
/// One finished renewal: who it was for, how its two logins were signed, and
/// when it was begun.
struct Renewal {
    expected: Expected,
    signer: rsa::RsaPrivateKey,
    old: Value,
    new: Value,
    tokens: [&'static str; 4],
    began: i64,
}
impl Renewal {
    fn new(began: i64) -> Self {
        Self {
            expected: Expected {
                run: uuid::Uuid::new_v4().to_string(),
                nonce: uuid::Uuid::new_v4(),
                subject: "synthetic-subject".into(),
                workspace: "synthetic-workspace".into(),
            },
            signer: issuer(0),
            old: claims(began - 30, "original"),
            new: claims(began, "replacement"),
            tokens: ["OLD_ACCESS", "OLD_REFRESH", "NEW_ACCESS", "NEW_REFRESH"],
            began,
        }
    }
    async fn keys(&self) -> PrivateResponse {
        let (_, provider, _) = fixture_signed_by(self.signer.clone());
        provider.keys().await.unwrap()
    }
    /// What it kept, as the renewal writes it.
    async fn kept(&self) -> Kept {
        let ids = [&self.old, &self.new].map(|claims| signed(&self.signer, claims));
        let [old_access, old_refresh, access, refresh] = self.tokens;
        let login = |id: &str, access: &str, refresh: &str| {
            serde_json::to_vec(&json!({"auth_mode":"chatgpt","OPENAI_API_KEY":null,
                "tokens":{"id_token":id,"access_token":access,"refresh_token":refresh,
                    "account_id":self.expected.workspace},
                "last_refresh":"2026-01-01T00:00:00Z"}))
            .unwrap()
        };
        let original = login(&ids[0], old_access, old_refresh);
        let digest = crate::launch_controller::hash(&original);
        let keys = self.keys().await.original().unwrap();
        let account = answer(200, true, &json!({"sub":self.expected.subject}));
        let account = account.original().unwrap();
        let refreshed =
            json!({"id_token":ids[1],"access_token":access,"refresh_token":refresh,"expires_in":9});
        [
            original,
            keys.clone(),
            account.clone(),
            refresh_intent(&self.expected, self.began, &digest).unwrap(),
            answer(200, true, &refreshed).original().unwrap(),
            keys,
            account,
            login(&ids[1], access, refresh),
        ]
    }
    fn judge(&self, kept: &Kept, now: i64) -> Result<Judged, Why> {
        let read = Originals::read(|phase| Ok(kept[at(phase)].clone()));
        read.unwrap().judge(&self.expected, now)
    }
    async fn refused(&self, now: i64) -> Option<Why> {
        self.judge(&self.kept().await, now).err()
    }
}
impl Enrolled {
    /// All a renewal of this login begun at `began` would have kept.
    pub(crate) async fn renewed_at(&self, run: &str, nonce: uuid::Uuid, began: i64) -> Kept {
        let mut renewal = Renewal::new(began);
        renewal.signer = self.provider.key.clone();
        renewal.expected.run = run.into();
        renewal.expected.nonce = nonce;
        renewal.kept().await
    }
}
fn now() -> i64 {
    boss_clock_client::wall_now().timestamp()
}

/// The originals of a renewal the production door made are judged whole, and
/// the proof made of them is the one that renewal handed out.
#[tokio::test]
async fn what_a_renewal_kept_makes_its_own_proof_again() {
    let (expected, provider, mut ledger) = fixture_signed_by(issuer(0));
    let first = renew(&expected, &provider, &mut ledger).await.unwrap();
    let names: Vec<_> = ledger.records.iter().map(|(name, _)| *name).collect();
    assert_eq!(names, RENEWAL, "the originals are not what a renewal keeps");
    let originals = Originals::read(|phase| Ok(ledger.records[at(phase)].1.clone())).unwrap();
    let judged = originals.judge(&expected, now()).ok().unwrap();
    assert_eq!(judged.access(), "SYNTHETIC_NEW_ACCESS");
    let keys = provider.keys().await.unwrap();
    let expires = judged.signed_by(&keys, now()).unwrap();
    let again = proof(&expected, &originals, expires);
    assert_eq!(
        (&again.run, again.nonce, &again.original, &again.replacement),
        (&first.run, first.nonce, &first.original, &first.replacement)
    );
    assert_eq!(
        (&again.subject, again.expires, &again.initial),
        (&first.subject, first.expires, &first.initial)
    );
    assert_eq!(provider.refreshes(), 1, "judging it spent a token");
}

/// Each original in turn: cut, padded, or taken from another person's run
/// that is whole in itself. The one that does not belong is named.
#[tokio::test]
async fn each_original_is_judged_by_the_others_and_named() {
    let began = now();
    let renewal = Renewal::new(began);
    let whole = renewal.kept().await;
    assert!(renewal.judge(&whole, began).is_ok());
    let mut other = Renewal::new(began);
    other.signer = issuer(1);
    other.expected.subject = "another-subject".into();
    other.expected.workspace = "another-workspace".into();
    for claims in [&mut other.old, &mut other.new] {
        claims["sub"] = json!("another-subject");
        claims["https://api.openai.com/auth"]["chatgpt_account_id"] = json!("another-workspace");
    }
    let foreign = other.kept().await;
    assert!(other.judge(&foreign, began).is_ok());
    for phase in RENEWAL {
        let bytes = &whole[at(phase)];
        let padded = [bytes.as_slice(), b"\n"].concat();
        let mut wrong = vec![
            ("empty", Vec::new()),
            ("cut", bytes[..bytes.len() - 1].to_vec()),
            ("another run's", foreign[at(phase)].clone()),
        ];
        // The store compares the login itself with the one it collected.
        if phase != "replacement" {
            wrong.push(("padded", padded));
        }
        for (what, bytes) in wrong {
            let mut kept = whole.clone();
            kept[at(phase)] = bytes;
            assert_eq!(
                renewal.judge(&kept, began).err(),
                Some(Why::Original(phase)),
                "{phase}: {what}"
            );
        }
    }
    // One that cannot be read is named by whoever reads it, and nothing
    // after it is read.
    let mut asked = Vec::new();
    let read = Originals::read(|phase| {
        asked.push(phase);
        match phase {
            "access-before" => Err(Why::Original(phase)),
            _ => Ok(whole[at(phase)].clone()),
        }
    });
    assert_eq!(read.err(), Some(Why::Original("access-before")));
    assert_eq!(asked, RENEWAL[..3]);
}

/// Well formed, and saying something the renewal could not have gone on from.
#[tokio::test]
async fn an_original_that_says_something_else_is_named() {
    let began = now();
    let renewal = Renewal::new(began);
    let whole = renewal.kept().await;
    let digest = crate::launch_controller::hash(&whole[0]);
    let text = String::from_utf8(whole[at("refresh-intent")].clone()).unwrap();
    let intent = |from: &str, to: &str| {
        let other = text.replace(from, to);
        assert_ne!(other, text, "{from}");
        ("refresh-intent", other.into_bytes())
    };
    let account = json!({"sub":"synthetic-subject"});
    let keys: Value = serde_json::from_slice(&renewal.keys().await.body).unwrap();
    let mut unknown = keys.clone();
    unknown["keys"][0]["kid"] = json!("another-key");
    let kept = |status, complete, body: &Value| answer(status, complete, body).original().unwrap();
    let refreshed = |changed: &str| {
        let answer: Value = serde_json::from_slice(&whole[at("refresh-response")]).unwrap();
        let body = base64::engine::general_purpose::STANDARD
            .decode(answer["body_base64"].as_str().unwrap())
            .unwrap();
        let mut body: Value = serde_json::from_slice(&body).unwrap();
        body[changed] = json!("ANOTHER_TOKEN");
        ("refresh-response", kept(200, true, &body))
    };
    let mut cases = vec![
        intent(ISSUER, "https://issuer.invalid"),
        intent(CLIENT, "app_another"),
        intent("managed-refresh", "managed-login"),
        intent(&renewal.expected.run, &uuid::Uuid::new_v4().to_string()),
        intent(
            &renewal.expected.nonce.to_string(),
            &uuid::Uuid::new_v4().to_string(),
        ),
        intent("\"began\":", "\"ended\":"),
        // It is the login that is not the one named, whoever changed it.
        ("original", intent(&digest, &"0".repeat(64)).1),
        refreshed("id_token"),
        refreshed("access_token"),
        refreshed("refresh_token"),
        ("refresh-response", kept(200, false, &json!({}))),
    ];
    for phase in ["keys", "replacement-keys"] {
        cases.push((phase, kept(503, true, &keys)));
        cases.push((phase, kept(200, false, &keys)));
        cases.push((phase, kept(200, true, &json!({"keys":[]}))));
        cases.push((phase, kept(200, true, &unknown)));
    }
    for phase in ["access-before", "access-after"] {
        cases.push((phase, kept(401, true, &account)));
        cases.push((phase, kept(200, false, &account)));
        cases.push((phase, kept(200, true, &json!({"sub":"another-subject"}))));
    }
    for (index, (named, bytes)) in cases.into_iter().enumerate() {
        let mut kept = whole.clone();
        let changed = match index {
            6 => "refresh-intent",
            _ => named,
        };
        kept[at(changed)] = bytes;
        assert_eq!(
            renewal.judge(&kept, began).err(),
            Some(Why::Original(named)),
            "case {index}"
        );
    }
}

/// The renewed login is held to all the renewal held it to, and to the
/// moment. The login it replaced is not held to its age.
#[tokio::test]
async fn a_renewed_login_must_be_current_fresh_and_the_same_persons() {
    let began = now();
    let good = || Renewal::new(began);
    let expires = good().new["exp"].as_i64().unwrap();
    assert_eq!(good().refused(expires - 1).await, None);
    assert_eq!(good().refused(expires).await, Some(Why::Expired));

    let mut outlived = good();
    outlived.old = claims(began - 7200, "outlived");
    assert_eq!(outlived.refused(began).await, None);
    // Issued up to five seconds before its refresh was begun, and no more.
    for (early, answer) in [(5, None), (6, Some(Why::Original("replacement")))] {
        let mut early_one = good();
        early_one.new = claims(began - early, "early");
        assert_eq!(early_one.refused(began).await, answer, "{early}");
    }
    // A token the refresh did not replace.
    for (old, new) in [(0, 2), (1, 3)] {
        let mut unspent = good();
        unspent.tokens[new] = unspent.tokens[old];
        assert_eq!(
            unspent.refused(began).await,
            Some(Why::Original("replacement"))
        );
    }
    let mut same = good();
    same.new = same.old.clone();
    assert_eq!(
        same.refused(began).await,
        Some(Why::Original("replacement"))
    );
    for (claim, value, old, new) in [
        ("sub", json!("another-subject"), "original", "replacement"),
        (
            "https://api.openai.com/auth",
            json!({"chatgpt_account_id":"another-workspace"}),
            "original",
            "replacement",
        ),
        ("aud", json!("app_another"), "keys", "replacement-keys"),
        (
            "iss",
            json!("https://issuer.invalid"),
            "keys",
            "replacement-keys",
        ),
        ("iat", json!(began + 60), "keys", "replacement-keys"),
    ] {
        let mut changed = good();
        changed.old[claim] = value.clone();
        let refused = changed.refused(began).await;
        assert_eq!(refused, Some(Why::Original(old)), "old {claim}");
        let mut changed = good();
        changed.new[claim] = value;
        let refused = changed.refused(began).await;
        assert_eq!(refused, Some(Why::Original(new)), "new {claim}");
    }
}

/// What the provider answers now is judged beside the originals, never
/// instead of them, and it is named when it does not confirm them.
#[tokio::test]
async fn todays_answers_must_confirm_both_logins() {
    let began = now();
    let renewal = Renewal::new(began);
    let judged = renewal.judge(&renewal.kept().await, began).ok().unwrap();
    let keys: Value = serde_json::from_slice(&renewal.keys().await.body).unwrap();
    let expires = renewal.new["exp"].as_i64().unwrap();
    let ask = |answer: &PrivateResponse, now| judged.signed_by(answer, now);
    let whole = answer(200, true, &keys);
    assert_eq!(ask(&whole, expires - 1), Ok(expires));
    assert_eq!(ask(&whole, expires), Err(Why::Expired));
    let mut unknown = keys.clone();
    unknown["keys"][0]["kid"] = json!("another-key");
    let mut elsewhere = Renewal::new(began);
    elsewhere.signer = issuer(1);
    for (what, answer) in [
        ("failed", answer(503, true, &keys)),
        ("cut", answer(200, false, &keys)),
        ("empty", answer(200, true, &json!({"keys":[]}))),
        ("an unknown key", answer(200, true, &unknown)),
        ("a wrong signature", elsewhere.keys().await),
    ] {
        assert_eq!(ask(&answer, began), Err(Why::Provider("keys")), "{what}");
    }
    // A key set that knows only one of the two.
    for (old, new) in [(0, 1), (1, 0)] {
        let mut split = Renewal::new(began);
        let mut kept = split.kept().await;
        split.signer = issuer(1);
        let theirs = split.kept().await;
        let foreign = |phase| theirs[at(phase)].clone();
        if old == 1 {
            for phase in ["original", "keys", "refresh-intent"] {
                kept[at(phase)] = foreign(phase);
            }
        } else {
            for phase in ["refresh-response", "replacement-keys", "replacement"] {
                kept[at(phase)] = foreign(phase);
            }
        }
        let judged = split.judge(&kept, began).ok().unwrap();
        assert_eq!(
            judged.signed_by(&whole, began),
            Err(Why::Provider("keys")),
            "old by {old}, new by {new}"
        );
    }
    let account = |subject: &str| json!({"sub":subject});
    let right = account("synthetic-subject");
    let ask = |answer| accessed(&answer, &renewal.expected);
    assert_eq!(ask(answer(200, true, &right)), Ok(()));
    for (what, answer) in [
        ("refused", answer(401, true, &right)),
        ("cut", answer(200, false, &right)),
        ("another's", answer(200, true, &account("another-subject"))),
        ("nobody's", answer(200, true, &json!({}))),
    ] {
        assert_eq!(ask(answer), Err(Why::Provider("access")), "{what}");
    }
}
