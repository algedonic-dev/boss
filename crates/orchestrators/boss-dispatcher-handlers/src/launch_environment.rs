//! Shared environment validation for harness admission and native intent.
pub const ACTOR_ENV: &str = "BOSS_ACTOR";
pub const ACTOR_FILE_ENV: &str = "BOSS_ACTOR_FILE";

/// Names a pass list may never carry: the launcher sets the first and
/// last itself, from the harness's own row, and the file variable is the
/// other way to name an actor. The same three are what the published
/// dev-isolation door (`infra/dev/control-tools.py`) must hand the CLI
/// (backlog 19dbaab9; pinned in `door_env.rs`).
pub const IDENTITY_ENV: [&str; 3] = [
    ACTOR_ENV,
    ACTOR_FILE_ENV,
    boss_jobs::car_release::AGENT_RUN_ENV,
];

/// [`forbidden_env`]'s word for a name of another harness's session —
/// the one refusal a `[session].env` is exempt from, because naming a
/// session's variable is what that table is for (`Session`). It is
/// the floor's LAST reason, so a name that gets it has cleared every
/// other one: the exemption can never cover an identity, credential or
/// loader name (review a7208df0).
pub const ANOTHER_SESSION: &str = "belongs to another harness's session";

/// A name a pass list may not carry, and why (review f7f0b689, B1). The
/// three identity names; then anything that reads as a credential or as
/// another harness's session, judged on the NAME, case-blind. Read over
/// `env` AND over `transcript.home_env`, which is a variable the launcher
/// passes on too. This is a floor, NOT a safe-list — `DATABASE_URL`,
/// `KUBECONFIG` and `NETRC` pass it — and not a proof that a list is safe: a secret under an innocent
/// name passes it, which is one reason every change under `infra/platform/harnesses` is
/// held for review (`mutating_verb::ALWAYS_DIRS`). The other reason is
/// `argv` and `sandbox`, which this module does not try to judge at
/// all — no list of "safe" commands would be true.
pub fn forbidden_env(name: &str) -> Option<&'static str> {
    let upper = name.to_ascii_uppercase();
    if upper.is_empty()
        || !upper
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        || upper.starts_with(|c: char| c.is_ascii_digit())
    {
        return Some("is not a plain variable name");
    }
    if IDENTITY_ENV.iter().any(|i| upper == *i) || upper.starts_with("BOSS_ACTOR") {
        return Some(
            "names an actor or a run — the launcher sets the harness's own and passes no other",
        );
    }
    if upper.starts_with("BOSS_MACHINE_TOKEN") {
        return Some("is the estate machine token's");
    }
    // What the process could NOT get by reading the account's files
    // (review e9514316, N13): a live agent socket, and the variables
    // that make it run code the file's argv never names.
    if upper == "SSH_AUTH_SOCK" {
        return Some("hands over a live agent socket");
    }
    // THE LOADERS, BY THE MEMBERS KNOWN TODAY. N13's list named one
    // member of most families; review b149c579 found eleven siblings and
    // review b40dbff7 eighteen more, five of them run as attacker-named
    // code on the dev pod. So this list is NOT complete and does not
    // claim to be: it holds the members of each family known so far —
    // the dynamic linker (LD_, DYLD_), every git variable but its
    // identity text, the programs ssh, sudo, cargo, a shell and a pager
    // run on their own, the configuration homes and library configs
    // whose files name code to load, and each interpreter's module path
    // and start-up options. The control on a pass list is the dock hold
    // every change under `infra/platform/harnesses` gets; this floor only spares that review
    // the names it already knows.
    //
    // git is a PREFIX (b40dbff7): GIT_DIR, GIT_COMMON_DIR and
    // GIT_WORK_TREE choose whose config — core.fsmonitor, core.pager,
    // hooks — git reads, and naming members one at a time is how two
    // reviews each found more. GIT_AUTHOR_* and GIT_COMMITTER_* stay
    // passable: text a commit records, which runs nothing.
    //
    // cargo, rustup, npm's config, pip and Lua are PREFIXES for the same
    // reason (re-review 702da60d, backlog 015ed327): cargo reads every
    // config key from a CARGO_<KEY> variable — CARGO_BUILD_RUSTC_WRAPPER
    // and CARGO_HOME (whose config.toml sets build.rustc-wrapper) were
    // each measured running a named wrapper — rustup picks the toolchain
    // whose binaries run from RUSTUP_TOOLCHAIN (a path is accepted) and
    // RUSTUP_HOME, npm and pip read every option from npm_config_<key> and
    // PIP_<OPTION> (script-shell names a program; a config file names an
    // index whose packages build by running their own code), and every
    // LUA_ variable is a start-up chunk or a module path.
    let git_identity = upper.starts_with("GIT_AUTHOR_") || upper.starts_with("GIT_COMMITTER_");
    if upper.starts_with("LD_")
        || upper.starts_with("DYLD_")
        || (upper.starts_with("GIT_") && !git_identity)
        || ["CARGO_", "RUSTUP_", "NPM_CONFIG_", "PIP_", "LUA_"]
            .iter()
            .any(|p| upper.starts_with(p))
        || [
            // Shells.
            "BASH_ENV",
            "ENV",
            "PROMPT_COMMAND",
            "ZDOTDIR",
            "SHELLOPTS",
            "PS4",
            // Programs ssh, sudo and other tools run by themselves.
            "SSH_ASKPASS",
            "SSH_SK_PROVIDER",
            "SSH_SK_HELPER",
            "SUDO_ASKPASS",
            "EDITOR",
            "VISUAL",
            "PAGER",
            "MANPAGER",
            "LESSOPEN",
            "LESSCLOSE",
            "RUSTFLAGS",
            // Configuration homes and library configs whose files name
            // programs to run or modules to load.
            "XDG_CONFIG_HOME",
            "AWS_CONFIG_FILE",
            "DOCKER_CONFIG",
            "GNUPGHOME",
            "GEM_HOME",
            "GEM_PATH",
            "XDG_CONFIG_DIRS",
            "OPENSSL_CONF",
            "OPENSSL_MODULES",
            "GCONV_PATH",
            // Interpreters' module paths and start-up options.
            "NODE_OPTIONS",
            "NODE_PATH",
            "PYTHONSTARTUP",
            "PYTHONPATH",
            "PYTHONHOME",
            "PYTHONUSERBASE",
            "PYTHONWARNINGS",
            "PYTHONBREAKPOINT",
            "PERL5OPT",
            "PERL5LIB",
            "PERLLIB",
            "RUBYOPT",
            "RUBYLIB",
            "JAVA_TOOL_OPTIONS",
            "_JAVA_OPTIONS",
        ]
        .contains(&upper.as_str())
    {
        return Some("makes the process load or run code its argv never names");
    }
    // WHAT THE TOOLCHAIN AND THE cc CRATE READ (backlog 685ce87c,
    // 2026-10-21). The list above grew one review at a time; the test
    // `the_floor_judges_every_name_the_pinned_toolchain_carries` now reads
    // the names out of cargo, cargo-clippy, cargo-fmt, clippy-driver and
    // rustfmt themselves and fails on one this floor neither refuses nor
    // passes with a written reason. Read off 1.96.1, the toolchain's own
    // namespaces are refused as PREFIXES: RUSTC (RUSTC_BOOTSTRAP unlocks
    // -Z codegen-backend, a library rustc loads; RUSTC_LINKER is the
    // linker cc infers its compiler from), RUSTDOC, CLIPPY_ (clippy-driver
    // appends CLIPPY_ARGS to rustc's command line, where -C linker= names
    // a program), and cargo's and clippy's private channels __CARGO and
    // __CLIPPY (__CARGO_FIX_PLZ makes cargo act as rustc's wrapper and
    // rewrite source). CARGO, RUSTFMT and BROWSER are the bare programs
    // cargo-clippy, cargo-fmt and `cargo doc --open` run (review dfd43fbd,
    // item 91a545eb). Their older hand-list entries are folded here
    // now that both env-floor cars have landed (0c4d504c).
    //
    // cc is a library, so no binary carries its names: they are read from
    // its source ([`CC_TOOLS`]) and pinned to the version Cargo.lock holds.
    // Each tool or flag variable is refused bare, as NAME_<target>, and as
    // HOST_NAME / TARGET_NAME — the four spellings cc 1.2.64's
    // `target_envs` reads. CROSS_COMPILE is the compiler's program prefix,
    // WASI_SDK_PATH the directory whose clang cc runs, SDKROOT, LIB and the
    // two wasm sysroots name libraries linked into what it builds, and
    // LDFLAGS carries -B and -fuse-ld= to the linker other build tools run.
    let cc_name = upper
        .strip_prefix("HOST_")
        .or_else(|| upper.strip_prefix("TARGET_"))
        .unwrap_or(&upper);
    if ["RUSTC", "RUSTDOC", "CLIPPY_", "__CARGO", "__CLIPPY"]
        .iter()
        .any(|p| upper.starts_with(p))
        || CC_TOOLS
            .iter()
            .any(|t| cc_name == *t || cc_name.starts_with(&format!("{t}_")))
        || [
            "CARGO",
            "RUSTFMT",
            "BROWSER",
            "CROSS_COMPILE",
            "WASI_SDK_PATH",
            "WASI_SYSROOT",
            "WASM_MUSL_SYSROOT",
            "SDKROOT",
            "LIB",
            "LDFLAGS",
        ]
        .contains(&upper.as_str())
    {
        return Some("makes the process load or run code its argv never names");
    }
    if ["TOKEN", "KEY", "SECRET", "PASSWORD", "CREDENTIAL"]
        .iter()
        .any(|w| upper.contains(w))
    {
        return Some("reads as a credential");
    }
    // ANOTHER HARNESS'S SESSION, DECIDED LAST (review a7208df0,
    // 2026-11-23). A `[session].env` is exempt from this reason alone
    // (`Session::check`); decided before the credential words, it
    // named ANTHROPIC_API_KEY and CLAUDE_CODE_OAUTH_TOKEN a session, and
    // the production reader accepted each as a session variable whose
    // value a later slice reads and records on a run. A pass list is
    // refused either way; only the reason it is given moves.
    if ["ANTHROPIC", "CLAUDE"].iter().any(|p| upper.starts_with(p)) {
        return Some(ANOTHER_SESSION);
    }
    None
}

/// The cc crate's tool and flag variables (cc 1.2.64, src/lib.rs: each
/// `getenv_with_target_prefixes` and `envflags` call). Each names a
/// program a build script runs or flags handed to one.
pub const CC_TOOLS: [&str; 10] = [
    "CC",
    "CXX",
    "AR",
    "RANLIB",
    "NVCC",
    "CXXSTDLIB",
    "CFLAGS",
    "CXXFLAGS",
    "ARFLAGS",
    "RANLIBFLAGS",
];
