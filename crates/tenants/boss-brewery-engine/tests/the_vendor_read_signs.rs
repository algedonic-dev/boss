//! Backlog cda177ef: the vendor list answers a caller by grant, so the
//! simulator's read of it names its automation. An unsigned read is
//! refused, and a refusal reads as no vendors: no supplier would answer.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;

use boss_policy_client::User;

#[test]
fn the_vendor_read_names_the_simulators_automation() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let head: Vec<String> = BufReader::new(stream.try_clone().unwrap())
            .lines()
            .map(Result::unwrap)
            .take_while(|line| !line.is_empty())
            .collect();
        let _ = stream.write_all(
            b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n[]",
        );
        head
    });

    assert!(boss_brewery_engine::fetch_vendors(&base).is_empty());

    let head = server.join().unwrap();
    assert!(
        head[0].starts_with("GET /api/inventory/vendors "),
        "{head:?}"
    );
    let signed = head
        .iter()
        .find_map(|line| line.strip_prefix("x-boss-user: "))
        .unwrap_or_else(|| panic!("the vendor read carries no identity: {head:?}"));
    let user: User = serde_json::from_str(signed).unwrap();
    assert_eq!(user.id, "automation:brewery-sim");
}
