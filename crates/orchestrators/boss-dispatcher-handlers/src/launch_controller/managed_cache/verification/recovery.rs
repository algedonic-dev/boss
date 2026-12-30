//! A finished renewal judged again from the originals it kept (68e53553 S4;
//! ported from the saved ref feat/verify-managed-issuer-publication at
//! 4409719770, managed_cache/verification/recovery.rs). A renewal spends its
//! refresh token once and hands its proof to the broker that asked. One that
//! restarted has only the files, and this is what they have to say, together
//! and beside what the provider answers now, before they are a proof again.
//!
//! The files prove nothing by being there. Each is judged as the renewal
//! judged it, and against the others, and the first one that does not agree
//! is named. Only the provider's two reads are asked again: `Reads` has no
//! refresh, so nothing here could spend a token.
//!
//! No file is touched here. The store reads and keeps them
//! (files/selection/recovery.rs).
use super::super::files::selection::recovery::Why;
use super::*;

/// The eight originals of one renewal, in the order of `RENEWAL`. Private
/// bytes: no Debug, and nothing here carries one into an answer.
#[derive(PartialEq, Eq)]
pub(crate) struct Originals([Vec<u8>; 8]);
impl Originals {
    pub(crate) fn read(
        mut kept: impl FnMut(&'static str) -> Result<Vec<u8>, Why>,
    ) -> Result<Self, Why> {
        let mut read = [const { Vec::new() }; 8];
        for (original, phase) in read.iter_mut().zip(RENEWAL) {
            *original = kept(phase)?;
        }
        Ok(Self(read))
    }
    pub(crate) fn replacement(&self) -> &[u8] {
        &self.0[7]
    }

    /// What these say of the renewal `expected` names, if they agree. The
    /// renewed login must be current at `now`. The one it replaces need not
    /// be: its age proves nothing (David, 2026-12-16, 68e53553), so it is
    /// judged at the moment it was spent.
    pub(crate) fn judge(&self, expected: &Expected, now: i64) -> Result<Judged, Why> {
        let [
            original,
            keys,
            access_before,
            intent,
            answer,
            replacement_keys,
            access_after,
            replacement,
        ] = &self.0;
        let not = |phase| move |_: CacheError| Why::Original(phase);
        let (began, input) = begun(intent, expected).map_err(not("refresh-intent"))?;
        if input != crate::launch_controller::hash(original) {
            return Err(Why::Original("original"));
        }
        let old = cache(original, expected).map_err(not("original"))?.tokens;
        let new = cache(replacement, expected)
            .map_err(not("replacement"))?
            .tokens;
        let answer = kept(answer)
            .and_then(|answer| answer.object())
            .map_err(not("refresh-response"))?;
        if [
            ("id_token", &new.id_token),
            ("access_token", &new.access_token),
            ("refresh_token", &new.refresh_token),
        ]
        .into_iter()
        .any(|(name, token)| answer[name].as_str() != Some(token.as_str()))
        {
            return Err(Why::Original("refresh-response"));
        }
        let signed = |phase, set: &[u8], login, token: &str, at| {
            let signed = kept(set)
                .and_then(|set| signed_claims(token, &key_set(&set)?, at))
                .map_err(not(phase))?;
            signed.belongs_to(expected).map_err(not(login))?;
            Ok(signed)
        };
        signed("keys", keys, "original", &old.id_token, began)?;
        let renewed = signed(
            "replacement-keys",
            replacement_keys,
            "replacement",
            &new.id_token,
            now,
        )?;
        replacement_freshness(&old, &new, renewed.issued, began).map_err(not("replacement"))?;
        for (phase, access) in [
            ("access-before", access_before),
            ("access-after", access_after),
        ] {
            kept(access)
                .and_then(|access| names_subject(&access, expected))
                .map_err(not(phase))?;
        }
        if renewed.expires <= now {
            return Err(Why::Expired);
        }
        Ok(Judged { old, new, began })
    }
}
/// An answer as `retain` wrote it, to the byte. Whether it is a whole and
/// good one, its reader asks.
fn kept(bytes: &[u8]) -> Result<PrivateResponse, CacheError> {
    #[derive(Deserialize)]
    struct Kept {
        status: u16,
        complete: bool,
        body_base64: String,
    }
    let kept: Kept = serde_json::from_slice(bytes).map_err(|_| CacheError::InvalidBinding)?;
    let answer = PrivateResponse {
        status: kept.status,
        complete: kept.complete,
        body: base64::engine::general_purpose::STANDARD
            .decode(kept.body_base64)
            .map_err(|_| CacheError::InvalidBinding)?,
    };
    if answer.original()? != bytes {
        return Err(CacheError::InvalidBinding);
    }
    Ok(answer)
}
/// When the refresh was begun and the digest of the login it was begun on,
/// from the one intent a renewal for `expected` could have written.
fn begun(intent: &[u8], expected: &Expected) -> Result<(i64, String), CacheError> {
    let said: Value = serde_json::from_slice(intent).map_err(|_| CacheError::InvalidBinding)?;
    let (Some(began), Some(input)) = (said["began"].as_i64(), said["input_sha256"].as_str()) else {
        return Err(CacheError::InvalidBinding);
    };
    if refresh_intent(expected, began, input)? != intent {
        return Err(CacheError::InvalidBinding);
    }
    Ok((began, input.to_owned()))
}

/// Originals that agree. They are still only what the disk says; the
/// provider's two answers make the proof. No Debug: it holds the tokens.
pub(crate) struct Judged {
    old: Tokens,
    new: Tokens,
    began: i64,
}
impl Judged {
    pub(crate) fn access(&self) -> &str {
        &self.new.access_token
    }
    /// Both logins are signed by keys the provider names today, and the
    /// renewed one is current. Answers when that one expires. Whose they are
    /// was judged with the originals, and they are the same tokens.
    ///
    /// The spent login is held to today's keys as well: both signatures then
    /// rest on what the provider says now, not on the kept key set alone. If it
    /// has retired the older key meanwhile, this refuses a good login, which
    /// only a new sign-in by a person brings back.
    pub(crate) fn signed_by(&self, keys: &PrivateResponse, now: i64) -> Result<i64, Why> {
        let not = |_: CacheError| Why::Provider("keys");
        let keys = key_set(keys).map_err(not)?;
        signed_claims(&self.old.id_token, &keys, self.began).map_err(not)?;
        let expires = signed_claims(&self.new.id_token, &keys, now)
            .map_err(not)?
            .expires;
        if expires <= now {
            return Err(Why::Expired);
        }
        Ok(expires)
    }
}
/// The provider says today that the renewed login's access token is the
/// expected account's.
pub(crate) fn accessed(access: &PrivateResponse, expected: &Expected) -> Result<(), Why> {
    names_subject(access, expected).map_err(|_| Why::Provider("access"))
}
/// The proof the renewal made, made again. Its caller has judged `originals`
/// and both of the provider's answers.
pub(crate) fn proof(expected: &Expected, originals: &Originals, expires: i64) -> Verified {
    Verified {
        run: expected.run.clone(),
        nonce: expected.nonce,
        original: crate::launch_controller::hash(&originals.0[0]),
        replacement: originals.replacement().to_vec(),
        subject: expected.subject.clone(),
        expires,
        initial: None,
    }
}
