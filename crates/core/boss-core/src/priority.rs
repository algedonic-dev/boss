//! Priority as a number with named bands — the ONE reader (backlog
//! 9ca42fe5, design 67f17da0 D1-D3; David, 2026-10-31).
//!
//! WHY. Priority is a closed four-word enum (`job::Priority`), ranked by
//! a `match` in `boss-jobs`' station queue and re-ranked by hand in six
//! tables and eight word lists that already disagree on where
//! `scheduled` sorts and which words escalate — the §9a defect class,
//! and a core code change for every new level. David decided that
//! priority is a NUMBER each station queue orders by, and that the words
//! are BANDS over it held in a registry: "the verbal labels [are]
//! heuristics on top of the numerical priority so we can be flexible
//! over time". The number is an integer 0..=1000 and HIGHER drains
//! first (D1). The bands are `infra/platform/priority-bands/<name>.toml`
//! (D2), compiled in by this crate's `build.rs` — the directory is the
//! roster — so a running binary answers without a checkout.
//!
//! THIS MODULE IS THE FIRST CAR OF THREE (D7): the registry and its
//! reader. It does not yet change what a packet stores or what any
//! guard reads; the enum stays until the number lands in one car, and
//! `of_legacy` is the bridge that car migrates through. Car 2a (readers
//! first, 2026-12-06) serves [`band_of`] beside the stored word on
//! every job read, and the platform seed publishes [`parse_dir`]'s rows
//! into the `priority_bands` table; neither changes an order or a guard.
//!
//! PURE: the same number always falls in the same band, and a set of
//! bands that leaves a gap, overlaps, or places a default or a migrated
//! word outside its own band is refused at parse, never answered.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::job::Priority;

include!(concat!(env!("OUT_DIR"), "/priority_band_files.rs"));

/// The top of the range; the bottom is 0 (D1).
pub const MAX: u16 = 1000;

/// One band: a named contiguous range over the number, from `floor` to
/// the next band's floor less one (the top band to [`MAX`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Band {
    pub name: String,
    /// The row's version, 1 or above. `boss-platform-workflow-seed`
    /// publishes the directory into the `priority_bands` table
    /// insert-if-missing by (name, version) (design 67f17da0 D2), so an
    /// edited band bumps this, and an edit without a bump is refused by
    /// the seed naming the field (`boss_jobs::bundle_seed`).
    pub version: i32,
    pub label: String,
    pub floor: u16,
    /// The number a packet gets when it is set by this band's name.
    pub default: u16,
    pub meaning: String,
    /// The band is listed on the top board and in `boss orient`'s
    /// outranks row (design 67f17da0 D2). A board flag, NOT the drain
    /// order: the number drains, so High drains before Standard with
    /// this flag false. Read by the CLI's gate line front tier and NEEDS
    /// YOU's outranking count (`boss-cli` `top_board::outranks_standard`,
    /// backlog 9ca42fe5's readers-first car, 2026-12-10), and by
    /// boss-jobs' `outranks` board (`outranks_regular_order` and the
    /// ranges its read fetches, car 1616f91b, review 4724c496 F2).
    pub outranks_standard: bool,
    /// The escalation router fires for it (D2): boss-jobs' `escalation`
    /// reads this flag since car 2b-1 (2026-12-06), in place of the two
    /// words it matched.
    pub triggers_escalation: bool,
    /// A dispatch of work below this band will be refused while the
    /// actor holds ready work in it (D2, the URGENT FIRST guard); no
    /// reader yet.
    pub first_dispatch_guard: bool,
    /// How long a priority in this band holds after it was last set or
    /// reaffirmed, in hours (design fe4a08fc D1). Past it, an open
    /// backlog item with no car in flight lapses one band down, by the
    /// dispatcher's `jobs.urgent_item_watch`. Absent: it never lapses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_after_hours: Option<u16>,
    /// How many open backlog items the band holds (design fe4a08fc D1).
    /// A person or an agent bringing in one more is refused, at the doors
    /// that set a priority; a machine's alarm is let in and the excess
    /// recorded. Absent: no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_open: Option<u16>,
    /// Each word of the old closed enum this band absorbs, and the
    /// number it becomes (D6).
    #[serde(default)]
    pub migrates_from: BTreeMap<String, u16>,
}

/// The whole registry, held in ascending `floor` order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bands {
    bands: Vec<Band>,
}

#[derive(Debug, thiserror::Error)]
pub enum PriorityError {
    #[error("priority band file {file} does not parse: {source}")]
    Parse {
        file: String,
        #[source]
        source: toml::de::Error,
    },
    #[error("no priority band is declared: every number would fall in none")]
    Empty,
    #[error("priority band directory {dir} cannot be read: {source}")]
    Unreadable {
        dir: String,
        #[source]
        source: std::io::Error,
    },
    #[error("priority band `{band}` declares version {version}; a version is 1 or above")]
    BadVersion { band: String, version: i32 },
    #[error(
        "priority band `{0}` expires after 0 hours: every priority set in it would lapse at once; leave the key out for a band that does not lapse"
    )]
    ExpiresAtOnce(String),
    #[error(
        "priority band `{0}` declares expires_after_hours, and no band lies below it for a priority to lapse to"
    )]
    NowhereToLapse(String),
    #[error(
        "priority band `{0}` holds at most 0 open items, so nobody could set a priority in it; leave the key out for a band with no limit"
    )]
    HoldsNone(String),
    #[error("priority band file {file} names band `{name}`; a band's name is its file name")]
    NameIsNotFile { file: String, name: String },
    #[error("priority band `{0}` is declared twice")]
    Duplicate(String),
    #[error(
        "the lowest priority band floor is {0}, so the numbers below it fall in no band; one band must start at 0"
    )]
    NoFloorZero(u16),
    #[error("priority bands `{0}` and `{1}` share floor {2}: one of them would hold no number")]
    SharedFloor(String, String, u16),
    #[error(
        "priority band `{band}` places {what} at {value}, outside its own range {floor}..={ceiling}"
    )]
    OutsideBand {
        band: String,
        what: String,
        value: u16,
        floor: u16,
        ceiling: u16,
    },
    #[error("legacy priority word `{2}` migrates in both `{0}` and `{1}`")]
    LegacyTwice(String, String, String),
    #[error(
        "legacy priority word `{word}` is also the name of band `{band}`, so it must migrate into that band at its default {default}"
    )]
    LegacyDisagrees {
        word: String,
        band: String,
        default: u16,
    },
    #[error("priority {0} is outside 0..={MAX}")]
    OutOfRange(String),
    #[error(
        "`{word}` is a word of the old closed priority enum and is no longer set: name band `{band}` or a number (it migrated to {number})"
    )]
    LegacyWord {
        word: String,
        band: String,
        number: u16,
    },
    #[error("`{input}` is neither a number 0..={MAX} nor a priority band (one of: {names})")]
    Unknown { input: String, names: String },
    #[error("legacy priority `{0}` migrates into no band")]
    NotMigrated(String),
}

/// Every legacy word's const, each of which must migrate into a band:
/// `parse` refuses a set that leaves one out (review 81d37df0 N1), and
/// `each_legacy_const_is_the_number_its_word_migrates_to` holds each
/// const to the number its word migrates to. (The closed enum this
/// listed went in car 2b-2b-2a; [`LegacyWord`], in this module, matches
/// its words without a wildcard in `word` — backlog 15137b61, N1.)
const LEGACY: [Priority; 4] = [
    Priority::Emergency,
    Priority::Urgent,
    Priority::Standard,
    Priority::Scheduled,
];

/// Parse and validate a set of band files, as (file name, text).
pub fn parse(files: &[(&str, &str)]) -> Result<Bands, PriorityError> {
    let mut bands = files
        .iter()
        .map(|(file, text)| {
            let band: Band = toml::from_str(text).map_err(|source| PriorityError::Parse {
                file: (*file).to_string(),
                source,
            })?;
            if file.strip_suffix(".toml") != Some(band.name.as_str()) {
                return Err(PriorityError::NameIsNotFile {
                    file: (*file).to_string(),
                    name: band.name,
                });
            }
            if band.version < 1 {
                return Err(PriorityError::BadVersion {
                    band: band.name,
                    version: band.version,
                });
            }
            if band.expires_after_hours == Some(0) {
                return Err(PriorityError::ExpiresAtOnce(band.name));
            }
            if band.max_open == Some(0) {
                return Err(PriorityError::HoldsNone(band.name));
            }
            Ok(band)
        })
        .collect::<Result<Vec<Band>, PriorityError>>()?;
    bands.sort_by_key(|b| b.floor);
    let lowest = bands.first().ok_or(PriorityError::Empty)?.floor;
    if lowest != 0 {
        return Err(PriorityError::NoFloorZero(lowest));
    }
    if let Some(w) = bands.windows(2).find(|w| w[0].floor == w[1].floor) {
        return Err(PriorityError::SharedFloor(
            w[0].name.clone(),
            w[1].name.clone(),
            w[0].floor,
        ));
    }
    let bands = Bands { bands };
    if let Some(stuck) = bands
        .all()
        .iter()
        .find(|b| b.expires_after_hours.is_some() && bands.below(b).is_none())
    {
        return Err(PriorityError::NowhereToLapse(stuck.name.clone()));
    }
    let mut seen = BTreeSet::new();
    if let Some(twice) = bands.all().iter().find(|b| !seen.insert(b.name.as_str())) {
        return Err(PriorityError::Duplicate(twice.name.clone()));
    }
    let mut legacy: BTreeMap<&str, &str> = BTreeMap::new();
    for band in bands.all() {
        let (floor, ceiling) = (band.floor, bands.ceiling(band));
        let outside = |what: String, value: u16| PriorityError::OutsideBand {
            band: band.name.clone(),
            what,
            value,
            floor,
            ceiling,
        };
        // A floor above MAX leaves the band a ceiling below its floor,
        // so its default fails here too.
        if !(floor..=ceiling).contains(&band.default) {
            return Err(outside("its default".to_string(), band.default));
        }
        for (word, &number) in &band.migrates_from {
            if !(floor..=ceiling).contains(&number) {
                return Err(outside(format!("legacy word `{word}`"), number));
            }
            if let Some(first) = legacy.insert(word.as_str(), band.name.as_str()) {
                return Err(PriorityError::LegacyTwice(
                    first.to_string(),
                    band.name.clone(),
                    word.clone(),
                ));
            }
            // A word that is also a band's name is read as that band by
            // `setting`, so the two readings must agree.
            if let Some(named) = bands.band(word)
                && (named.name != band.name || named.default != number)
            {
                return Err(PriorityError::LegacyDisagrees {
                    word: word.clone(),
                    band: named.name.clone(),
                    default: named.default,
                });
            }
        }
    }
    // Last, so a set that breaks a rule above names that rule first.
    for p in LEGACY {
        bands.of_legacy(p)?;
    }
    Ok(bands)
}

/// The tree's own registry — the embedded files, parsed once. A set
/// that does not validate is a build defect (`the_tree_registry_parses`
/// pins it), surfaced as an error rather than a default band that would
/// rank every packet alike.
pub fn bands() -> Result<&'static Bands, &'static PriorityError> {
    static BANDS: OnceLock<Result<Bands, PriorityError>> = OnceLock::new();
    BANDS.get_or_init(|| parse(PRIORITY_BAND_FILES)).as_ref()
}

/// A band directory read at RUN time — every `*.toml` in `dir`, through
/// [`parse`]. The one caller is `boss-platform-workflow-seed`, which
/// publishes the directory it is handed (`--priority-bands-path`, or
/// the sibling of `--seed-path`) into the `priority_bands` table; the
/// same rules refuse a bad set there as at compile time, so the table
/// never holds a set this reader would refuse.
pub fn parse_dir(dir: &std::path::Path) -> Result<Bands, PriorityError> {
    let unreadable = |source| PriorityError::Unreadable {
        dir: dir.display().to_string(),
        source,
    };
    let mut paths: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .map_err(unreadable)?
        .map(|e| e.map(|e| e.path()))
        .collect::<Result<_, _>>()
        .map_err(unreadable)?;
    paths.retain(|p| p.is_file() && p.extension().and_then(|x| x.to_str()) == Some("toml"));
    paths.sort();
    let files = paths
        .iter()
        .map(|p| {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            std::fs::read_to_string(p)
                .map(|text| (name, text))
                .map_err(unreadable)
        })
        .collect::<Result<Vec<(String, String)>, PriorityError>>()?;
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(f, t)| (f.as_str(), t.as_str()))
        .collect();
    parse(&files)
}

/// Why the tree's registry could not name a priority's band.
#[derive(Debug, thiserror::Error)]
pub enum LegacyBandError {
    #[error("the tree's priority bands do not validate: {0}")]
    Registry(&'static PriorityError),
    #[error(transparent)]
    Band(#[from] PriorityError),
}

/// The band a packet's priority falls in, through the tree's registry
/// (backlog 9ca42fe5, design 67f17da0 D5, car 2a — readers first). Every
/// job read serves this beside the priority, so a reader can move onto
/// the band before any writer does. Read off the NUMBER since car
/// 2b-2b-2b: a legacy const is its word's migrated number (D6, pinned by
/// `each_legacy_const_is_the_number_its_word_migrates_to`), so the four
/// words answer as they did, and a number between them answers too.
/// Every number in range falls in a band of a set that validates.
pub fn band_of(p: Priority) -> Result<&'static Band, LegacyBandError> {
    let bands = bands().map_err(LegacyBandError::Registry)?;
    Ok(bands.band_of(p.number())?)
}

// READERS FIRST, THE REST OF THE WAY (backlog 9ca42fe5, design 67f17da0
// D3, car 2b-1, 2026-12-06). Car 2b-2 stores a number in place of the
// word. Measured on origin/main 328fe1b4 by run 941b1070: 25 untyped
// Rust reads of the wire word in 16 files, each with its own table or
// comparison, would have read every packet as standard once the word
// went — silently, because a JSON string the compiler cannot see is
// still well-formed when it is absent. Every such reader, and every
// typed one the lint counted, now spells, reads and ranks the stored
// word through the functions below, so 2b-2's change of what is
// stored is an edit here, and `priority-is-read-through-its-reader`
// refuses a Rust line that compares one anywhere else.

/// The word `p`'s number was recorded under: as the log spells it in
/// every event before the number was served (2026-12-13), and as the
/// `jobs.priority` column still holds it — or `None` for a number between
/// the four consts, which no word names (car 2b-2b-2b). No job read
/// serves it, and a saved view's filter naming one is read as the
/// numbers it stood for ([`numbers_named`]). The word outlives the consts:
/// a bounded close recorded the sha256 of a row that spelt it, and
/// `boss_jobs::packet_budget::row_digest` reproduces that through here
/// (`each_recorded_word_is_spelt_for_its_number_and_reads_back`). Prose
/// that wants a priority spelt either way uses its `Display`.
pub fn word(p: Priority) -> Option<&'static str> {
    legacy_word(p).map(|w| match w {
        LegacyWord::Emergency => "emergency",
        LegacyWord::Urgent => "urgent",
        LegacyWord::Standard => "standard",
        LegacyWord::Scheduled => "scheduled",
    })
}

/// The four words of the closed enum. `job::Priority`'s Debug goes
/// through it, and [`word`] spells each; its `Serialize` writes the
/// number and names no word (design 67f17da0 D5, 2026-12-13). Its own
/// `Deserialize` derive read the wire until the wire took a band's name
/// as well (D4, 2026-12-17), and went then: the wire reads a word through
/// [`of_word`], so a word and its refusal have one spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LegacyWord {
    Emergency,
    Urgent,
    Standard,
    Scheduled,
}

impl From<LegacyWord> for Priority {
    fn from(w: LegacyWord) -> Self {
        match w {
            LegacyWord::Emergency => Priority::Emergency,
            LegacyWord::Urgent => Priority::Urgent,
            LegacyWord::Standard => Priority::Standard,
            LegacyWord::Scheduled => Priority::Scheduled,
        }
    }
}

/// The legacy word of a priority, or `None` for a number between the
/// four consts. It ended in `unreachable!` while the consts were the
/// only constructors, which `Serialize` (then) and `Debug` would have
/// reached on the first value between them (backlog
/// 15137b61); car 2b-2b-2b, which builds such values, answers `None`.
pub(crate) fn legacy_word(p: Priority) -> Option<LegacyWord> {
    LEGACY_WORDS.into_iter().find(|&w| Priority::from(w) == p)
}

/// Every [`LegacyWord`]; `From<LegacyWord>` is the one map to its const.
const LEGACY_WORDS: [LegacyWord; 4] = [
    LegacyWord::Emergency,
    LegacyWord::Urgent,
    LegacyWord::Standard,
    LegacyWord::Scheduled,
];

/// A stored word read back, or `None` for any text that is not one —
/// exact, as the column and the wire spell it.
pub fn of_word(s: &str) -> Option<Priority> {
    LEGACY.into_iter().find(|&p| word(p) == Some(s))
}

/// The numbers a text priority names, both ends included: a band's name
/// is its band, and a stored word is every number recorded under it, from
/// its own up to the next word's. A word that is also a band's name is the
/// band. `None` for any other text. A saved view's filter is read through
/// it (boss-views `filter`), so a view written with either still answers.
pub fn numbers_named(s: &str) -> Option<(u16, u16)> {
    let bands = bands().ok()?;
    if let Some(band) = bands.band(s) {
        return Some((band.floor, bands.ceiling(band)));
    }
    let at = of_word(s)?.number();
    let others = || LEGACY.iter().map(|p| p.number());
    let low = if others().any(|n| n < at) { at } else { 0 };
    let high = others().filter(|n| *n > at).min().map_or(MAX, |n| n - 1);
    Some((low, high))
}

/// A priority spelt as TEXT, read as the wire reads it: a stored word
/// ([`of_word`]), else a band's NAME as that band's default (D4).
/// `Ok(None)` for any other text; `Err` only when the text is no word
/// and the tree's registry does not validate. The ONE reading of a text
/// priority, shared by the typed wire ([`WireVisitor`]) and the untyped
/// reader ([`on_wire`]): the wire took a band's name from 2026-12-17
/// (car 4a88dc88) while `on_wire` kept a reading of its own that knew
/// only the words, so a value a writer sent and a reader took back
/// without the server between them read as none once it named a band
/// (review c74399ea A1/A2; pinned by
/// `the_untyped_reader_reads_what_the_wire_reads`).
fn of_text(s: &str) -> Result<Option<Priority>, &'static PriorityError> {
    if let Some(p) = of_word(s) {
        return Ok(Some(p));
    }
    Ok(bands()?
        .band(s)
        .and_then(|b| Priority::try_from(b.default).ok()))
}

/// A packet's priority as JSON carries it (`row["priority"]`, or a body
/// a writer sent): a number 0..=MAX, the word a read served and the log
/// recorded before 2026-12-13 (car 2b-2b-2b, readers first), or a band's
/// name, read as its default exactly as the wire reads it ([`of_text`],
/// D4). `None` when the value carries none or carries something that is
/// none of those. Each caller says what `None` means for it, as it did
/// when it kept its own table.
pub fn on_wire(v: &serde_json::Value) -> Option<Priority> {
    match v {
        serde_json::Value::String(s) => of_text(s).ok().flatten(),
        serde_json::Value::Number(n) => n
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .and_then(|n| Priority::try_from(n).ok()),
        _ => None,
    }
}

/// The served priority spelt for prose, a log line or a rule's word set:
/// [`on_wire`]'s reading as its `Display` — a legacy const's stored word,
/// any other priority its number. So a word and the number it migrates
/// to spell the same, and the car that serves the number changes no text
/// and no membership an untyped reader computes (readers first, design
/// 67f17da0 D3, 2026-12-08: car 9c9f8a04 named eighteen such readers
/// still taking the wire's priority as a JSON string). `None` when
/// [`on_wire`] reads none.
pub fn spelt(v: &serde_json::Value) -> Option<String> {
    on_wire(v).map(|p| p.to_string())
}

/// Refuse a body's `priority` that is a word of the old enum and no
/// band's name: `emergency`, `urgent`, `scheduled` (D4, "no alias
/// period"). The error names the band and the number to send instead. The
/// jobs API asks this of each body that sets a priority; the type itself
/// still reads the words ([`WireVisitor`]), because the log spells one in
/// every event before 2026-12-13 and a replay must read it. Anything else
/// is left for the type's own reading to take or refuse.
pub fn refuse_old_word(sent: &serde_json::Value) -> Result<(), PriorityError> {
    let (Some(word), Ok(bands)) = (sent.as_str(), bands()) else {
        return Ok(());
    };
    match bands.setting(word) {
        Err(old @ PriorityError::LegacyWord { .. }) => Err(old),
        _ => Ok(()),
    }
}

/// How the wire's priority is read (`job::Priority`'s `Deserialize`): an
/// integer 0..=MAX (car 2b-2b-2b), a band's NAME, which reads as that
/// band's `default` (D4, 2026-12-17), or a stored word. A number out of
/// range is refused naming it; any other text is refused naming the
/// bands. A door refuses a stored word before this reads it
/// ([`refuse_old_word`]).
///
/// THE WIRE READS A BAND NAME (design 67f17da0 D4, readers before
/// writers; backlog 9ca42fe5, 2026-12-17). `boss job priority` took
/// `high` through [`Bands::setting`] since the writers car, but sent the
/// number, because the wire read only the number and the four words: a
/// string writer — a handler's JSON, a script's `--data` — saying
/// `critical` or `high` was refused 422 at the create and the priority
/// door. The car that moves those writers to band names needs every
/// image a deploy can roll back to reading them first, so this reads
/// them and refuses nothing it read before. The log never holds a name:
/// a read value serialises as its number, so a replay stays a function
/// of the log, not of a band's current default.
pub(crate) struct WireVisitor;

impl serde::de::Visitor<'_> for WireVisitor {
    type Value = Priority;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "a priority: a number 0..={MAX} or a band's name")
    }

    fn visit_str<E: serde::de::Error>(self, s: &str) -> Result<Priority, E> {
        if let Some(p) = of_text(s).map_err(E::custom)? {
            return Ok(p);
        }
        let names = bands()
            .map_err(E::custom)?
            .all()
            .iter()
            .rev()
            .map(|b| b.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        Err(E::custom(format_args!(
            "unknown priority `{s}`: expected a number 0..={MAX} or a band ({names})"
        )))
    }

    fn visit_u64<E: serde::de::Error>(self, n: u64) -> Result<Priority, E> {
        u16::try_from(n)
            .ok()
            .and_then(|n| Priority::try_from(n).ok())
            .ok_or_else(|| E::custom(PriorityError::OutOfRange(n.to_string())))
    }

    fn visit_i64<E: serde::de::Error>(self, n: i64) -> Result<Priority, E> {
        u64::try_from(n)
            .map_err(|_| E::custom(PriorityError::OutOfRange(n.to_string())))
            .and_then(|n| self.visit_u64(n))
    }
}

// THE FOUR-STEP RANK IS GONE (backlog 9ca42fe5, design 67f17da0 D1/D3,
// 2026-12-11). `rank` answered 0..=3 — how many legacy consts stood
// above a priority — for the readers still on the old scale. Cars
// b1a0a277, fbf58ac3 and 1616f91b moved the station comparator, the
// CLI's drain order and the outranks board onto the number or a band
// flag, which left it two callers, both tests, and a dead wrapper in
// boss-jobs' station queue. A reader that orders priorities compares
// `Priority::number`, higher first; one that asks a band's question
// reads the band's flag through `band_of`. Nothing collapses a 650 and
// a 700 onto one step any longer.

// THE CHANGES LIFT IS GONE (backlog 8756ed61; design 374a5dac Q1, answered
// A by David 2026-12-12). `changes_repair_priority` ranked a CHANGES repair
// one level above its item (design 3f6b579f D1 rule 3), so a STANDARD
// repair outranked every FRESH URGENT build: measured 2026-12-12 on the
// live build queue, 37 standard repairs stood ahead of 14 fresh urgent
// builds, and the lift had not drained them in 80 days. A repair now keeps
// its item's own priority, and drains first only within it (the queue's
// repair lane, backlog 205ce78a).

// TWO QUESTIONS NARROWER THAN A BAND (review 1157e2b7, B1, 2026-12-06).
// Most readers ask a band's question — does it escalate, does it outrank
// standard — and read the band's flag. Three ask about ONE word inside
// Critical, and moving them onto the band would change what they do:
// the company-outcome share and the outcome claims hand an emergency a
// lane of its own while an urgent build heads its outcome's order, and
// the diagnostic drain takes urgent first as it always has. The repair
// first wrapped those comparisons in `rank(..)`, which the lint could
// not see and which said nothing a reader of the code could ask about;
// each is now a question asked here, by name, and car 2b-2 answers it
// from the number (emergency migrates to 900 and urgent to 800).

/// Is `p` the emergency word — the top of the scale, above everything
/// else in Critical?
/// Answered from the number (car 2b-2b-2a): at or above emergency's 900.
pub fn is_emergency(p: Priority) -> bool {
    p.number() >= Priority::Emergency.number()
}

/// Is `p` the urgent word — Critical, but below emergency? From the
/// number: at or above urgent's 800 and below emergency's 900.
pub fn is_urgent(p: Priority) -> bool {
    (Priority::Urgent.number()..Priority::Emergency.number()).contains(&p.number())
}

/// What a read serves as `priority_band` (design 67f17da0 D5): the
/// band's name, the label a surface prints, and its three flags — not
/// its range, default or meaning, which `GET /api/priority-bands`
/// serves once for every reader that explains a priority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BandOnRead<'a> {
    pub name: &'a str,
    pub label: &'a str,
    pub outranks_standard: bool,
    pub triggers_escalation: bool,
    pub first_dispatch_guard: bool,
}

impl Band {
    /// The band as a read serves it beside a packet's priority.
    pub fn on_read(&self) -> BandOnRead<'_> {
        BandOnRead {
            name: &self.name,
            label: &self.label,
            outranks_standard: self.outranks_standard,
            triggers_escalation: self.triggers_escalation,
            first_dispatch_guard: self.first_dispatch_guard,
        }
    }
}

impl Bands {
    /// Every band, lowest floor first.
    pub fn all(&self) -> &[Band] {
        &self.bands
    }

    /// The band named `name`.
    pub fn band(&self, name: &str) -> Option<&Band> {
        self.bands.iter().find(|b| b.name == name)
    }

    /// The band next below `band`, or `None` for the lowest.
    pub fn below(&self, band: &Band) -> Option<&Band> {
        self.bands
            .iter()
            .filter(|b| b.floor < band.floor)
            .max_by_key(|b| b.floor)
    }

    /// The highest number `band` holds: the next band's floor less one,
    /// or [`MAX`] for the top band.
    pub fn ceiling(&self, band: &Band) -> u16 {
        self.bands
            .iter()
            .map(|b| b.floor)
            .filter(|&f| f > band.floor)
            .min()
            .map_or(MAX, |next| next - 1)
    }

    /// The band a number falls in: the one with the highest floor at or
    /// below it. A number above [`MAX`] is refused.
    pub fn band_of(&self, n: u16) -> Result<&Band, PriorityError> {
        if n > MAX {
            return Err(PriorityError::OutOfRange(n.to_string()));
        }
        // `parse` guarantees a band at floor 0, so one always matches.
        self.bands
            .iter()
            .rev()
            .find(|b| b.floor <= n)
            .ok_or(PriorityError::Empty)
    }

    /// The band an old enum word migrates into, with its number.
    fn absorbing(&self, word: &str) -> Option<(&Band, u16)> {
        self.bands
            .iter()
            .find_map(|b| b.migrates_from.get(word).map(|&n| (b, n)))
    }

    /// The number an old enum word becomes (D6), or `None` for a word
    /// no band absorbs.
    pub fn migrate(&self, word: &str) -> Option<u16> {
        self.absorbing(word).map(|(_, n)| n)
    }

    /// The number a packet carrying the closed enum migrates to — the
    /// bridge the car that lands the number moves every packet through.
    /// The word is [`word`]'s, the stored TEXT's own spelling, so this
    /// table and the column cannot disagree about a name. A number between the
    /// consts is no legacy word, and is refused naming it.
    pub fn of_legacy(&self, p: Priority) -> Result<u16, PriorityError> {
        word(p)
            .and_then(|word| self.migrate(word))
            .ok_or_else(|| PriorityError::NotMigrated(p.to_string()))
    }

    /// What a human or agent sets (D4): a number 0..=MAX, or a band's
    /// name, which sets its default. A word of the old enum that is not
    /// itself a band's name is refused, naming the band it migrated to —
    /// no alias period before 1.0.0.
    pub fn setting(&self, input: &str) -> Result<u16, PriorityError> {
        let input = input.trim();
        if let Ok(n) = input.parse::<i64>() {
            return u16::try_from(n)
                .ok()
                .filter(|&n| n <= MAX)
                .ok_or_else(|| PriorityError::OutOfRange(input.to_string()));
        }
        if let Some(band) = self.band(input) {
            return Ok(band.default);
        }
        if let Some((band, number)) = self.absorbing(input) {
            return Err(PriorityError::LegacyWord {
                word: input.to_string(),
                band: band.name.clone(),
                number,
            });
        }
        Err(PriorityError::Unknown {
            input: input.to_string(),
            names: self
                .bands
                .iter()
                .rev()
                .map(|b| b.name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn band(name: &str, floor: u16, default: u16, migrates: &str) -> String {
        format!(
            "name = \"{name}\"\nversion = 1\nlabel = \"{name}\"\nfloor = {floor}\n\
             default = {default}\nmeaning = \"m\"\noutranks_standard = false\n\
             triggers_escalation = false\nfirst_dispatch_guard = false\n\
             [migrates_from]\n{migrates}\n"
        )
    }

    /// Car 1's README owed "a version on each row" (design 67f17da0 D2:
    /// published insert-if-missing by (name, version)). Every tree band
    /// states one, a band without one does not parse, and a version
    /// below 1 is refused naming the band.
    #[test]
    fn every_band_states_its_version() {
        for b in tree().all() {
            assert!(b.version >= 1, "{} v{}", b.name, b.version);
        }
        let unversioned = band("a", 0, 5, "").replace("version = 1\n", "");
        assert!(matches!(
            parse(&[("a.toml", unversioned.as_str())]),
            Err(PriorityError::Parse { .. })
        ));
        let zero = band("a", 0, 5, "").replace("version = 1\n", "version = 0\n");
        match parse(&[("a.toml", zero.as_str())]) {
            Err(PriorityError::BadVersion { band, version }) => {
                assert_eq!((band.as_str(), version), ("a", 0));
            }
            other => panic!("want BadVersion, got {other:?}"),
        }
    }

    /// D5, car 2a: a job read serves the band its stored word falls in,
    /// beside the unchanged word. Through the registry, never a table:
    /// emergency and urgent are Critical, standard and scheduled are
    /// Standard, and the wire shape is the five keys D5 names.
    #[test]
    fn a_stored_word_reads_as_the_band_it_migrates_into() {
        let name = |p| band_of(p).expect("the tree registry").name.as_str();
        assert_eq!(name(Priority::Emergency), "critical");
        assert_eq!(name(Priority::Urgent), "critical");
        assert_eq!(name(Priority::Standard), "standard");
        assert_eq!(name(Priority::Scheduled), "standard");
        let wire = serde_json::to_value(
            band_of(Priority::Urgent)
                .expect("the tree registry")
                .on_read(),
        )
        .expect("serialises");
        assert_eq!(
            wire,
            serde_json::json!({
                "name": "critical",
                "label": "Critical",
                "outranks_standard": true,
                "triggers_escalation": true,
                "first_dispatch_guard": true,
            })
        );
    }

    fn tree() -> &'static Bands {
        bands().expect("the tree's priority bands validate")
    }

    /// A window of no hours, or one with no band to lapse to, is refused
    /// at parse: either would be a rule that acts on every item at once
    /// or on none.
    #[test]
    fn a_window_that_cannot_work_is_refused() {
        let zero =
            band("a", 0, 5, "").replace("version = 1\n", "version = 1\nexpires_after_hours = 0\n");
        assert!(matches!(
            parse(&[("a.toml", zero.as_str())]),
            Err(PriorityError::ExpiresAtOnce(b)) if b == "a"
        ));
        let lowest = zero.replace("hours = 0", "hours = 72");
        assert!(matches!(
            parse(&[("a.toml", lowest.as_str())]),
            Err(PriorityError::NowhereToLapse(b)) if b == "a"
        ));
        let full = band("a", 0, 5, "").replace("version = 1\n", "version = 1\nmax_open = 0\n");
        assert!(matches!(
            parse(&[("a.toml", full.as_str())]),
            Err(PriorityError::HoldsNone(b)) if b == "a"
        ));
    }

    #[test]
    fn the_tree_registry_parses() {
        let names: Vec<&str> = tree().all().iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["standard", "high", "critical"]);
    }

    /// The three rows David decided on 2026-10-31, as design 67f17da0 D2
    /// placed them. A changed floor or flag is a decision, so it changes
    /// this test in the same car.
    #[test]
    fn the_decided_rows_stand() {
        let b = tree();
        let row = |n: &str| b.band(n).expect(n).clone();
        let (c, h, s) = (row("critical"), row("high"), row("standard"));
        assert_eq!(
            (c.floor, c.default, b.ceiling(&c)),
            (700, 800, MAX),
            "critical"
        );
        assert_eq!((h.floor, h.default, b.ceiling(&h)), (400, 500, 699), "high");
        assert_eq!(
            (s.floor, s.default, b.ceiling(&s)),
            (0, 200, 399),
            "standard"
        );
        assert!(c.outranks_standard && c.triggers_escalation && c.first_dispatch_guard);
        // David, design fe4a08fc Q2: 72 hours, and only Critical lapses.
        assert_eq!(
            [&c, &h, &s].map(|band| band.expires_after_hours),
            [Some(72), None, None]
        );
        // David, design fe4a08fc Q1: ten, and only Critical is limited.
        assert_eq!(
            [&c, &h, &s].map(|band| band.max_open),
            [Some(10), None, None]
        );
        let below = |band| b.below(band).map(|b| b.name.as_str());
        assert_eq!(
            [&c, &h, &s].map(below),
            [Some("high"), Some("standard"), None]
        );
        for quiet in [&h, &s] {
            assert!(
                !(quiet.outranks_standard
                    || quiet.triggers_escalation
                    || quiet.first_dispatch_guard),
                "{} carries no flag",
                quiet.name
            );
        }
        assert_eq!(
            (c.label.as_str(), h.label.as_str(), s.label.as_str()),
            ("Critical", "High", "Standard")
        );
    }

    #[test]
    fn every_number_falls_in_exactly_the_band_its_floors_say() {
        let b = tree();
        for (n, want) in [
            (0, "standard"),
            (399, "standard"),
            (400, "high"),
            (699, "high"),
            (700, "critical"),
            (MAX, "critical"),
        ] {
            assert_eq!(b.band_of(n).expect("in range").name, want, "{n}");
        }
        assert!(matches!(
            b.band_of(MAX + 1),
            Err(PriorityError::OutOfRange(_))
        ));
    }

    /// Every word of the closed enum migrates, and the migration keeps
    /// the order the station queue drains in today (emergency, urgent,
    /// standard, scheduled) — so the car that lands the number moves no
    /// packet ahead of or behind another.
    #[test]
    fn the_legacy_enum_migrates_in_its_drain_order() {
        let b = tree();
        let n = |p| b.of_legacy(p).expect("migrates");
        let order = [
            n(Priority::Emergency),
            n(Priority::Urgent),
            n(Priority::Standard),
            n(Priority::Scheduled),
        ];
        assert_eq!(order, [900, 800, 200, 100]);
        assert_eq!(b.band_of(order[1]).expect("in range").name, "critical");
        assert_eq!(b.band_of(order[3]).expect("in range").name, "standard");
        assert_eq!(b.migrate("urgent"), Some(800));
        assert_eq!(
            b.migrate("high"),
            None,
            "high is new; nothing migrates into it"
        );
    }

    #[test]
    fn a_setting_is_a_number_or_a_band_name() {
        let b = tree();
        assert_eq!(b.setting("650").expect("number"), 650);
        assert_eq!(b.setting(" 0 ").expect("number"), 0);
        assert_eq!(b.setting("high").expect("band"), 500);
        assert_eq!(b.setting("critical").expect("band"), 800);
        // `standard` is a band name AND an old word, and both read 200.
        assert_eq!(b.setting("standard").expect("band"), 200);
        assert!(matches!(
            b.setting("1001"),
            Err(PriorityError::OutOfRange(_))
        ));
        assert!(matches!(b.setting("-1"), Err(PriorityError::OutOfRange(_))));
        assert!(matches!(
            b.setting("loud"),
            Err(PriorityError::Unknown { .. })
        ));
    }

    /// D4: no alias period. The refusal names the band the word became.
    #[test]
    fn a_legacy_word_is_refused_naming_its_band() {
        let err = tree().setting("urgent").expect_err("refused");
        match &err {
            PriorityError::LegacyWord { word, band, number } => {
                assert_eq!(
                    (word.as_str(), band.as_str(), *number),
                    ("urgent", "critical", 800)
                );
            }
            other => panic!("wrong refusal: {other:?}"),
        }
        assert!(err.to_string().contains("critical"), "{err}");
        assert!(matches!(
            tree().setting("scheduled"),
            Err(PriorityError::LegacyWord { .. })
        ));
    }

    #[test]
    fn a_gap_at_the_bottom_is_refused() {
        let files = [("a.toml", band("a", 10, 20, ""))];
        let files: Vec<(&str, &str)> = files.iter().map(|(f, t)| (*f, t.as_str())).collect();
        assert!(matches!(parse(&files), Err(PriorityError::NoFloorZero(10))));
    }

    #[test]
    fn a_shared_floor_is_refused() {
        let texts = [band("a", 0, 5, ""), band("b", 0, 6, "")];
        let files = [("a.toml", texts[0].as_str()), ("b.toml", texts[1].as_str())];
        assert!(matches!(parse(&files), Err(PriorityError::SharedFloor(..))));
    }

    #[test]
    fn a_default_or_a_migrated_word_outside_its_band_is_refused() {
        let texts = [band("a", 0, 150, ""), band("b", 100, 200, "")];
        let files = [("a.toml", texts[0].as_str()), ("b.toml", texts[1].as_str())];
        assert!(matches!(
            parse(&files),
            Err(PriorityError::OutsideBand { .. })
        ));
        let texts = [band("a", 0, 50, "old = 120"), band("b", 100, 200, "")];
        let files = [("a.toml", texts[0].as_str()), ("b.toml", texts[1].as_str())];
        let err = parse(&files).expect_err("refused");
        assert!(err.to_string().contains("old"), "{err}");
        let texts = [band("a", 0, 1001, "")];
        let files = [("a.toml", texts[0].as_str())];
        assert!(matches!(
            parse(&files),
            Err(PriorityError::OutsideBand { .. })
        ));
    }

    #[test]
    fn a_legacy_word_migrates_once_and_agrees_with_a_band_of_its_name() {
        let texts = [
            band("a", 0, 50, "old = 10"),
            band("b", 100, 200, "old = 150"),
        ];
        let files = [("a.toml", texts[0].as_str()), ("b.toml", texts[1].as_str())];
        assert!(matches!(parse(&files), Err(PriorityError::LegacyTwice(..))));
        let texts = [band("a", 0, 50, "b = 10"), band("b", 100, 200, "")];
        let files = [("a.toml", texts[0].as_str()), ("b.toml", texts[1].as_str())];
        assert!(matches!(
            parse(&files),
            Err(PriorityError::LegacyDisagrees { .. })
        ));
        let texts = [band("a", 0, 50, "a = 40")];
        let files = [("a.toml", texts[0].as_str())];
        assert!(matches!(
            parse(&files),
            Err(PriorityError::LegacyDisagrees { .. })
        ));
    }

    /// Review 81d37df0 N1: a word of the closed enum that no band
    /// absorbs used to parse clean and fail only at `of_legacy`, at call
    /// time. The set is refused at parse instead, as the README says.
    #[test]
    fn a_legacy_enum_word_no_band_absorbs_is_refused_at_parse() {
        let files: Vec<(&str, String)> = PRIORITY_BAND_FILES
            .iter()
            .map(|(f, t)| (*f, t.replace("scheduled = 100\n", "")))
            .collect();
        let files: Vec<(&str, &str)> = files.iter().map(|(f, t)| (*f, t.as_str())).collect();
        match parse(&files) {
            Err(PriorityError::NotMigrated(word)) => assert_eq!(word, "scheduled"),
            other => panic!("want NotMigrated(scheduled), got {other:?}"),
        }
    }

    /// A band's name is its whole band and an old word the numbers that
    /// were stored under it; `standard`, both, is the band. The words
    /// between them cover the scale above the band without a gap.
    #[test]
    fn a_text_priority_names_a_range_of_numbers() {
        let set = bands().expect("the tree's bands");
        for band in set.all() {
            assert_eq!(
                numbers_named(&band.name),
                Some((band.floor, set.ceiling(band))),
                "{}",
                band.name
            );
        }
        assert_eq!(numbers_named("scheduled"), Some((0, 199)));
        assert_eq!(numbers_named("urgent"), Some((800, 899)));
        assert_eq!(numbers_named("emergency"), Some((900, MAX)));
        for not in ["", "Urgent", "someday"] {
            assert_eq!(numbers_named(not), None, "{not:?}");
        }
    }

    /// Car 2b-2b-2a: a priority IS its number (D1). Each of the four
    /// temporary variant-named consts holds exactly the number the
    /// tree's registry migrates its word to (D6), so the type and
    /// `infra/platform/priority-bands/` cannot disagree, and `LEGACY`
    /// lists each const once.
    #[test]
    fn each_legacy_const_is_the_number_its_word_migrates_to() {
        let b = tree();
        for p in LEGACY {
            assert_eq!(
                word(p).and_then(|w| b.migrate(w)),
                Some(p.number()),
                "{p:?}"
            );
        }
        let numbers: BTreeSet<u16> = LEGACY.iter().map(|p| p.number()).collect();
        assert_eq!(numbers.len(), LEGACY.len(), "no two consts share a number");
        assert_eq!(Priority::Emergency.number(), 900);
        assert_eq!(Priority::Urgent.number(), 800);
        assert_eq!(Priority::Standard.number(), 200);
        assert_eq!(Priority::Scheduled.number(), 100);
    }

    /// Design 67f17da0 D1/D5 (2026-12-13): every priority is SERVED as
    /// its number, the four a word migrated to included. The word is
    /// still read, because the log and an older caller spell it, any
    /// other text is refused with the closed enum's own message, and
    /// Debug and Display still name the word, so no log line or prose
    /// changed with the wire.
    #[test]
    fn every_priority_is_served_as_its_number_and_a_word_still_reads() {
        for (p, w, d) in [
            (Priority::Emergency, "emergency", "Emergency"),
            (Priority::Urgent, "urgent", "Urgent"),
            (Priority::Standard, "standard", "Standard"),
            (Priority::Scheduled, "scheduled", "Scheduled"),
        ] {
            let wire = serde_json::to_value(p).expect("serialises");
            assert_eq!(wire, serde_json::json!(p.number()), "{w}");
            for spelt in [wire, serde_json::json!(w)] {
                let back: Priority = serde_json::from_value(spelt).expect("reads back");
                assert_eq!(back, p);
            }
            assert_eq!(format!("{p:?}"), d);
            assert_eq!(p.to_string(), w);
        }
        // Every number in the range, so no value is served another way.
        for n in 0..=MAX {
            let p = Priority::try_from(n).expect("in range");
            assert_eq!(serde_json::to_value(p).expect("serialises"), n);
        }
        let refused = serde_json::from_value::<Priority>(serde_json::json!("loud"))
            .expect_err("a word that is neither a band nor one of the four is refused");
        assert_eq!(
            refused.to_string(),
            "unknown priority `loud`: expected a number 0..=1000 or a band (critical, high, standard)"
        );
    }

    /// D4, readers before writers (2026-12-17): the wire reads a band's
    /// NAME as the band's default, as `boss job priority` already did,
    /// so a string writer — a handler's JSON, a script's `--data` — can
    /// say `critical` or `high` before any door refuses the old words.
    /// Until then those still read, and `standard`, a band's name and an
    /// old word, reads 200 either way. A name is exact, as a stored word
    /// is: no case folding, no trimming.
    #[test]
    fn the_wire_reads_a_band_name_as_its_default() {
        use serde_json::json;
        let read = serde_json::from_value::<Priority>;
        for band in tree().all() {
            let p = read(json!(band.name)).expect("a band's name reads");
            assert_eq!(p.number(), band.default, "{}", band.name);
        }
        assert_eq!(read(json!("high")).expect("high").number(), 500);
        assert_eq!(read(json!("critical")).expect("critical"), Priority::Urgent);
        assert_eq!(
            read(json!("standard")).expect("standard"),
            Priority::Standard
        );
        for (word, p) in [
            ("emergency", Priority::Emergency),
            ("urgent", Priority::Urgent),
            ("scheduled", Priority::Scheduled),
        ] {
            assert_eq!(read(json!(word)).expect("an old word reads"), p);
        }
        for bad in ["High", " high", "high ", "loud", ""] {
            let err = read(json!(bad)).expect_err("refused").to_string();
            assert!(err.contains("critical, high, standard"), "{bad:?}: {err}");
        }
    }

    /// §9a, readers before writers (design 67f17da0 D4; review c74399ea
    /// A1/A2 of car 4a88dc88, 2026-12-17): the untyped reader, `on_wire`,
    /// reads exactly what the wire reads. The wire took a band's name
    /// from 4a88dc88 while `on_wire` still read only a number or a word,
    /// so a value a WRITER sent and a reader took back without the server
    /// between them — a filed withdrawal baseline, a handler's target
    /// level, an operator's `--priority high` on a follow-up — read as
    /// none the moment a writer said `critical` or `high`. Two readings
    /// of one string are pinned equal here, input class by input class.
    #[test]
    fn the_untyped_reader_reads_what_the_wire_reads() {
        use serde_json::json;
        let names = tree().all().iter().map(|b| json!(b.name));
        let words = LEGACY
            .into_iter()
            .map(|p| json!(word(p).expect("a legacy const has its word")));
        let others = [
            json!(0),
            json!(650),
            json!(MAX),
            json!(MAX + 1),
            json!(-1),
            json!(650.5),
            json!("High"),
            json!(" high"),
            json!("loud"),
            json!(""),
            json!("650"),
            json!(null),
            json!(true),
            json!(["high"]),
        ];
        for v in names.chain(words).chain(others) {
            let wire = serde_json::from_value::<Priority>(v.clone()).ok();
            assert_eq!(on_wire(&v), wire, "{v}");
        }
        assert_eq!(on_wire(&json!("high")).map(Priority::number), Some(500));
        assert_eq!(on_wire(&json!("critical")), Some(Priority::Urgent));
        assert_eq!(spelt(&json!("high")).as_deref(), Some("500"));
        assert_eq!(spelt(&json!("critical")).as_deref(), Some("urgent"));
    }

    /// Car 2b-2b-2a: the in-band questions are answered from the number,
    /// so a number between the four consts is asked by where it falls.
    /// (The station rank this test also pinned went on 2026-12-11; an
    /// order is the number's own.)
    #[test]
    fn the_in_band_questions_read_the_number() {
        assert!(is_emergency(Priority::Emergency));
        assert!(!is_emergency(Priority::Urgent));
        assert!(is_urgent(Priority::Urgent));
        assert!(!is_urgent(Priority::Emergency) && !is_urgent(Priority::Standard));
        let at = |n| Priority::try_from(n).expect("in range");
        assert!(is_emergency(at(950)) && !is_urgent(at(950)));
        assert!(is_urgent(at(850)) && !is_emergency(at(850)));
        assert!(!is_urgent(at(750)), "Critical, but below urgent's 800");
    }

    /// Car 2b-2b-2b (design 67f17da0 D1; backlog 15137b61): a number
    /// between the four consts is a priority. It falls in the band its
    /// number says, and it serialises, prints and reads back as that
    /// number. `legacy_word` ended in `unreachable!`, which `Serialize`
    /// and `Debug` both reached, so the first such value would have
    /// panicked every JSON write of its packet.
    #[test]
    fn a_number_between_the_legacy_consts_is_a_priority_that_never_panics() {
        let high = Priority::try_from(650).expect("650 is in 0..=1000");
        assert_eq!(high.number(), 650);
        assert_eq!(band_of(high).expect("a band").name, "high");
        assert_eq!(
            serde_json::to_value(high).expect("serialises"),
            serde_json::json!(650)
        );
        assert_eq!(format!("{high:?}"), "Priority(650)");
        assert_eq!(high.to_string(), "650");
        assert_eq!(word(high), None, "no stored word names 650");
        assert!(
            (Priority::Standard.number()..Priority::Urgent.number()).contains(&high.number()),
            "it drains after urgent and before standard"
        );
        let back: Priority = serde_json::from_value(serde_json::json!(650)).expect("reads back");
        assert_eq!(back, high);
        assert_eq!(on_wire(&serde_json::json!(650)), Some(high));
        // A legacy const prints its word, as the column stores it.
        assert_eq!(Priority::Urgent.to_string(), "urgent");
        assert_eq!(word(Priority::Scheduled), Some("scheduled"));
        // The number a word migrates to IS that word's const (D6).
        assert_eq!(Priority::try_from(800).expect("in range"), Priority::Urgent);
        assert!(matches!(
            Priority::try_from(MAX + 1),
            Err(PriorityError::OutOfRange(_))
        ));
    }

    /// Readers first (builder rule 21.4): the wire reads a priority
    /// NUMBER as well as a stored word, so the car that serves the number
    /// breaks no typed Rust reader. A number outside 0..=MAX, a negative
    /// one and a fraction are refused, and the refusal names the number.
    #[test]
    fn the_wire_reads_a_number_as_well_as_a_word() {
        use serde_json::json;
        let read = serde_json::from_value::<Priority>;
        assert_eq!(read(json!(800)).expect("a number"), Priority::Urgent);
        assert_eq!(read(json!(0)).expect("the floor").number(), 0);
        assert_eq!(read(json!(MAX)).expect("the top").number(), MAX);
        for bad in [json!(1001), json!(-1), json!(70000), json!(650.5)] {
            assert!(read(bad.clone()).is_err(), "{bad}");
        }
        let err = read(json!(1001)).expect_err("above MAX").to_string();
        assert!(err.contains("1001"), "{err}");
        assert_eq!(on_wire(&json!(800)), Some(Priority::Urgent));
        assert_eq!(on_wire(&json!(1001)), None);
        assert_eq!(on_wire(&json!(-1)), None);
    }

    /// Readers first, the untyped half (design 67f17da0 D3, 2026-12-08):
    /// the served priority spelt for prose, a log line or a rule's word
    /// set reads the SAME for a stored word and for the number that word
    /// migrates to, so the car that serves the number changes no text and
    /// no membership a reader of the wire computes. A number between the
    /// consts is spelt as its number; anything else is none.
    #[test]
    fn a_served_priority_is_spelt_the_same_as_word_or_number() {
        use serde_json::json;
        for p in LEGACY {
            let word = word(p).expect("a legacy const has its word");
            assert_eq!(spelt(&json!(word)).as_deref(), Some(word), "{p:?}");
            assert_eq!(spelt(&json!(p.number())).as_deref(), Some(word), "{p:?}");
        }
        assert_eq!(spelt(&json!(650)).as_deref(), Some("650"));
        for none in [
            json!(null),
            json!("loud"),
            json!(" urgent"),
            json!(1001),
            json!(-1),
            json!(["urgent"]),
        ] {
            assert_eq!(spelt(&none), None, "{none}");
        }
    }

    /// Review 81d37df0 B1 and B2. `outranks_standard` is a BOARD flag
    /// (design 67f17da0 D2: on the top board and in `boss orient`'s
    /// outranks row); the number does the draining, so High drains
    /// before Standard with the flag false. And the README states what
    /// reads the registry today, dated, rather than the design's end
    /// state as present fact: a band edit changes no guard until the car
    /// that converges that guard lands.
    #[test]
    fn the_registry_says_what_each_flag_drives_and_what_reads_it_today() {
        let readme = include_str!("../../../../infra/platform/priority-bands/README.md");
        let row = readme
            .lines()
            .find(|l| l.starts_with("| `outranks_standard` |"))
            .expect("the README's key table has an outranks_standard row");
        assert!(row.contains("top board"), "README row: {row}");
        assert!(readme.contains("## What reads it today"), "README");
        // Dated, and re-dated by the car that rewrites it (the car that
        // serves the number, backlog 9ca42fe5, 2026-12-13).
        assert!(readme.contains("As of 2026-12-13"), "README is dated");
        let source = include_str!("priority.rs");
        let lines: Vec<&str> = source.lines().collect();
        let at = lines
            .iter()
            .position(|l| l.trim() == "pub outranks_standard: bool,")
            .expect("the field");
        assert!(
            lines[..at]
                .iter()
                .rev()
                .take_while(|l| l.trim_start().starts_with("///"))
                .any(|l| l.contains("top board")),
            "the field's doc names the top board"
        );
        let b = tree();
        let high = b.band("high").expect("high");
        let standard = b.band("standard").expect("standard");
        assert!(!high.outranks_standard && high.floor > b.ceiling(standard));
    }

    #[test]
    fn a_band_is_named_by_its_file_and_states_every_flag() {
        let text = band("a", 0, 5, "");
        assert!(matches!(
            parse(&[("b.toml", text.as_str())]),
            Err(PriorityError::NameIsNotFile { .. })
        ));
        let flagless = text.replace("first_dispatch_guard = false\n", "");
        assert!(matches!(
            parse(&[("a.toml", flagless.as_str())]),
            Err(PriorityError::Parse { .. })
        ));
        assert!(matches!(parse(&[]), Err(PriorityError::Empty)));
        let again = band("a", 100, 150, "");
        assert!(matches!(
            parse(&[("a.toml", text.as_str()), ("a.toml", again.as_str())]),
            Err(PriorityError::Duplicate(_))
        ));
    }

    /// The seed reads the directory at run time, the reader compiles it
    /// in; both go through `parse_dir`'s twin, `parse`, so the rows the
    /// seed publishes are the rows every binary answers with.
    #[test]
    fn the_directory_read_at_run_time_is_the_compiled_registry() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../infra/platform/priority-bands");
        let read = parse_dir(&dir).expect("the in-tree directory parses");
        assert_eq!(&read, tree());
    }

    /// The word each migrated number was recorded under is spelt and read
    /// back HERE. The words are typed out, because nothing serialises one
    /// any longer (design 67f17da0 D5, 2026-12-13) and the log still
    /// needs them: `boss_jobs::packet_budget::row_digest` spells a row's
    /// priority through [`word`] to reproduce the sha256 a bounded close
    /// recorded, so a car that deletes the consts keeps this mapping.
    #[test]
    fn each_recorded_word_is_spelt_for_its_number_and_reads_back() {
        for (n, w) in [
            (900, "emergency"),
            (800, "urgent"),
            (200, "standard"),
            (100, "scheduled"),
        ] {
            let p = Priority::try_from(n).expect("in range");
            assert_eq!(word(p), Some(w), "{n}");
            assert_eq!(of_word(w), Some(p), "{w}");
            assert_eq!(on_wire(&serde_json::json!(w)), Some(p), "{w}");
        }
        for not in ["", "Urgent", " urgent", "high", "critical"] {
            assert_eq!(of_word(not), None, "{not:?}");
        }
        for not in [serde_json::Value::Null, serde_json::json!(["urgent"])] {
            assert_eq!(on_wire(&not), None, "{not}");
        }
    }

    /// The two in-band questions (review 1157e2b7, B1): `is_emergency`
    /// is the top of the scale and `is_urgent` the word below it, each
    /// answered by exactly one stored word, and both inside the band
    /// that escalates — so a reader asking either is asking a narrower
    /// question than the band, by name, here rather than by a variant
    /// compared where it is used.
    #[test]
    fn the_in_band_questions_each_name_one_critical_word() {
        let emergency: Vec<Priority> = LEGACY.into_iter().filter(|&p| is_emergency(p)).collect();
        assert_eq!(emergency, vec![Priority::Emergency]);
        let urgent: Vec<Priority> = LEGACY.into_iter().filter(|&p| is_urgent(p)).collect();
        assert_eq!(urgent, vec![Priority::Urgent]);
        let top = LEGACY.into_iter().max_by_key(|p| p.number());
        assert_eq!(top, Some(Priority::Emergency), "emergency tops the scale");
        for p in [Priority::Emergency, Priority::Urgent] {
            let band = band_of(p).expect("a band");
            assert!(band.triggers_escalation, "{p:?} is Critical");
        }
    }
}
