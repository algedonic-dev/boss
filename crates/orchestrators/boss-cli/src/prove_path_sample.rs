//! Advisory facts about literal file operands in an unattended probe.

use boss_jobs::probe::{PathSample, PathSampleKind, host_path_operands};

use super::Shell;
use crate::door_env::NoTokenInReach;

const SAMPLE_SECS: u64 = 3;

// No path forms part of the program. The only bytes that leave this
// process are one classification per input path.
const CLASSIFY: &str = r#"
PATH=/usr/bin:/bin
[[ "$EUID" != 0 && $(id -un) = "$1" ]] || exit 1
shift
root=$(pwd -P) || exit 1

classify() {
    local path=$1 resolved size start
    resolved=$(realpath -m -- "$path" 2>/dev/null) || return
    if [[ "$resolved" != "$path" || "$path" = "$root" || "$path" = "$root/"* ]]; then
        return
    fi
    if ! size=$(stat --format=%s -- "$path" 2>&1); then
        if [[ "$size" = *": No such file or directory" ]]; then
            printf '%s' missing
        fi
        return
    fi
    [[ -f "$path" && -r "$path" && "$size" =~ ^[0-9]+$ ]] || return
    if [[ -x "$path" && "$size" -ge 2 && "$size" -lt 4096 ]]; then
        start=$(head -c 2 -- "$path" 2>/dev/null) || return
        if [[ "$start" = '#!' ]]; then
            printf '%s' wrapper
            return
        fi
    fi
    printf '%s' file
}

for path in "$@"; do
    classify "$path"
    printf '\n'
done
"#;

/// Called only after the verified unattended shell returned a verdict
/// eligible for diagnostics. Take its cwd and account for the helper,
/// with a separate short bound and no credential or reader socket.
pub(super) fn observe(probe: &str, shell: &Shell) -> Vec<PathSample> {
    let paths = host_path_operands(probe);
    let Some(user) = shell.user.as_deref() else {
        return Vec::new();
    };
    if paths.is_empty() {
        return Vec::new();
    }
    let Ok(no_token) = NoTokenInReach::new() else {
        return Vec::new();
    };
    let mut observer = shell.clone().allow_listed();
    observer.env.clear();
    observer.path_prefix = None;
    observer.timeout_secs = Some(
        shell
            .timeout_secs
            .unwrap_or(SAMPLE_SECS)
            .clamp(1, SAMPLE_SECS),
    );
    let mut args = vec!["-c", CLASSIFY, "boss-probe-path-sample", user];
    args.extend(paths.iter().map(String::as_str));
    let Ok(out) = observer.read("bash", &args, &no_token) else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let Ok(classes) = std::str::from_utf8(&out.stdout) else {
        return Vec::new();
    };
    if classes.lines().count() != paths.len() {
        return Vec::new();
    }
    paths
        .into_iter()
        .zip(classes.lines())
        .filter_map(|(path, class)| {
            let kind = match class {
                "missing" => PathSampleKind::Missing,
                "wrapper" => PathSampleKind::Wrapper,
                "file" => PathSampleKind::File,
                _ => return None,
            };
            Some(PathSample {
                path,
                exists: kind != PathSampleKind::Missing,
                kind,
            })
        })
        .collect()
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn proof_path_sample_uses_the_probe_identity_and_returns_only_classes() {
        let fixture = boss_testing::scratch_dir("probe-path-sample");
        let tree = fixture.join("checkout");
        std::fs::create_dir(&tree).unwrap();
        let wrapper = fixture.join("wrapper");
        let file = fixture.join("file");
        let missing = fixture.join("missing");
        let link = fixture.join("link");
        boss_testing::write_exec(&wrapper, "#!/bin/sh\necho test-content\n");
        std::fs::write(&file, "test-content").unwrap();
        let inside = tree.join("inside");
        std::fs::write(&inside, "test-content").unwrap();
        symlink(&file, &link).unwrap();
        let probe = format!(
            "grep -Fq expected {}\ncat {} {} {} {}",
            wrapper.display(),
            file.display(),
            missing.display(),
            link.display(),
            inside.display()
        );
        let mut shell = Shell::here(Some(&tree)).allow_listed();
        let user = std::process::Command::new("id")
            .arg("-un")
            .output()
            .unwrap();
        shell.user = Some(String::from_utf8(user.stdout).unwrap().trim().to_string());
        let results = observe(&probe, &shell);
        if super::super::running_as_root() {
            assert!(results.is_empty());
            return;
        }
        let row = |path: &std::path::Path, kind| PathSample {
            path: path.to_str().unwrap().to_string(),
            exists: kind != PathSampleKind::Missing,
            kind,
        };
        assert_eq!(
            results,
            [
                row(&wrapper, PathSampleKind::Wrapper),
                row(&file, PathSampleKind::File),
                row(&missing, PathSampleKind::Missing),
            ]
        );
        shell.user = Some("not-the-running-probe-account".into());
        assert!(observe(&probe, &shell).is_empty());
    }
}
