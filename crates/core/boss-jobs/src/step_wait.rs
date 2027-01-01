//! The existing structured STEP wait declaration, separate from the scalar JOB
//! waiting_on edge. Readers share its grammar; operational wait bounds stay with
//! the observer, never with the claims projection.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    Person,
    Packet,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    pub on: Target,
    pub id: String,
    pub since: DateTime<Utc>,
    pub why: String,
    /// The flag the wait is for, by id. Its answer ends the wait
    /// (backlog 0c41987b); a wait that names none ends by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flag: Option<String>,
}

impl Declaration {
    pub fn parse(value: &Value) -> Option<Self> {
        let wait: Self = serde_json::from_value(value.clone()).ok()?;
        (!wait.id.trim().is_empty() && !wait.why.trim().is_empty()).then_some(wait)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_may_name_its_flag_and_an_older_one_reads_as_it_was() {
        let old = serde_json::json!({"on": "person", "id": "emp-1",
            "since": "2026-12-28T10:00:00Z", "why": "a question"});
        let read = Declaration::parse(&old).unwrap();
        assert_eq!(read.flag, None);
        assert_eq!(serde_json::to_value(&read).unwrap(), old);
        let mut named = old;
        named["flag"] = "f-1".into();
        assert_eq!(
            Declaration::parse(&named).unwrap().flag.as_deref(),
            Some("f-1")
        );
    }
}
