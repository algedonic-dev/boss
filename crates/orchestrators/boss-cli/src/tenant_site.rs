//! What a tenant's `site/` publishes, judged before it is published —
//! the `site/` rows of `boss tenant check` (design 8b43be21 row A5,
//! backlog 1f156f3d).
//!
//! WHY. Every file directly under a tenant's `site/` is an anonymous
//! page: the converge stages it into the `boss-site` ConfigMap
//! (cluster-deploy-lib.sh `site_stage`) and the gateway answers it on
//! the site's hostname with no session (boss-gateway site.rs). Until
//! this module nothing read the directory — `check` judged
//! `tenant.toml` and `seeds/` — so a backup copy, a source map, a draft
//! or a page naming a LAN address was one commit from the public
//! internet, and the edge's sign-in was the only thing in front of it.
//!
//! THE RULES, each about a FILE or a LINE:
//!   * a regular file — a symlink is refused, because `site_stage`
//!     copies what it points at (`site/x.json -> ../seeds/…`);
//!   * a plain name (letters, digits, `.`, `_`, `-`), which is also what
//!     a ConfigMap key may hold, and no dotfile;
//!   * a type the gateway names ([`KNOWN_TYPES`]);
//!   * no draft: no part of its path starts with `_` or carries the word
//!     `draft`, `drafts` or `wip`;
//!   * no source map, as a file or as a `sourceMappingURL` reference;
//!   * in a text file, no internal host name and no LAN address.
//!
//! THE NAMES AND ADDRESSES ARE THE ESTATE'S. They are read out of
//! infra/estate/estate.toml, the one file that spells them (CLAUDE.md
//! §9a), compiled in because the check runs offline on a checkout with
//! no product tree beside it. The private RANGES are the standard
//! library's, and the private-use name suffixes ([`PRIVATE_SUFFIXES`])
//! are the reserved ones; neither is an estate fact.
//!
//! WHAT A FINDING SAYS: the file, the line and the rule. Never the text
//! that matched — the report is a car's receipt, a converge packet and a
//! journal line, and repeating a private name there would publish it
//! again.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;

use crate::tenant::{Row, Status};

/// The directory, beside `tenant.toml` and `seeds/`.
pub const DIR: &str = "site";

const ESTATE_TOML: &str = include_str!("../../../../infra/estate/estate.toml");

/// The file types the gateway serves under a type of their own
/// (static_files.rs `guess_content_type`; anything else goes out as
/// `application/octet-stream`), and whether the type is text a page
/// rule can read. Held equal to that match by a test.
const KNOWN_TYPES: &[(&str, bool)] = &[
    ("html", true),
    ("js", true),
    ("mjs", true),
    ("css", true),
    ("json", true),
    ("svg", true),
    ("png", false),
    ("ico", false),
    ("woff2", false),
];

/// Name suffixes no public resolver answers: the cluster's own, mDNS
/// (RFC 6762), `internal` (ICANN, 2024) and the home-network ones.
const PRIVATE_SUFFIXES: &[&str] = &[".svc", ".local", ".internal", ".lan", ".home.arpa"];

/// `estate.toml`'s flat keys that name no internal host: the public
/// mirror, and a repository path. Named, so a key added later is judged
/// until someone says it is public.
const NOT_INTERNAL_HOSTS: &[&str] = &["mirror_url", "forge_repository"];

/// `site_stage`'s own bound: the whole directory is one ConfigMap.
const MAX_BYTES: u64 = 1_000_000;

/// A file's findings printed before the rest are counted.
const MAX_SHOWN: usize = 10;

const HOST_RULE: &str = "an internal host name (one infra/estate/estate.toml declares, or a name \
                         only a private network answers)";
const ADDRESS_RULE: &str =
    "a LAN address (a private range, or one infra/estate/estate.toml declares)";
const MAP_RULE: &str = "a source map reference (sourceMappingURL)";

/// The estate's own names and addresses, as a page may not carry them.
#[derive(Debug, PartialEq, Eq)]
struct Internal {
    hosts: BTreeSet<String>,
    addresses: BTreeSet<IpAddr>,
}

impl Internal {
    fn parse(estate: &str) -> Result<Self, String> {
        let why = |e: String| format!("infra/estate/estate.toml could not be read: {e}");
        let table: toml::Table =
            toml::from_str(estate).map_err(|e: toml::de::Error| why(e.to_string()))?;
        let nodes = boss_jobs::estate_seed::parse_estate_toml(estate).map_err(why)?;
        let flat = table
            .iter()
            .filter(|(key, _)| !NOT_INTERNAL_HOSTS.contains(&key.as_str()))
            .filter_map(|(_, value)| value.as_str())
            .map(host_of);
        let identities = table
            .get("host_identity")
            .and_then(|t| t.as_table())
            .into_iter()
            .flat_map(|t| t.values())
            .filter_map(|v| v.as_str())
            .map(str::to_string);
        let named = flat
            .chain(identities)
            .chain(nodes.iter().map(|n| n.id.clone()))
            .chain(nodes.iter().map(|n| n.address.clone()));
        let mut out = Self {
            hosts: BTreeSet::new(),
            addresses: BTreeSet::new(),
        };
        for name in named.filter(|n| !n.is_empty()) {
            match name.parse::<IpAddr>() {
                Ok(address) => {
                    out.addresses.insert(address);
                }
                Err(_) => {
                    let name = name.to_ascii_lowercase();
                    // The bare Service name is the same host by its
                    // short spelling.
                    if let Some((first, _)) = name.split_once('.') {
                        out.hosts.insert(first.to_string());
                    }
                    out.hosts.insert(name);
                }
            }
        }
        // No evidence is not a pass: an estate that names nothing would
        // let every page through.
        if out.hosts.is_empty() || out.addresses.is_empty() {
            return Err(why("it names no host or no address".to_string()));
        }
        Ok(out)
    }

    fn holds_address(&self, line: &str) -> bool {
        runs(line, |c| c.is_ascii_digit() || c == '.')
            .filter_map(|run| run.trim_matches('.').parse::<Ipv4Addr>().ok())
            .any(|a| is_lan_v4(a) || self.addresses.contains(&IpAddr::V4(a)))
            || runs(line, |c| c.is_ascii_alphanumeric() || c == ':')
                .filter_map(|run| run.parse::<Ipv6Addr>().ok())
                .any(|a| is_lan_v6(a) || self.addresses.contains(&IpAddr::V6(a)))
    }

    fn holds_host(&self, line: &str) -> bool {
        let line = line.to_ascii_lowercase();
        self.hosts.iter().any(|host| names(&line, host))
            || runs(&line, |c| c.is_ascii_alphanumeric() || c == '-' || c == '.').any(|run| {
                let run = run.trim_matches('.');
                PRIVATE_SUFFIXES
                    .iter()
                    .any(|s| run.len() > s.len() && run.ends_with(s))
            })
    }
}

/// `scheme://host:port/path` → `host`, and a bare `host[:port]` as it is.
fn host_of(value: &str) -> String {
    let after = value.split_once("://").map_or(value, |(_, rest)| rest);
    let authority = after.split('/').next().unwrap_or("");
    authority.split(':').next().unwrap_or("").to_string()
}

/// RFC 1918, link-local, and the carrier-grade range (RFC 6598). Not
/// loopback: `127.0.0.1` in an install example names the READER's own
/// machine, and nothing of the estate.
fn is_lan_v4(a: Ipv4Addr) -> bool {
    let [first, second, ..] = a.octets();
    a.is_private() || a.is_link_local() || (first == 100 && (second & 0xc0) == 64)
}

/// Unique-local (fc00::/7) and link-local (fe80::/10).
fn is_lan_v6(a: Ipv6Addr) -> bool {
    let first = a.segments()[0];
    (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
}

/// The maximal runs of characters `keep` admits.
fn runs(text: &str, keep: impl Fn(char) -> bool) -> impl Iterator<Item = &str> {
    text.split(move |c: char| !keep(c))
        .filter(|run| !run.is_empty())
}

/// Whether `line` (lowercased) names `host`. A name with a digit, a dot
/// or a hyphen is nobody's English, so the bare name counts. One that is
/// a plain word — the estate has a node called `forge` — counts only
/// where a URL or an address puts a host, or every page that says the
/// word would be refused.
fn names(line: &str, host: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    let plain = host.chars().all(|c| c.is_ascii_alphabetic());
    line.match_indices(host).any(|(at, _)| {
        let (before, after) = (&line[..at], &line[at + host.len()..]);
        if before.ends_with(word) || after.starts_with(word) {
            return false;
        }
        let port = after
            .strip_prefix(':')
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
        !plain || before.ends_with("//") || before.ends_with('@') || port
    })
}

/// A part of a path that says it is not finished.
fn says_draft(part: &str) -> bool {
    part.starts_with('_')
        || part
            .to_ascii_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| matches!(word, "draft" | "drafts" | "wip"))
}

/// The rules about a name, the directory's own parts included.
fn name_findings(rel: &str) -> Vec<String> {
    let mut out = Vec::new();
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    if rel.split('/').any(|part| !part.chars().all(plain)) {
        out.push("a name may hold only letters, digits, `.`, `_` and `-`".to_string());
    }
    if rel.split('/').any(|part| part.starts_with('.')) {
        out.push("a dotfile".to_string());
    }
    if rel.split('/').any(says_draft) {
        out.push(
            "a draft (a name that starts with `_`, or carries draft, drafts or wip)".to_string(),
        );
    }
    out
}

/// The rules about a file's type, by the extension the gateway would
/// read. `Ok(true)` is a text type.
fn type_of(rel: &str) -> Result<bool, String> {
    let ext = Path::new(rel)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    if ext == "map" {
        return Err("a source map".to_string());
    }
    KNOWN_TYPES
        .iter()
        .find(|(known, _)| *known == ext)
        .map(|(_, text)| *text)
        .ok_or_else(|| {
            let known: Vec<&str> = KNOWN_TYPES.iter().map(|(known, _)| *known).collect();
            format!("not a file type a site publishes ({})", known.join(", "))
        })
}

/// The rules about what a text file says, by line.
fn text_findings(bytes: &[u8], internal: &Internal) -> Vec<String> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return vec!["not UTF-8, so its lines were not read".to_string()];
    };
    let mut out = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let n = index + 1;
        if line.contains("sourceMappingURL") {
            out.push(format!("line {n}: {MAP_RULE}"));
        }
        if internal.holds_address(line) {
            out.push(format!("line {n}: {ADDRESS_RULE}"));
        }
        if internal.holds_host(line) {
            out.push(format!("line {n}: {HOST_RULE}"));
        }
    }
    out
}

/// One file's findings. `path` is already known to be a regular file.
fn file_findings(path: &Path, rel: &str, internal: &Internal) -> Vec<String> {
    let mut out = name_findings(rel);
    let text = match type_of(rel) {
        Ok(text) => text,
        Err(why) => {
            out.push(why);
            return out;
        }
    };
    match std::fs::metadata(path) {
        Ok(m) if m.len() > MAX_BYTES => {
            out.push(format!(
                "over the {MAX_BYTES} bytes a site is staged within"
            ));
        }
        Ok(_) if !text => {}
        Ok(_) => match std::fs::read(path) {
            Ok(bytes) => out.extend(text_findings(&bytes, internal)),
            Err(e) => out.push(format!("could not be read: {e}")),
        },
        Err(e) => out.push(format!("could not be read: {e}")),
    }
    out
}

/// A name as a report may print it: one word on one line, so a name with
/// a space or a newline in it cannot pass for a row of its own.
fn printable(rel: &str) -> String {
    rel.escape_default().to_string().replace(' ', "\\x20")
}

fn refused(rel: &str, findings: &[String]) -> Row {
    let mut shown: Vec<String> = findings.iter().take(MAX_SHOWN).cloned().collect();
    if findings.len() > MAX_SHOWN {
        shown.push(format!("and {} more", findings.len() - MAX_SHOWN));
    }
    Row {
        path: format!("{DIR}/{}", printable(rel)),
        status: Status::Invalid,
        detail: shown.join("\n"),
    }
}

/// Every entry under `dir`, `rel` being its path below `site/`. Counts
/// the files it judged; a directory that cannot be listed is a finding,
/// never an empty one.
fn walk(dir: &Path, rel: &str, internal: &Internal, rows: &mut Vec<Row>) -> usize {
    let mut entries = Vec::new();
    match std::fs::read_dir(dir) {
        Ok(rd) => {
            for entry in rd {
                match entry {
                    Ok(e) => entries.push(e),
                    Err(e) => rows.push(refused(rel, &[format!("could not be listed: {e}")])),
                }
            }
        }
        Err(e) => {
            rows.push(refused(rel, &[format!("could not be listed: {e}")]));
            return 0;
        }
    }
    entries.sort_by_key(|e| e.file_name());
    let mut judged = 0;
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let below = if rel.is_empty() {
            name
        } else {
            format!("{rel}/{name}")
        };
        // `file_type` does not follow a link.
        match entry.file_type() {
            Ok(t) if t.is_dir() => judged += walk(&entry.path(), &below, internal, rows),
            Ok(t) if t.is_file() => {
                judged += 1;
                let findings = file_findings(&entry.path(), &below, internal);
                if !findings.is_empty() {
                    rows.push(refused(&below, &findings));
                }
            }
            Ok(_) => rows.push(refused(
                &below,
                &["not a regular file (a link publishes what it points at)".to_string()],
            )),
            Err(e) => rows.push(refused(&below, &[format!("could not be read: {e}")])),
        }
    }
    judged
}

/// The rows `boss tenant check` reports for `tenant/site/`: none when
/// the tenant has no site, one OK row when every file passes, and one
/// INVALID row per refused file.
pub fn rows(tenant: &Path) -> Vec<Row> {
    rows_against(tenant, Internal::parse(ESTATE_TOML))
}

fn rows_against(tenant: &Path, internal: Result<Internal, String>) -> Vec<Row> {
    let site = tenant.join(DIR);
    let invalid = |why: String| {
        vec![Row {
            path: format!("{DIR}/"),
            status: Status::Invalid,
            detail: why,
        }]
    };
    match std::fs::symlink_metadata(&site) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return invalid("not a directory".to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => return invalid(format!("could not be read: {e}")),
    }
    let internal = match internal {
        Ok(internal) => internal,
        Err(why) => return invalid(why),
    };
    let mut rows = Vec::new();
    let judged = walk(&site, "", &internal, &mut rows);
    if rows.is_empty() {
        rows.push(Row {
            path: format!("{DIR}/"),
            status: Status::Ok,
            detail: format!(
                "{judged} files: known types, plain names, no draft, no source map, no internal \
                 host name or LAN address"
            ),
        });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_testing::scratch::{create_dir, scratch_dir, write_file};
    use std::path::PathBuf;

    /// A site of one clean page, stylesheet and document, as a tenant's
    /// is, plus the files each case adds.
    fn tenant(case: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = scratch_dir(&format!("tenant-site-{case}"));
        let site = dir.join(DIR);
        create_dir(&site);
        write_file(
            &site.join("index.html"),
            "<!doctype html>\n<p>The forge is where work is built. Version 10.2.3.</p>\n\
             <p>Run it on http://127.0.0.1:7900 or see https://boss.example.com/docs.</p>\n\
             <p>8.8.8.8 is a public resolver and 172.32.0.1 is not private.</p>\n",
        );
        write_file(
            &site.join("style.css"),
            "a::before { content: 'x'; }\n.row-2 { width: 10.5%; }\n",
        );
        write_file(&site.join("evidence.json"), "{\"draft\": false}\n");
        for (rel, body) in files {
            let path = site.join(rel);
            create_dir(path.parent().unwrap());
            write_file(&path, body);
        }
        dir
    }

    /// The refused rows as `path: detail`, an OK row being nothing.
    fn refusals(dir: &Path) -> Vec<(String, String)> {
        rows(dir)
            .into_iter()
            .filter(|r| r.status != Status::Ok)
            .map(|r| (r.path, r.detail))
            .collect()
    }

    #[test]
    fn a_tenant_without_a_site_has_no_row_and_a_clean_site_has_one() {
        let none = scratch_dir("tenant-site-none");
        assert_eq!(rows(&none), Vec::new());
        let clean = tenant("clean", &[("docs/guide.html", "<p>read this</p>\n")]);
        let rows = rows(&clean);
        assert_eq!(rows.len(), 1, "{rows:#?}");
        assert_eq!(
            (rows[0].path.as_str(), rows[0].status),
            ("site/", Status::Ok)
        );
        assert!(rows[0].detail.starts_with("4 files"), "{}", rows[0].detail);
        // This repository's example tenant publishes no site.
        let example = boss_testing::repo_root().join("examples/brewery");
        assert_eq!(super::rows(&example), Vec::new());
    }

    #[test]
    fn only_a_known_type_with_a_plain_finished_name_is_published() {
        for (file, rule) in [
            ("index.html.bak", "not a file type"),
            ("notes.md", "not a file type"),
            ("seeds.toml", "not a file type"),
            ("dump.sql", "not a file type"),
            ("LICENSE", "not a file type"),
            ("index.HTML", "not a file type"),
            ("index.html~", "not a file type"),
            (".htaccess", "a dotfile"),
            (".env.json", "a dotfile"),
            (".well/known.json", "a dotfile"),
            ("app.js.map", "a source map"),
            ("_next.html", "a draft"),
            ("post-draft.html", "a draft"),
            ("Draft.html", "a draft"),
            ("drafts/post.html", "a draft"),
            ("wip_page.html", "a draft"),
            ("two words.html", "only letters, digits"),
            ("a\nINVALID x.html", "only letters, digits"),
        ] {
            let dir = tenant("names", &[(file, "x\n")]);
            let found = refusals(&dir);
            assert_eq!(found.len(), 1, "{file}: {found:?}");
            assert_eq!(found[0].0, format!("site/{}", printable(file)));
            assert!(
                !found[0].0.contains([' ', '\n']),
                "one word, one line: {found:?}"
            );
            assert!(found[0].1.contains(rule), "{file}: {found:?}");
        }
        // Words that only start like one are names.
        let dir = tenant(
            "near-names",
            &[("drafting.html", "x\n"), ("wipe.css", "x\n")],
        );
        assert_eq!(refusals(&dir), Vec::new());
    }

    #[test]
    fn a_link_is_refused_because_the_stage_copies_what_it_points_at() {
        let dir = tenant("links", &[]);
        write_file(&dir.join("employees.json"), "[]\n");
        std::os::unix::fs::symlink("../employees.json", dir.join("site/people.json")).unwrap();
        std::os::unix::fs::symlink("..", dir.join("site/up")).unwrap();
        let found = refusals(&dir);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(
            found.iter().all(|(_, d)| d.contains("not a regular file")),
            "{found:?}"
        );
        // And the directory itself.
        let linked = scratch_dir("tenant-site-linked");
        std::os::unix::fs::symlink(dir.join(DIR), linked.join(DIR)).unwrap();
        assert_eq!(
            refusals(&linked),
            vec![("site/".to_string(), "not a directory".to_string())]
        );
    }

    #[test]
    fn a_source_map_reference_is_refused_by_line() {
        let dir = tenant(
            "map-ref",
            &[("app.js", "run();\n//# sourceMappingURL=app.js.map\n")],
        );
        let found = refusals(&dir);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].1, format!("line 2: {MAP_RULE}"));
    }

    #[test]
    fn a_lan_address_is_refused_in_every_private_range_and_never_repeated() {
        for address in [
            "10.1.2.3",
            "http://10.1.2.3:8080/x",
            "10.1.0.0/16",
            "at 10.1.2.3.",
            "172.16.0.9",
            "172.31.255.1",
            "192.168.7.7",
            "169.254.1.1",
            "100.64.0.1",
            "100.127.9.9",
            "http://[fd12:3456::1]/",
            "fe80::1",
        ] {
            let body = format!("<p>one</p>\n<p>{address}</p>\n");
            for file in ["p.html", "p.js", "p.css", "p.json", "p.svg", "in/p.mjs"] {
                let dir = tenant("lan", &[(file, &body)]);
                assert_eq!(
                    refusals(&dir),
                    vec![(format!("site/{file}"), format!("line 2: {ADDRESS_RULE}"))],
                    "{address} in {file}"
                );
            }
        }
        for public in [
            "100.63.0.1",
            "100.128.0.1",
            "2001:db8::1",
            "11.1.2.3",
            "10.1.2",
        ] {
            let dir = tenant("public-address", &[("p.html", public)]);
            assert_eq!(refusals(&dir), Vec::new(), "{public}");
        }
    }

    #[test]
    fn a_private_use_name_is_refused_and_a_word_like_one_is_not() {
        for name in [
            "http://jobs.prod.svc.cluster.local:7900/api",
            "jobs.prod.svc",
            "printer.local",
            "db.internal",
            "nas.LAN",
            "box.home.arpa.",
        ] {
            let dir = tenant("private-names", &[("p.html", name)]);
            assert_eq!(
                refusals(&dir),
                vec![("site/p.html".to_string(), format!("line 1: {HOST_RULE}"))],
                "{name}"
            );
        }
        for word in [
            "local",
            "the internal team",
            "lantern.example",
            ".local { }",
        ] {
            let dir = tenant("near-private", &[("p.html", word)]);
            assert_eq!(refusals(&dir), Vec::new(), "{word}");
        }
    }

    /// The names and addresses come from the estate file: every node,
    /// every address and every service it declares is refused, and no
    /// finding says which one it was.
    #[test]
    fn everything_the_estate_file_declares_is_refused_in_a_page() {
        let internal = Internal::parse(ESTATE_TOML).unwrap();
        let table: toml::Table = toml::from_str(ESTATE_TOML).unwrap();
        let nodes = boss_jobs::estate_seed::parse_estate_toml(ESTATE_TOML).unwrap();
        let mut spelled: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
        spelled.extend(nodes.iter().map(|n| n.address.clone()));
        for key in [
            "sor_url",
            "sor_cluster_url",
            "forge_host",
            "forge_url",
            "forge_registry",
            "forge_journal",
        ] {
            spelled.push(host_of(table[key].as_str().unwrap()));
        }
        spelled.extend(
            table["host_identity"]
                .as_table()
                .unwrap()
                .values()
                .map(|v| v.as_str().unwrap().to_string()),
        );
        for name in spelled {
            assert!(
                internal.hosts.contains(&name)
                    || name
                        .parse()
                        .is_ok_and(|a: IpAddr| internal.addresses.contains(&a)),
                "estate.toml declares {name} and the check does not know it"
            );
            let dir = tenant(
                "estate",
                &[(
                    "p.html",
                    &format!("<p>\n<a href=\"http://{name}:80/\">x</a>\n"),
                )],
            );
            let found = refusals(&dir);
            assert_eq!(found.len(), 1, "{name}: {found:?}");
            // The line and the rule, and not a word of what matched.
            assert!(
                [HOST_RULE, ADDRESS_RULE]
                    .iter()
                    .any(|rule| found[0].1 == format!("line 2: {rule}")),
                "{found:?}"
            );
        }
        // The public mirror is not an internal host.
        let dir = tenant(
            "mirror",
            &[("p.html", table["mirror_url"].as_str().unwrap())],
        );
        assert_eq!(refusals(&dir), Vec::new());
    }

    #[test]
    fn a_plain_word_is_a_host_only_where_a_host_stands() {
        for (line, host, is) in [
            ("the forge builds it", "forge", false),
            ("a forge: what it is", "forge", false),
            ("http://forge/x", "forge", true),
            ("git@forge", "forge", true),
            ("forge:3000", "forge", true),
            ("reforge:3000", "forge", false),
            ("n-1 is a node", "n-1", true),
            ("http://n-1.example", "n-1", true),
            ("n-10 and an-1", "n-1", false),
        ] {
            assert_eq!(names(line, host), is, "{host} in {line}");
        }
    }

    #[test]
    fn what_cannot_be_judged_is_refused_and_never_passed() {
        let dir = tenant("utf8", &[]);
        std::fs::write(dir.join("site/p.html"), [0xff, 0xfe, b'x']).unwrap();
        let found = refusals(&dir);
        assert!(
            found.len() == 1 && found[0].1.contains("not UTF-8"),
            "{found:?}"
        );
        // An estate nobody could read judges nothing.
        let dir = tenant("estate-dark", &[]);
        for estate in ["not toml", "", "mirror_url = \"https://example.com\"\n"] {
            let internal = Internal::parse(estate);
            assert!(internal.is_err(), "{estate:?}");
            let rows = rows_against(&dir, internal);
            assert_eq!(rows.len(), 1, "{rows:?}");
            assert_eq!(rows[0].status, Status::Invalid);
        }
        let big = "x\n".repeat(600_000);
        let dir = tenant("big", &[("p.html", &big)]);
        let found = refusals(&dir);
        assert!(
            found.len() == 1 && found[0].1.contains("over the"),
            "{found:?}"
        );
    }

    #[test]
    fn a_files_findings_are_bounded_and_the_rest_are_counted() {
        let body = "10.1.2.3\n".repeat(25);
        let dir = tenant("bounded", &[("p.html", &body)]);
        let found = refusals(&dir);
        assert_eq!(found.len(), 1);
        let lines: Vec<&str> = found[0].1.lines().collect();
        assert_eq!(lines.len(), MAX_SHOWN + 1, "{lines:?}");
        assert_eq!(*lines.last().unwrap(), "and 15 more");
    }

    /// The verb a tenant car's receipt is copied from, the converge runs
    /// and the publish refuses on: a refused site fails it.
    #[test]
    fn tenant_check_carries_the_sites_verdict() {
        let dir = scratch_dir("tenant-site-verb").join("acme");
        crate::tenant::init("acme", Some(&dir)).unwrap();
        create_dir(&dir.join(DIR));
        write_file(&dir.join("site/index.html"), "<p>hello</p>\n");
        let report = crate::tenant::check(&dir);
        assert!(report.passed(), "{}", report.render(&dir));
        assert!(report.render(&dir).contains("OK       site/"));

        write_file(
            &dir.join("site/index.html"),
            "<p>hello</p>\n<p>10.1.2.3</p>\n",
        );
        let report = crate::tenant::check(&dir);
        let text = report.render(&dir);
        assert!(!report.passed(), "{text}");
        assert!(crate::tenant::passing_receipt(&text).is_err(), "{text}");
        assert!(
            text.lines()
                .any(|l| l.starts_with("  INVALID  site/index.html ") && l.contains(" line 2: ")),
            "the row the converge reads a file and a line from: {text}"
        );
        assert!(
            !text.contains("10.1.2.3") && !text.contains("hello"),
            "{text}"
        );
    }

    /// The two lists are one fact (CLAUDE.md §9a): the types a site may
    /// hold are the arms of the gateway's content-type match.
    #[test]
    fn the_known_types_are_the_ones_the_gateway_names() {
        let source = std::fs::read_to_string(
            boss_testing::repo_root().join("crates/core/boss-gateway/src/static_files.rs"),
        )
        .unwrap();
        let body = source
            .split_once("fn guess_content_type(path: &Path) -> HeaderValue {")
            .and_then(|(_, rest)| rest.split_once("match ext {"))
            .and_then(|(_, rest)| rest.split_once("_ =>"))
            .map(|(arms, _)| arms)
            .expect("the gateway's content-type match");
        let gateway: BTreeSet<String> = body
            .lines()
            .filter_map(|l| l.split_once("=>").map(|(exts, _)| exts))
            .flat_map(|exts| exts.split('|'))
            .map(|ext| ext.trim().trim_matches('"').to_string())
            .collect();
        let ours: BTreeSet<String> = KNOWN_TYPES.iter().map(|(e, _)| e.to_string()).collect();
        assert_eq!(ours, gateway);
    }
}
