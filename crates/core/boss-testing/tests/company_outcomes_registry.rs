//! The operating plan records David's launch outcomes as rows (ca40acd4 Q1).

use boss_testing::repo_root;

#[test]
fn company_outcomes_seed_davids_launch_order_and_owners() {
    let path = repo_root().join("crates/orchestrators/boss-cli/data/company-outcomes.toml");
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
            )
        })
        .collect();
    assert_eq!(
        actual,
        [
            (
                1,
                "public-front-door",
                "Secure the public website",
                vec!["engineering", "operations"],
            ),
            (
                2,
                "marketing-owns-www",
                "Marketing owns the www landing page",
                vec!["marketing"],
            ),
            (
                3,
                "product-owns-catalog",
                "Product owns the SKUs and catalog",
                vec!["product"],
            ),
            (
                4,
                "wired-and-measured",
                "Connect launch work to compliance and improvement",
                vec!["engineering", "operations", "finance"],
            ),
        ]
    );
}
