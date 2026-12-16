//! The toolchain a fixture crate must be built with.

use std::ffi::OsString;

/// The toolchain the repository pins, for `RUSTUP_TOOLCHAIN` on a cargo
/// a test starts: the one the test itself runs under when rustup named
/// it, else the channel `rust-toolchain.toml` names.
///
/// A fixture crate builds in a scratch directory OUTSIDE the repository,
/// so `rust-toolchain.toml` does not reach it, and the wide runner starts
/// a test binary with CARGO = the rustup proxy and no RUSTUP_TOOLCHAIN —
/// so the fixture got rustup's DEFAULT toolchain. On the forge image that
/// is the pin; on GitHub's runner it is the image's preinstalled stable,
/// and tests failed only on the mirror Gate, twice: the build-stamp pair
/// (backlog f6948792, 2026-11-20), then `wt-cargo suite`'s clean-up once
/// that stable was cargo 1.100, which lays its target dir out differently
/// (backlog 42041d35, 2026-12-16) — the fix for the first lived in the
/// first's own file. Read from the pin, never typed, so it keeps one copy.
///
/// # Panics
/// When `rust-toolchain.toml` cannot be read or names no channel.
pub fn pinned_toolchain() -> OsString {
    if let Some(inherited) = std::env::var_os("RUSTUP_TOOLCHAIN") {
        return inherited;
    }
    let path = crate::repo_root().join("rust-toolchain.toml");
    let pin =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let parsed: toml::Table = pin
        .parse()
        .unwrap_or_else(|e| panic!("parse {}: {e}", path.display()));
    parsed
        .get("toolchain")
        .and_then(|t| t.get("channel"))
        .and_then(toml::Value::as_str)
        .unwrap_or_else(|| panic!("{} names no [toolchain] channel", path.display()))
        .into()
}
