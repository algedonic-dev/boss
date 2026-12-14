//! The real platform stations, without their crossing marks or their
//! admission protocols, for a seed run whose workflow bundle is a fixture:
//! the seed refuses a mark naming a kind its own workflow bundle does not
//! declare (backlog 11fb5155), and an `admits_with` naming a protocol it
//! does not publish (design ac03ddee), so a fixture bundle and the real
//! stations are no pair. Every other field of every row is the tree's.

use std::path::{Path, PathBuf};

/// The first line of a row's marks, which the rows write last.
const MARKS: &str = "\n[station.flow.";

/// The line naming a row's admission protocol (`admission` admits with
/// `marshal-a-car`, 00fa31bf).
const ADMITS_WITH: &str = "admits_with";

/// A copy of the platform station bundle under `scratch`, unmarked and
/// admitting with nothing.
pub fn unmarked_stations(scratch: &Path) -> PathBuf {
    let (dir, cut) = copy(scratch, "stations", false);
    assert!(cut > 0, "no real row declares marks, so nothing needs this");
    dir
}

/// A copy of the platform station bundle under `scratch` that keeps its
/// marks but admits with nothing: for a run that judges the real marks
/// against a fixture bundle.
#[allow(dead_code)]
pub fn stations_admitting_with_nothing(scratch: &Path) -> PathBuf {
    copy(scratch, "marked-stations", true).0
}

fn copy(scratch: &Path, name: &str, keep_marks: bool) -> (PathBuf, usize) {
    let dir = scratch.join(name);
    boss_testing::create_dir(&dir);
    let real = Path::new(boss_jobs::station_seed::platform_stations_path());
    let mut cut = 0;
    let mut admitting = 0;
    for file in boss_jobs::seed_loader::bundle_files(real).expect("the real station bundle") {
        let row = std::fs::read_to_string(&file).expect("read a real station row");
        let plain = match row.split_once(MARKS) {
            Some((before, _)) if !keep_marks => {
                cut += 1;
                before
            }
            _ => row.as_str(),
        };
        let kept: Vec<&str> = plain
            .lines()
            .filter(|line| !line.trim_start().starts_with(ADMITS_WITH))
            .collect();
        if kept.len() != plain.lines().count() {
            admitting += 1;
        }
        let name = file.file_name().expect("a file name");
        boss_testing::write_file(&dir.join(name), &format!("{}\n", kept.join("\n")));
    }
    assert!(
        admitting > 0,
        "no real row admits with a protocol, so drop the filter"
    );
    (dir, cut)
}
