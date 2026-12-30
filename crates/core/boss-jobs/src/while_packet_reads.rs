//! A STEP WRITE THAT LANDS ONLY WHILE ITS PACKET STILL READS AS JUDGED
//! (backlog 4d416279, review cacf4b3c F2).
//!
//! A green at the Testing station finishes a car's own `gate` step only
//! while the car is marked for Engineering's line. The mark is on the
//! packet and the write is on a step, so a compare on the step
//! ([`crate::step_metadata_write::EXPECT_HEADER`]) protects nothing the
//! writer judged: an operator who takes the mark off while a verdict is
//! being delivered leaves the step exactly as it was read, and its `gate`
//! would complete on a car that had left the line.
//!
//! The writer names the packet keys it judged in [`HEADER`], each as it
//! read them (`null` = absent). The adapter judges them under the packet's
//! row lock in the write's own transaction
//! ([`crate::port::JobsRepository::update_step_while_packet_reads_at`]),
//! which every packet metadata write takes too: a change of one either
//! committed first, and the write is refused with 409 [`CODE`] and nothing
//! written, or it waits until the write has committed.
//!
//! A header for the reason [`crate::while_open`] gives, and with its
//! rollout: a jobs API that predates it ignores it.

use serde_json::{Map, Value, json};

/// The request header carrying the packet-metadata keys the write judged,
/// encoded by [`crate::step_metadata_write::expectation_header`].
pub const HEADER: &str = "x-boss-while-packet-reads";

/// The machine's name for the refusal, which a caller recognises it by.
pub const CODE: &str = "packet_changed";

/// The refusal's words, for a person.
pub const ERROR: &str = "the packet no longer reads as this step write judged it — nothing was \
     written; read the packet again";

/// PURE: the refusal's body — one builder for the door and its mocks.
pub fn refusal_body(step_id: &str) -> Value {
    json!({ "error": ERROR, "code": CODE, "step_id": step_id })
}

/// PURE: is this 409 body the refusal [`refusal_body`] builds?
pub fn is_refusal(body: &Value) -> bool {
    body.get("code").and_then(Value::as_str) == Some(CODE)
}

/// PURE: the keys a [`HEADER`] carries. One that cannot be read is
/// refused, never dropped into the unjudged write it asked not to be, and
/// so is one that names no key, which would judge nothing.
pub fn from_header(raw: &[u8]) -> Result<Map<String, Value>, String> {
    let read = std::str::from_utf8(raw)
        .ok()
        .and_then(|text| serde_json::from_str::<Map<String, Value>>(text).ok());
    read.filter(|expect| !expect.is_empty()).ok_or_else(|| {
        format!(
            "{HEADER} must be a JSON object of the packet metadata keys this write judged, each \
             as it was read (null = absent)"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_header_that_judges_nothing_is_refused() {
        let expect = Map::from_iter([("mark".to_string(), json!("true — on"))]);
        let sent = crate::step_metadata_write::expectation_header(&expect);
        assert_eq!(from_header(sent.as_bytes()), Ok(expect));
        for raw in ["", "{}", "[]", "\"mark\"", "{\"mark\"", "null"] {
            assert!(from_header(raw.as_bytes()).is_err(), "{raw}");
        }
        assert!(from_header(&[0xff]).is_err());
    }

    #[test]
    fn the_refusal_is_recognised_by_its_code_alone() {
        assert!(is_refusal(&refusal_body("s")));
        assert!(!is_refusal(&json!({ "error": ERROR })));
        assert!(!is_refusal(&json!({ "code": "step_changed" })));
    }
}
