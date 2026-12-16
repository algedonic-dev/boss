//! The operating plan records David's company outcomes as rows (ca40acd4 Q1).
//! Since 2026-12-09 (backlog 4cefcaad) the three initiatives are the only
//! active outcomes; the four launch outcomes are paused, rows and slugs kept.

use boss_testing::repo_root;

#[test]
fn company_outcomes_seed_davids_initiatives_then_the_paused_launch_outcomes() {
    let path = repo_root().join("infra/platform/company-outcomes.toml");
    let source = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read the company outcomes at {}: {error}", path.display()));
    let registry: toml::Value = toml::from_str(&source).expect("parse the company outcomes");
    let mut rows = registry["outcome"].as_array().expect("rows").clone();
    rows.sort_by_key(|row| row["rank"].as_integer().expect("rank"));
    let actual: Vec<_> = rows
        .iter()
        .map(|row| {
            let owners: Vec<_> = row["owners"]
                .as_array()
                .expect("owners")
                .iter()
                .map(|owner| owner.as_str().expect("owner"))
                .collect();
            (
                row["rank"].as_integer().expect("rank"),
                row["slug"].as_str().expect("slug"),
                row["title"].as_str().expect("title"),
                owners,
                row.get("status")
                    .map_or("active", |status| status.as_str().expect("status")),
            )
        })
        .collect();
    assert_eq!(
        actual,
        [
            (
                1,
                "development-station",
                "Engineering's Development station, review zone first",
                vec!["engineering"],
                "active",
            ),
            (
                2,
                "build-runner",
                "The build-runner, ready for activation",
                vec!["engineering", "operations"],
                "active",
            ),
            (
                3,
                "non-code-change-path",
                "A streamlined path for non-code changes",
                vec!["engineering"],
                "active",
            ),
            (
                4,
                "public-front-door",
                "Secure the public website",
                vec!["engineering", "operations"],
                "paused",
            ),
            (
                5,
                "marketing-owns-www",
                "Marketing owns the www landing page",
                vec!["marketing"],
                "paused",
            ),
            (
                6,
                "product-owns-catalog",
                "Product owns the SKUs and catalog",
                vec!["product"],
                "paused",
            ),
            (
                7,
                "wired-and-measured",
                "Connect launch work to compliance and improvement",
                vec!["engineering", "operations", "finance"],
                "paused",
            ),
        ]
    );
}
