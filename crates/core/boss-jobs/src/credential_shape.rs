//! WHAT A CREDENTIAL VALUE LOOKS LIKE — asked of a field that names a
//! credential and may never hold one (backlog e9e1bdcb).
//!
//! A rotation's scope step names the old token by its name or numeric id
//! at the issuer, and a person may paste the token itself. A completed
//! step cannot be edited and its event keeps what it held, so the value
//! is refused before it is stored. A step-type field opts in as data
//! (`refuses = "credential-value"` in `seeds/step_types.toml`), and
//! [`crate::step_registry::StepRegistry::refused_values`] asks this at
//! every door that writes step metadata.
//!
//! REFUSED, each naming its shape and never the text:
//!
//! - a private key block (`-----BEGIN`);
//! - a JSON Web Token's opening, `eyJ` and ten more characters: base64 of
//!   `{"`, so any JSON credential in base64 as well;
//! - an issuer's prefix ([`ISSUER_PREFIXES`]) before a run of twelve or
//!   more letters and digits with a digit inside it;
//! - twenty or more hex digits in a row, one of them a letter. A forge
//!   token is forty;
//! - one word whose parts mix upper case, lower case and inner digits
//!   over twenty or more characters, with two or more digit groups
//!   (base64, base64url, base62);
//! - twenty-four or more letters of one case and digits in a row, with
//!   three or more digit groups inside (base32, base36).
//!
//! "Inside" is what tells a token from a name: a person puts the year or
//! the date at the end of a word, and a random value puts digits through
//! the middle of it. So kebab names, dates, the broker's own
//! `<secret>-<first 8 of the packet id>`, all-digit ids and a dashed UUID
//! pass. A name that IS forty hex characters is refused, and the issuer's
//! numeric id names the same token; so is a UUID written without dashes.
//!
//! WHAT STILL GETS THROUGH, because nothing here tells it from a name: a
//! value or a fragment shorter than the runs above, a password or
//! passphrase of words, a value with no letters or no digits, and a value
//! broken up by dashes or spaces into short pieces. A random value can
//! also happen to carry too few digits: of 20,000 drawn per shape, hex
//! never passed at 32 or 40 characters, base62 passed 1 in 80 at 40,
//! base64url 1 in 20 at 40 and base62 1 in 7 at 24. This is a check for a
//! mistaken paste, not a proof that the text is no secret.

use serde_json::Value;

/// Prefixes an issuer puts on its own tokens and nobody puts on a name
/// for one. The general runs catch most full tokens without this list; it
/// is for the short and the one-case ones.
const ISSUER_PREFIXES: &[&str] = &[
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "xoxb-",
    "xoxp-",
    "sk-ant-",
];

const PREFIXED_RUN: usize = 12;
const JWT_RUN: usize = 10;
const HEX_RUN: usize = 20;
const MIXED_RUN: usize = 20;
const ONE_CASE_RUN: usize = 24;

/// The shape of a credential value found anywhere in `value`, a string or
/// any JSON holding strings, or `None`. The answer is one of this file's
/// own phrases, so a caller may print it: it never carries the text.
pub fn credential_shape(value: &Value) -> Option<&'static str> {
    match value {
        Value::String(text) => shape_of(text),
        Value::Array(items) => items.iter().find_map(credential_shape),
        Value::Object(map) => map
            .iter()
            .find_map(|(key, item)| shape_of(key).or_else(|| credential_shape(item))),
        Value::Null | Value::Bool(_) | Value::Number(_) => None,
    }
}

fn shape_of(text: &str) -> Option<&'static str> {
    if text.contains("-----BEGIN") {
        return Some("a private key block");
    }
    if after_marker(text, "eyJ")
        .any(|rest| leading(rest, |c| c.is_ascii_alphanumeric() || "_-".contains(c)) >= JWT_RUN)
    {
        return Some("the opening of a JSON Web Token");
    }
    if ISSUER_PREFIXES.iter().any(|prefix| {
        after_marker(text, prefix).any(|rest| {
            let run = &rest[..leading(rest, |c| c.is_ascii_alphanumeric())];
            run.len() >= PREFIXED_RUN && inner_digit_groups(run) > 0
        })
    }) {
        return Some("an issuer's token prefix");
    }
    if text
        .split(|c: char| !c.is_ascii_hexdigit())
        .any(|run| run.len() >= HEX_RUN && run.contains(|c: char| c.is_ascii_alphabetic()))
    {
        return Some("a long unbroken run of hex");
    }
    if text
        .split(|c: char| !(c.is_ascii_alphanumeric() || "+/=_-".contains(c)))
        .any(mixes_case_and_digits)
        || text
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|run| run.len() >= ONE_CASE_RUN && one_case(run) && inner_digit_groups(run) >= 3)
    {
        return Some("a long run of letters and digits mixed together");
    }
    None
}

/// What follows each occurrence of `marker` that begins a word, so
/// `task-ant-` is not `sk-ant-`.
fn after_marker<'a>(text: &'a str, marker: &'a str) -> impl Iterator<Item = &'a str> {
    text.match_indices(marker)
        .filter(|(at, _)| !text[..*at].ends_with(|c: char| c.is_ascii_alphanumeric()))
        .map(move |(at, _)| &text[at + marker.len()..])
}

/// How many bytes of `text` from its start satisfy `is`, an ASCII test.
fn leading(text: &str, is: impl Fn(char) -> bool) -> usize {
    text.find(|c: char| !is(c)).unwrap_or(text.len())
}

/// The groups of digits with letters on both sides.
fn inner_digit_groups(run: &str) -> usize {
    run.trim_matches(|c: char| c.is_ascii_digit())
        .split(|c: char| !c.is_ascii_digit())
        .filter(|group| !group.is_empty())
        .count()
}

fn one_case(run: &str) -> bool {
    !(run.contains(|c: char| c.is_ascii_uppercase())
        && run.contains(|c: char| c.is_ascii_lowercase()))
}

/// Judged over the word's parts together, because base64url carries `-`
/// and `_` and a real token is often broken by one.
fn mixes_case_and_digits(word: &str) -> bool {
    let (letters, groups) = word
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !one_case(part))
        .map(|part| (part.len(), inner_digit_groups(part)))
        .filter(|(_, groups)| *groups > 0)
        .fold((0, 0), |(len, all), (part, groups)| {
            (len + part, all + groups)
        });
    letters >= MIXED_RUN && groups >= 2
}

#[cfg(test)]
mod tests {
    use super::credential_shape;
    use serde_json::json;

    /// Synthetic, and joined here so no scanner reads a token in the file.
    fn joined(parts: &[&str]) -> String {
        parts.concat()
    }

    #[test]
    fn the_shapes_of_a_credential_value_are_refused() {
        let hex = joined(&["9f3a7c1e5b", "2d8046ab91", "c4e7350f68", "1b9ad2e6f0"]);
        let mixed = joined(&["Wq8ZtRk5NvXj", "2HsLy9MpGu4T"]);
        let cases = [
            ("a forge token", hex.clone()),
            ("upper-case hex", hex.to_uppercase()),
            ("half a forge token", hex[..20].to_string()),
            ("32 hex", hex[..32].to_string()),
            (
                "a token inside a sentence",
                format!("it was {hex}, I think"),
            ),
            ("a token glued to a word", format!("token{hex}")),
            (
                "a token in a URL",
                format!("https://someone:{hex}@forge.test/x"),
            ),
            ("base62", mixed.clone()),
            ("base62 in quotes", format!("\"{mixed}\"\n")),
            (
                "base64url, broken by its own dashes",
                joined(&["kV7_bQ2xRm9", "-Tz4LpW8sYc", "_3nHd6JgF5a"]),
            ),
            (
                "base64",
                joined(&["kV7/bQ2xRm9", "+Tz4LpW8sYc", "3nHd6JgF5a=="]),
            ),
            ("base36", joined(&["k3jx9q2mw7", "tz4vb8rn1c", "p6yd5"])),
            ("a GitHub token", joined(&["gh", "s_", "16C7e42F292c69"])),
            ("a GitLab token", joined(&["glp", "at-", "x4mk9vq2tz7rw"])),
            ("a JWT", joined(&["ey", "JhbGciOiJub25l", "In0.e30.c2ln"])),
            (
                "a private key",
                joined(&["-----BE", "GIN PRIVATE KEY-----\nabc"]),
            ),
        ];
        for (what, text) in &cases {
            assert!(credential_shape(&json!(text)).is_some(), "{what} passed");
            assert!(
                credential_shape(&json!({ "a": [text] })).is_some(),
                "{what} passed inside other JSON"
            );
            assert!(
                credential_shape(&json!({ text.as_str(): 1 })).is_some(),
                "{what} passed as a key"
            );
        }
    }

    #[test]
    fn the_names_and_ids_issuers_really_use_pass() {
        for name in [
            // The broker's own names, and the hand-made ones its rules spare.
            "boss-dev-forge-token-1a2b3c4d",
            "boss-gcp-root-tree-token-9f3a7c1e",
            "forge-host-checkout-token-deadbeef",
            "forge-registry-push-token-20261213",
            "boss-gcp",
            "boss-gcp-tunnel",
            "boss-cluster-0a1b2c3d",
            "github-dr-push-token",
            // Dates, versions, spaces, case.
            "forge-checkout-2026-12-13T12-00-00Z",
            "forge-checkout-20261213T120000Z",
            "Forge Host Checkout (2026-12-13, David)",
            "ForgeHostCheckoutToken2026",
            "ForgeV2CheckoutTokenForBossGcp",
            "forgehostcheckouttoken2026",
            "FORGE_HOST_CHECKOUT_TOKEN_V2",
            "k8s-node3-x2x9z-runner",
            "github_pat_for_boss_2026",
            "ghp_publishtoken2026",
            "task-ant-farm4everyone",
            "david@algedonic.dev/forge.checkout.token",
            // Ids: numeric, however long, and a UUID in its usual form.
            "7",
            "18446744073709551615",
            "3f2a9c1e-8b7d-4c6a-9e5f-1a2b3c4d5e6f",
            "3F2A9C1E-8B7D-4C6A-9E5F-1A2B3C4D5E6F",
            "boss-cluster-3f2a9c1e-8b7d-4c6a-9e5f-1a2b3c4d5e6f",
            "sha256:1a2b3c4d5e6f",
            // A last eight, the retiring field's whole value.
            "1b9ad2e6",
            "",
            "clé-de-forge-é2026",
        ] {
            assert_eq!(credential_shape(&json!(name)), None, "{name} was refused");
        }
        assert_eq!(credential_shape(&json!(18446744073709551615_u64)), None);
        assert_eq!(credential_shape(&json!(null)), None);
    }

    /// The limits the module text states, pinned so it stays true: each of
    /// these could be a secret, and each could be a name.
    #[test]
    fn what_gets_through_is_what_the_module_says_gets_through() {
        for text in [
            joined(&["9f3a7c1e5b", "2d8046ab9"]),
            joined(&["Wq8ZtRk5", "NvXj2Hs"]),
            joined(&["correct-horse", "-battery-staple"]),
            joined(&["4071", "9226", "3358", "1094", "7765", "2210"]),
            joined(&["9f3a7c1e-5b2d8046-", "ab91c4e7-350f681b"]),
        ] {
            assert_eq!(credential_shape(&json!(text)), None);
        }
    }
}
