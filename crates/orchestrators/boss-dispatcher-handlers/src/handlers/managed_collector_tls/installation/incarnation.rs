//! The exact container an installation was bound to, or a candidate to follow
//! it. A candidate carries no authority: only a separately committed custody
//! chain can select one for serving, and that chain is not ported yet.
use super::{Original, Refused, field, pod_identity};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Incarnation {
    pod: Value,
    container: String,
    restart_count: u64,
}
impl Incarnation {
    pub(crate) fn pod(&self) -> &Value {
        &self.pod
    }
    pub(crate) fn from_root(original: &Original) -> Result<Self, Refused> {
        original.uid()?;
        Ok(Self {
            pod: original.pod.clone(),
            container: original.container.clone(),
            restart_count: 0,
        })
    }
    fn status<'a>(&self, pod: &'a Value) -> Result<&'a Value, Refused> {
        let statuses = pod
            .pointer("/status/containerStatuses")
            .and_then(Value::as_array)
            .ok_or(Refused)?;
        let selected = statuses
            .iter()
            .filter(|status| status["name"].as_str() == Some(&self.container))
            .collect::<Vec<_>>();
        let [status] = selected.as_slice() else {
            return Err(Refused);
        };
        Ok(status)
    }
    pub(crate) fn identity(&self) -> Result<Value, Refused> {
        self.observed_identity(&self.pod)
    }
    pub(crate) fn observed_identity(&self, pod: &Value) -> Result<Value, Refused> {
        if self.status(pod)?["restartCount"].as_u64() != Some(self.restart_count) {
            return Err(Refused);
        }
        let mut normalized = pod.clone();
        let statuses = normalized
            .pointer_mut("/status/containerStatuses")
            .and_then(Value::as_array_mut)
            .ok_or(Refused)?;
        let status = statuses
            .iter_mut()
            .find(|status| status["name"].as_str() == Some(&self.container))
            .ok_or(Refused)?;
        status["restartCount"] = Value::from(0);
        pod_identity(&normalized, &self.container)
    }
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "68e53553 S4: the custody handoff judges its candidate with this, and is ported with the mutation journal"
        )
    )]
    pub(crate) fn successor(&self, pod: Value) -> Result<Self, Refused> {
        self.identity()?;
        let same_pod = field(&self.pod, "/metadata/uid")? == field(&pod, "/metadata/uid")?;
        let restart_count = if same_pod {
            self.restart_count.checked_add(1).ok_or(Refused)?
        } else {
            0
        };
        let candidate = Self {
            pod,
            container: self.container.clone(),
            restart_count,
        };
        candidate.identity()?;
        if same_pod {
            let previous = self.status(&self.pod)?;
            let next = candidate.status(&candidate.pod)?;
            let terminated = next.pointer("/lastState/terminated").ok_or(Refused)?;
            if field(&self.pod, "/metadata/name")? != field(&candidate.pod, "/metadata/name")?
                || self.pod.get("spec") != candidate.pod.get("spec")
                || field(terminated, "/containerID")? != field(previous, "/containerID")?
                || field(next, "/containerID")? == field(previous, "/containerID")?
                || field(terminated, "/startedAt")? != field(previous, "/state/running/startedAt")?
                || terminated["exitCode"].as_i64().is_none()
            {
                return Err(Refused);
            }
            let time = |value: &Value,
                        path: &str|
             -> Result<chrono::DateTime<chrono::FixedOffset>, Refused> {
                chrono::DateTime::parse_from_rfc3339(field(value, path)?).map_err(|_| Refused)
            };
            let started = time(previous, "/state/running/startedAt")?;
            let ended = time(terminated, "/finishedAt")?;
            let next_started = time(next, "/state/running/startedAt")?;
            if ended < started || next_started < ended {
                return Err(Refused);
            }
        }
        // A different Pod still requires independent original-name absence;
        // this identity candidate grants neither custody nor body admission.
        Ok(candidate)
    }
}
