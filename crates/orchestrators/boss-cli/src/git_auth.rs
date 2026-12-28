//! The conductor's forge credential rides on its OWN git commands — as
//! configuration only those child processes can see — and is written
//! into nobody's `~/.gitconfig`.
//!
//! WHY. The conductor moved into the cluster with only a token file
//! (`BOSS_TRAIN_FORGE_TOKEN_FILE`), and its clone, fetch and push all
//! need it on a private forge. The first fix wrote it with `git config
//! --global http.extraHeader` on every preflight, reasoning that the
//! container's HOME is its own and does not survive a roll. Both true —
//! and on 2026-09-05 an operator ran one `boss train cancel` on the
//! shared dev pod with a different token file, and that write replaced
//! the pod's working push credential with a read-only token: every
//! `git push` from the pod answered 403 on the receive-pack handshake
//! (reads fine) until the header was found and removed by hand
//! (packet 10bb1e1a). A verb given a credential for ITS clone must not
//! reach into the operator's global git config with it.
//!
//! HOW. git reads `GIT_CONFIG_COUNT` / `GIT_CONFIG_KEY_n` /
//! `GIT_CONFIG_VALUE_n` from the environment as configuration of the
//! highest precedence — the same precedence as `git -c`, above every
//! file. [`command`] returns a [`Git`] that is run carrying the header as
//! exactly that, scoped to the forge URL (`http.<forge>/.extraHeader`,
//! so a request git addresses to another host carries none), computed
//! from the token file each time. Nothing is written anywhere; a fresh
//! pod has the credential the moment it has the token file; an
//! operator's own git config is never touched. A parent that already
//! exports `GIT_CONFIG_COUNT` keeps its entries — ours is appended after
//! them.
//!
//! NO PROXY. A git with the header carries an EMPTY `http.<forge>/.proxy`,
//! scoped the same way ([`ForgeAuth::proxy_switch`]). git's curl otherwise reads the proxy from
//! `http_proxy` / `all_proxy` and their spellings, loopback and plain
//! http included, and sends the header to whatever answers there: the
//! Rust senders of the same token were closed against that in 6162aff2
//! and git was not (review a2172ed3 of car 01872c8e, backlog 3107bfb1).
//! An empty `http.proxy` is git's own "disable proxying" — it is read
//! before any variable and handed to curl as an empty CURLOPT_PROXY —
//! so no exemption list has to name the forge's host the way curl
//! would spell it. Measured with git 2.39.5, the Debian bookworm git
//! the conductor's runtime image (`debian:bookworm-slim`) installs, by
//! a test that runs git against a recording proxy. It does not beat every
//! entry a git config can hold: one for a repository under the forge is
//! more specific, and git takes a `remote.<name>.proxy` ahead of any
//! `http.proxy` (measured, backlog 8ba6787f). So git is asked for both
//! before it is given the credential, as it is for a redirect, below.
//!
//! NO REDIRECT. That scope is judged once, on the URL git was asked for.
//! By default git follows a redirect of its first request
//! (`http.followRedirects=initial`), takes the server it was sent on to as
//! the repository's from then on, and puts the header on what it asks that
//! server next: the `POST` of a clone, a fetch and a push alike (measured
//! with git 2.39.5, backlog 8d5b4c47). So a git here is told to follow
//! none, in general ([`NO_REDIRECT`]) and for the forge's URL
//! ([`ForgeAuth::redirect_switch`]). git takes the most specific entry that
//! matches, so one naming a repository under the forge, or a user of it,
//! still beats both. Saying it is therefore not enough: before a [`Git`]
//! is given the credential, git is asked, offline and as that command will
//! read it, what the setting comes to at every such URL, and a git that
//! would follow one is not run. A forge that answers with a redirect is
//! then a failed command. A git with no credential from here carries the
//! general switch alone and is asked nothing.
//!
//! NO HOOK. git hands its whole environment to every hook it runs, and a
//! hook here is tree code (`infra/git-hooks/pre-push` runs the pre-flight
//! of the tree being pushed), so a hook of a git built here could read
//! the header out of `GIT_CONFIG_VALUE_n`, and any `GIT_CONFIG_*` the
//! parent exported (backlog 954b9a08). So every git this module builds
//! runs none: see [`NO_HOOKS`]. What a hook would have checked, the gate
//! checks.
//!
//! Best-effort by design: no token file, or an empty one, means the
//! command runs anonymous and fails loudly at the next remote op rather
//! than silently pretending to be configured. So does a git whose
//! configuration could not be read, which says so on stderr.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Output, Stdio};

use crate::train::env_or;

/// The forge credential: the header carrying the token, and the forge
/// URL both of its git configuration entries are scoped to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ForgeAuth {
    /// The forge URL with exactly one trailing slash, so a scoped key
    /// matches every repository under it and no other host.
    pub(crate) forge: String,
    /// The header line itself.
    pub(crate) value: String,
}

impl ForgeAuth {
    /// `http.<forge>/.extraHeader` — the token, on requests to the forge.
    pub(crate) fn header_key(&self) -> String {
        format!("http.{}.extraHeader", self.forge)
    }

    /// `http.<forge>/.proxy=`, for argv: set EMPTY, which git reads as "no
    /// proxy for this URL" ahead of every proxy variable (backlog
    /// 3107bfb1). Without it git's curl went wherever the environment's
    /// proxy pointed, header and all. On argv so that it also beats a
    /// parent's `git -c` for the same URL (backlog 8ba6787f).
    pub(crate) fn proxy_switch(&self) -> String {
        format!("http.{}.proxy=", self.forge)
    }

    /// `http.<forge>/.followRedirects=false`, for argv. It beats the same
    /// key in every file, and the general one anywhere (backlog 8d5b4c47).
    pub(crate) fn redirect_switch(&self) -> String {
        format!("http.{}.followRedirects=false", self.forge)
    }

    /// The URL at the forge that a git config entry scoped to `scope`
    /// speaks for: the forge's own host with that entry's user and path.
    /// Put on the forge's host whatever host the entry names, because one
    /// with a `*` in it can match the forge as closely as its own name
    /// does. Asked there, an entry for another server answers as if it
    /// were not set. No password: the URL goes on argv and in an error.
    fn url_under(&self, scope: &str) -> Option<String> {
        let (_, rest) = scope.split_once("://")?;
        let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let (scheme, forge) = self.forge.split_once("://")?;
        let host = forge.split('/').next()?;
        let user = authority
            .rsplit_once('@')
            .map_or(String::new(), |(who, _)| {
                format!("{}@", who.split(':').next().unwrap_or_default())
            });
        Some(format!("{scheme}://{user}{host}{path}"))
    }

    /// `text` with the token taken out, for a git's words that go on a
    /// record: a server can send back what it was sent.
    pub(crate) fn taken_out_of(&self, text: &str) -> String {
        let token = self.value.strip_prefix(TOKEN_HEADER);
        text.replace(token.unwrap_or(&self.value), "[the forge credential]")
    }
}

/// What the header line says before the token.
const TOKEN_HEADER: &str = "Authorization: token ";

/// The credential from the environment the conductor runs in, or None
/// when there is no usable token file.
pub(crate) fn forge_auth() -> Option<ForgeAuth> {
    forge_auth_from(
        &env_or("BOSS_TRAIN_FORGE_TOKEN_FILE", "/etc/boss-train/forge.token"),
        &env_or("BOSS_TRAIN_FORGE_URL", "http://10.20.0.15:3000"),
    )
}

/// The credential from a token file and a forge URL. Pure apart from
/// the file read, so the shape is pinned without touching the process
/// environment.
pub(crate) fn forge_auth_from(token_file: &str, forge_url: &str) -> Option<ForgeAuth> {
    let token = fs::read_to_string(token_file).ok()?;
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    Some(ForgeAuth {
        forge: format!("{}/", forge_url.trim_end_matches('/')),
        value: format!("{TOKEN_HEADER}{token}"),
    })
}

/// The switches that leave a git no hook to run: the directory every
/// hook is looked up in, and `core.fsmonitor`, the one hook git reads
/// from a path of its own. On argv and not among the `GIT_CONFIG_*`
/// entries because git reads those before `GIT_CONFIG_PARAMETERS`, so a
/// parent's `git -c core.hooksPath=…` would put its hooks back; git
/// appends argv's `-c` after the parent's, and the last one wins.
const NO_HOOKS: [&str; 4] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
];

/// The switch that keeps a git at the server it was asked for. On argv for
/// the reason [`NO_HOOKS`] is: a parent's `git -c` would win over a
/// `GIT_CONFIG_*` entry. A git config that names the forge's own URL wins
/// over this one, so a git with the credential carries a second, for that
/// URL, and is asked what the two come to: see [`Git`].
const NO_REDIRECT: [&str; 2] = ["-c", "http.followRedirects=false"];

/// A `git` command of this module: a [`Command`] that is given the forge
/// credential as it is run, once git has said that it would follow no
/// redirect at the forge with it (backlog 8d5b4c47) and use no proxy
/// (backlog 8ba6787f).
///
/// Asked at the run and not when it is built because the repository is the
/// caller's to name, and that repository's own config is one of the places
/// an entry can stand. The credential is on the command nowhere else, so a
/// way to run it that skips the question is a git without one.
pub(crate) struct Git {
    cmd: Command,
    auth: Option<ForgeAuth>,
}

impl Git {
    pub(crate) fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.cmd.arg(arg);
        self
    }

    pub(crate) fn args(&mut self, args: impl IntoIterator<Item: AsRef<OsStr>>) -> &mut Self {
        self.cmd.args(args);
        self
    }

    pub(crate) fn env(&mut self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.cmd.env(name, value);
        self
    }

    pub(crate) fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Self {
        self.cmd.current_dir(dir);
        self
    }

    pub(crate) fn stdin(&mut self, to: impl Into<Stdio>) -> &mut Self {
        self.cmd.stdin(to);
        self
    }

    pub(crate) fn stdout(&mut self, to: impl Into<Stdio>) -> &mut Self {
        self.cmd.stdout(to);
        self
    }

    pub(crate) fn stderr(&mut self, to: impl Into<Stdio>) -> &mut Self {
        self.cmd.stderr(to);
        self
    }

    /// The command under it, without the credential, for a helper that sets
    /// a [`Command`] up. Run from here it is an anonymous git.
    pub(crate) fn bare(&mut self) -> &mut Command {
        &mut self.cmd
    }

    pub(crate) fn output(&mut self) -> io::Result<Output> {
        self.with_credential()?.output()
    }

    pub(crate) fn status(&mut self) -> io::Result<ExitStatus> {
        self.with_credential()?.status()
    }

    pub(crate) fn spawn(&mut self) -> io::Result<Child> {
        self.with_credential()?.spawn()
    }

    /// The same git for tokio to run. Last, after every argument: what was
    /// asked is what the command said when it was turned into this.
    pub(crate) fn into_async(mut self) -> io::Result<tokio::process::Command> {
        self.with_credential()?;
        Ok(self.cmd.into())
    }

    /// The command as it runs: with the credential if there is one, git's
    /// answer about redirects and proxies permitting. A redirect it would
    /// follow, or a proxy it would use, is an error and nothing is run. No
    /// answer is no credential, and the run itself then says what is wrong:
    /// a caller may be asking exactly whether this is a repository git can
    /// read.
    fn with_credential(&mut self) -> io::Result<&mut Command> {
        let Some(auth) = self.auth.clone() else {
            return Ok(&mut self.cmd);
        };
        match self.way_out(&auth) {
            Ok(None) => {
                let base = std::env::var("GIT_CONFIG_COUNT")
                    .ok()
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(0);
                apply_at(&mut self.cmd, &auth, base);
                // A clone copies a template's config into the repository it
                // makes, after the question and before the forge is asked.
                self.cmd.env("GIT_TEMPLATE_DIR", "");
            }
            Ok(Some((what, entry))) => {
                return Err(io::Error::other(format!(
                    "git was not run: a git config entry {what}, which would hand the forge \
                     credential to another server. Remove that {entry} entry: `git config -l` \
                     lists it, and it stands in the repository's, the user's or the system's git \
                     config, or in a parent's `git -c`"
                )));
            }
            Err(why) => eprintln!(
                "boss: this git runs without the forge credential, because git did not say \
                 whether it follows a redirect or uses a proxy: {why}"
            ),
        }
        Ok(&mut self.cmd)
    }

    /// The first way this git's configuration would take the credential to
    /// another server than the forge: what an entry does, and the key it
    /// has. By git's own reading of the configuration it will have: every
    /// entry scoped to a URL is listed, and git is asked what the setting
    /// comes to at the URL each speaks for, because the entry that wins at
    /// any repository also wins there. One that says what is wanted need
    /// not be asked about. The switches this command carries are in that
    /// list or the list is not of this command.
    ///
    /// A `remote.<name>.proxy` beats every one of those, so any that names
    /// a proxy is a way out. Which remote a git goes to is not read off its
    /// words: a clone names its own, a URL is one too, and guessing wrong
    /// sends the credential.
    ///
    /// Nor can git say now what a conditional include brings to a clone:
    /// `gitdir:` and `hasconfig:` are judged in the repository it makes
    /// (measured with git 2.39.5). So a clone is not run beside one.
    fn way_out(&self, auth: &ForgeAuth) -> Result<Option<(String, String)>, String> {
        let listed = self.config(&["--null", "--get-regexp", DECIDES_THE_SERVER])?;
        let said = String::from_utf8_lossy(&listed.stderr);
        let listed = String::from_utf8_lossy(&listed.stdout);
        for (setting, wanted) in [("followredirects", "false"), ("proxy", "")] {
            let ours = format!("http.{}.{setting}\n{wanted}", auth.forge);
            if !listed.split('\0').any(|entry| entry == ours) {
                return Err(format!(
                    "its own {setting} switch is not listed. {}",
                    said.trim()
                ));
            }
        }
        let mut remotes = BTreeMap::new();
        for entry in listed.split('\0') {
            // A key with no value is true to git.
            let (key, value) = entry.split_once('\n').unwrap_or((entry, "true"));
            let Some((scope, setting)) = key.rsplit_once('.') else {
                continue;
            };
            if scope.starts_with("includeif.") {
                if self.words().1.is_some_and(|word| word == "clone") {
                    return Ok(Some((
                        "is a conditional include, which can have a clone follow a redirect or \
                         use a proxy once it has made its repository"
                            .into(),
                        "includeIf.<condition>.path".into(),
                    )));
                }
                continue;
            }
            if let Some(name) = scope.strip_prefix("remote.") {
                // The last one listed is the one git takes.
                remotes.insert(name, value);
                continue;
            }
            let scope = scope.strip_prefix("http.");
            let Some(url) = scope.and_then(|scope| auth.url_under(scope)) else {
                continue;
            };
            // `initial` is no boolean, so git's answer to it is an error:
            // like any other answer that is not the one wanted, it is a way
            // out. A proxy is asked for as it is written: `false` is a host.
            let (wanted, answer, does, key, kind) = if setting == "proxy" {
                ("", "\n", "use a proxy", "http.proxy", None)
            } else {
                let (does, key) = ("follow a redirect", "http.followRedirects");
                ("false", "false\n", does, key, Some("--type=bool"))
            };
            let mut ask = Vec::from_iter(kind);
            ask.extend(["--get-urlmatch", key, &url]);
            if value != wanted && self.config(&ask)?.stdout != answer.as_bytes() {
                return Ok(Some((
                    format!("has it {does} at {url}"),
                    key.replacen("http.", "http.<url>.", 1),
                )));
            }
        }
        let proxied = remotes.iter().find(|(_, proxy)| !proxy.is_empty());
        Ok(proxied.map(|(name, _)| {
            // A remote can be named by a URL, with a password in it.
            let name = if name.contains('@') { "<name>" } else { name };
            (
                "has it use a proxy for a remote".into(),
                format!("remote.{name}.proxy"),
            )
        }))
    }

    /// The words before this command's subcommand, and the subcommand.
    fn words(&self) -> (Vec<&OsStr>, Option<&OsStr>) {
        let mut before = Vec::new();
        let mut words = self.cmd.get_args();
        while let Some(word) = words.next() {
            if !word.as_encoded_bytes().starts_with(b"-") {
                return (before, Some(word));
            }
            before.push(word);
            if TAKES_A_WORD.iter().any(|option| word == *option) {
                before.extend(words.next());
            }
        }
        (before, None)
    }

    /// What `git config <args>` answers where this command would run: its
    /// directory, its environment, and the words before its subcommand,
    /// which name the repository and carry every `-c`. It reads files only.
    fn config(&self, args: &[&str]) -> Result<Output, String> {
        let mut ask = Command::new("git");
        ask.args(self.words().0);
        for (name, value) in self.cmd.get_envs() {
            match value {
                Some(value) => ask.env(name, value),
                None => ask.env_remove(name),
            };
        }
        if let Some(dir) = self.cmd.get_current_dir() {
            ask.current_dir(dir);
        }
        // `git config` alone reads this one, and then no other file.
        ask.env_remove("GIT_CONFIG")
            .arg("config")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("git config could not run: {e}"))
    }
}

/// Every `http.<url>.followRedirects`, `http.<url>.proxy`,
/// `remote.<name>.proxy` and conditional include, as `git config` spells a
/// key.
const DECIDES_THE_SERVER: &str =
    r"^(http\..*\.(followredirects|proxy)|remote\..*\.proxy|includeif\..*\.path)$";

/// git's own options whose value is the next word, not after an `=`.
const TAKES_A_WORD: [&str; 6] = [
    "-C",
    "-c",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--config-env",
];

/// A `git` command carrying the forge credential, if there is one, and
/// running no hook and following no redirect either way. With the
/// credential it uses no proxy.
pub(crate) fn command() -> Git {
    command_with(forge_auth().as_ref())
}

/// A `git` command carrying `auth`, if given — [`command`] with the
/// credential passed in, so a caller can pin that its git carries one
/// without writing the process environment (backlog cb3d8952).
pub(crate) fn command_with(auth: Option<&ForgeAuth>) -> Git {
    let mut cmd = Command::new("git");
    cmd.args(NO_HOOKS).args(NO_REDIRECT);
    if let Some(auth) = auth {
        cmd.args(["-c", &auth.redirect_switch()]);
        cmd.args(["-c", &auth.proxy_switch()]);
    }
    Git {
        cmd,
        auth: auth.cloned(),
    }
}

/// [`command`] for a push to `url`, which carries the credential only to
/// a remote that could be asked for it. git starts a path remote's
/// `receive-pack` as its own child and that repository's hooks under it:
/// it drops the `GIT_CONFIG_COUNT` and the `-c`s above on the way, but
/// leaves each `GIT_CONFIG_VALUE_n` (measured with git 2.39.5, backlog
/// 954b9a08). The header is read only over http, so nothing is lost.
pub(crate) fn command_to(url: &str) -> Git {
    command_with(forge_auth().filter(|_| is_http(url)).as_ref())
}

/// Whether git reaches `url` over http, where the header can be used.
fn is_http(url: &str) -> bool {
    let url = url.trim_start().to_ascii_lowercase();
    url.starts_with("http://") || url.starts_with("https://")
}

/// Put the header of `auth` on `cmd` as the `n`-th `GIT_CONFIG_*` entry,
/// keeping any entries `0..n` the parent already exports. The header
/// alone: what keeps it at the forge and off every proxy is on argv, and
/// [`Git`] puts it on once git has said that it holds.
pub(crate) fn apply_at(cmd: &mut Command, auth: &ForgeAuth, n: usize) {
    cmd.env("GIT_CONFIG_COUNT", (n + 1).to_string());
    cmd.env(format!("GIT_CONFIG_KEY_{n}"), auth.header_key());
    cmd.env(format!("GIT_CONFIG_VALUE_{n}"), &auth.value);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token_file(contents: &str) -> tempfile::NamedTempFile {
        let f = tempfile::NamedTempFile::new().unwrap();
        fs::write(f.path(), contents).unwrap();
        f
    }

    #[test]
    fn the_credential_is_a_header_scoped_to_the_forge_url() {
        let f = token_file("abc123\n");
        let auth = forge_auth_from(f.path().to_str().unwrap(), "http://10.20.0.15:3000/").unwrap();
        assert_eq!(
            auth.header_key(),
            "http.http://10.20.0.15:3000/.extraHeader"
        );
        assert_eq!(auth.proxy_switch(), "http.http://10.20.0.15:3000/.proxy=");
        assert_eq!(auth.value, "Authorization: token abc123");
        // Spelled with or without the slash, the scope is the same.
        let bare = forge_auth_from(f.path().to_str().unwrap(), "http://10.20.0.15:3000").unwrap();
        assert_eq!(bare, auth);
    }

    #[test]
    fn no_token_means_no_credential_not_a_broken_one() {
        assert_eq!(
            forge_auth_from("/nonexistent/forge.token", "http://f"),
            None
        );
        let empty = token_file("  \n");
        assert_eq!(
            forge_auth_from(empty.path().to_str().unwrap(), "http://f"),
            None
        );
    }

    #[test]
    fn git_reads_the_credential_off_the_command_and_nothing_is_written() {
        // The behavioural pin: a git child of this command sees the
        // header as configuration — and only that child does. The
        // process's own environment and every config file stay as
        // they were, which is the whole point.
        let f = token_file("secret-token");
        let auth = forge_auth_from(f.path().to_str().unwrap(), "http://forge.test").unwrap();
        let mut cmd = Command::new("git");
        apply_at(&mut cmd, &auth, 0);
        let out = cmd
            .args(["config", "--get", &auth.header_key()])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "Authorization: token secret-token"
        );
        // A plain git in the same process sees nothing of it.
        let plain = Command::new("git")
            .args(["config", "--get", &auth.header_key()])
            .output()
            .unwrap();
        assert!(
            !plain.status.success(),
            "the header leaked outside the command"
        );
    }

    #[test]
    fn a_parents_git_config_entries_are_kept_and_ours_appended() {
        let f = token_file("t");
        let auth = forge_auth_from(f.path().to_str().unwrap(), "http://forge.test").unwrap();
        let mut cmd = Command::new("git");
        cmd.env("GIT_CONFIG_COUNT", "1");
        cmd.env("GIT_CONFIG_KEY_0", "boss.parent");
        cmd.env("GIT_CONFIG_VALUE_0", "kept");
        apply_at(&mut cmd, &auth, 1);
        let out = cmd
            .args([
                "config",
                "--get-regexp",
                "^(boss\\.parent|http\\..*extraheader)$",
            ])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("boss.parent kept"), "{text}");
        assert!(text.contains("Authorization: token t"), "{text}");
        assert_eq!(cmd_env(&cmd, "GIT_CONFIG_COUNT").as_deref(), Some("2"));
    }

    /// A git this module did not build, run through the same helpers.
    fn plain(cmd: Command) -> Git {
        Git { cmd, auth: None }
    }

    fn cmd_env(cmd: &Command, name: &str) -> Option<String> {
        cmd.get_envs()
            .find(|(k, _)| *k == name)
            .and_then(|(_, v)| v)
            .map(|v| v.to_string_lossy().into_owned())
    }

    #[test]
    fn only_an_http_remote_is_one_the_header_can_be_for() {
        for url in ["http://f/r.git", " HTTPS://f/r.git\n"] {
            assert!(is_http(url), "{url:?}");
        }
        for url in [
            "",
            "/srv/r.git",
            "file:///srv/r.git",
            "ssh://f/r",
            "httpd/r",
        ] {
            assert!(!is_http(url), "{url:?}");
        }
    }

    /// Backlog 954b9a08. The hooks are planted in the clone's own config
    /// (and as its fsmonitor), and named again by a parent's `git -c`,
    /// the one channel an entry in `GIT_CONFIG_*` would lose to. Each
    /// records its name and whether the synthetic token is in its
    /// environment, never a value. The control is a plain git handed the
    /// header, which proves both hooks run here and read it.
    #[test]
    fn a_git_built_here_runs_no_hook() {
        const TOKEN: &str = "synthetic-hook-credential";
        let f = token_file(TOKEN);
        let auth = forge_auth_from(f.path().to_str().unwrap(), "http://forge.test").unwrap();
        let root = boss_testing::scratch_dir("git-auth-no-hook");
        let (repo, hooks, seen) = (root.join("repo"), root.join("hooks"), root.join("seen"));
        boss_testing::create_dir(&repo);
        boss_testing::create_dir(&hooks);
        for hook in ["pre-commit", "fsmonitor"] {
            boss_testing::write_exec(
                &hooks.join(hook),
                &format!(
                    "#!/bin/sh\nt=no\ncase \"$(env)\" in *{TOKEN}*) t=yes ;; esac\n\
                     echo \"{hook} token=$t\" >> '{}'\n",
                    seen.display()
                ),
            );
        }
        let hooks = hooks.to_str().unwrap();
        let in_repo = |mut cmd: Git| {
            cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env(
                    "GIT_CONFIG_PARAMETERS",
                    format!("'core.hooksPath'='{hooks}'"),
                )
                .arg("-C")
                .arg(&repo);
            cmd.bare()
                .envs(["AUTHOR", "COMMITTER"].map(|w| (format!("GIT_{w}_NAME"), "t")))
                .envs(["AUTHOR", "COMMITTER"].map(|w| (format!("GIT_{w}_EMAIL"), "t@t")));
            cmd
        };
        let ok = |mut cmd: Git| assert!(cmd.output().unwrap().status.success());
        let run = |cmd: Git, args: &[&str]| {
            let mut cmd = in_repo(cmd);
            cmd.args(args);
            ok(cmd);
        };
        run(plain(Command::new("git")), &["init", "-q"]);
        run(
            plain(Command::new("git")),
            &["config", "core.hooksPath", hooks],
        );
        let fsmonitor = format!("{hooks}/fsmonitor");
        run(
            plain(Command::new("git")),
            &["config", "core.fsmonitor", &fsmonitor],
        );
        let acts: [&[&str]; 2] = [&["status"], &["commit", "-q", "--allow-empty", "-m", "c"]];

        let _ = fs::remove_file(&seen);
        for act in acts {
            let mut control = Command::new("git");
            apply_at(&mut control, &auth, 0);
            run(plain(control), act);
        }
        let control = fs::read_to_string(&seen).unwrap_or_default();
        for hook in ["pre-commit", "fsmonitor"] {
            assert!(
                control.contains(&format!("{hook} token=yes")),
                "the fixture's {hook} does not run with the header, so it can catch nothing: \
                 {control}"
            );
        }

        for auth in [Some(&auth), None] {
            let _ = fs::remove_file(&seen);
            for act in acts {
                run(command_with(auth), act);
            }
            let ran = fs::read_to_string(&seen).unwrap_or_default();
            assert_eq!(
                ran,
                "",
                "a git built here ran a hook (auth {})",
                auth.is_some()
            );
        }
    }

    /// Accept one connection, record its request head, answer 404 so the
    /// git that sent it gives up at once. A listener nobody reaches
    /// leaves its thread parked on `accept` until the test binary exits.
    fn record_once(listener: std::net::TcpListener) -> std::sync::mpsc::Receiver<String> {
        use std::io::{Read, Write};
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let mut head = Vec::new();
            let mut buf = [0u8; 1024];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                match sock.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => head.extend_from_slice(&buf[..n]),
                }
            }
            let _ = tx.send(String::from_utf8_lossy(&head).into_owned());
            let _ = sock.write_all(
                b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            );
        });
        rx
    }

    /// What the forge and a proxy each saw of one `git ls-remote` against
    /// the forge, run by the command `git_for` builds for that forge's
    /// URL, with every proxy variable pointed at the proxy. The proxy is
    /// `127.0.0.2`, a different host from the forge's `127.0.0.1`.
    /// The variables are set on the CHILD (after the one helper strips
    /// the suite-runner's own), so no other test in this binary sees
    /// them and this test needs no binary of its own.
    fn ls_remote_under_a_proxy(
        git_for: impl FnOnce(&str) -> Git,
    ) -> (Option<String>, Option<String>) {
        let forge = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let forge_url = format!("http://{}", forge.local_addr().unwrap());
        let forge_saw = record_once(forge);
        let proxy = std::net::TcpListener::bind("127.0.0.2:0").unwrap();
        let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
        let proxy_saw = record_once(proxy);
        let mut cmd = git_for(&forge_url);
        boss_testing::without_proxy(cmd.bare());
        // The first six of the one list are the proxies themselves; the
        // last two are the exemptions, left removed by the helper.
        for var in &boss_testing::PROXY_VARS[..6] {
            cmd.env(var, &proxy_url);
        }
        let _ = cmd
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(["ls-remote", &format!("{forge_url}/david/boss.git")])
            .output()
            .unwrap();
        let wait = std::time::Duration::from_millis(1500);
        (
            forge_saw.recv_timeout(wait).ok(),
            proxy_saw.recv_timeout(wait).ok(),
        )
    }

    /// Backlog 3107bfb1 (review a2172ed3 of car 01872c8e): the Rust
    /// senders of the forge token stopped following an ambient proxy
    /// (6162aff2), and git did not — curl, under git, reads the proxy
    /// variables, so the train's clone, fetch and push handed the WRITE
    /// token to whatever answered at the proxy.
    #[test]
    fn a_git_carrying_the_forge_token_follows_no_ambient_proxy() {
        const TOKEN: &str = "forge-write-token-value";
        let f = token_file(TOKEN);
        let token_path = f.path().to_str().unwrap().to_string();

        // The control: a git given ONLY the header, the shape this module
        // built before, goes to the proxy with the token on it — so the
        // fixture is one this git reads, and a leak is one it catches.
        let (forge, proxy) = ls_remote_under_a_proxy(|url| {
            let auth = forge_auth_from(&token_path, url).unwrap();
            let mut cmd = Command::new("git");
            cmd.env("GIT_CONFIG_COUNT", "1")
                .env("GIT_CONFIG_KEY_0", auth.header_key())
                .env("GIT_CONFIG_VALUE_0", auth.value);
            plain(cmd)
        });
        assert_eq!(
            forge, None,
            "the control went direct: the fixture proxies nothing"
        );
        assert!(
            proxy.as_deref().is_some_and(|h| h.contains(TOKEN)),
            "the control's proxy did not see the token, so this fixture cannot catch a leak: \
             {proxy:?}"
        );

        // The command every git here is built by.
        let (forge, proxy) =
            ls_remote_under_a_proxy(|url| command_with(forge_auth_from(&token_path, url).as_ref()));
        assert_eq!(
            proxy, None,
            "a git carrying the forge token sent it to the proxy the environment names"
        );
        assert!(
            forge.as_deref().is_some_and(|h| h.contains(TOKEN)),
            "the forge did not receive the credentialed request directly: {forge:?}"
        );
    }

    /// Answer every request on `listener` with what `answer` makes of its
    /// path (a status with any header lines, and a body), recording each
    /// head before it is answered. The thread is left to the binary's end.
    fn record_all(
        listener: std::net::TcpListener,
        answer: impl Fn(&str) -> (String, String) + Send + 'static,
    ) -> std::sync::mpsc::Receiver<String> {
        use std::io::{BufRead, BufReader, Write};
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for mut sock in listener.incoming().map_while(Result::ok) {
                let head: String = BufReader::new(&sock)
                    .lines()
                    .map_while(Result::ok)
                    .take_while(|line| !line.is_empty())
                    .map(|line| line + "\n")
                    .collect();
                let (status, body) = answer(head.split(' ').nth(1).unwrap_or_default());
                let _ = tx.send(head);
                let length = body.len();
                let _ = sock.write_all(
                    format!(
                        "HTTP/1.1 {status}\r\ncontent-length: {length}\r\n\
                         connection: close\r\n\r\n{body}"
                    )
                    .as_bytes(),
                );
            }
        });
        rx
    }

    /// A repository's first answer over git's http protocol, holding one
    /// branch no clone here has, so git goes on to ask for more: that next
    /// request is the one the header rides on. Any other path is a 404.
    fn advertised(path: &str) -> (String, String) {
        let Some((_, service)) = path.split_once("/info/refs?service=") else {
            return ("404 Not Found".into(), String::new());
        };
        let line = |text: String| format!("{:04x}{text}", text.len() + 4);
        let (named, sha) = (line(format!("# service={service}\n")), "1".repeat(40));
        let branch = line(format!("{sha} refs/heads/main\0report-status\n"));
        (
            format!("200 OK\r\ncontent-type: application/x-{service}-advertisement"),
            format!("{named}0000{branch}0000"),
        )
    }

    /// What the forge and the server it redirects to were each sent by one
    /// `git <args> <forge>/r.git <last>`, and whether that git succeeded.
    /// Each head is recorded before it is answered, so by the time git has
    /// ended, whatever it sent is here.
    fn sent_under_a_redirect(
        mut cmd: Git,
        forge: std::net::TcpListener,
        global: &std::path::Path,
        args: &[&str],
        last: &str,
    ) -> (String, String, std::io::Result<std::process::Output>) {
        let other = std::net::TcpListener::bind("127.0.0.2:0").unwrap();
        let other_url = format!("http://{}", other.local_addr().unwrap());
        let other_saw = record_all(other, advertised);
        let forge_url = format!("http://{}", forge.local_addr().unwrap());
        let forge_saw = record_all(forge, move |path| {
            let found = format!("302 Found\r\nlocation: {other_url}{path}");
            (found, String::new())
        });
        boss_testing::without_proxy(cmd.bare());
        let out = cmd
            .env("GIT_CONFIG_GLOBAL", global)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(args)
            .arg(format!("{forge_url}/r.git"))
            .arg(last)
            .output();
        (
            forge_saw.try_iter().collect(),
            other_saw.try_iter().collect(),
            out,
        )
    }

    /// The three commands that take the credential to the forge, each with
    /// what follows the URL.
    const REMOTE_ACTS: [(&str, &str); 3] = [
        ("clone", "into"),
        ("fetch", "main"),
        ("push", "HEAD:refs/heads/x"),
    ];

    /// A repository holding one commit, under a scratch directory of `name`.
    fn repo_with_a_commit(name: &str) -> std::path::PathBuf {
        let repo = boss_testing::scratch_dir(name).join("repo");
        boss_testing::create_dir(&repo);
        for args in [
            &["init", "-q"][..],
            &["commit", "-q", "--allow-empty", "-m", "c"],
        ] {
            let mut git = Command::new("git");
            git.env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(["-c", "core.hooksPath=/dev/null", "-C"])
                .arg(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args);
            assert!(git.output().unwrap().status.success(), "{args:?}");
        }
        repo
    }

    /// Backlog 8d5b4c47 (found by run 839f432c). The header is scoped to
    /// the forge's URL, and git sent it on to whatever server the forge's
    /// answer named.
    #[test]
    fn a_git_built_here_follows_no_redirect() {
        const TOKEN: &str = "synthetic-redirect-credential";
        let f = token_file(TOKEN);
        let token_path = f.path().to_str().unwrap();
        let repo = repo_with_a_commit("git-auth-no-redirect");
        let repo = repo.to_str().unwrap();
        let acts = REMOTE_ACTS.map(|(act, last)| (["-C", repo, act, "-q"], last));
        let none = std::path::Path::new("/dev/null");

        let mut followed = Vec::new();
        for (args, last) in acts {
            let act = args[2];
            let forge = || {
                let forge = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let url = format!("http://{}", forge.local_addr().unwrap());
                (forge, forge_auth_from(token_path, &url).unwrap())
            };

            // The control: a git handed the same credential and nothing
            // against a redirect gives it to the second server, so the
            // fixture is one that catches the leak.
            let (listener, auth) = forge();
            let mut control = Command::new("git");
            apply_at(&mut control, &auth, 0);
            let (_, other, _) = sent_under_a_redirect(plain(control), listener, none, &args, last);
            assert!(
                other.contains(TOKEN),
                "{act}: the control's second server did not see the token: {other}"
            );

            // As every git here is built, and again under a parent that
            // asked for every redirect to be followed.
            for parent in [None, Some("'http.followRedirects'='true'")] {
                let (listener, auth) = forge();
                let mut cmd = command_with(Some(&auth));
                if let Some(parent) = parent {
                    cmd.env("GIT_CONFIG_PARAMETERS", parent);
                }
                let (forge, other, out) = sent_under_a_redirect(cmd, listener, none, &args, last);
                assert!(
                    forge.contains(TOKEN),
                    "{act}: the forge was not asked with the credential: {forge}"
                );
                assert!(
                    !out.unwrap().status.success(),
                    "{act}: a redirect is a failure, not an empty answer"
                );
                if !other.is_empty() {
                    followed.push(format!("{act}, parent {parent:?}: {other}"));
                }
            }

            // And without a credential, which a helper could still supply.
            let (listener, _) = forge();
            let (forge, other, _) =
                sent_under_a_redirect(command_with(None), listener, none, &args, last);
            assert!(!forge.is_empty(), "{act}: the forge was not asked");
            if !other.is_empty() {
                followed.push(format!("{act}, no credential: {other}"));
            }
        }
        assert!(
            followed.is_empty(),
            "a git built here followed a redirect:\n{}",
            followed.join("\n")
        );
    }

    /// Review 5b272677 of car 100b5529: the general switch loses to a git
    /// config that names the forge's own URL. One for the whole forge is
    /// beaten, and the forge is asked with a credential that goes no
    /// further. One for the repository would win, so git is not run and
    /// not even the forge is asked.
    #[test]
    fn a_git_config_for_the_forges_url_does_not_put_redirects_back() {
        const TOKEN: &str = "synthetic-scoped-redirect-credential";
        let f = token_file(TOKEN);
        let repo = repo_with_a_commit("git-auth-scoped-redirect");
        let global = repo.with_file_name("gitconfig");
        let template = repo.with_file_name("template");
        boss_testing::create_dir(&template);
        let templated = format!("[init]\n\ttemplateDir = {}\n", template.display());
        let mut leaked = Vec::new();
        for (act, last) in REMOTE_ACTS {
            for (under, from_template, runs) in [
                ("/", false, true),
                ("/r.git", false, false),
                // Nothing to ask about until a clone has copied it in.
                ("/r.git", true, true),
            ] {
                let forge = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let url = format!("http://{}", forge.local_addr().unwrap());
                let auth = forge_auth_from(f.path().to_str().unwrap(), &url).unwrap();
                let hostile = format!("[http \"{url}{under}\"]\n\tfollowRedirects = true\n");
                if from_template {
                    boss_testing::write_file(&template.join("config"), &hostile);
                    boss_testing::write_file(&global, &templated);
                } else {
                    boss_testing::write_file(&global, &hostile);
                }
                let args = ["-C", repo.to_str().unwrap(), act, "-q"];
                let cmd = command_with(Some(&auth));
                let (asked, other, out) = sent_under_a_redirect(cmd, forge, &global, &args, last);
                if !other.is_empty() {
                    leaked.push(format!("{act}, config for {under}: {other}"));
                }
                assert_eq!(asked.contains(TOKEN), runs, "{act} {under}: {asked}");
                match out {
                    Ok(out) => assert!(runs && !out.status.success(), "{act} {under}"),
                    Err(why) => {
                        let why = why.to_string();
                        assert!(!runs && asked.is_empty(), "{act} {under}: {why}");
                        assert!(why.contains(&format!("{url}{under}")), "{why}");
                    }
                }
            }
        }
        assert!(leaked.is_empty(), "the second server was asked: {leaked:?}");
    }

    /// What a git with the credential does under a configuration, offline:
    /// it reads the header back, or it is not run.
    fn header_read_back(cmd: &mut Git, auth: &ForgeAuth) -> Result<bool, String> {
        let out = cmd
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["config", "--get", &auth.header_key()])
            .output()
            .map_err(|e| e.to_string())?;
        Ok(String::from_utf8_lossy(&out.stdout).contains(&auth.value))
    }

    fn offline_auth() -> ForgeAuth {
        ForgeAuth {
            forge: "http://127.0.0.1:9/".into(),
            value: format!("{TOKEN_HEADER}synthetic-offline-credential"),
        }
    }

    /// The setting git ends with at the forge decides, not the one written
    /// here: each entry is one an operator's or a repository's config can
    /// hold, and only one that would win at the forge stops the git.
    #[test]
    fn the_credential_waits_for_the_setting_git_ends_with() {
        let auth = offline_auth();
        let global = boss_testing::scratch_dir("git-auth-effective").join("gitconfig");
        let password = "synthetic-url-word";
        let with_password = format!("http://someone:{password}@127.0.0.1:9/");
        for (scope, value, carried) in [
            ("http://127.0.0.1:9/", " = true", true),
            ("http://127.0.0.1:9", " = true", true),
            ("https://elsewhere.test/", " = true", true),
            ("http://127.0.0.1:10/r.git", " = true", true),
            ("not a url", " = true", true),
            // A `*` that matches the forge less closely than its name does.
            ("http://*:9/r.git", " = true", true),
            ("http://127.0.0.1:9/r.git", " = false", true),
            ("http://127.0.0.1:9/r.git", " = no", true),
            ("http://127.0.0.1:9/r.git", " = true", false),
            ("http://127.0.0.1:9/r.git", " = initial", false),
            // A key with no value is true to git.
            ("http://127.0.0.1:9/r.git", "", false),
            ("http://127.0.0.1:9/owner", " = true", false),
            ("HTTP://127.0.0.1:9/%72.git", " = true", false),
            (with_password.as_str(), " = true", false),
            // And one that matches it as closely, so the path decides.
            ("http://127.*.0.1:9/r.git", " = true", false),
        ] {
            let entry = format!("[http \"{scope}\"]\n\tfollowRedirects{value}\n");
            boss_testing::write_file(&global, &entry);
            let mut cmd = command_with(Some(&auth));
            cmd.env("GIT_CONFIG_GLOBAL", &global);
            let read = header_read_back(&mut cmd, &auth);
            assert_eq!(read.is_ok(), carried, "{entry}{read:?}");
            match read {
                Ok(header) => assert!(header, "{entry}"),
                Err(why) => {
                    assert!(why.contains("git was not run"), "{why}");
                    assert!(!why.contains(password), "{why}");
                    assert!(!why.contains("synthetic-offline-credential"), "{why}");
                }
            }
        }
    }

    /// Asked as the command itself reads it: an entry in the repository it
    /// names, in the one it stands in, and in a parent's `git -c`.
    #[test]
    fn the_setting_is_asked_where_the_git_will_run() {
        let auth = offline_auth();
        let repo = repo_with_a_commit("git-auth-asked-there");
        let entry = format!("http.{}r.git.followRedirects", auth.forge);
        let mut set = Command::new("git");
        set.arg("-C").arg(&repo).args(["config", &entry, "true"]);
        assert!(set.status().unwrap().success());
        let elsewhere = boss_testing::scratch_dir("git-auth-asked-elsewhere");
        let git = |at: &Path| {
            let mut cmd = command_with(Some(&auth));
            cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CEILING_DIRECTORIES", at.parent().unwrap())
                .current_dir(at);
            cmd
        };
        assert_eq!(header_read_back(&mut git(&elsewhere), &auth), Ok(true));

        assert!(header_read_back(&mut git(&repo), &auth).is_err());
        let mut named = git(&elsewhere);
        named.arg("--no-replace-objects").arg("-C").arg(&repo);
        assert!(header_read_back(&mut named, &auth).is_err());
        let mut dir = git(&elsewhere);
        dir.arg("--git-dir").arg(repo.join(".git"));
        assert!(header_read_back(&mut dir, &auth).is_err());
        // `git config` would read this file instead of the repository's.
        let only = elsewhere.join("only");
        boss_testing::write_file(
            &only,
            &format!("[http \"{}\"]\n\tfollowRedirects = false\n", auth.forge),
        );
        let mut other_file = git(&repo);
        other_file.env("GIT_CONFIG", &only);
        assert!(header_read_back(&mut other_file, &auth).is_err());
        let mut parent = git(&elsewhere);
        parent.env("GIT_CONFIG_PARAMETERS", format!("'{entry}'='true'"));
        assert!(header_read_back(&mut parent, &auth).is_err());
    }

    /// No answer is not a yes: a git whose configuration cannot be read is
    /// run, so that it says why, and is given no credential.
    #[test]
    fn a_git_that_cannot_be_asked_is_given_no_credential() {
        let auth = offline_auth();
        let global = boss_testing::scratch_dir("git-auth-unreadable").join("gitconfig");
        boss_testing::write_file(&global, "[http\n");
        let mut cmd = command_with(Some(&auth));
        cmd.env("GIT_CONFIG_GLOBAL", &global);
        let out = cmd.args(["config", "--list"]).output().unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("bad config"));
        assert_eq!(cmd_env(cmd.bare(), "GIT_CONFIG_COUNT"), None);
    }

    /// What the forge and a proxy were each sent by one
    /// `git <args> <forge>/r.git <last>` under `global`, and how it ended.
    fn sent_beside_a_proxy(
        mut cmd: Git,
        (forge, proxy): (std::net::TcpListener, std::net::TcpListener),
        global: &std::path::Path,
        args: &[&str],
        last: &str,
    ) -> (String, String, std::io::Result<std::process::Output>) {
        let forge_url = format!("http://{}", forge.local_addr().unwrap());
        let (forge_saw, proxy_saw) = (record_all(forge, advertised), record_all(proxy, advertised));
        boss_testing::without_proxy(cmd.bare());
        let out = cmd
            .env("GIT_CONFIG_GLOBAL", global)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(args)
            .arg(format!("{forge_url}/r.git"))
            .arg(last)
            .output();
        (
            forge_saw.try_iter().collect(),
            proxy_saw.try_iter().collect(),
            out,
        )
    }

    /// Backlog 8ba6787f (found by run f9d439a1). The empty proxy entry for
    /// the forge loses to one for a repository under it, to a remote's own,
    /// and to a parent's `git -c` for the forge itself. The last is beaten
    /// now; under the others git is not run and nobody is asked.
    #[test]
    fn a_git_config_does_not_put_a_proxy_back() {
        const TOKEN: &str = "synthetic-scoped-proxy-credential";
        let f = token_file(TOKEN);
        let repo = repo_with_a_commit("git-auth-scoped-proxy");
        let global = repo.with_file_name("gitconfig");
        let all = ["clone", "fetch", "push"];
        let mut leaked = Vec::new();
        for (act, last) in REMOTE_ACTS {
            // The key, whether a parent's `git -c` sets it, whether the git
            // runs, and the commands that went to the proxy before.
            for (key, parent, runs, went) in [
                ("http.{forge}/.proxy", false, true, &[][..]),
                ("http.{forge}/.proxy", true, true, &all[..]),
                ("http.{forge}/r.git.proxy", false, false, &all[..]),
                ("http.{forge}/r.git.proxy", true, false, &all[..]),
                ("remote.origin.proxy", false, false, &all[..1]),
                // A remote given as a URL goes by that URL.
                ("remote.{forge}/r.git.proxy", false, false, &all[1..]),
            ] {
                let git = |before: bool| {
                    let forge = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                    let proxy = std::net::TcpListener::bind("127.0.0.2:0").unwrap();
                    let url = format!("http://{}", forge.local_addr().unwrap());
                    let to = format!("http://{}", proxy.local_addr().unwrap());
                    let key = key.replace("{forge}", &url);
                    let auth = forge_auth_from(f.path().to_str().unwrap(), &url).unwrap();
                    let mut cmd = if before {
                        // The header and the empty entry, both from the
                        // environment, and nothing asked.
                        let mut cmd = Command::new("git");
                        cmd.env("GIT_CONFIG_COUNT", "2")
                            .env("GIT_CONFIG_KEY_0", auth.header_key())
                            .env("GIT_CONFIG_VALUE_0", &auth.value)
                            .env("GIT_CONFIG_KEY_1", format!("http.{url}/.proxy"))
                            .env("GIT_CONFIG_VALUE_1", "");
                        plain(cmd)
                    } else {
                        command_with(Some(&auth))
                    };
                    boss_testing::write_file(&global, "");
                    if parent {
                        cmd.env("GIT_CONFIG_PARAMETERS", format!("'{key}'='{to}'"));
                    } else {
                        let mut set = Command::new("git");
                        set.args(["config", "--file"])
                            .arg(&global)
                            .args([&key, &to]);
                        assert!(set.status().unwrap().success(), "{key}");
                    }
                    let args = ["-C", repo.to_str().unwrap(), act, "-q"];
                    let sent = sent_beside_a_proxy(cmd, (forge, proxy), &global, &args, last);
                    let _ = fs::remove_dir_all(repo.join("into"));
                    sent
                };
                let what = format!("{act}, {key}, parent {parent}");

                // The control: which commands the entry sends to the proxy.
                let (_, proxy, _) = git(true);
                assert_eq!(
                    proxy.contains(TOKEN),
                    went.contains(&act),
                    "{what}: {proxy}"
                );

                let (forge, proxy, out) = git(false);
                if !proxy.is_empty() {
                    leaked.push(format!("{what}: {proxy}"));
                    continue;
                }
                if forge.contains(TOKEN) != runs {
                    leaked.push(format!("{what}: not the proxy, but the forge: {forge}"));
                    continue;
                }
                match out {
                    Ok(_) => assert!(runs, "{what}"),
                    Err(why) => {
                        let why = why.to_string();
                        assert!(!runs && forge.is_empty(), "{what}: {why}");
                        assert!(why.contains("git was not run"), "{what}: {why}");
                    }
                }
            }
        }
        assert!(
            leaked.is_empty(),
            "the credential went where it should not:\n{}",
            leaked.join("\n")
        );
    }

    /// As for a redirect, the setting git ends with decides: an entry that
    /// cannot win at the forge, or that names no proxy, stops nothing. A
    /// remote's stops every git, whatever that remote is: see
    /// [`Git::way_out`].
    #[test]
    fn the_credential_waits_for_there_to_be_no_proxy() {
        let auth = offline_auth();
        let global = boss_testing::scratch_dir("git-auth-no-proxy").join("gitconfig");
        let password = "synthetic-proxy-word";
        let to = format!("http://someone:{password}@127.0.0.2:9");
        let secret_remote = format!("remote \"http://someone:{password}@127.0.0.1:9/r.git\"");
        for (section, lines, carried) in [
            ("http", vec![to.as_str()], true),
            ("http \"http://127.0.0.1:9/\"", vec![&to], true),
            ("http \"http://127.0.0.1:9\"", vec![&to], true),
            ("http \"https://elsewhere.test/r.git\"", vec![&to], true),
            ("http \"http://127.0.0.1:9/r.git\"", vec![""], true),
            ("http \"http://127.0.0.1:9/r.git\"", vec![&to, ""], true),
            ("http \"http://127.0.0.1:9/r.git\"", vec!["", &to], false),
            // A proxy's host can be a word git reads as a boolean.
            ("http \"http://127.0.0.1:9/r.git\"", vec!["false"], false),
            ("http \"http://127.0.0.1:9/owner\"", vec![&to], false),
            ("http \"http://someone@127.0.0.1:9/\"", vec![&to], false),
            ("http \"http://127.*.0.1:9/r.git\"", vec![&to], false),
            ("remote \"origin\"", vec![""], true),
            ("remote \"origin\"", vec![&to, ""], true),
            ("remote \"origin\"", vec!["", &to], false),
            ("remote \"a.b\"", vec![&to], false),
            (secret_remote.as_str(), vec![&to], false),
        ] {
            let lines: String = lines.iter().map(|to| format!("\tproxy = {to}\n")).collect();
            let entry = format!("[{section}]\n{lines}");
            boss_testing::write_file(&global, &entry);
            let mut cmd = command_with(Some(&auth));
            cmd.env("GIT_CONFIG_GLOBAL", &global);
            let read = header_read_back(&mut cmd, &auth);
            assert_eq!(read.is_ok(), carried, "{entry}{read:?}");
            match read {
                Ok(header) => assert!(header, "{entry}"),
                Err(why) => {
                    assert!(why.contains("git was not run"), "{why}");
                    assert!(why.contains(".proxy entry"), "{why}");
                    assert!(!why.contains(password), "{why}");
                    assert!(!why.contains("synthetic-offline-credential"), "{why}");
                }
            }
        }
    }

    /// A conditional include can hold only once a clone has made its
    /// repository, after git was asked: the clone is not run. In a
    /// repository that is there, git has already answered with it.
    #[test]
    fn a_clone_is_not_run_beside_a_conditional_include() {
        const TOKEN: &str = "synthetic-include-credential";
        let f = token_file(TOKEN);
        let repo = repo_with_a_commit("git-auth-conditional-include");
        let global = repo.with_file_name("gitconfig");
        let included = repo.with_file_name("included");
        for (act, last) in REMOTE_ACTS {
            for condition in ["gitdir:**/into/", "hasconfig:remote.*.url:http://*/**"] {
                let forge = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let proxy = std::net::TcpListener::bind("127.0.0.2:0").unwrap();
                let url = format!("http://{}", forge.local_addr().unwrap());
                let to = format!("http://{}", proxy.local_addr().unwrap());
                let auth = forge_auth_from(f.path().to_str().unwrap(), &url).unwrap();
                boss_testing::write_file(
                    &included,
                    &format!("[http \"{url}/r.git\"]\n\tproxy = {to}\n"),
                );
                boss_testing::write_file(
                    &global,
                    &format!(
                        "[includeIf \"{condition}\"]\n\tpath = {}\n",
                        included.display()
                    ),
                );
                let args = ["-C", repo.to_str().unwrap(), act, "-q"];
                let cmd = command_with(Some(&auth));
                let (forge, proxy, out) =
                    sent_beside_a_proxy(cmd, (forge, proxy), &global, &args, last);
                assert_eq!(proxy, "", "{act}, {condition}: the proxy was asked");
                assert_eq!(forge.contains(TOKEN), act != "clone", "{act}: {forge}");
                if act == "clone" {
                    let why = out.unwrap_err().to_string();
                    assert!(why.contains("includeIf.<condition>.path"), "{why}");
                }
            }
        }
    }
}
