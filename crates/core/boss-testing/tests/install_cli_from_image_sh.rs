//! `infra/estate/install-cli-from-image.sh` is RUN, not read — against a
//! stubbed `curl` that serves a small but REAL OCI image out of fixture
//! files (a token endpoint, an index, a platform manifest and gzip-tar
//! layer blobs), and records every URL it is asked for. The image's
//! `usr/local/bin/boss` is a stub which, like the real binary, is
//! compiled from `unknown` and reads `BOSS_BUILD_COMMIT` at runtime.
//! Every verdict below is one the script actually reached.
//!
//! WHY THE STEP EXISTS (backlog 6f58e9a1, David's option (b),
//! 2026-09-15). boss-gcp's `/usr/local/bin/boss` had no refresh path:
//! only a human `deploy-services.sh prod` — a full deploy of the second
//! stack 45641c91 retires — ever installed it, and boss-gcp-converge
//! installed units only. The binary there printed `boss 0.1.0` with no
//! commit at all, older than built_from itself, so every host verb that
//! shells to the CLI refused 78 by name (ops-request 20ba7cdf) and the
//! 17 adrift workflow kinds stayed unpublished. Now the converge
//! installs the CLI from the cluster image at the sha it converged to,
//! so "the CLI on this host" is the tree's CLI by construction and a
//! read on the converge packet (`cli_sha` beside `converge_sha`).
//!
//! WHY CURL AND NOT DOCKER (the rebuild of car c142457c, 2026-09-16).
//! The first build shelled to `docker pull/create/cp`. Measured
//! 2026-09-16 00:30Z, ops-request 546c13fc: boss-gcp has no docker and
//! David has said it gets none; and the image tag it pulled was the
//! FULL 40-char sha while the registry tags every image with the
//! deploy runner's 7-char short sha (tags/list: 00444a6, 0d54622, …),
//! so every pull would have been a 404. The forge package is public
//! and its token endpoint hands out a pull token with no credentials,
//! so the pull is curl + tar. Both defects are pinned here: the tag in
//! the URL is the short sha (and the full sha is never requested), and
//! nothing on PATH but curl, jq, tar, gzip, sha256sum and flock (the
//! store lock concurrent installs take turns on, backlog 9e1f037a) is needed.
//!
//! What each case pins: the binary lands under a per-FULL-sha
//! generation and `/usr/local/bin/boss` is a wrapper that names that
//! sha as `BOSS_BUILD_COMMIT`; the install is CONFIRMED through
//! `boss --version` and an unconfirmed one leaves the previous
//! generation linked; a second tick at the same sha fetches nothing; a
//! tag the registry does not have is refused naming the URL and the
//! HTTP code with the body printed whole; a blob whose bytes do not
//! hash to the manifest's digest is refused; a layer above the binary
//! that whites it out is refused; a layer that is not gzip tar is
//! refused by media type; an unreachable token endpoint is refused
//! naming its URL; the facts ride the run summary; and, driven through
//! the converge itself, the units still install and report when the
//! CLI step fails.
//!
//! WHY IT LIVES UNDER infra/estate/ (backlog 9f00a805, consolidation
//! H8, car 1). Measured 2026-09-18 on #448: infra/forge/*.sh is 32
//! scripts / 9,790 lines, the largest of them shell twins of CLI verbs
//! (run-car-probe.sh for `boss prove --from-car`, tenant-census.sh for
//! `boss tenant`, …), each with its own pin — because the forge had no
//! `boss` binary. boss-gcp had solved exactly that on 2026-09-15, so the
//! installer moved from infra/gcp/ to the directory the roles installer
//! reads (infra/estate/roles.toml, node-roles.sh), and BOTH converges
//! call it: boss-gcp's unchanged, and the forge's install.sh for the
//! `cluster-operator` role — the host cluster management runs on, whose
//! tooling (talosctl, kubectl) the CLI joins. The forge cases at the end
//! pin that path: the sha the converge hands over is installed and
//! recorded as `cli_sha`; a tag the deploy runner has not built YET is
//! `not yet`, exit 0 — the forge converges every ten minutes and builds
//! the image on the same host a few minutes after each train, so a red
//! there would be a red on every train; and a real refusal still reds
//! the converge with the units installed and reported. boss-gcp's
//! converge took the same treatment on 2026-09-26 (backlog f15ff5f2),
//! with a limit on the wait's age that reds a build that is not coming.
//!
//! Nothing here touches a host or a registry. `curl` is a stub on
//! every path.

use boss_testing::{create_dir, repo_root, scratch_dir, write_exec, write_file};
use std::path::{Path, PathBuf};
use std::process::Command;

const SCRIPT: &str = "infra/estate/install-cli-from-image.sh";
const CONVERGE: &str = "infra/gcp/boss-gcp-converge.sh";
const REGISTRY_HOST: &str = "registry.invalid:3000";
const REPO_IMAGE: &str = "registry.invalid:3000/david/boss";
const GZIP: &str = "application/vnd.oci.image.layer.v1.tar+gzip";

const SHA_A: &str = "aaaaaaaa1111111111111111111111111111aaaa";
const SHA_B: &str = "bbbbbbbb2222222222222222222222222222bbbb";
const SHA_C: &str = "cccccccc3333333333333333333333333333cccc";
/// A sha the registry has no tag for.
const SHA_D: &str = "dddddddd4444444444444444444444444444dddd";

#[test]
fn compiler_receipt_is_copied_whole_from_the_verified_image_and_bound_to_its_binary() {
    let case = Case::with_image(
        "compiler-receipt",
        Image {
            compiler_receipt: true,
            ..Image::default()
        },
    );
    let original = std::fs::read(case.root.join("compiler-original.json")).unwrap();
    let (exit, output) = case.run(SHA_A, &[]);
    assert_eq!(exit, 0, "{output}");
    assert_eq!(
        std::fs::read(case.store.join(SHA_A).join("boss-inputs.json")).unwrap(),
        original
    );
    assert_eq!(
        std::fs::read_link(case.store.join("current")).unwrap(),
        Path::new(SHA_A)
    );
    assert!(output.contains("compiler inputs: verified"), "{output}");
}

#[test]
fn a_receipt_for_other_binary_bytes_cannot_qualify_reuse() {
    let case = Case::with_image(
        "compiler-mismatch",
        Image {
            compiler_receipt: true,
            wrong_compiler_hash: true,
            ..Image::default()
        },
    );
    let (exit, output) = case.run(SHA_A, &[]);
    assert_eq!(exit, 0, "the real legacy CLI still installs: {output}");
    assert!(!case.store.join(SHA_A).join("boss-inputs.json").exists());
    assert!(
        case.store
            .join(SHA_A)
            .join("boss-inputs.invalid.json")
            .exists()
    );
    assert!(output.contains("compiler inputs: unusable"), "{output}");
}

#[test]
fn an_image_whiteout_removes_compiler_receipt_eligibility() {
    let case = Case::with_image(
        "compiler-whiteout",
        Image {
            compiler_receipt: true,
            top_inputs_whiteout: true,
            ..Image::default()
        },
    );
    let (exit, output) = case.run(SHA_A, &[]);
    assert_eq!(exit, 0, "{output}");
    assert!(!case.store.join(SHA_A).join("boss-inputs.json").exists());
    assert!(
        output.contains("image deletes compiler receipt"),
        "{output}"
    );
}

#[test]
fn compatible_source_reuses_the_existing_image_without_retagging_or_pulling() {
    let case = Case::with_image(
        "source-compatible",
        Image {
            compiler_receipt: true,
            ..Image::default()
        },
    );
    assert_eq!(case.run(SHA_A, &[]).0, 0);
    let requests = std::fs::read(&case.curl_log).unwrap();
    let (exit, output) = case.run(SHA_B, &[("STUB_IMAGE_COMPATIBLE", "yes".into())]);
    assert_eq!(exit, 0, "{output}");
    assert_eq!(
        std::fs::read_link(case.store.join("current")).unwrap(),
        Path::new(SHA_A)
    );
    assert!(!case.store.join(SHA_B).exists());
    assert_eq!(
        std::fs::read(&case.curl_log).unwrap(),
        requests,
        "no image pull is owed for qualified unchanged compiler inputs"
    );
    assert_eq!(case.summary("cli_sha"), SHA_A);
    assert_eq!(case.summary("cli_compatible_source"), SHA_B);
}

#[test]
fn selected_manifest_descriptor_size_must_match_before_installing() {
    let case = Case::with_image(
        "selected-manifest-size",
        Image {
            control_config: true,
            ..Image::default()
        },
    );
    let path = case.fix.join("index.json");
    let mut index: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    index["manifests"][0]["size"] = 1.into();
    std::fs::write(&path, index.to_string()).unwrap();
    let (exit, output) = case.run(SHA_A, &[]);
    assert_ne!(
        exit, 0,
        "digest-correct contradictory size must refuse: {output}"
    );
    assert!(output.contains("manifest size mismatch"), "{output}");
    assert!(!case.store.join("current").exists());
    assert!(!case.store.join(SHA_A).join("config.json").exists());
    assert!(!case.dev_control().exists());
}

#[test]
fn invalid_selected_manifest_sizes_preserve_a_warm_generation() {
    for size in [
        serde_json::Value::Null,
        1.into(),
        0.into(),
        (-1).into(),
        serde_json::json!(1.5),
        serde_json::json!("100"),
        1_048_577.into(),
    ] {
        let case = Case::with_image(
            "invalid-manifest-size",
            Image {
                control_config: true,
                ..Image::default()
            },
        );
        assert_eq!(case.run(SHA_A, &[]).0, 0);
        let generation = case.store.join(SHA_A);
        std::fs::remove_file(generation.join("config.json")).unwrap();
        std::fs::remove_file(generation.join("config-source.json")).unwrap();
        let path = case.fix.join("index.json");
        let original = std::fs::read_to_string(&path).unwrap();
        let mut index: serde_json::Value = serde_json::from_str(&original).unwrap();
        if size.is_null() {
            index["manifests"][0]
                .as_object_mut()
                .unwrap()
                .remove("size");
        } else {
            index["manifests"][0]["size"] = size.clone();
        }
        let failed_index = index.to_string();
        std::fs::write(&path, &failed_index).unwrap();
        case.clear_requests();
        let (exit, output) = case.run(SHA_A, &[]);
        assert_ne!(exit, 0, "invalid size {size} must refuse: {output}");
        let contradiction = size == serde_json::json!(1);
        let cause = if contradiction {
            "manifest size mismatch"
        } else {
            "manifest descriptor invalid"
        };
        assert!(output.contains(cause), "{output}");
        assert_eq!(
            case.requests()
                .iter()
                .any(|url| url.contains("/manifests/sha256:")),
            contradiction
        );
        assert!(!generation.join("config.json").exists());
        assert_eq!(case.current().as_deref(), Some(SHA_A));
        assert!(!case.dev_control().exists());
        let retained = std::fs::read_dir(generation.join("control-manifests"))
            .unwrap()
            .map(|entry| entry.unwrap().path().join("worker_image/tag.json"))
            .find(|path| std::fs::read_to_string(path).ok().as_deref() == Some(&failed_index))
            .expect("failed index retained in its original attempt");
        let manifest_path = retained.with_file_name("manifest.json");
        let failed_manifest = std::fs::read(&manifest_path).ok();
        assert_eq!(failed_manifest.is_some(), contradiction);
        std::fs::write(&path, original).unwrap();
        let (exit, output) = case.run(SHA_A, &[]);
        assert_eq!(exit, 0, "valid descriptor recovery: {output}");
        assert!(generation.join("config.json").exists());
        assert_eq!(std::fs::read_to_string(retained).unwrap(), failed_index);
        assert_eq!(std::fs::read(manifest_path).ok(), failed_manifest);
    }
}

#[test]
fn multiple_platform_documents_cannot_prepare_worker_images() {
    let case = Case::with_image(
        "multiple-platform-documents",
        Image {
            control_config: true,
            multiple_platform_documents: true,
            ..Image::default()
        },
    );
    let (exit, output) = case.run(SHA_A, &[]);
    assert_ne!(exit, 0, "conflicting platform stream must refuse: {output}");
    assert!(output.contains("exactly one JSON object"), "{output}");
    assert!(!case.store.join("current").exists());
    assert!(!case.store.join(SHA_A).join("config.json").exists());
    assert!(!case.dev_control().exists());
}

#[test]
fn multiple_oci_documents_cannot_prepare_a_warm_generation() {
    for boundary in ["manifest", "tag"] {
        let case = Case::with_image(
            boundary,
            Image {
                control_config: true,
                ..Image::default()
            },
        );
        assert_eq!(case.run(SHA_A, &[]).0, 0);
        let generation = case.store.join(SHA_A);
        std::fs::remove_file(generation.join("config.json")).unwrap();
        std::fs::remove_file(generation.join("config-source.json")).unwrap();
        let index_path = case.fix.join("index.json");
        let original = std::fs::read_to_string(&index_path).unwrap();
        if boundary == "tag" {
            std::fs::write(&index_path, format!("{{}}\n{original}")).unwrap();
        } else {
            let mut index: serde_json::Value = serde_json::from_str(&original).unwrap();
            let digest = index["manifests"][0]["digest"].as_str().unwrap();
            let manifest =
                std::fs::read_to_string(case.fix.join("manifests").join(digest)).unwrap();
            let staged = case.root.join("multiple-manifest.json");
            std::fs::write(&staged, format!("{{}}\n{manifest}")).unwrap();
            let digest = sha256_of(&staged);
            std::fs::copy(&staged, case.fix.join("manifests").join(&digest)).unwrap();
            index["manifests"][0]["digest"] = digest.into();
            index["manifests"][0]["size"] = std::fs::metadata(staged).unwrap().len().into();
            std::fs::write(index_path, index.to_string()).unwrap();
        }
        let (exit, output) = case.run(SHA_A, &[]);
        assert_ne!(
            exit, 0,
            "multiple {boundary} documents must refuse before preparing: {output}"
        );
        assert!(output.contains("exactly one JSON object"), "{output}");
        assert!(!generation.join("config.json").exists());
        assert_eq!(case.current().as_deref(), Some(SHA_A));
        assert!(!case.dev_control().exists());
    }
}

#[test]
fn a_digest_verified_image_config_without_a_document_cannot_prepare_worker_images() {
    let case = Case::with_image(
        "empty-platform-config",
        Image {
            control_config: true,
            empty_platform_document: true,
            ..Image::default()
        },
    );
    let (exit, output) = case.run(SHA_A, &[]);
    assert_ne!(
        exit, 0,
        "digest/size verification does not prove a platform document exists: {output}"
    );
    assert!(!case.store.join("current").exists());
    assert!(!case.store.join(SHA_A).join("config.json").exists());
    assert!(!case.dev_control().exists());
}

#[test]
fn group_readable_generation_configuration_is_refused_without_a_rewrite() {
    use std::os::unix::fs::PermissionsExt;
    let case = Case::with_image(
        "unsafe-generation-config",
        Image {
            control_config: true,
            ..Image::default()
        },
    );
    assert_eq!(case.run(SHA_A, &[]).0, 0);
    let path = case.store.join(SHA_A).join("config.json");
    let original = std::fs::read(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    case.clear_requests();
    let (exit, output) = case.run(SHA_A, &[]);
    assert_ne!(exit, 0, "unsafe config must refuse: {output}");
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert!(case.requests().is_empty());
    assert!(!case.dev_control().exists());
}

#[test]
fn contradictory_blob_size_refuses_before_extraction_or_current_change() {
    assert!(tools());
    let case = Case::with_image(
        "blob-size-contradiction",
        Image {
            wrong_blob_size: true,
            ..Image::default()
        },
    );
    let (exit, output) = case.run(SHA_A, &[]);
    assert_ne!(
        exit, 0,
        "descriptor size disagreement must refuse before extraction: {output}"
    );
    assert!(!case.store.join("current").exists());
    assert!(!case.store.join(SHA_A).exists());
}

#[test]
fn installed_control_config_is_resolved_from_its_published_inputs_without_activation() {
    assert!(tools(), "required installer fixture tools missing");
    let case = Case::with_image(
        "published-control-config",
        Image {
            control_config: true,
            ..Image::default()
        },
    );
    let (exit, output) = case.run(SHA_A, &[]);
    assert_eq!(exit, 0, "{output}");
    let path = case.store.join(SHA_A).join("config.json");
    assert!(
        path.is_file(),
        "published generation must carry resolved config; {output}"
    );
    let config: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(
        config["forge_url"],
        "http://forge.invalid:3000/david/boss.git"
    );
    for field in ["worker_image", "postgres_image"] {
        assert!(
            config[field].as_str().unwrap().contains("@sha256:"),
            "{field} must bind published immutable bytes"
        );
    }
    assert!(
        !case.dev_control().exists(),
        "config preparation cannot activate global routing"
    );
    assert!(
        case.requests()
            .iter()
            .any(|url| url.contains("david/boss-ci/manifests/rust1.96"))
    );
    assert!(
        case.requests()
            .iter()
            .any(|url| url.contains("david/postgres/manifests/16"))
    );
}

#[test]
fn a_new_image_generation_uses_its_own_bootstrap_even_when_the_previous_reader_is_broken() {
    assert!(tools(), "required installer fixture tools missing");
    let case = Case::with_image(
        "control-reader-recovery",
        Image {
            control_config: true,
            ..Image::default()
        },
    );
    let (exit, output) = case.run(SHA_A, &[]);
    assert_eq!(exit, 0, "{output}");
    // The local fixture publishes SHA_A's archive. Move its installed
    // layout to the old name, whose reader deliberately refuses before
    // inspecting any archive, then require a fresh verified SHA_A pull.
    std::fs::rename(case.store.join(SHA_A), case.store.join(SHA_B)).unwrap();
    std::fs::remove_file(case.store.join("current")).unwrap();
    std::os::unix::fs::symlink(SHA_B, case.store.join("current")).unwrap();
    let previous = case.store.join(SHA_B).join("dev-control");
    std::fs::write(
        &previous,
        b"#!/bin/bash\necho old-reader-refused >&2\nexit 73\n",
    )
    .unwrap();
    let (exit, output) = case.run(SHA_B, &[]);
    assert_ne!(
        exit, 0,
        "warm old generation must expose its broken reader: {output}"
    );
    assert!(output.contains("old-reader-refused"), "{output}");
    let (exit, output) = case.run(SHA_A, &[]);
    assert_eq!(
        exit, 0,
        "new generation must install without warming the old reader: {output}"
    );
    assert_eq!(case.current().as_deref(), Some(SHA_A));
    assert!(case.store.join(SHA_A).join("config.json").is_file());
    assert!(
        !case.dev_control().exists(),
        "recovery cannot activate isolation"
    );
}

#[test]
fn resolved_control_configuration_is_immutable_and_a_warm_missing_config_is_prepared() {
    assert!(tools());
    let case = Case::with_image(
        "control-config-repeat",
        Image {
            control_config: true,
            ..Image::default()
        },
    );
    assert_eq!(case.run(SHA_A, &[]).0, 0);
    let path = case.store.join(SHA_A).join("config.json");
    let original = std::fs::read(&path).unwrap();
    case.clear_requests();
    assert_eq!(
        case.run(SHA_A, &[("STUB_BAD_WORKER_MANIFEST", "1".into())])
            .0,
        0,
        "retained config must not follow a moved tag"
    );
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert!(
        case.requests().is_empty(),
        "same generation verifies its immutable binding without network"
    );
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_file(case.store.join(SHA_A).join("config-source.json")).unwrap();
    assert_eq!(
        case.run(SHA_A, &[]).0,
        0,
        "confirmed CLI is not proof that config was prepared"
    );
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert!(
        case.requests()
            .iter()
            .any(|url| url.contains("david/boss-ci/manifests/rust1.96"))
    );
    std::fs::write(&path, b"{\"forge_url\":\"http://wrong.invalid/repo.git\"}").unwrap();
    let (exit, text) = case.run(SHA_A, &[]);
    assert_ne!(exit, 0);
    assert!(text.contains("immutable controller configuration binding changed"));
    assert_eq!(
        std::fs::read_link(case.store.join("current")).unwrap(),
        PathBuf::from(SHA_A)
    );
    assert!(!case.dev_control().exists());
}

#[test]
fn a_failed_control_image_resolution_keeps_previous_current_and_full_originals() {
    assert!(tools());
    let previous = Case::new("control-config-previous");
    assert_eq!(previous.run(SHA_B, &[]).0, 0);
    let case = Case::with_image(
        "control-config-refusal",
        Image {
            control_config: true,
            ..Image::default()
        },
    );
    let extra = [
        (
            "BOSS_CLI_STORE",
            previous.store.to_string_lossy().into_owned(),
        ),
        (
            "BOSS_CLI_LINK",
            previous.link.to_string_lossy().into_owned(),
        ),
        (
            "BOSS_DEV_CONTROL_STORE",
            previous.dev_control().to_string_lossy().into_owned(),
        ),
        ("STUB_BAD_WORKER_MANIFEST", "1".into()),
    ];
    let (exit, output) = case.run(SHA_A, &extra);
    assert_ne!(
        exit, 0,
        "corrupt worker manifest cannot prepare a generation"
    );
    assert!(output.contains("manifest digest mismatch"), "{output}");
    assert_eq!(
        std::fs::read_link(previous.store.join("current")).unwrap(),
        PathBuf::from(SHA_B)
    );
    assert!(!previous.store.join(SHA_A).join("config.json").exists());
    assert!(!previous.dev_control().exists());
    let retained = previous
        .store
        .join(SHA_A)
        .join("control-manifests/worker_image/manifest.json");
    let retained = if retained.exists() {
        retained
    } else {
        std::fs::read_dir(previous.store.join(SHA_A).join("control-manifests"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
            .join("worker_image/manifest.json")
    };
    let original = std::fs::read(&retained).unwrap();
    assert!(
        String::from_utf8_lossy(&original).ends_with("DISTINCTIVE-WORKER-MANIFEST-CORRUPTION\n")
    );
    let retry = &extra[..3];
    let (exit, output) = case.run(SHA_A, retry);
    assert_eq!(exit, 0, "{output}");
    assert_eq!(
        std::fs::read(&retained).unwrap(),
        original,
        "successful retry must conserve the failed native response"
    );
}

fn has(tool: &str) -> bool {
    Command::new("sh")
        .args(["-c", &format!("command -v {tool} >/dev/null 2>&1")])
        .status()
        .is_ok_and(|s| s.success())
}

fn tools() -> bool {
    ["jq", "tar", "gzip", "sha256sum"].iter().all(|t| has(t))
}

fn sha256_of(path: &Path) -> String {
    let out = Command::new("sha256sum").arg(path).output().unwrap();
    let hex = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    format!("sha256:{hex}")
}

/// How the fixture image is shaped: the base layer always carries
/// `usr/local/bin/boss` and, unless `no_counter`, `usr/local/bin/boss-
/// leaked-policy` beside it — the real image's shape, where one
/// `COPY --from=rust-build /out/ /usr/local/bin/` puts every workspace
/// binary in one layer (measured on boss:c033e6a, 2026-09-27: layer 4
/// of 33 carries both). The top layer is a small unrelated file, or a
/// whiteout for the CLI or for the counter, or is declared with a
/// non-gzip media type.
#[derive(Clone, Copy, Default)]
struct Image {
    compiler_receipt: bool,
    wrong_compiler_hash: bool,
    top_inputs_whiteout: bool,
    top_whiteout: bool,
    top_counter_whiteout: bool,
    no_counter: bool,
    top_zstd: bool,
    bootstrap_link: bool,
    control_link: bool,
    bootstrap_duplicate: bool,
    bootstrap_whiteout: bool,
    control_config: bool,
    wrong_blob_size: bool,
    empty_platform_document: bool,
    multiple_platform_documents: bool,
}

/// One fixture: a stub `curl` on PATH serving an OCI image from files,
/// a generation store, a link path standing in for /usr/local/bin/boss,
/// and a run-summary file.
struct Case {
    root: PathBuf,
    bin: PathBuf,
    fix: PathBuf,
    store: PathBuf,
    link: PathBuf,
    summary: PathBuf,
    curl_log: PathBuf,
}

impl Case {
    fn new(name: &str) -> Self {
        Self::with_image(name, Image::default())
    }

    fn with_image(name: &str, image: Image) -> Self {
        let root = scratch_dir(&format!("install-cli-{name}"));
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let fix = root.join("registry");
        std::fs::create_dir_all(fix.join("blobs")).unwrap();
        std::fs::create_dir_all(fix.join("manifests")).unwrap();
        let store = root.join("opt-boss-cli");
        let link = root.join("usr-local-bin").join("boss");
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        let summary = root.join("summary.json");
        let curl_log = root.join("curl.log");

        // --- the image, as files ------------------------------------------
        // Layer 0 (base): usr/local/bin/boss — a stub that, like the
        // image's real binary, knows its commit only from
        // BOSS_BUILD_COMMIT; or, under STUB_BOSS_SAYS, names a commit
        // the wrapper did not set (an install that must NOT confirm).
        let base = root.join("layer-base");
        create_dir(&base.join("usr/local/bin"));
        write_exec(
            &base.join("usr/local/bin/boss"),
            "#!/bin/sh\nif [ \"${STUB_IMAGE_COMPATIBLE:-}\" = yes ] && [ \"${1:-}\" = channels ] && [ \"${2:-}\" = --compatible-source ]; then\n printf '{\"schema\":1,\"compatible\":true,\"compiler_inputs_equal\":true,\"binary_image\":\"%s\",\"compatible_source\":\"%s\",\"delivery_evidence\":{\"arrived\":true,\"selection_ready\":true}}\\n' \"$BOSS_BUILD_COMMIT\" \"$3\"\n exit 0\nfi\necho \"boss 0.1.0 built from ${STUB_BOSS_SAYS:-${BOSS_BUILD_COMMIT:-unknown}}\"\n",
        );
        // The code-branch counter the codebase-metrics chore runs
        // (backlog c4d60110): a stub that prints its own name, so a test
        // can run the installed copy and know which file answered.
        let mut base_members = vec!["usr/local/bin/boss"];
        if image.compiler_receipt {
            let binary_hash = if image.wrong_compiler_hash {
                "0".repeat(64)
            } else {
                sha256_of(&base.join("usr/local/bin/boss"))
                    .trim_start_matches("sha256:")
                    .to_owned()
            };
            write_file(&base.join("usr/local/bin/boss-inputs.json"),&serde_json::json!({"schema":1,"reusable":true,"binaries":{"boss":binary_hash},"files":{"infra/oss-quickstart/Dockerfile":{"sha256":"retained-recipe"}},"original_dep_info":{"boss":"full original dependencies\n"}}).to_string());
            std::fs::copy(
                base.join("usr/local/bin/boss-inputs.json"),
                root.join("compiler-original.json"),
            )
            .unwrap();
            base_members.push("usr/local/bin/boss-inputs.json");
        }
        create_dir(&base.join("opt/boss"));
        write_file(
            &base.join("opt/boss/dev-control.tar"),
            "published control artifact bytes",
        );
        base_members.push("opt/boss/dev-control.tar");
        if image.control_link {
            std::fs::remove_file(base.join("opt/boss/dev-control.tar")).unwrap();
            std::os::unix::fs::symlink("dev-control", base.join("opt/boss/dev-control.tar"))
                .unwrap();
        }
        // The bootstrap records the argv it was run with and answers
        // STUB_BOOTSTRAP_RC, so a re-activation case can read both.
        write_exec(
            &base.join("opt/boss/dev-control"),
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\necho 'stub bootstrap said DISTINCTIVE-BOOTSTRAP-OUTPUT'\nexit \"${{STUB_BOOTSTRAP_RC:-0}}\"\n",
                root.join("bootstrap-executed").display()
            ),
        );
        if image.bootstrap_link {
            std::fs::remove_file(base.join("opt/boss/dev-control")).unwrap();
            std::os::unix::fs::symlink("dev-control.tar", base.join("opt/boss/dev-control"))
                .unwrap();
        }
        base_members.push("opt/boss/dev-control");
        if image.bootstrap_duplicate {
            base_members.push("opt/boss/dev-control");
        }
        if !image.no_counter {
            write_exec(
                &base.join("usr/local/bin/boss-leaked-policy"),
                "#!/bin/sh\necho stub-boss-leaked-policy\n",
            );
            base_members.push("usr/local/bin/boss-leaked-policy");
        }
        if image.control_config {
            let source = root.join("control-source");
            create_dir(&source.join("infra/dev"));
            create_dir(&source.join("infra/estate"));
            write_file(
                &source.join("infra/dev/control-files.txt"),
                "infra/dev/control-artifact.py\ninfra/dev/control-images.json\ninfra/estate/estate.toml\n",
            );
            std::fs::copy(
                repo_root().join("infra/dev/control-artifact.py"),
                source.join("infra/dev/control-artifact.py"),
            )
            .unwrap();
            write_file(
                &source.join("infra/dev/control-images.json"),
                r#"{"worker_image":{"repository":"david/boss-ci","tag":"rust1.96"},"postgres_image":{"repository":"david/postgres","tag":"16"},"forge_repository":"david/boss"}"#,
            );
            write_file(
                &source.join("infra/estate/estate.toml"),
                "forge_registry = \"registry.invalid:3000\"\nforge_url = \"http://forge.invalid:3000\"\n",
            );
            write_exec(&base.join("usr/local/bin/kubectl"), "#!/bin/sh\nexit 99\n");
            let packed = Command::new("python3")
                .arg(repo_root().join("infra/dev/control-artifact.py"))
                .arg("pack")
                .arg(&source)
                .arg(base.join("usr/local/bin"))
                .arg(base.join("opt/boss/dev-control.tar"))
                .arg(SHA_A)
                .output()
                .unwrap();
            assert!(
                packed.status.success(),
                "published fixture archive: {}",
                text(&packed)
            );
            std::fs::copy(
                repo_root().join("infra/dev/control-artifact.py"),
                base.join("opt/boss/dev-control"),
            )
            .unwrap();
        }
        let base_blob = tar_gz(&base, &base_members, &fix);
        // Layer 1 (top): unrelated, or the whiteout that deletes the
        // binary (or the counter) from every layer below it.
        let top = root.join("layer-top");
        let top_member = if image.top_whiteout {
            "usr/local/bin/.wh.boss"
        } else if image.top_inputs_whiteout {
            "usr/local/bin/.wh.boss-inputs.json"
        } else if image.top_counter_whiteout {
            "usr/local/bin/.wh.boss-leaked-policy"
        } else if image.bootstrap_whiteout {
            "opt/boss/.wh.dev-control"
        } else {
            "etc/motd"
        };
        create_dir(top.join(top_member).parent().unwrap());
        write_file(&top.join(top_member), "");
        let top_blob = tar_gz(&top, &[top_member], &fix);
        let top_type = if image.top_zstd {
            "application/vnd.oci.image.layer.v1.tar+zstd"
        } else {
            GZIP
        };
        let config_descriptor = if image.control_config {
            let path = root.join("image-config.json");
            write_file(
                &path,
                if image.empty_platform_document {
                    " \n\t"
                } else if image.multiple_platform_documents {
                    "{\"architecture\":\"arm64\",\"os\":\"linux\"}\n{\"architecture\":\"amd64\",\"os\":\"linux\"}"
                } else {
                    r#"{"architecture":"amd64","os":"linux"}"#
                },
            );
            let digest = sha256_of(&path);
            let size = std::fs::metadata(&path).unwrap().len();
            std::fs::copy(&path, fix.join("blobs").join(&digest)).unwrap();
            serde_json::json!({"mediaType":"application/vnd.oci.image.config.v1+json","digest":digest,"size":size})
        } else {
            serde_json::json!({"mediaType":"application/vnd.oci.image.config.v1+json","digest":"sha256:0000000000000000000000000000000000000000000000000000000000000000","size":2})
        };
        let manifest = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "config": config_descriptor,
            "layers": [
                {"mediaType": GZIP, "digest": base_blob.0, "size": base_blob.1 + u64::from(image.wrong_blob_size)},
                {"mediaType": top_type, "digest": top_blob.0, "size": top_blob.1},
            ]
        });
        let manifest_path = root.join("manifest.json");
        write_file(&manifest_path, &manifest.to_string());
        let mdigest = sha256_of(&manifest_path);
        let msize = std::fs::metadata(&manifest_path).unwrap().len();
        std::fs::copy(&manifest_path, fix.join("manifests").join(&mdigest)).unwrap();
        // The index the tag resolves to: buildx's shape — one platform
        // manifest and one unknown/unknown attestation.
        let index = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.index.v1+json",
            "manifests": [
                {"mediaType": "application/vnd.oci.image.manifest.v1+json", "digest": mdigest, "size": msize, "platform": {"architecture": "amd64", "os": "linux"}},
                {"mediaType": "application/vnd.oci.image.manifest.v1+json", "digest": "sha256:1111111111111111111111111111111111111111111111111111111111111111", "size": 564, "platform": {"architecture": "unknown", "os": "unknown"}}
            ]
        });
        write_file(&fix.join("index.json"), &index.to_string());
        write_file(
            &fix.join("token.json"),
            r#"{"token":"stub-anonymous-pull-token"}"#,
        );
        // The tags the registry knows: the deploy runner's short shas.
        write_file(
            &fix.join("tags"),
            &format!("{}\n{}\n{}\n", &SHA_A[..7], &SHA_B[..7], &SHA_C[..7]),
        );

        // --- the stub curl -------------------------------------------------
        // Reads the request shape the script uses (-o, -D, -H, the URL
        // last), logs the URL, and answers from the fixture the way the
        // forge registry does: /v2/ is 401 with a Www-Authenticate
        // naming the token realm; the token endpoint answers with no
        // credentials; manifests and blobs need the bearer token.
        // STUB_TOKEN_DOWN makes the token endpoint unreachable (curl
        // exit 7); STUB_CORRUPT_BLOB serves every blob with bytes
        // appended, so no blob hashes to its digest; STUB_BLOB_DELAY
        // holds every blob fetch open that many seconds, the window in
        // which a second install of the same sha used to land.
        write_exec(
            &bin.join("curl"),
            r#"#!/usr/bin/env bash
out=/dev/null; hdr=/dev/null; auth=""; url=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) out="$2"; shift ;;
    -D) hdr="$2"; shift ;;
    -H) case "$2" in
          Authorization:*) echo "$2" >> "$STUB_CURL_LOG.argv-auth" ;;
          @*) auth="$(cat "${2#@}")" ;;
        esac; shift ;;
    --max-time|-w) shift ;;
    -*) ;;
    *) url="$1" ;;
  esac
  shift
done
echo "$url" >> "$STUB_CURL_LOG"
: > "$hdr"
path="${url#*://}"; path="${path#*/}"
case "$path" in
  v2/)
    printf 'HTTP/1.1 401 Unauthorized\r\nWww-Authenticate: Bearer realm="http://registry.invalid:3000/v2/token",service="container_registry"\r\n\r\n' > "$hdr"
    printf '{"errors":[{"code":"UNAUTHORIZED"}]}' > "$out"; printf 401; exit 0 ;;
  v2/token?*)
    if [ -n "${STUB_TOKEN_DOWN:-}" ]; then
      echo "curl: (7) Failed to connect to registry.invalid port 3000: DISTINCTIVE-CONNECTION-REFUSED (stub)" >&2
      printf 000; exit 7
    fi
    cp "$STUB_REGISTRY/token.json" "$out"; printf 200; exit 0 ;;
esac
if [ "$auth" != "Authorization: Bearer stub-anonymous-pull-token" ]; then
  printf '{"errors":[{"code":"UNAUTHORIZED","message":"no bearer token (stub)"}]}' > "$out"; printf 401; exit 0
fi
case "$path" in
  v2/david/boss/manifests/sha256:*|v2/david/boss-ci/manifests/sha256:*|v2/david/postgres/manifests/sha256:*)
    d="${path##*/}"
    if [ -f "$STUB_REGISTRY/manifests/$d" ]; then
      cp "$STUB_REGISTRY/manifests/$d" "$out"
      if [ -n "${STUB_BAD_WORKER_MANIFEST:-}" ] && [[ "$path" = v2/david/boss-ci/* ]]; then echo DISTINCTIVE-WORKER-MANIFEST-CORRUPTION >> "$out"; fi
      printf 200; exit 0
    fi ;;
  v2/david/boss/manifests/*|v2/david/boss-ci/manifests/*|v2/david/postgres/manifests/*)
    tag="${path##*/}"
    if grep -qx -- "$tag" "$STUB_REGISTRY/tags" || [ "$tag" = rust1.96 ] || [ "$tag" = 16 ]; then
      printf 'HTTP/1.1 200 OK\r\nContent-Type: application/vnd.oci.image.index.v1+json\r\n\r\n' > "$hdr"
      cp "$STUB_REGISTRY/index.json" "$out"; printf 200; exit 0
    fi ;;
  v2/david/boss/blobs/sha256:*|v2/david/boss-ci/blobs/sha256:*|v2/david/postgres/blobs/sha256:*)
    d="${path##*/}"
    if [ -f "$STUB_REGISTRY/blobs/$d" ]; then
      [ -n "${STUB_BLOB_DELAY:-}" ] && sleep "$STUB_BLOB_DELAY"
      cp "$STUB_REGISTRY/blobs/$d" "$out"
      [ -n "${STUB_CORRUPT_BLOB:-}" ] && echo corrupt >> "$out"
      if [ -n "${STUB_VANISHING_BLOB:-}" ]; then rm -f "$out"; printf 200; exit 0; fi
      printf 200; exit 0
    fi ;;
esac
printf '{"errors":[{"code":"NOT_FOUND","message":"DISTINCTIVE-REGISTRY-404 for %s (stub)"}]}' "$path" > "$out"
printf 404; exit 0
"#,
        );
        Self {
            root,
            bin,
            fix,
            store,
            link,
            summary,
            curl_log,
        }
    }

    fn run(&self, sha: &str, extra: &[(&str, String)]) -> (i32, String) {
        let mut cmd = Command::new("bash");
        cmd.arg(repo_root().join(SCRIPT)).arg(sha);
        self.env(&mut cmd, extra);
        let out = cmd.output().expect("install-cli-from-image.sh runs");
        (out.status.code().unwrap_or(-1), text(&out))
    }

    fn env(&self, cmd: &mut Command, extra: &[(&str, String)]) {
        cmd.env_clear()
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.bin.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .env("STUB_CURL_LOG", &self.curl_log)
            .env("STUB_REGISTRY", &self.fix)
            .env("BOSS_CLI_IMAGE_REPO", REPO_IMAGE)
            .env("BOSS_CLI_PLATFORM", "amd64/linux")
            .env("BOSS_CLI_STORE", &self.store)
            .env("BOSS_CLI_LINK", &self.link)
            // Never the pod's real dev isolation store: a fixture
            // bootstrap must not re-activate (or refuse) a live selector.
            .env("BOSS_DEV_CONTROL_STORE", self.dev_control())
            .env("BOSS_RUN_SUMMARY_FILE", &self.summary);
        for (k, v) in extra {
            cmd.env(k, v);
        }
    }

    /// This fixture's dev isolation store (the pod's is /work/tools/dev-control).
    fn dev_control(&self) -> PathBuf {
        self.root.join("dev-control")
    }

    /// An activated store: the 0700 directory and a selector naming a
    /// generation, the shape `dev-control activate` leaves.
    fn activated(&self, sha: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let store = self.dev_control();
        std::fs::create_dir_all(&store).unwrap();
        // mode-bits-ok: a directory, never exec'd
        std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(store.join(".activation.lock"), "").unwrap();
        // mode-bits-ok: activation lock, never exec'd
        std::fs::set_permissions(
            store.join(".activation.lock"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let selector = store.join("enabled");
        std::os::unix::fs::symlink(store.join("generations").join(sha), &selector).unwrap();
        selector
    }

    /// Every URL the stub curl was asked for, in order.
    fn requests(&self) -> Vec<String> {
        std::fs::read_to_string(&self.curl_log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn clear_requests(&self) {
        let _ = std::fs::remove_file(&self.curl_log);
    }

    fn summary(&self, key: &str) -> String {
        let s = std::fs::read_to_string(&self.summary).unwrap_or_default();
        let v: serde_json::Value = serde_json::from_str(&s).unwrap_or_default();
        v.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    }

    fn current(&self) -> Option<String> {
        std::fs::read_link(self.store.join("current"))
            .ok()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
    }

    /// What the host's PATH would answer: `boss --version` through the
    /// link, with nothing in the environment — the wrapper must supply
    /// the commit itself.
    fn version_through_link(&self) -> (i32, String) {
        let out = Command::new(&self.link)
            .arg("--version")
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .output()
            .expect("the link runs");
        (out.status.code().unwrap_or(-1), text(&out))
    }
}

/// A gzip tar of the named members under `dir`, stored in the fixture
/// registry under its own digest; returns (digest, size).
fn tar_gz(dir: &Path, members: &[&str], fix: &Path) -> (String, u64) {
    let tmp = fix.join(format!(
        "layer-{}.tgz",
        dir.file_name().unwrap().to_string_lossy()
    ));
    let out = Command::new("tar")
        .arg("-czf")
        .arg(&tmp)
        .arg("--owner=0")
        .arg("--group=0")
        .arg("-C")
        .arg(dir)
        .args(members)
        .output()
        .unwrap();
    assert!(out.status.success(), "tar: {}", text(&out));
    let digest = sha256_of(&tmp);
    let size = std::fs::metadata(&tmp).unwrap().len();
    std::fs::rename(&tmp, fix.join("blobs").join(&digest)).unwrap();
    (digest, size)
}

fn text(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn is_symlink(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

#[test]
fn the_tree_sha_lands_as_a_generation_and_the_wrapper_names_it() {
    if !tools() {
        return;
    }
    let c = Case::new("install");
    let (rc, out) = c.run(SHA_A, &[]);
    assert_eq!(rc, 0, "{out}");

    // Per-FULL-sha generation, current linked to it, the link a wrapper.
    assert!(
        c.store.join(SHA_A).join("boss").is_file(),
        "the binary lands under the generation path named by the full sha: {out}"
    );
    assert!(
        c.store.join(SHA_A).join("manifest.json").is_file(),
        "the manifest that named the layers stays beside the binary: {out}"
    );
    assert!(
        !c.store.join(SHA_A).join("pull").exists(),
        "the HTTP transcripts (token included) do not stay in the generation: {out}"
    );
    assert_eq!(c.current().as_deref(), Some(SHA_A), "{out}");
    assert!(
        is_symlink(&c.link),
        "the link is a symlink to the wrapper: {out}"
    );
    assert_eq!(
        std::fs::read_link(&c.link).unwrap(),
        c.store.join("boss"),
        "the link resolves to the store's wrapper: {out}"
    );

    // The one thing the whole car is for: the host's `boss --version`
    // names the converged commit — the FULL sha — with nothing set by
    // the caller.
    let (vrc, v) = c.version_through_link();
    assert_eq!(vrc, 0, "{v}");
    assert!(
        v.contains(&format!("built from {SHA_A}")),
        "the wrapper sets BOSS_BUILD_COMMIT to the generation's full sha: {v}"
    );

    // And the facts ride the packet: the full sha, the image by its
    // short tag.
    let image = format!("{REPO_IMAGE}:{}", &SHA_A[..7]);
    assert_eq!(c.summary("cli_sha"), SHA_A);
    assert_eq!(c.summary("cli_result"), "ok");
    assert_eq!(c.summary("cli_action"), "installed");
    assert_eq!(c.summary("cli_image"), image);
    assert!(
        out.contains("CONFIRMED") && out.contains(&SHA_A[..8]),
        "the run says it confirmed, and which sha: {out}"
    );
}

/// Defect (2) of the first build: it pulled `<repo>:<full sha>` while
/// the deploy runner tags every image with `git rev-parse --short`
/// (cluster-deploy-runner.sh: "the short tag stays the image name, the
/// full sha is the attestation") — measured 2026-09-16 00:30Z against
/// tags/list, every tag is 7 characters.
#[test]
fn the_image_is_fetched_by_its_short_tag_and_the_full_sha_is_never_requested() {
    if !tools() {
        return;
    }
    let c = Case::new("short-tag");
    let (rc, out) = c.run(SHA_A, &[]);
    assert_eq!(rc, 0, "{out}");
    // The pull token rode in a header FILE: the stub honours only `-H
    // @file` as a credential and logs any `Authorization:` handed over in
    // argv, where every local user reads it in ps (backlog 5f3ad356).
    let argv_auth = c.curl_log.with_extension("log.argv-auth");
    assert!(
        !argv_auth.exists(),
        "the pull token must never be in curl's argv: {}",
        std::fs::read_to_string(&argv_auth).unwrap_or_default()
    );
    let reqs = c.requests();
    let short = format!(
        "http://{REGISTRY_HOST}/v2/david/boss/manifests/{}",
        &SHA_A[..7]
    );
    assert!(
        reqs.contains(&short),
        "the tag in the manifest URL is the 7-char short sha: {reqs:?}"
    );
    assert!(
        !reqs
            .iter()
            .any(|u| u.contains(&format!("manifests/{SHA_A}"))),
        "the full sha is the attestation, never the tag: {reqs:?}"
    );
    // The registry was driven the way an anonymous pull is: /v2/, the
    // token realm with the pull scope and no credentials, the index,
    // the platform manifest by digest, then blobs by digest.
    assert_eq!(reqs[0], format!("http://{REGISTRY_HOST}/v2/"), "{reqs:?}");
    assert_eq!(
        reqs[1],
        format!(
            "http://{REGISTRY_HOST}/v2/token?service=container_registry&scope=repository:david/boss:pull"
        ),
        "the token realm and service come from the registry's own Www-Authenticate: {reqs:?}"
    );
    assert!(
        reqs.iter().any(|u| u.starts_with(&format!(
            "http://{REGISTRY_HOST}/v2/david/boss/manifests/sha256:"
        ))),
        "the amd64/linux manifest is fetched by the digest the index names: {reqs:?}"
    );
    assert!(
        reqs.iter().any(|u| u.starts_with(&format!(
            "http://{REGISTRY_HOST}/v2/david/boss/blobs/sha256:"
        ))),
        "{reqs:?}"
    );
    assert!(
        !out.contains("docker"),
        "no docker anywhere in a successful run's account of itself: {out}"
    );
}

#[test]
fn a_second_tick_at_the_same_sha_fetches_nothing_and_still_verifies() {
    if !tools() {
        return;
    }
    let c = Case::new("unchanged");
    let (rc, out) = c.run(SHA_A, &[]);
    assert_eq!(rc, 0, "{out}");
    c.clear_requests();
    let _ = std::fs::remove_file(&c.summary);

    let (rc, out) = c.run(SHA_A, &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(
        c.requests().is_empty(),
        "a tick that has the sha already must not pull the image again every half hour: {:?}",
        c.requests()
    );
    assert_eq!(c.summary("cli_action"), "unchanged", "{out}");
    assert_eq!(c.summary("cli_result"), "ok");
    assert_eq!(c.summary("cli_sha"), SHA_A);
    let (_, v) = c.version_through_link();
    assert!(v.contains(&format!("built from {SHA_A}")), "{v}");
}

// ---------------------------------------------------------------------------
// THE CODE-BRANCH COUNTER, BESIDE THE CLI (backlog c4d60110). The daily
// codebase-metrics chore on boss-gcp filed `code_branches_on_kind: null`
// on 11 of 11 packets (2026-09-17..27) because `boss-leaked-policy` was
// on no path it looked at. The image already carries it — the deploy
// runner copies every `boss-*` release binary into /usr/local/bin, in
// the same layer as the CLI — so the counter rides the CLI's own door:
// the same pull, the same digest-verified layer, the same per-sha
// generation, and `current/boss-leaked-policy` is the path the unit
// names. It never costs the CLI: an image without it installs the CLI
// and says `absent:` on the packet, and the chore then records why it
// could not count.
// ---------------------------------------------------------------------------

#[test]
fn the_counter_lands_beside_the_cli_in_the_same_generation() {
    if !tools() {
        return;
    }
    let c = Case::new("counter");
    let (rc, out) = c.run(SHA_A, &[]);
    assert_eq!(rc, 0, "{out}");
    let counter = c.store.join(SHA_A).join("boss-leaked-policy");
    assert!(
        counter.is_file(),
        "the counter lands in the generation named by the full sha, beside boss: {out}"
    );
    // The path the unit names — through `current`, so it moves with
    // every converge and never names a sha.
    let via_current = c.store.join("current").join("boss-leaked-policy");
    let ran = Command::new(&via_current)
        .output()
        .expect("current/boss-leaked-policy runs");
    assert_eq!(
        String::from_utf8_lossy(&ran.stdout).trim(),
        "stub-boss-leaked-policy",
        "current/boss-leaked-policy is the image's counter, executable: {out}"
    );
    assert_eq!(c.summary("cli_leaked_policy"), "installed", "{out}");

    // A tick that finds the generation already on disk pulls nothing and
    // still reports what the generation holds.
    let _ = std::fs::remove_file(&c.summary);
    c.clear_requests();
    let (rc, out) = c.run(SHA_A, &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(c.requests().is_empty(), "{:?}", c.requests());
    assert_eq!(c.summary("cli_leaked_policy"), "installed", "{out}");
}

#[test]
fn the_control_artifact_lands_as_inert_bytes_in_the_verified_cli_generation() {
    if !tools() {
        return;
    }
    let c = Case::new("control-artifact");
    let (rc, out) = c.run(SHA_A, &[]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(
        std::fs::read(c.store.join(SHA_A).join("dev-control.tar"))
            .expect("verified control artifact installed"),
        b"published control artifact bytes",
        "artifact extraction must conserve the verified layer's bytes: {out}"
    );
    assert!(
        !c.store.join(SHA_A).join("enabled").exists(),
        "installing an artifact does not activate it"
    );
    assert_eq!(
        std::fs::read(c.store.join(SHA_A).join("dev-control"))
            .expect("published bootstrap is installed beside inert archive"),
        std::fs::read(c.root.join("layer-base/opt/boss/dev-control")).unwrap(),
        "bootstrap bytes must come from the same verified image"
    );
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(c.store.join(SHA_A).join("dev-control"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
    assert!(
        !c.root.join("bootstrap-executed").exists(),
        "installation must never execute the bootstrap"
    );
}

#[test]
fn control_staging_failure_names_its_phase_exit_and_whole_stderr_without_replacing_old_state() {
    assert!(
        tools(),
        "staging diagnostics require the real fixture archive tools"
    );
    let real_tar = Command::new("sh")
        .args(["-c", "command -v tar"])
        .output()
        .unwrap();
    let real_tar = String::from_utf8(real_tar.stdout).unwrap();
    for member in ["opt/boss/dev-control.tar", "opt/boss/dev-control"] {
        for failure in ["extract", "open"] {
            let c = Case::new(&format!(
                "control-staging-{failure}-{}",
                member.replace('/', "-")
            ));
            assert_eq!(c.run(SHA_A, &[]).0, 0);
            let old_binary = std::fs::read(c.store.join(SHA_A).join("boss")).unwrap();
            let old_archive = std::fs::read(c.store.join(SHA_A).join("dev-control.tar")).unwrap();
            let selector = c.activated(SHA_A);
            let old_selector = std::fs::read_link(&selector).unwrap();
            let stderr = "tar: DISTINCTIVE-STAGING-BEGIN\ntar: Wrote only 2048 of 10240 bytes (injected)\ntar: DISTINCTIVE-STAGING-END\n";
            write_exec(
                &c.bin.join("tar"),
                &format!(
                    r#"#!/usr/bin/env bash
if [ "$1" = -tzf ] && [ "${{STUB_STAGE_FAILURE:-}}" = open ]; then
  mkdir -p "$BOSS_CLI_STORE/.staging-{SHA_B}/${{STUB_STAGE_MEMBER##*/}}"
fi
if [ "$1" = -xOzf ] && [ "${{3:-}}" = -- ] && [ "${{4:-}}" = "${{STUB_STAGE_MEMBER:-}}" ] && [ "${{STUB_STAGE_FAILURE:-}}" = extract ]; then
  printf '%s' partial-member-bytes
  printf '%s' '{stderr}' >&2
  exit 73
fi
exec '{}' "$@"
"#,
                    real_tar.trim()
                ),
            );
            let (rc, out) = c.run(
                SHA_B,
                &[
                    ("STUB_STAGE_MEMBER", member.into()),
                    ("STUB_STAGE_FAILURE", failure.into()),
                ],
            );
            assert_eq!(rc, 1, "{out}");
            assert_eq!(c.current().as_deref(), Some(SHA_A), "{out}");
            assert_eq!(
                std::fs::read(c.store.join(SHA_A).join("boss")).unwrap(),
                old_binary
            );
            assert_eq!(
                std::fs::read(c.store.join(SHA_A).join("dev-control.tar")).unwrap(),
                old_archive
            );
            assert_eq!(std::fs::read_link(selector).unwrap(), old_selector);
            assert!(!c.store.join(SHA_B).exists(), "{out}");
            assert!(!c.root.join("bootstrap-executed").exists(), "{out}");
            assert!(
                !out.contains("not a regular readable file"),
                "valid member was misdiagnosed: {out}"
            );
            assert!(out.contains("staging extraction/write"), "{out}");
            assert!(out.contains(member), "{out}");
            if failure == "extract" {
                assert!(out.contains("exit 73"), "{out}");
                assert!(out.contains(stderr), "complete original stderr: {out}");
                assert!(c.summary("cli_result").contains("exit 73"), "{out}");
            } else {
                assert!(out.contains("exit 1"), "{out}");
                assert!(
                    out.contains("Is a directory"),
                    "shell output-open stderr: {out}"
                );
            }
            assert!(out.contains("storage observation"), "{out}");
            assert!(
                !out.contains("No space left"),
                "no invented storage cause: {out}"
            );
        }
    }
}

#[test]
fn malformed_or_deleted_control_bootstrap_is_never_installed_or_executed() {
    assert!(tools(), "owning bootstrap controls require fixture tools");
    for (name, image, expected) in [
        (
            "bootstrap-link",
            Image {
                bootstrap_link: true,
                ..Default::default()
            },
            1,
        ),
        (
            "bootstrap-duplicate",
            Image {
                bootstrap_duplicate: true,
                ..Default::default()
            },
            1,
        ),
        (
            "bootstrap-whiteout",
            Image {
                bootstrap_whiteout: true,
                ..Default::default()
            },
            0,
        ),
    ] {
        let c = Case::with_image(name, image);
        let (rc, out) = c.run(SHA_A, &[]);
        assert_eq!(rc, expected, "{name}: {out}");
        assert!(
            !c.store.join(SHA_A).join("dev-control").exists(),
            "{name}: {out}"
        );
        assert!(!c.root.join("bootstrap-executed").exists(), "{name}: {out}");
    }
}

#[test]
fn a_nonregular_control_archive_remains_a_validation_refusal() {
    assert!(tools());
    let c = Case::with_image(
        "control-archive-link",
        Image {
            control_link: true,
            ..Image::default()
        },
    );
    let (rc, out) = c.run(SHA_A, &[]);
    assert_eq!(rc, 1, "{out}");
    assert!(
        out.contains("control artifact in layer 0 is not a regular readable file"),
        "{out}"
    );
    assert!(!out.contains("staging extraction/write"), "{out}");
    assert!(c.current().is_none(), "{out}");
    assert!(!c.store.join(SHA_A).exists(), "{out}");
    assert!(!c.root.join("bootstrap-executed").exists(), "{out}");
}

// ---------------------------------------------------------------------
// DEV ISOLATION FOLLOWS MAIN (design a68fc42a D6 and D1, David
// 2026-10-10; backlog b3071bf4). The store and selector live on the
// /work PVC, and each verified install re-activates through the NEW
// generation's own bootstrap — but ONLY where a selector already
// exists: activating is the operator's act. A re-activation that fails
// leaves a REFUSED selector, so the doors refuse candidate execution
// rather than run it beside the token.
// ---------------------------------------------------------------------

#[test]
fn with_no_selector_an_install_never_runs_the_bootstrap() {
    assert!(tools(), "dev isolation controls require fixture tools");
    let c = Case::new("dev-control-inert");
    std::fs::create_dir_all(c.dev_control()).unwrap();
    let (rc, out) = c.run(SHA_A, &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(
        !c.root.join("bootstrap-executed").exists(),
        "no selector, no activation: {out}"
    );
    assert!(
        !c.dev_control().join("enabled").exists()
            && std::fs::symlink_metadata(c.dev_control().join("enabled")).is_err(),
        "an install never creates a selector: {out}"
    );
    assert!(
        c.summary("cli_dev_control_activation").starts_with("inert"),
        "{}",
        c.summary("cli_dev_control_activation")
    );
}

#[test]
fn a_selector_makes_each_verified_install_re_activate_through_the_new_bootstrap() {
    assert!(tools(), "dev isolation controls require fixture tools");
    let c = Case::new("dev-control-follow");
    let selector = c.activated(SHA_A);
    let (rc, out) = c.run(SHA_B, &[]);
    assert_eq!(rc, 0, "{out}");
    let argv = std::fs::read_to_string(c.root.join("bootstrap-executed"))
        .unwrap_or_else(|_| panic!("the new generation's bootstrap ran: {out}"));
    let argv: Vec<&str> = argv.lines().collect();
    assert_eq!(
        argv,
        [
            "activate",
            SHA_B,
            "--cli-store",
            &c.store.display().to_string(),
            "--store",
            &c.dev_control().display().to_string(),
            "--reactivate"
        ],
        "{out}"
    );
    assert_eq!(
        c.summary("cli_dev_control_activation"),
        format!("re-activated at {SHA_B}"),
        "{out}"
    );
    assert_eq!(
        std::fs::read_link(&selector).unwrap(),
        c.dev_control().join("generations").join(SHA_A),
        "the installer itself never writes a generation into the selector"
    );
    let log = std::fs::read_to_string(c.dev_control().join("activation.log")).unwrap();
    assert!(
        log.contains(SHA_B) && log.contains("DISTINCTIVE-BOOTSTRAP-OUTPUT"),
        "{log}"
    );
}

#[test]
fn a_failed_re_activation_refuses_the_selector_and_still_installs_the_cli() {
    assert!(tools(), "dev isolation controls require fixture tools");
    for (name, image, extra) in [
        (
            "dev-control-refused",
            Image::default(),
            vec![("STUB_BOOTSTRAP_RC", "3".to_string())],
        ),
        (
            "dev-control-no-bootstrap",
            Image {
                bootstrap_whiteout: true,
                ..Default::default()
            },
            vec![],
        ),
    ] {
        let c = Case::with_image(name, image);
        let selector = c.activated(SHA_A);
        let (rc, out) = c.run(SHA_B, &extra);
        assert_eq!(rc, 0, "{name}: the CLI is still the tree's: {out}");
        assert_eq!(c.current().as_deref(), Some(SHA_B), "{name}: {out}");
        assert_eq!(
            std::fs::read_link(&selector).unwrap(),
            Path::new("refused"),
            "{name}: a selector that could not be re-established is REFUSED, never left exposed: {out}"
        );
        let verdict = c.summary("cli_dev_control_activation");
        assert!(verdict.starts_with("REFUSED"), "{name}: {verdict}");
        let log = std::fs::read_to_string(c.dev_control().join("activation.log")).unwrap();
        assert!(
            log.contains("REFUSED") && log.contains(SHA_B),
            "{name}: {log}"
        );
        assert!(
            out.contains("REFUSED") && out.contains("activation.log"),
            "{name}: the refusal is loud where the pass is read: {out}"
        );
    }
}

#[test]
fn a_failed_installer_waits_for_rollback_and_never_recreates_its_selector() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    let c = Case::new("dev-control-rollback-race");
    let selector = c.activated(SHA_A);
    let mut lock = Command::new("flock")
        .arg(c.dev_control().join(".activation.lock"))
        .args(["sh", "-c", "printf locked; read release"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut locked = [0; 6];
    std::io::Read::read_exact(lock.stdout.as_mut().unwrap(), &mut locked).unwrap();
    assert_eq!(&locked, b"locked");
    let mut command = Command::new("bash");
    command.arg(repo_root().join(SCRIPT)).arg(SHA_B);
    c.env(&mut command, &[("STUB_BOOTSTRAP_RC", "3".to_string())]);
    let mut install = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The complete suite pulls many fixture images concurrently; this
    // is a setup bound, not the barrier or an ordering assumption.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !c.root.join("bootstrap-executed").exists() {
        assert!(Instant::now() < deadline, "fixture bootstrap did not run");
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(100));
    let still_waiting = install.try_wait().unwrap().is_none();
    // The operator's completed off transition, under the SAME lock.
    std::fs::write(c.dev_control().join("off.json"), "{\"state\":\"off\"}").unwrap();
    // mode-bits-ok: a controller record, never exec'd
    std::fs::set_permissions(
        c.dev_control().join("off.json"),
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    std::fs::remove_file(&selector).unwrap();
    boss_testing::feed_stdin(&mut lock, b"release\n");
    assert!(lock.wait().unwrap().success());
    let out = install.wait_with_output().unwrap();
    assert!(
        still_waiting,
        "installer wrote refusal without the activation lock: {}",
        text(&out)
    );
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        std::fs::symlink_metadata(&selector).is_err(),
        "failed installer undid rollback: {}",
        text(&out)
    );
    assert!(
        c.summary("cli_dev_control_activation").starts_with("off:"),
        "{}",
        text(&out)
    );
}

#[test]
fn invalid_off_documents_never_bypass_installer_refusal() {
    assert!(tools());
    for bootstrap_rc in ["0", "3"] {
        for (name, raw) in [
            ("empty", ""),
            ("whitespace", " \n\t"),
            ("malformed", "{"),
            ("null", "null"),
            ("wrong-state", "{\"state\":\"on\"}"),
            ("extra-field", "{\"state\":\"off\",\"extra\":true}"),
            ("multiple", "{\"state\":\"on\"} {\"state\":\"off\"}"),
            ("linked", "{\"state\":\"off\"}"),
            ("unsafe-mode", "{\"state\":\"off\"}"),
        ] {
            let c = Case::new(&format!("invalid-off-{name}"));
            let selector = c.activated(SHA_A);
            let off = c.dev_control().join("off.json");
            if name == "linked" {
                let target = c.root.join("linked-off.json");
                std::fs::write(&target, raw).unwrap();
                std::os::unix::fs::symlink(target, &off).unwrap();
            } else {
                std::fs::write(&off, raw).unwrap();
                // mode-bits-ok: a controller record, never exec'd
                std::fs::set_permissions(
                    &off,
                    std::os::unix::fs::PermissionsExt::from_mode(if name == "unsafe-mode" {
                        0o644
                    } else {
                        0o600
                    }),
                )
                .unwrap();
            }
            let (rc, out) = c.run(SHA_B, &[("STUB_BOOTSTRAP_RC", bootstrap_rc.to_string())]);
            assert_eq!(rc, 0, "the CLI itself is confirmed: {out}");
            assert_eq!(
                std::fs::read_link(&selector).unwrap(),
                Path::new("refused"),
                "{name}: {out}"
            );
            assert!(
                c.summary("cli_dev_control_activation")
                    .starts_with("REFUSED"),
                "{name}: {out}"
            );
            assert!(!out.contains("off: rollback completed"), "{name}: {out}");
        }
    }
}

#[test]
fn an_interrupted_valid_off_finishes_removing_the_installer_selector() {
    assert!(tools());
    for bootstrap_rc in ["0", "3"] {
        let c = Case::new("interrupted-off");
        let selector = c.activated(SHA_A);
        std::fs::write(c.dev_control().join("off.json"), "{\"state\":\"off\"}").unwrap();
        // mode-bits-ok: a controller record, never exec'd
        std::fs::set_permissions(
            c.dev_control().join("off.json"),
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )
        .unwrap();
        let (rc, out) = c.run(SHA_B, &[("STUB_BOOTSTRAP_RC", bootstrap_rc.to_string())]);
        assert_eq!(rc, 0, "{out}");
        assert!(
            std::fs::symlink_metadata(selector).is_err(),
            "off was acknowledged while a selector remained: {out}"
        );
        assert!(
            c.summary("cli_dev_control_activation").starts_with("off:"),
            "{out}"
        );
    }
}

#[test]
fn an_image_without_the_counter_still_installs_the_cli_and_says_absent() {
    if !tools() {
        return;
    }
    let c = Case::with_image(
        "no-counter",
        Image {
            no_counter: true,
            ..Image::default()
        },
    );
    let (rc, out) = c.run(SHA_A, &[]);
    assert_eq!(
        rc, 0,
        "the counter is the chore's, never the CLI's precondition: {out}"
    );
    let (_, v) = c.version_through_link();
    assert!(v.contains(&format!("built from {SHA_A}")), "{v}");
    assert!(!c.store.join(SHA_A).join("boss-leaked-policy").exists());
    let got = c.summary("cli_leaked_policy");
    assert!(
        got.starts_with("absent:") && got.contains("usr/local/bin/boss-leaked-policy"),
        "the packet names what is missing, not a blank: {got}"
    );
}

#[test]
fn a_whiteout_of_the_counter_above_it_is_absent_not_installed() {
    if !tools() {
        return;
    }
    let c = Case::with_image(
        "counter-whiteout",
        Image {
            top_counter_whiteout: true,
            ..Image::default()
        },
    );
    let (rc, out) = c.run(SHA_A, &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(
        !c.store.join(SHA_A).join("boss-leaked-policy").exists(),
        "a layer above deletes it, so the runtime has none and neither may the host: {out}"
    );
    let got = c.summary("cli_leaked_policy");
    assert!(
        got.starts_with("absent:") && got.contains("whiteout"),
        "{got}"
    );
}

#[test]
fn a_new_sha_flips_current_and_keeps_the_previous_generation_on_disk() {
    if !tools() {
        return;
    }
    let c = Case::new("flip");
    let (rc, out) = c.run(SHA_A, &[]);
    assert_eq!(rc, 0, "{out}");
    let (rc, out) = c.run(SHA_B, &[]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(c.current().as_deref(), Some(SHA_B), "{out}");
    assert!(
        c.store.join(SHA_A).join("boss").is_file(),
        "the previous generation is the revert target and stays: {out}"
    );
    let (_, v) = c.version_through_link();
    assert!(v.contains(&format!("built from {SHA_B}")), "{v}");
    assert_eq!(c.summary("cli_action"), "installed");

    // Old generations are pruned past the keep count; the current one
    // never is.
    let (rc, out) = c.run(SHA_C, &[("BOSS_CLI_KEEP", "2".into())]);
    assert_eq!(rc, 0, "{out}");
    assert!(
        !c.store.join(SHA_A).exists(),
        "with keep=2, the oldest of three generations is pruned: {out}"
    );
    assert!(c.store.join(SHA_B).exists() && c.store.join(SHA_C).exists());
    assert_eq!(c.current().as_deref(), Some(SHA_C));
}

/// NEVER BACKWARDS, UNDER THE LOCK (review fea0a737 of car a51bb843,
/// backlog f72c9a8f). With BOSS_CLI_FORWARD_ONLY naming a checkout, a
/// sha that is an ancestor of the generation `current` already names is
/// `superseded` (exit 3), judged after the store's lock is taken, and
/// nothing is pulled or moved; a descendant installs; and an ancestry
/// read that errors is `unordered` (exit 4), refused closed (review
/// 5f191039). Without it, an older sha still installs — on boss-gcp and
/// the forge that is a rollback target, and they never set it.
#[test]
fn forward_only_refuses_an_ancestor_of_current_and_a_rollback_without_it_still_flips() {
    if !tools() {
        return;
    }
    let c = Case::new("forward-only");
    let repo = c.root.join("repo");
    create_dir(&repo);
    let git = |args: &[&str]| -> String {
        let out = Command::new("git")
            .current_dir(&repo)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@test",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?}: {}", text(&out));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["init", "-q"]);
    let mut shas = Vec::new();
    for train in ["older", "newer"] {
        write_file(&repo.join("train"), train);
        git(&["add", "train"]);
        git(&["commit", "-q", "-m", train]);
        shas.push(git(&["rev-parse", "HEAD"]));
    }
    let (older, newer) = (&shas[0], &shas[1]);
    // The registry holds both trains' images, by their short tags.
    write_file(
        &c.fix.join("tags"),
        &format!("{}\n{}\n", &older[..7], &newer[..7]),
    );
    let forward = [("BOSS_CLI_FORWARD_ONLY", repo.display().to_string())];

    let (rc, out) = c.run(newer, &forward);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(c.current().as_deref(), Some(newer.as_str()), "{out}");

    c.clear_requests();
    let (rc, out) = c.run(older, &forward);
    assert_eq!(rc, 3, "an ancestor of current is superseded: {out}");
    assert!(out.contains("SUPERSEDED"), "said loudly: {out}");
    assert!(
        c.summary("cli_result").starts_with("superseded:"),
        "and on the packet: {out}"
    );
    assert_eq!(
        c.current().as_deref(),
        Some(newer.as_str()),
        "current stays at the later generation: {out}"
    );
    assert!(
        c.requests().is_empty(),
        "nothing is pulled for a sha that will not be installed: {:?}",
        c.requests()
    );

    // An ordering git cannot read is not a pass (review 5f191039): with
    // the opt-in set, an ancestry read that errors refuses, closed — the
    // same older sha that installed when this read answered 128 and was
    // taken as "not proved backwards". Only that read fails here.
    let real_git = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .expect("locate git")
            .stdout,
    )
    .expect("utf8");
    write_exec(
        &c.bin.join("git"),
        &format!(
            concat!(
                "#!/usr/bin/env bash\n",
                "case \" $* \" in *\" merge-base --is-ancestor \"*)\n",
                "    echo 'fatal: DISTINCTIVE-INJECTED-ANCESTRY-FAILURE (stub)' >&2; exit 128 ;;\n",
                "esac\n",
                "exec '{}' \"$@\"\n",
            ),
            real_git.trim()
        ),
    );
    let wrapper = std::fs::read(c.store.join("boss")).expect("the wrapper");
    c.clear_requests();
    let (rc, out) = c.run(older, &forward);
    assert_eq!(rc, 4, "an unreadable order refuses: {out}");
    assert!(
        out.contains("UNORDERED") && out.contains("DISTINCTIVE-INJECTED-ANCESTRY-FAILURE"),
        "said loudly, with git's own words: {out}"
    );
    assert!(
        c.summary("cli_result").starts_with("unordered:"),
        "and on the packet: {out}"
    );
    assert_eq!(
        c.current().as_deref(),
        Some(newer.as_str()),
        "current is untouched: {out}"
    );
    assert_eq!(
        std::fs::read(c.store.join("boss")).expect("the wrapper"),
        wrapper,
        "the wrapper is untouched: {out}"
    );
    let (_, v) = c.version_through_link();
    assert!(v.contains(&format!("built from {newer}")), "{v}");
    assert!(
        c.requests().is_empty(),
        "nothing is pulled: {:?}",
        c.requests()
    );
    std::fs::remove_file(c.bin.join("git")).expect("remove the failing git");

    // Unset, the older sha is a rollback target and installs.
    let (rc, out) = c.run(older, &[]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(c.current().as_deref(), Some(older.as_str()), "{out}");

    // Forward is never refused.
    let (rc, out) = c.run(newer, &forward);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(c.current().as_deref(), Some(newer.as_str()), "{out}");
}

/// The image's `boss` is compiled from `unknown` and says only what its
/// environment tells it; a binary that names ANOTHER commit than the
/// generation's — a wrapper defect, a wrong image, a copy that is not
/// what the tag says — must not be confirmed, and the previous
/// generation must still answer.
#[test]
fn a_binary_that_names_another_commit_is_not_confirmed_and_the_previous_generation_stays_linked() {
    if !tools() {
        return;
    }
    let c = Case::new("unconfirmed");
    let (rc, out) = c.run(SHA_A, &[]);
    assert_eq!(rc, 0, "{out}");
    let _ = std::fs::remove_file(&c.summary);

    let (rc, out) = c.run(SHA_B, &[("STUB_BOSS_SAYS", "deadbeef".repeat(5))]);
    assert_ne!(rc, 0, "an unconfirmed install must exit non-zero: {out}");
    assert_eq!(
        c.current().as_deref(),
        Some(SHA_A),
        "the previous generation stays linked: {out}"
    );
    let (_, v) = c.version_through_link();
    assert!(
        v.contains(&format!("built from {SHA_A}")),
        "the host's boss still answers with the last confirmed sha: {v}"
    );
    assert!(
        !c.store.join(SHA_B).exists(),
        "an unconfirmed generation does not stay on disk as if it were one: {out}"
    );
    assert!(
        !c.store.join(format!(".staging-{SHA_B}")).exists(),
        "staging is removed on refusal: {out}"
    );
    assert!(
        out.contains("NOT CONFIRMED") && out.contains("deadbeef"),
        "the refusal says what the binary actually said: {out}"
    );
    assert_eq!(c.summary("cli_sha"), SHA_B, "the sha it TRIED is recorded");
    let result = c.summary("cli_result");
    assert!(
        result.starts_with("unconfirmed"),
        "cli_result names the verdict: {result}"
    );
    assert!(
        c.summary("anomalies").contains("NOT CONFIRMED"),
        "the reason rides the packet's anomalies, not only the journal"
    );
}

/// A tag the registry does not have — the deploy runner builds the
/// image a few minutes after a train lands — is `not yet`, exit 75,
/// naming the URL and the HTTP code with the registry's body printed
/// whole. A distinct exit, since 2026-09-18 (9f00a805): on the forge
/// the converge that installs the CLI runs on the host that builds the
/// image, so this is the ordinary state of the first tick after every
/// train, and the caller decides whether it is red (boss-gcp, every
/// half hour) or a wait for the next tick (the forge).
#[test]
fn a_tag_the_registry_lacks_is_not_yet_naming_the_url_and_the_http_code() {
    if !tools() {
        return;
    }
    let c = Case::new("no-tag");
    let (rc, out) = c.run(SHA_D, &[]);
    assert_eq!(rc, 75, "not yet is exit 75, distinct from a refusal: {out}");
    let murl = format!(
        "http://{REGISTRY_HOST}/v2/david/boss/manifests/{}",
        &SHA_D[..7]
    );
    assert!(out.contains(&murl), "the refusal names the URL: {out}");
    assert!(out.contains("HTTP 404"), "and the code: {out}");
    assert!(
        out.contains("DISTINCTIVE-REGISTRY-404"),
        "the registry's body is printed, not reduced: {out}"
    );
    assert!(
        !out.contains("docker login") && !out.contains("daemon.json"),
        "nothing about a credential or a daemon — there is none: {out}"
    );
    assert!(c.current().is_none(), "nothing was linked: {out}");
    assert!(
        !c.link.exists(),
        "a first install that failed leaves the link alone: {out}"
    );
    let result = c.summary("cli_result");
    assert!(
        result.starts_with("not yet"),
        "the verdict is not yet, never refused: {result}"
    );
    assert!(
        result.contains("HTTP 404") && result.contains(&murl),
        "the packet's cli_result carries the URL and the code: {result}"
    );
    assert_eq!(c.summary("cli_sha"), SHA_D);
    assert!(
        !c.requests().iter().any(|u| u.contains("/blobs/")),
        "no blob is fetched for an image that does not exist: {:?}",
        c.requests()
    );
}

#[test]
fn an_unreachable_token_endpoint_is_refused_naming_its_url() {
    if !tools() {
        return;
    }
    let c = Case::new("token-down");
    let (rc, out) = c.run(SHA_A, &[("STUB_TOKEN_DOWN", "1".into())]);
    assert_ne!(rc, 0, "{out}");
    let turl = format!(
        "http://{REGISTRY_HOST}/v2/token?service=container_registry&scope=repository:david/boss:pull"
    );
    assert!(
        out.contains(&turl),
        "the refusal names the token URL: {out}"
    );
    assert!(
        out.contains("curl exited 7") && out.contains("DISTINCTIVE-CONNECTION-REFUSED"),
        "curl's own exit and message are printed: {out}"
    );
    let result = c.summary("cli_result");
    assert!(
        result.starts_with("refused") && result.contains(&turl),
        "{result}"
    );
    assert!(c.current().is_none() && !c.link.exists(), "{out}");
    assert!(
        !c.requests().iter().any(|u| u.contains("/manifests/")),
        "nothing past the token is asked for: {:?}",
        c.requests()
    );
}

/// A blob whose bytes do not hash to the digest the manifest names is
/// not read at all — tar never sees it — and nothing is installed.
#[test]
fn a_blob_that_does_not_match_its_digest_is_refused_before_tar_reads_it() {
    if !tools() {
        return;
    }
    let c = Case::new("digest-mismatch");
    let (rc, out) = c.run(SHA_A, &[("STUB_CORRUPT_BLOB", "1".into())]);
    assert_ne!(rc, 0, "{out}");
    assert!(
        out.contains("digest mismatch"),
        "the refusal names the verdict: {out}"
    );
    assert!(
        out.contains("sha256:") && out.contains("/blobs/sha256:"),
        "and the digest expected plus the URL it came from: {out}"
    );
    assert!(c.current().is_none() && !c.link.exists(), "{out}");
    assert!(
        !c.store.join(SHA_A).exists() && !c.store.join(format!(".staging-{SHA_A}")).exists(),
        "nothing from an untrusted image stays on disk: {out}"
    );
    let result = c.summary("cli_result");
    assert!(
        result.starts_with("refused") && result.contains("digest mismatch"),
        "{result}"
    );
}

/// A fetch that reports success and leaves no bytes is NOT a digest
/// mismatch, and must not say it is.
///
/// MEASURED IN PRODUCTION 2026-09-20 (backlog 112b1d87). A layer fetch
/// answered HTTP 200 with rc 0 and produced no file
/// (`layer.blob: No such file or directory`); the script hashed the
/// absent file, `sha256sum` wrote its complaint to stderr and nothing
/// to stdout, and the run refused with "blob digest mismatch … the
/// bytes fetched hash to sha256:" — an EMPTY actual hash.
///
/// The wrong verdict is the defect, not the failure. A digest mismatch
/// reads as corruption or a tampered registry and sends its reader to
/// the wrong investigation; the real condition was transient and the
/// identical call installed cleanly two minutes later. So the refusal
/// must name no-bytes, and must NOT be a mismatch.
#[test]
fn a_fetch_that_leaves_no_bytes_is_refused_as_no_bytes_not_as_a_mismatch() {
    if !tools() {
        return;
    }
    let c = Case::new("vanishing-blob");
    let (rc, out) = c.run(SHA_A, &[("STUB_VANISHING_BLOB", "1".into())]);

    // 75, not 1: this condition is RETRYABLE and the exit code is what
    // a caller reads. The production instance installed cleanly two
    // minutes later, so a fatal verdict would have been wrong twice.
    assert_eq!(rc, 75, "a transient no-bytes fetch is `not yet`: {out}");

    // THE VERDICT, not the prose. The refusal's explanation says the
    // words "not a digest mismatch", so asserting on the whole output
    // would match its own disclaimer; `cli_result` is the one line a
    // reader and the run summary both take as the answer.
    let result = c.summary("cli_result");
    assert!(
        result.starts_with("not yet") && result.contains("no bytes"),
        "the verdict names what actually happened: {result}"
    );
    assert!(
        !out.contains("blob digest mismatch"),
        "and the mismatch refusal — the one that reads as corruption or a tampered \
         registry — must not fire when no bytes arrived: {out}"
    );
    // The DECLARED size is named, not asserted as a literal: the
    // fixture's layer differs by a byte or two between runs, so a
    // hardcoded count here would be a flake rather than a check.
    assert!(
        out.contains("the manifest says is") && out.contains("/blobs/sha256:"),
        "it still names the size the manifest declared and the URL asked: {out}"
    );
    assert!(
        c.current().is_none() && !c.link.exists(),
        "nothing is installed: {out}"
    );
}

/// CONCURRENT INSTALLS OF ONE SHA TAKE TURNS (backlog 9e1f037a). On the
/// dev pod the installer has many callers for the SAME sha at the same
/// moment — every builder's shim runs it before a write verb once a
/// train lands, and polls it every 30 s while the image is late, beside
/// the reclaim sidecar's hourly pass — and each run used to `rm -rf` and
/// refill ONE staging directory, `.staging-<sha>`, with no lock.
/// Measured 2026-09-23 against the real forge registry, image
/// 10.20.0.15:3000/david/boss:8c122d9 — the image the packet's refusal
/// named: alone it installs clean (layer 4 carries the binary, digest
/// verified); two to four concurrent runs into one store gave 12
/// refusals in 14, none of them true — "layer 26 is '', not a gzip
/// tar", "has no amd64/linux manifest", "lists no layers", "layer 4 is
/// not a readable gzip tar", "layer 9 arrived with no bytes" — and one
/// run walked PAST layer 4 to layer 3, the only way the packet's refusal
/// could have named layer 1 at all. A refusal that blames the image for
/// a collision between two installers sends its reader to the registry.
#[test]
fn concurrent_installs_of_one_sha_take_turns_and_pull_the_image_once() {
    if !tools() || !has("flock") {
        return;
    }
    let c = Case::new("concurrent");
    let children: Vec<_> = (0..4)
        .map(|_| {
            let mut cmd = Command::new("bash");
            cmd.arg(repo_root().join(SCRIPT)).arg(SHA_A);
            c.env(&mut cmd, &[("STUB_BLOB_DELAY", "0.4".into())]);
            cmd.stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("install-cli-from-image.sh starts")
        })
        .collect();
    let outs: Vec<_> = children
        .into_iter()
        .map(|ch| {
            ch.wait_with_output()
                .expect("install-cli-from-image.sh ends")
        })
        .collect();
    for out in &outs {
        let t = text(out);
        assert_eq!(
            out.status.code(),
            Some(0),
            "every concurrent install confirms — none refuses over another's staging: {t}"
        );
        assert!(t.contains("CONFIRMED"), "{t}");
    }
    assert_eq!(c.current().as_deref(), Some(SHA_A));
    let blobs = c
        .requests()
        .iter()
        .filter(|u| u.contains("/blobs/"))
        .count();
    assert_eq!(
        blobs,
        2,
        "the two layers are pulled ONCE: the runs that waited find the generation \
         the first one installed and fetch nothing: {:?}",
        c.requests()
    );
    let (_, v) = c.version_through_link();
    assert!(v.contains(&format!("built from {SHA_A}")), "{v}");
}

/// A layer ABOVE the one carrying the binary that whites it out means
/// the image has no /usr/local/bin/boss at runtime; the lower copy is
/// not installed as if it did.
#[test]
fn a_whiteout_in_a_higher_layer_is_refused_rather_than_the_deleted_copy_installed() {
    if !tools() {
        return;
    }
    let c = Case::with_image(
        "whiteout",
        Image {
            top_whiteout: true,
            ..Image::default()
        },
    );
    let (rc, out) = c.run(SHA_A, &[]);
    assert_ne!(rc, 0, "{out}");
    assert!(
        out.contains("whiteout") && out.contains("usr/local/bin/.wh.boss"),
        "the refusal names the whiteout entry and its layer: {out}"
    );
    assert!(c.current().is_none() && !c.link.exists(), "{out}");
    assert!(!c.store.join(SHA_A).exists(), "{out}");
    let result = c.summary("cli_result");
    assert!(
        result.starts_with("refused") && result.contains("whiteout"),
        "{result}"
    );
}

#[test]
fn a_layer_that_is_not_gzip_tar_is_refused_by_media_type_without_fetching_it() {
    if !tools() {
        return;
    }
    let c = Case::with_image(
        "zstd",
        Image {
            top_zstd: true,
            ..Image::default()
        },
    );
    let (rc, out) = c.run(SHA_A, &[]);
    assert_ne!(rc, 0, "{out}");
    assert!(
        out.contains("application/vnd.oci.image.layer.v1.tar+zstd")
            && out.contains("not a gzip tar"),
        "the refusal names the media type: {out}"
    );
    assert!(
        !c.requests().iter().any(|u| u.contains("/blobs/")),
        "a layer this script cannot read is not downloaded: {:?}",
        c.requests()
    );
    assert!(c.current().is_none() && !c.link.exists(), "{out}");
    let result = c.summary("cli_result");
    assert!(
        result.starts_with("refused") && result.contains("+zstd"),
        "{result}"
    );
}

#[test]
fn a_host_without_curl_is_refused_by_name() {
    if !tools() {
        return;
    }
    let c = Case::new("no-curl");
    std::fs::remove_file(c.bin.join("curl")).unwrap();
    // The system PATH carries a real curl beside bash and coreutils; the
    // test must never reach the curl and must keep the rest. Every PATH
    // directory holding a curl is replaced by a mirror of symlinks to
    // everything in it BUT curl.
    let mirrors = c.root.join("path-without-curl");
    let clean_path = std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .filter(|d| !d.is_empty())
        .enumerate()
        .map(|(i, d)| {
            let dir = Path::new(d);
            if !dir.join("curl").exists() {
                return d.to_string();
            }
            let mirror = mirrors.join(i.to_string());
            std::fs::create_dir_all(&mirror).unwrap();
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                if entry.file_name() != "curl" {
                    let _ =
                        std::os::unix::fs::symlink(entry.path(), mirror.join(entry.file_name()));
                }
            }
            mirror.to_string_lossy().into_owned()
        })
        .collect::<Vec<_>>()
        .join(":");
    let mut cmd = Command::new("bash");
    cmd.arg(repo_root().join(SCRIPT)).arg(SHA_A);
    c.env(&mut cmd, &[]);
    cmd.env("PATH", format!("{}:{clean_path}", c.bin.display()));
    let out = cmd.output().unwrap();
    let t = text(&out);
    assert_ne!(out.status.code(), Some(0), "{t}");
    assert!(t.contains("no curl"), "{t}");
    assert!(
        t.contains("no docker"),
        "the refusal says docker is not what is missing: {t}"
    );
    assert!(c.summary("cli_result").starts_with("refused"), "{t}");
    assert!(c.summary("cli_result").contains("curl"), "{t}");
}

/// The first install on a host that carries the OLD real-file binary:
/// make-before-break means that file is untouched until a generation
/// has been confirmed, and replaced by the wrapper link only then.
#[test]
fn the_old_real_file_binary_is_replaced_only_after_a_generation_is_confirmed() {
    if !tools() {
        return;
    }
    let c = Case::new("old-binary");
    write_exec(&c.link, "#!/bin/sh\necho 'boss 0.1.0'\n");
    let (rc, out) = c.run(SHA_A, &[("STUB_TOKEN_DOWN", "1".into())]);
    assert_ne!(rc, 0, "{out}");
    assert!(
        !is_symlink(&c.link),
        "the old binary is still what the host has: {out}"
    );
    let (_, v) = c.version_through_link();
    assert!(v.contains("boss 0.1.0"), "{v}");

    let (rc, out) = c.run(SHA_A, &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(is_symlink(&c.link), "{out}");
    let (_, v) = c.version_through_link();
    assert!(v.contains(&format!("built from {SHA_A}")), "{v}");
}

/// The argument is the FULL sha — the attestation, the generation's
/// name, what `boss --version` must print. A short sha is not enough
/// to attest with, even though the tag is derived from it.
#[test]
fn usage_is_refused_without_a_full_sha() {
    if !tools() {
        return;
    }
    let c = Case::new("usage");
    for bad in ["", "abc123", &SHA_A[..7], "not-a-sha-at-all"] {
        let (rc, out) = c.run(bad, &[]);
        assert_ne!(rc, 0, "{bad:?}: {out}");
        assert!(
            c.requests().is_empty(),
            "{bad:?}: the registry was asked: {out}"
        );
    }
}

// ---------------------------------------------------------------------------
// Through the converge: the units install first and report whatever the
// CLI step does; the CLI step gets the sha the tree converged to.
// ---------------------------------------------------------------------------

/// A forge fixture the converge fast-forwards from, and a clone one
/// commit behind it — the state the whole loop is about.
struct Converge {
    case: Case,
    clone: PathBuf,
    want: String,
    calls: PathBuf,
    nodes: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        text(&out)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

impl Converge {
    fn new(name: &str) -> Self {
        let case = Case::new(&format!("converge-{name}"));
        let root = &case.root;
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let forge = root.join("forge.git");
        git(
            root,
            &[
                "init",
                "--quiet",
                "--bare",
                "--initial-branch=main",
                forge.to_str().unwrap(),
            ],
        );
        let seed = root.join("seed");
        git(
            root,
            &[
                "clone",
                "--quiet",
                forge.to_str().unwrap(),
                seed.to_str().unwrap(),
            ],
        );
        write_file(&seed.join("file"), "one\n");
        git(&seed, &["add", "file"]);
        git(&seed, &["commit", "--quiet", "-m", "one"]);
        git(&seed, &["push", "--quiet", "origin", "main"]);
        let first = git(&seed, &["rev-parse", "HEAD"]);
        write_file(&seed.join("file"), "one\ntwo\n");
        git(&seed, &["commit", "--quiet", "-am", "two"]);
        git(&seed, &["push", "--quiet", "origin", "main"]);
        let want = git(&seed, &["rev-parse", "HEAD"]);
        let clone = root.join("clone");
        git(
            root,
            &[
                "clone",
                "--quiet",
                "--origin",
                "forge",
                forge.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        git(&clone, &["reset", "--hard", "--quiet", &first]);
        // The registry has the image for the commit the tree will
        // converge to — under the deploy runner's short tag.
        let tags = case.fix.join("tags");
        let mut have = std::fs::read_to_string(&tags).unwrap();
        have.push_str(&want[..7]);
        have.push('\n');
        write_file(&tags, &have);

        let calls = root.join("calls.log");
        write_exec(
            &case.bin.join("installer-ok"),
            "#!/usr/bin/env bash\necho \"stub installer: args=$*\" >>\"$STUB_CALLS\"\necho 'units: 6 timer unit pair(s) installed and enabled'\nexit 0\n",
        );
        let nodes = root.join("nodes.json");
        write_file(
            &nodes,
            r#"{"data":[{"id":"boss-gcp","roles":["off-cluster-observer"]}]}"#,
        );
        Self {
            case,
            clone,
            want,
            calls,
            nodes,
        }
    }

    fn run(&self, extra: &[(&str, String)]) -> (i32, String) {
        let mut cmd = Command::new("bash");
        cmd.arg(repo_root().join(CONVERGE));
        self.case.env(&mut cmd, extra);
        cmd.env("HOME", self.case.root.join("home"))
            .env("BOSS_GCP_REPO_DIR", &self.clone)
            // The address file the converge renders before it installs
            // anything: into the scratch root here, never /etc.
            .env("BOSS_GCP_CONVERGE_SOR_ENV", self.case.root.join("sor.env"))
            // The journal cap (backlog d3c7eada): its drop-in into the
            // scratch root, never /etc, and a restart that does nothing.
            .env(
                "BOSS_JOURNALD_CONF_DIR",
                self.case.root.join("journald.conf.d"),
            )
            .env("BOSS_JOURNALD_SYSTEMCTL", "true")
            // The cluster-operator's Talos client, which the converge's
            // host check judges whatever the roles turn out to be
            // (backlog 62b09c57, N7): never downloaded to this machine.
            .env("INSTALL_TALOSCTL", "0")
            .env(
                "BOSS_GCP_CONVERGE_INSTALLER",
                self.case.bin.join("installer-ok"),
            )
            .env("BOSS_GCP_CONVERGE_CLI_INSTALLER", repo_root().join(SCRIPT))
            .env("BOSS_NODE_ID", "boss-gcp")
            .env(
                "BOSS_ESTATE_NODES_URL",
                format!("file://{}", self.nodes.display()),
            )
            .env("BOSS_NODE_ROLES_CACHE", self.case.root.join("roles.cache"))
            .env("STUB_CALLS", &self.calls);
        // A case's own env wins over the defaults above — how a case
        // swaps the real CLI installer for a stub with one exit code.
        for (k, v) in extra {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("boss-gcp-converge.sh runs");
        (out.status.code().unwrap_or(-1), text(&out))
    }

    fn installer_calls(&self) -> String {
        std::fs::read_to_string(&self.calls).unwrap_or_default()
    }
}

#[test]
fn the_converge_installs_the_cli_at_the_sha_it_converged_to_and_records_both() {
    if !tools() || !has("git") {
        return;
    }
    let cv = Converge::new("ok");
    let (rc, out) = cv.run(&[]);
    assert_eq!(rc, 0, "{out}");
    assert!(
        cv.installer_calls().contains("args=units"),
        "the units install ran: {out}"
    );
    let c = &cv.case;
    assert_eq!(c.summary("converge_sha"), cv.want, "{out}");
    assert_eq!(
        c.summary("cli_sha"),
        cv.want,
        "the CLI step is handed the FULL sha the tree converged to: {out}"
    );
    assert_eq!(c.summary("cli_result"), "ok", "{out}");
    assert_eq!(
        c.summary("cli_image"),
        format!("{REPO_IMAGE}:{}", &cv.want[..7]),
        "and pulls the image by its short tag: {out}"
    );
    let (_, v) = c.version_through_link();
    assert!(
        v.contains(&format!("built from {}", cv.want)),
        "the host's boss names the converged commit: {v}"
    );
    assert!(
        c.requests().contains(&format!(
            "http://{REGISTRY_HOST}/v2/david/boss/manifests/{}",
            &cv.want[..7]
        )),
        "{:?}",
        c.requests()
    );
    assert!(
        out.contains("  cli: "),
        "the CLI step's every line is printed under its own prefix, like the installer's: {out}"
    );
}

#[test]
fn a_cli_failure_does_not_stop_the_units_converge_and_is_on_the_packet() {
    if !tools() || !has("git") {
        return;
    }
    let cv = Converge::new("cli-fails");
    let (rc, out) = cv.run(&[("STUB_TOKEN_DOWN", "1".into())]);
    assert_ne!(
        rc, 0,
        "a converge whose CLI step failed has not converged: {out}"
    );
    assert!(
        cv.installer_calls().contains("args=units"),
        "the units installed regardless: {out}"
    );
    let c = &cv.case;
    // The tree moved and the units facts were recorded before the CLI
    // step could fail.
    assert_eq!(git(&cv.clone, &["rev-parse", "HEAD"]), cv.want);
    assert_eq!(c.summary("converge_sha"), cv.want, "{out}");
    assert_eq!(c.summary("converge_remote"), "forge");
    assert_eq!(c.summary("cli_sha"), cv.want);
    assert!(
        c.summary("cli_result").starts_with("refused"),
        "{}",
        c.summary("cli_result")
    );
    assert!(
        out.contains("DISTINCTIVE-CONNECTION-REFUSED") && out.contains("/v2/token"),
        "curl's output and the URL reach the journal in full: {out}"
    );
    assert!(
        out.contains("the CLI step FAILED"),
        "the converge names which step failed: {out}"
    );
}

/// boss-gcp's converge WAITS on a tag the registry lacks, the way the
/// forge's does (backlog f15ff5f2). Until 2026-09-26 it redded there:
/// the tick after every train ran before the deploy runner had pushed
/// the image, systemd recorded 75/TEMPFAIL, and the unit observer filed
/// an URGENT alarm that the next tick closed by itself — 7 of them
/// between 2026-09-23 and 2026-09-26, none a fault (alarm 4c79e76d:
/// train #713 landed 16:14Z, the tick 404'd at 16:41:58Z, the image
/// rolled 16:43:49Z). The wait is on the packet — `cli_result` from the
/// installer, `cli_wait_minutes` from the converge — and nothing reads
/// FAILED.
#[test]
fn the_gcp_converge_waits_on_a_tag_the_registry_lacks_and_records_the_wait() {
    if !tools() || !has("git") {
        return;
    }
    let cv = Converge::new("not-yet");
    // Forget the image for the commit the tree converges to.
    write_file(&cv.case.fix.join("tags"), "");
    let (rc, out) = cv.run(&[]);
    assert_eq!(
        rc, 0,
        "an image the deploy runner has not built yet is a wait, not a red converge: {out}"
    );
    assert!(cv.installer_calls().contains("args=units"), "{out}");
    let c = &cv.case;
    assert_eq!(c.summary("converge_sha"), cv.want, "{out}");
    assert_eq!(c.summary("cli_sha"), cv.want);
    assert!(
        c.summary("cli_result").starts_with("not yet")
            && c.summary("cli_result").contains("HTTP 404"),
        "the installer's own verdict rides the packet: {}",
        c.summary("cli_result")
    );
    assert!(
        !c.summary("cli_wait_minutes").is_empty(),
        "the converge records how long the CLI has waited: {out}"
    );
    assert_eq!(
        c.summary("cli_exit"),
        "",
        "a wait is not an exit to report: {out}"
    );
    assert!(
        !out.contains("FAILED"),
        "nothing about a failure — this is a wait, not a fault: {out}"
    );
    assert!(
        out.contains("next tick"),
        "the converge says what happens next: {out}"
    );
}

/// THE WAIT HAS A LIMIT. A CLI still `not yet` long after the commit it
/// lacks landed is no longer the deploy runner's few minutes — it is a
/// build that is not coming, and the host's CLI is falling behind the
/// tree: the 2026-09-15 defect this step exists to prevent. Past
/// BOSS_GCP_CONVERGE_CLI_WAIT_MAX_MIN the converge reds, naming the age
/// — the alarm is the age of the wait, not the first tick after every
/// train. A limit of 0 makes any wait too long.
#[test]
fn a_cli_wait_past_its_limit_reds_the_gcp_converge_naming_the_age() {
    if !tools() || !has("git") {
        return;
    }
    let cv = Converge::new("not-yet-too-long");
    write_file(&cv.case.fix.join("tags"), "");
    let (rc, out) = cv.run(&[("BOSS_GCP_CONVERGE_CLI_WAIT_MAX_MIN", "0".into())]);
    assert_eq!(rc, 75, "a wait past its limit reds the converge: {out}");
    assert!(cv.installer_calls().contains("args=units"), "{out}");
    let c = &cv.case;
    assert_eq!(c.summary("cli_exit"), "75", "{out}");
    assert!(!c.summary("cli_wait_minutes").is_empty(), "{out}");
    assert!(
        out.contains("the CLI step FAILED") && out.contains("limit 0 min"),
        "the red names the age and the limit it crossed: {out}"
    );
    assert!(
        c.summary("anomalies").contains("not built"),
        "and the packet says why: {}",
        c.summary("anomalies")
    );
}

/// The converge's verdict turns on the CLI step's EXIT CODE alone, so a
/// stub pins it without a registry: 75 is a recorded wait and exit 0;
/// any other non-zero is still a failed converge carrying its exit.
#[test]
fn a_stubbed_cli_step_exit_75_is_a_wait_and_exit_1_is_a_red() {
    if !tools() || !has("git") {
        return;
    }
    let cv = Converge::new("stub-cli");
    let stub = |rc: i32| {
        let p = cv.case.bin.join(format!("cli-exit-{rc}"));
        write_exec(
            &p,
            &format!("#!/usr/bin/env bash\necho \"stub cli step: sha=$1 exit {rc}\"\nexit {rc}\n"),
        );
        p
    };
    let wait = stub(75);
    let (rc, out) = cv.run(&[(
        "BOSS_GCP_CONVERGE_CLI_INSTALLER",
        wait.display().to_string(),
    )]);
    assert_eq!(rc, 0, "exit 75 from the CLI step is a wait: {out}");
    assert!(out.contains("stub cli step: sha="), "{out}");
    assert!(
        !cv.case.summary("cli_wait_minutes").is_empty(),
        "the converge records the wait itself, even when the step recorded nothing: {out}"
    );
    assert_eq!(cv.case.summary("cli_exit"), "", "{out}");

    let bad = stub(1);
    let (rc, out) = cv.run(&[("BOSS_GCP_CONVERGE_CLI_INSTALLER", bad.display().to_string())]);
    assert_eq!(
        rc, 1,
        "any other non-zero exit still reds the converge: {out}"
    );
    assert!(out.contains("the CLI step FAILED (exit 1)"), "{out}");
    assert_eq!(cv.case.summary("cli_exit"), "1", "{out}");
    assert_eq!(
        cv.case.summary("cli_wait_minutes"),
        "",
        "a refusal is not a wait: {out}"
    );
}

/// A FAILED JOURNAL CAP NEVER HOLDS THE CLI BACK (backlog d3c7eada,
/// review b5adba9d). journald is not what the converge delivers: a
/// restart that keeps failing must leave the CLI step running on every
/// tick, and the failure stays red — recorded on the packet and the exit
/// non-zero at the END, over the CLI's success and over its wait's
/// exit 0 alike.
#[test]
fn a_failed_journal_cap_still_runs_the_cli_step_and_reds_at_the_end() {
    if !tools() || !has("git") {
        return;
    }
    let cv = Converge::new("journal-cap-fails");
    let stub = |rc: i32| {
        let p = cv.case.bin.join(format!("cli-exit-{rc}"));
        write_exec(
            &p,
            &format!("#!/usr/bin/env bash\necho \"stub cli step: sha=$1 exit {rc}\"\nexit {rc}\n"),
        );
        p
    };
    for cli_rc in [0, 75] {
        let cli = stub(cli_rc);
        let (rc, out) = cv.run(&[
            ("BOSS_JOURNALD_SYSTEMCTL", "false".into()),
            ("BOSS_GCP_CONVERGE_CLI_INSTALLER", cli.display().to_string()),
        ]);
        assert!(
            out.contains("stub cli step: sha="),
            "a failed journal cap must not stop the CLI step (cli exit {cli_rc}): {out}"
        );
        assert_ne!(
            rc, 0,
            "a failed journal cap reds the run at the end (cli exit {cli_rc}): {out}"
        );
        assert!(
            cv.case.summary("journal_cap").starts_with("failed (exit"),
            "the packet says the cap failed: {}",
            cv.case.summary("journal_cap")
        );
        assert!(
            cv.case.summary("anomalies").contains("journal cap"),
            "and a note says why: {}",
            cv.case.summary("anomalies")
        );
    }
}

// ---------------------------------------------------------------------------
// Through the forge's installer (backlog 9f00a805, consolidation H8,
// car 1): infra/forge/install.sh installs the CLI for the
// cluster-operator role, at the sha forge-converge hands it, from the
// registry the rendered address file names — and never reds the
// converge for an image the deploy runner has not built yet.
// ---------------------------------------------------------------------------

const FORGE_INSTALL: &str = "infra/forge/install.sh";
const FORGE_CONVERGE: &str = "infra/forge/forge-converge.sh";

/// What the forge declares in infra/estate/estate.toml, and therefore
/// what its converge hands its installer. Both roles matter to this
/// file: `cluster-operator` is what brings the CLI these tests are
/// about, and since 2026-09-22 (backlog cb9eb0f2) `ops-runner` is what
/// installs the ops runner — until then the runner landed on every
/// host regardless, which is what made the declaration decorative.
///
/// READ from the declaration, never typed here (CLAUDE.md §9a, backlog
/// 1c7f8f23): a literal copy would let this file go on proving the
/// forge installs a runner after the estate stopped asking for one,
/// which is the exact drift the role was added to end. One definition
/// cannot disagree with itself, so there is nothing to pin.
fn forge_roles() -> String {
    let toml = std::fs::read_to_string(repo_root().join("infra/estate/estate.toml"))
        .expect("estate.toml is readable");
    let forge = toml
        .split("[[node]]")
        .find(|block| block.contains("id = \"forge\""))
        .expect("estate.toml declares the forge node");
    let list = forge
        .lines()
        .find_map(|l| l.trim().strip_prefix("roles = ["))
        .and_then(|l| l.strip_suffix(']'))
        .expect("the forge node declares roles");
    list.split(',')
        .map(|r| r.trim().trim_matches('"'))
        .filter(|r| !r.is_empty())
        .collect::<Vec<_>>()
        .join(",")
}

/// The forge installer, driven into a scratch root the way
/// infra/lint/forge-install-covers-the-ops-runner.sh drives it: a stub
/// systemctl, no kubectl/talosctl download, the address file rendered
/// into scratch — plus this file's stub registry on PATH and the
/// generation store under scratch.
struct ForgeInstall {
    case: Case,
    etc: PathBuf,
    sor_env: PathBuf,
}

impl ForgeInstall {
    fn new(name: &str) -> Self {
        let case = Case::new(&format!("forge-{name}"));
        let etc = case.root.join("etc-systemd");
        std::fs::create_dir_all(&etc).unwrap();
        write_exec(
            &case.bin.join("systemctl"),
            "#!/usr/bin/env bash\necho \"systemctl $*\" >>\"$STUB_SYSTEMCTL_LOG\"\n[ \"${1:-}\" = is-active ] && echo active\nexit 0\n",
        );
        // The package manager the journal door asks when its socket unit
        // is absent, and an empty unit library so it is absent here as on
        // a machine without the package (backlog 62b09c57, N7: this
        // fixture left both at the machine's own until install.sh's host
        // check judged them).
        write_exec(&case.bin.join("apt-get"), "#!/bin/sh\nexit 0\n");
        std::fs::create_dir_all(case.root.join("unit-lib")).unwrap();
        let sor_env = case.root.join("sor.env");
        Self { case, etc, sor_env }
    }

    /// Run install.sh with the given roles and converged sha (`None`
    /// leaves BOSS_CONVERGE_SHA unset — a hand run outside the
    /// converge).
    fn run(&self, roles: &str, sha: Option<&str>, extra: &[(&str, String)]) -> (i32, String) {
        let mut cmd = Command::new("bash");
        cmd.arg(repo_root().join(FORGE_INSTALL));
        self.case.env(&mut cmd, extra);
        // The registry host is NOT named here: the installer must take
        // it from the address file install.sh renders, the way the
        // boss-gcp installer does (forge-defaults.sh over sor.sh).
        cmd.env_remove("BOSS_CLI_IMAGE_REPO");
        cmd.env("HOME", self.case.root.join("home"))
            .env("INSTALL_ETC", &self.etc)
            .env("INSTALL_SYSTEMCTL", self.case.bin.join("systemctl"))
            .env("INSTALL_KUBECTL", "0")
            .env("INSTALL_TALOSCTL", "0")
            .env("INSTALL_APT_GET", self.case.bin.join("apt-get"))
            .env("INSTALL_UNIT_LIB", self.case.root.join("unit-lib"))
            .env(
                "BOSS_OPS_RUNNER_RETIRED",
                self.case.root.join("ops-runner.retired"),
            )
            .env("INSTALL_SOR_ENV", &self.sor_env)
            .env("BOSS_SOR_ENV", &self.sor_env)
            .env("BOSS_NODE_ROLES", roles)
            .env("STUB_SYSTEMCTL_LOG", self.case.root.join("systemctl.log"));
        if let Some(sha) = sha {
            cmd.env("BOSS_CONVERGE_SHA", sha);
        }
        let out = cmd.output().expect("install.sh runs");
        (out.status.code().unwrap_or(-1), text(&out))
    }

    /// The registry host the rendered address file names — the one
    /// tree source, read back rather than spelled here.
    fn registry_host(&self) -> String {
        std::fs::read_to_string(&self.sor_env)
            .unwrap_or_default()
            .lines()
            .find_map(|l| l.strip_prefix("BOSS_FORGE_REGISTRY_HOST="))
            .map(str::to_string)
            .unwrap_or_default()
    }

    fn units_installed(&self) -> bool {
        self.etc.join("forge-converge.service").is_file()
    }

    /// Asked separately from the unit pairs, because it is answered by a
    /// different declaration: the ops runner lands only where the host's
    /// roles name `ops-runner` (backlog cb9eb0f2). A host that is not
    /// one still converges every unit above it.
    fn runner_installed(&self) -> bool {
        self.etc.join("boss-ops-runner.service").is_file()
    }
}

#[test]
fn the_forge_installs_the_cli_for_cluster_operator_at_the_converged_sha_from_the_registry_the_address_file_names()
 {
    if !tools() {
        return;
    }
    let f = ForgeInstall::new("ok");
    let (rc, out) = f.run(&forge_roles(), Some(SHA_A), &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(f.units_installed(), "the units converge as before: {out}");
    assert!(
        f.runner_installed(),
        "the forge declares ops-runner, so its converge installs one: {out}"
    );
    let c = &f.case;
    assert_eq!(
        c.summary("cli_sha"),
        SHA_A,
        "cli_sha on the forge's converge packet is the sha it was handed: {out}"
    );
    assert_eq!(c.summary("cli_result"), "ok", "{out}");
    assert_eq!(c.summary("cli_action"), "installed", "{out}");
    let host = f.registry_host();
    assert!(
        !host.is_empty(),
        "the rendered address file names the registry host"
    );
    assert_eq!(
        c.summary("cli_image"),
        format!("{host}/david/boss:{}", &SHA_A[..7]),
        "the image repo comes from the rendered address file, never a literal: {out}"
    );
    assert!(
        c.requests()
            .iter()
            .any(|u| u == &format!("http://{host}/v2/david/boss/manifests/{}", &SHA_A[..7])),
        "the registry the address file names is the one asked: {:?}",
        c.requests()
    );
    let (_, v) = c.version_through_link();
    assert!(
        v.contains(&format!("built from {SHA_A}")),
        "the forge's boss names the converged commit: {v}"
    );
    assert!(
        out.contains("  cli: "),
        "the CLI step's every line is printed under its own prefix: {out}"
    );
}

#[test]
fn a_host_without_the_role_installs_no_cli_and_says_so() {
    if !tools() {
        return;
    }
    let f = ForgeInstall::new("no-role");
    let (rc, out) = f.run("off-cluster-observer", Some(SHA_A), &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(f.units_installed(), "{out}");
    assert!(
        f.case.requests().is_empty(),
        "no registry request without the role: {:?}",
        f.case.requests()
    );
    assert!(!f.case.link.exists(), "{out}");
    assert!(
        out.contains("cluster-operator not among this host's roles"),
        "{out}"
    );
    // And neither role is declared here, so no ops runner either — the
    // same reading of the same list, one installer down (cb9eb0f2).
    assert!(
        !f.runner_installed(),
        "a host declaring only off-cluster-observer was given an ops runner: {out}"
    );
    assert!(
        out.contains("does not declare the ops-runner role"),
        "and the run says why it installed none: {out}"
    );
}

/// THE OTHER DIRECTION OF THE SAME DECLARATION (backlog 1c7f8f23, the
/// second half of cb9eb0f2). Skipping an install is not an uninstall:
/// drop `ops-runner` from a host's roles and the runner already on it
/// keeps running, keeps claiming ops-request packets, and the estate's
/// map — which draws the DECLARATION — shows no runner there. A second
/// executor on one queue that nothing reports is this repo's recurring
/// shape, a wrong target answering instead of erroring.
///
/// The converge does NOT remove it, and that is the decision, not an
/// omission: the runner is the DOOR every bounded verb arrives
/// through, which is why `uninstall-not-in-role.sh` hard-keeps it and
/// why infra/lint/boss-gcp-converges-itself.sh refuses to let it become
/// a roles.toml row. A converge that stops an executor on a file edit
/// is destructive-by-policy, and CLAUDE.md puts that on the other side
/// of the line from the mechanical work a converge may do. So the
/// converge REPORTS, loudly and on the packet, and leaves the stopping
/// to a deliberate bounded step.
#[test]
fn a_host_that_drops_the_role_keeps_its_runner_and_the_converge_says_so_on_the_packet() {
    if !tools() {
        return;
    }
    let f = ForgeInstall::new("stranded");
    let (rc, out) = f.run(&forge_roles(), Some(SHA_A), &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(f.runner_installed(), "the declared run installs one: {out}");
    let _ = std::fs::remove_file(&f.case.summary);

    // The estate drops the role; everything else about the host is the
    // same, and it converges again half an hour later.
    let (rc, out) = f.run("cluster-operator", Some(SHA_A), &[]);
    assert_eq!(
        rc, 0,
        "reporting a stranded runner must not red the converge of a host whose every other unit is fine: {out}"
    );
    assert!(
        f.runner_installed(),
        "the converge removed the runner — stopping an executor on a declaration edit is not a converge's to do: {out}"
    );
    assert!(
        out.contains("STILL INSTALLED"),
        "the run must say the runner is still there, not merely that none was installed: {out}"
    );
    let summary = f.case.summary("ops_runner");
    assert!(
        summary.contains("still installed"),
        "ops_runner on the packet reads as an ordinary skip: {summary}"
    );
    let anomalies = f.case.summary("anomalies");
    assert!(
        anomalies.contains("boss-ops-runner"),
        "the finding reaches only the journal, which a reader without host access never sees: {anomalies:?} / {out}"
    );
}

/// And the quiet half, which is most hosts: one that never had a runner
/// records the skip as a FIELD and files no anomaly. An anomaly on
/// every non-runner host's converge, every half hour, is the
/// permanently-warning channel nobody reads by the time it matters.
#[test]
fn a_host_that_never_had_a_runner_files_no_anomaly_about_not_having_one() {
    if !tools() {
        return;
    }
    let f = ForgeInstall::new("quiet");
    let (rc, out) = f.run("off-cluster-observer", Some(SHA_A), &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(!f.runner_installed(), "{out}");
    assert!(
        f.case.summary("ops_runner").contains("not in role"),
        "the skip is still recorded as a field: {out}"
    );
    assert!(
        !f.case.summary("anomalies").contains("boss-ops-runner"),
        "a host that never had a runner reports one as an anomaly: {}",
        f.case.summary("anomalies")
    );
}

/// The ordinary state of the first tick after a train: the checkout is
/// at the merge, the deploy runner on this same host has not pushed the
/// image for it yet. Not a red — the converge says so, records it, and
/// the next tick retries. The previous CLI stays.
#[test]
fn an_image_the_deploy_runner_has_not_built_yet_is_not_a_red_converge_on_the_forge() {
    if !tools() {
        return;
    }
    let f = ForgeInstall::new("not-yet");
    let (rc, out) = f.run(&forge_roles(), Some(SHA_A), &[]);
    assert_eq!(rc, 0, "{out}");
    let _ = std::fs::remove_file(&f.case.summary);

    let (rc, out) = f.run(&forge_roles(), Some(SHA_D), &[]);
    assert_eq!(
        rc, 0,
        "a tag the deploy runner has not built yet must not red the forge converge: {out}"
    );
    assert!(f.units_installed(), "{out}");
    let c = &f.case;
    assert_eq!(
        c.summary("cli_sha"),
        SHA_D,
        "the sha it tried is recorded: {out}"
    );
    assert!(
        c.summary("cli_result").starts_with("not yet"),
        "{}",
        c.summary("cli_result")
    );
    assert!(
        c.summary("cli_result").contains("HTTP 404"),
        "the URL and the code ride the packet: {}",
        c.summary("cli_result")
    );
    assert!(
        out.contains("not in the registry yet") && out.contains("next tick"),
        "the installer says what it is waiting for: {out}"
    );
    assert!(
        !out.contains("FAILED"),
        "nothing about a failure — this is a wait, not a fault: {out}"
    );
    assert_eq!(
        c.current().as_deref(),
        Some(SHA_A),
        "the previous generation stays linked: {out}"
    );
    let (_, v) = c.version_through_link();
    assert!(v.contains(&format!("built from {SHA_A}")), "{v}");
}

/// A REAL refusal — the registry unreachable, a digest mismatch — is
/// still a failed converge on the forge, as on boss-gcp: the units are
/// installed and reported first, the CLI step's exit rides the packet.
#[test]
fn a_real_cli_refusal_still_reds_the_forge_converge_with_the_units_installed() {
    if !tools() {
        return;
    }
    let f = ForgeInstall::new("refused");
    let (rc, out) = f.run(
        &forge_roles(),
        Some(SHA_A),
        &[("STUB_TOKEN_DOWN", "1".into())],
    );
    assert_ne!(rc, 0, "{out}");
    assert!(f.units_installed(), "the units installed regardless: {out}");
    assert!(
        std::fs::read_to_string(f.case.root.join("systemctl.log"))
            .unwrap_or_default()
            .contains("enable --now forge-converge.timer"),
        "and their timers were enabled before the CLI verdict reddened the run: {out}"
    );
    let c = &f.case;
    assert_eq!(c.summary("cli_sha"), SHA_A);
    assert!(
        c.summary("cli_result").starts_with("refused"),
        "{}",
        c.summary("cli_result")
    );
    assert_eq!(c.summary("cli_exit"), "1", "{out}");
    assert!(
        out.contains("DISTINCTIVE-CONNECTION-REFUSED") && out.contains("the CLI step FAILED"),
        "{out}"
    );
}

/// A hand run of install.sh (no converge around it) has no sha to
/// install for; it says so on the packet and installs no CLI rather
/// than guessing one.
#[test]
fn a_hand_run_without_a_converged_sha_installs_no_cli_and_says_so() {
    if !tools() {
        return;
    }
    let f = ForgeInstall::new("no-sha");
    let (rc, out) = f.run(&forge_roles(), None, &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(f.case.requests().is_empty(), "{:?}", f.case.requests());
    assert!(
        f.case.summary("cli_result").starts_with("skipped"),
        "{}",
        f.case.summary("cli_result")
    );
    assert!(out.contains("BOSS_CONVERGE_SHA"), "the fix is named: {out}");
}

/// forge-converge.sh hands install.sh the sha it converged to under the
/// name install.sh reads — the loop itself needs root and a checkout
/// owner (runuser), so the handoff is pinned by text.
#[test]
fn the_forge_converge_hands_the_installer_the_sha_it_converged_to() {
    let converge = std::fs::read_to_string(repo_root().join(FORGE_CONVERGE)).unwrap();
    let install = std::fs::read_to_string(repo_root().join(FORGE_INSTALL)).unwrap();
    assert!(
        converge.contains("export BOSS_CONVERGE_SHA"),
        "{FORGE_CONVERGE}: exports BOSS_CONVERGE_SHA for install.sh"
    );
    assert!(
        install.contains("${BOSS_CONVERGE_SHA:-}")
            && install.contains("estate/install-cli-from-image.sh"),
        "{FORGE_INSTALL}: reads BOSS_CONVERGE_SHA and runs the estate installer"
    );
}
