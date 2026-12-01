//! The real platform stations, without their crossing marks, for a seed
//! run whose workflow bundle is a fixture: the seed refuses a mark naming
//! a kind its own workflow bundle does not declare (backlog 11fb5155), so
//! a fixture bundle and the real stations are no pair. Every other field
//! of every row is the tree's.

use std::path::{Path, PathBuf};

/// The first line of a row's marks, which the rows write last.
const MARKS: &str = "\n[station.flow.";

/// A copy of the platform station bundle under `scratch`, unmarked.
pub fn unmarked_stations(scratch: &Path) -> PathBuf {
    let dir = scratch.join("stations");
    boss_testing::create_dir(&dir);
    let real = Path::new(boss_jobs::station_seed::platform_stations_path());
    let mut cut = 0;
    for file in boss_jobs::seed_loader::bundle_files(real).expect("the real station bundle") {
        let row = std::fs::read_to_string(&file).expect("read a real station row");
        let plain = match row.split_once(MARKS) {
            Some((before, _)) => {
                cut += 1;
                before
            }
            None => row.as_str(),
        };
        let name = file.file_name().expect("a file name");
        boss_testing::write_file(&dir.join(name), &format!("{plain}\n"));
    }
    assert!(cut > 0, "no real row declares marks, so nothing needs this");
    dir
}
