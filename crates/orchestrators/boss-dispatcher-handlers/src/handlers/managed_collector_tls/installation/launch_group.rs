//! A launch group's protected CREATE journal (68e53553 S4; ported from the
//! saved ref feat/verify-managed-issuer-publication at 4409719770). The group's
//! intent is retained before anything is sent, each object's one POST is
//! reserved before it is sent, and the reply is kept whole before anyone reads
//! it. A reservation with no reply is UNKNOWN: it never becomes permission to
//! POST again. The owning driver must authenticate and qualify the intent;
//! this module does not authenticate IPC, and nothing calls it yet.
//!
//! The saved ref's `inputs` arrives in parts: its launch admission, the kept
//! record of it and the group's reservation are in launch_group/inputs.rs,
//! the look that finds it running in inputs/running.rs, its first running
//! record in inputs/records.rs and the file its reader opens in
//! inputs/run_file.rs, and what an ended group is published by in
//! inputs/publication.rs.
use super::super::observer::{NativeReply, Target};
use super::*;

#[path = "launch_group/inputs.rs"]
pub(super) mod inputs;

/// The most of a CREATE request this journal sends. A reply is kept with the
/// request that drew it, and the whole record must fit the protected store's
/// LIMIT, which already holds the largest reply a capture keeps (a body at
/// NATIVE_BODY_LIMIT and headers at NATIVE_HEADERS_LIMIT). A larger request
/// is refused before its object's one attempt is reserved, so a POST is never
/// sent whose reply the store would refuse to keep. A test pins the sum.
const CREATE_REQUEST_LIMIT: usize = 12 * 1024;

#[derive(Clone, Copy, Serialize, Deserialize)]
enum Object {
    Workspace,
    Job,
}
impl Object {
    /// The object a request creates, only when it is `run`'s own. The caller
    /// passes the run that owns the record, and the request's label must spell
    /// exactly that run: a label is never the source of the identity the
    /// journal starts, reserves and keeps the attempt under (review 55ad3a96
    /// F1, 68e53553).
    fn target(self, request: &Value, run: uuid::Uuid) -> Result<Target, Refused> {
        if run.is_nil() {
            return Err(Refused);
        }
        let run = run.to_string();
        if request["metadata"]["labels"]["boss.dev/agent-run"].as_str() != Some(run.as_str())
            || request["metadata"]["namespace"] != crate::launch_job::NAMESPACE
            || request["metadata"].get("uid").is_some()
            || request["metadata"].get("resourceVersion").is_some()
            || request["metadata"].get("deletionTimestamp").is_some()
            || request.get("status").is_some()
        {
            return Err(Refused);
        }
        let (version, kind, name, target) = match self {
            Self::Workspace => {
                let name = crate::launch_job::workspace_name(&run);
                (
                    "v1",
                    "PersistentVolumeClaim",
                    name.clone(),
                    Target::Workspace(name),
                )
            }
            Self::Job => {
                let name = crate::launch_job::name(&run);
                ("batch/v1", "Job", name.clone(), Target::ComputeJob(name))
            }
        };
        if request["apiVersion"] != version
            || request["kind"] != kind
            || request["metadata"]["name"] != name
        {
            return Err(Refused);
        }
        Ok(target)
    }
    fn name(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Job => "job",
        }
    }
    /// This object's request in a group's intent and what it creates, only
    /// when the journal could send it: `run`'s own object, within
    /// CREATE_REQUEST_LIMIT. Asked before a login is leased for the group and
    /// again before an attempt is reserved, so both hold it to one judgement.
    fn requested(self, intent: &Value, run: uuid::Uuid) -> Result<(Value, Target), Refused> {
        let request = intent["creates"][self.name()].clone();
        if !request.is_object()
            || serde_json::to_vec(&request).map_err(|_| Refused)?.len() > CREATE_REQUEST_LIMIT
        {
            return Err(Refused);
        }
        let target = self.target(&request, run)?;
        Ok((request, target))
    }
}

#[async_trait]
trait NativeCreate: Send + Sync {
    /// The production adapter must conserve the complete request/response and
    /// partial transport failure in these protected original bytes. `run` is
    /// the group's own, never the request's label.
    async fn create(
        &self,
        object: Object,
        run: uuid::Uuid,
        request: Value,
    ) -> Result<NativeOriginal, Refused>;
}

/// Whole private native evidence has no value-bearing Debug implementation.
/// NativeReply's bounded base64 body codec is reused directly, without another
/// byte-array encoding around the serialized native response.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeOriginal {
    #[serde(
        serialize_with = "super::super::observer::bytes_base64",
        deserialize_with = "super::super::observer::bytes_from_base64"
    )]
    request: Vec<u8>,
    reply: NativeReply,
}
impl NativeOriginal {
    /// Only a whole 201 whose body parses and names the exact object the
    /// journal asked for is a creation. Status and error alone are never
    /// trusted: a reply closed early can read 201 with no error (review
    /// ce0c9155 B3), so the body is parsed and matched field by field.
    fn created_object(
        &self,
        object: Object,
        run: uuid::Uuid,
        request: &Value,
    ) -> Result<Value, Refused> {
        let target = object.target(request, run)?;
        if self.request != serde_json::to_vec(request).map_err(|_| Refused)?
            || self.reply.target != target
            || self.reply.status != Some(201)
            || self.reply.error.is_some()
            || self.reply.body.len() > super::super::observer::NATIVE_BODY_LIMIT
            || !request["spec"].is_object()
        {
            return Err(Refused);
        }
        let created: Value = serde_json::from_slice(&self.reply.body).map_err(|_| Refused)?;
        for pointer in [
            "/apiVersion",
            "/kind",
            "/metadata/namespace",
            "/metadata/name",
            "/metadata/labels",
        ] {
            if created.pointer(pointer) != request.pointer(pointer) {
                return Err(Refused);
            }
        }
        let uid = uuid::Uuid::parse_str(field(&created, "/metadata/uid")?).map_err(|_| Refused)?;
        let version = field(&created, "/metadata/resourceVersion")?;
        if uid.is_nil()
            || version.chars().any(|c| c.is_control() || c.is_whitespace())
            || !created["metadata"]["deletionTimestamp"].is_null()
            || created["metadata"]
                .get("ownerReferences")
                .is_some_and(|owners| {
                    !owners.is_null() && !owners.as_array().is_some_and(Vec::is_empty)
                })
        {
            return Err(Refused);
        }
        match object {
            Object::Workspace => crate::launch_controller::workspace_identity(&created, request)
                .map_err(|_| Refused)?,
            Object::Job => {
                if crate::launch_binding::normalized_job_v1(&created).map_err(|_| Refused)?["spec"]
                    != request["spec"]
                {
                    return Err(Refused);
                }
            }
        }
        Ok(created)
    }
}

/// Deliberately private: no request body or metadata resolver can manufacture
/// a journal handle. The forthcoming owning driver must authenticate and
/// qualify its complete intent before invoking this internal persistence edge.
struct Group {
    store: Arc<FileBoundStore>,
    owner: ServingOwner,
    run: uuid::Uuid,
    original: Vec<u8>,
    authority: Arc<dyn boss_jobs::credentials::generation::GenerationAuthority>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OriginalIntent {
    schema: u32,
    installation: uuid::Uuid,
    generation: uuid::Uuid,
    original_sha256: String,
    custody_sha256: String,
    run: uuid::Uuid,
    nonce: uuid::Uuid,
    intent: Value,
}
impl OriginalIntent {
    /// `run`'s kept intent and its exact bytes, when it is this
    /// installation's. Which custody and generation it names is the caller's
    /// to judge. Blocking, under the operation lock.
    fn kept(
        root: &File,
        uid: u32,
        owner: &ServingOwner,
        run: uuid::Uuid,
    ) -> Result<(Vec<u8>, Self), Refused> {
        let bytes = read(root, &Group::file(run), uid, LIMIT)?;
        let original: Self = serde_json::from_slice(&bytes).map_err(|_| Refused)?;
        if original.schema != 2
            || original.installation != owner.original.installation
            || original.original_sha256 != owner.original.sha256()?
            || original.run != run
            || original.intent["run"] != run.to_string()
            || original.intent["nonce"] != original.nonce.to_string()
        {
            return Err(Refused);
        }
        Ok((bytes, original))
    }
}
#[derive(Serialize, Deserialize)]
enum Completion {
    Original(NativeOriginal),
    /// No fabricated native status or body. The prior attempt stays consumed.
    NativePortRefused,
}
impl Completion {
    /// Any refusal is the fixed Refused: serde's text can quote a value from
    /// a damaged record, so it never leaves here (review ce0c9155 B4).
    fn original(bytes: &[u8], request: &Value, target: &Target) -> Result<NativeOriginal, Refused> {
        match serde_json::from_slice(bytes).map_err(|_| Refused)? {
            Self::Original(original)
                if original.request == serde_json::to_vec(request).map_err(|_| Refused)?
                    && original.reply.target == *target =>
            {
                Ok(original)
            }
            Self::Original(_) => Err(Refused),
            Self::NativePortRefused => Err(Refused),
        }
    }
}

impl HttpPodReader {
    async fn create_at(
        &self,
        object: Object,
        run: uuid::Uuid,
        request: Value,
        base: &str,
    ) -> Result<NativeOriginal, Refused> {
        let target = object.target(&request, run)?;
        let path = target.create_path()?;
        // Copy the exact serialized outbound body. A reconstructed later GET
        // or caller-carried object never supplies these native creation bytes.
        let request = serde_json::to_vec(&request).map_err(|_| Refused)?;
        if request.len() > CREATE_REQUEST_LIMIT {
            return Err(Refused);
        }
        let response = self
            .client
            .post(format!("{base}{path}"))
            .header("Content-Type", "application/json")
            .bearer_auth(&self.token)
            .body(request.clone())
            .send()
            .await;
        let reply = Self::capture_reply(target, response).await;
        Ok(NativeOriginal { request, reply })
    }
}

#[async_trait]
impl NativeCreate for HttpPodReader {
    async fn create(
        &self,
        object: Object,
        run: uuid::Uuid,
        request: Value,
    ) -> Result<NativeOriginal, Refused> {
        use tracing::instrument::WithSubscriber;
        self.create_at(object, run, request, "https://kubernetes.default.svc")
            .with_subscriber(tracing::subscriber::NoSubscriber::default())
            .await
    }
}
/// A group whose whole intent is judged and measured, with nothing written:
/// what `keep` writes is exactly what was judged. It is not a journal handle.
struct Plan(Group);
impl Plan {
    /// Keep the intent, then register it with its generation. It takes the
    /// group's name whole or not at all, so a write that stopped part way
    /// leaves a part only under a staging name nothing reads. A refusal says
    /// neither act happened nor that it did not: `Group::resume` registers a
    /// kept intent again, and nothing has been sent either way. An intent
    /// already kept is accepted only when it is these exact bytes.
    async fn keep(self) -> Result<Group, Refused> {
        let Self(group) = self;
        let (run, saved, custody) = (group.run, group.original.clone(), group.owner.clone());
        group
            .store
            .filesystem(move |root, uid| {
                let _operation = custody::operation_lock(root, uid)?;
                custody::owner_at(root, uid, &custody)?;
                custody::resolve(root, uid, &custody.custody)?;
                let name = Group::file(run);
                match open(root, &name, OFlags::RDONLY) {
                    Err(error) if error == rustix::io::Errno::NOENT => {
                        let staging =
                            format!("launch-group-{run}-{}.staging", uuid::Uuid::new_v4());
                        inputs::publish_new(root, &staging, &name, &saved, uid).map_err(|_| Refused)
                    }
                    // `retain` writes nothing over a name that is there: it
                    // compares and syncs it.
                    _ => retain(root, &name, &saved, uid).map(|_| ()),
                }
            })
            .await?;
        group
            .authority
            .register_compute_group(
                run,
                serde_json::from_slice(&group.original).map_err(|_| Refused)?,
            )
            .await
            .map_err(|_| Refused)?;
        Ok(group)
    }
}
impl Group {
    /// The one name a run's intent is kept under: a run has one group.
    fn file(run: uuid::Uuid) -> String {
        format!("launch-group-{run}.json")
    }
    async fn perform(
        self: Arc<Self>,
        object: Object,
        native: Arc<dyn NativeCreate>,
    ) -> Result<NativeOriginal, Refused> {
        use tracing::instrument::WithSubscriber;
        tokio::spawn(
            async move {
                let original: OriginalIntent =
                    serde_json::from_slice(&self.original).map_err(|_| Refused)?;
                // The group's own run, not the request's label, names the
                // object: a request for another run is refused here, before
                // the durable start and the attempt reservation that would
                // record it under this group (review 55ad3a96 F1).
                let (request, target) = object.requested(&original.intent, self.run)?;
                // This actual owner outlives the HTTP waiter, native callback and
                // all blocking retention work. Dropping a JoinHandle cannot abort it.
                if self.reserve_attempt(object).await.is_err() {
                    return Completion::original(
                        &self.response(object).await?.ok_or(Refused)?,
                        &request,
                        &target,
                    );
                }
                let completion = match native.create(object, self.run, request.clone()).await {
                    Ok(original) => Completion::Original(original),
                    Err(_) => Completion::NativePortRefused,
                };
                let bytes = serde_json::to_vec(&completion).map_err(|_| Refused)?;
                self.retain_response(object, &bytes).await?;
                Completion::original(&bytes, &request, &target)
            }
            .with_subscriber(tracing::subscriber::NoSubscriber::default()),
        )
        .await
        .map_err(|_| Refused)?
    }
    #[cfg(test)]
    async fn reserve(
        store: Arc<FileBoundStore>,
        owner: ServingOwner,
        run: uuid::Uuid,
        nonce: uuid::Uuid,
        intent: Value,
        authority: Arc<dyn boss_jobs::credentials::generation::GenerationAuthority>,
    ) -> Result<Self, Refused> {
        Self::plan(store, owner, run, nonce, intent, authority)
            .await?
            .keep()
            .await
    }
    /// Judge one group's intent whole and write nothing. The generation must
    /// be this installation's, reserved by the custody that serves it now,
    /// and the intent must fit the store it will be kept in.
    async fn plan(
        store: Arc<FileBoundStore>,
        owner: ServingOwner,
        run: uuid::Uuid,
        nonce: uuid::Uuid,
        intent: Value,
        authority: Arc<dyn boss_jobs::credentials::generation::GenerationAuthority>,
    ) -> Result<Plan, Refused> {
        if run.is_nil()
            || nonce.is_nil()
            || !intent.is_object()
            || intent["run"] != run.to_string()
            || intent["nonce"] != nonce.to_string()
        {
            return Err(Refused);
        }
        let incarnation = store.owner_incarnation(&owner).await?;
        if authority.installation() != owner.original.installation
            || authority.generation().is_nil()
            || store.generation_producer(authority.generation()).await? != incarnation
        {
            return Err(Refused);
        }
        let original = serde_json::to_vec(&OriginalIntent {
            schema: 2,
            installation: owner.original.installation,
            generation: authority.generation(),
            original_sha256: owner.original.sha256()?,
            custody_sha256: owner.custody.clone(),
            run,
            nonce,
            intent,
        })
        .map_err(|_| Refused)?;
        if original.len() as u64 > LIMIT {
            return Err(Refused);
        }
        Ok(Plan(Self {
            store,
            owner,
            run,
            original,
            authority,
        }))
    }

    /// Reopen the actual immutable journal under its current installation
    /// custody. No caller supplies reconstructed intent, a new nonce or an
    /// assertion that an uncertain native attempt did not happen.
    async fn resume(
        store: Arc<FileBoundStore>,
        owner: ServingOwner,
        run: uuid::Uuid,
        nonce: uuid::Uuid,
        authority: Arc<dyn boss_jobs::credentials::generation::GenerationAuthority>,
    ) -> Result<Self, Refused> {
        if run.is_nil() || nonce.is_nil() {
            return Err(Refused);
        }
        let incarnation = store.owner_incarnation(&owner).await?;
        let generation = authority.generation();
        if authority.installation() != owner.original.installation
            || generation.is_nil()
            || store.generation_producer(generation).await? != incarnation
        {
            return Err(Refused);
        }
        let custody = owner.clone();
        let original = store
            .filesystem(move |root, uid| {
                let _operation = custody::operation_lock(root, uid)?;
                custody::owner_at(root, uid, &custody)?;
                custody::resolve(root, uid, &custody.custody)?;
                let (bytes, original) = OriginalIntent::kept(root, uid, &custody, run)?;
                if original.generation != generation
                    || original.custody_sha256 != custody.custody
                    || original.nonce != nonce
                {
                    return Err(Refused);
                }
                Ok(bytes)
            })
            .await?;
        // Resume the same durable registration, including a crash between the
        // original write and registration. Existing different intent refuses.
        authority
            .register_compute_group(run, serde_json::from_slice(&original).map_err(|_| Refused)?)
            .await
            .map_err(|_| Refused)?;
        Ok(Self {
            store,
            owner,
            run,
            original,
            authority,
        })
    }

    /// A reservation is never retried, even when the exact reservation bytes
    /// already exist. Only this successful new write permits the native POST.
    async fn reserve_attempt(&self, object: Object) -> Result<(), Refused> {
        let run = self.run;
        let original = self.original.clone();
        let custody = self.owner.clone();
        // This durable start can replay, but only a NEW per-object journal
        // reservation below authorizes a native POST.
        self.authority
            .start_compute_group(run)
            .await
            .map_err(|_| Refused)?;
        self.store
            .filesystem(move |root, uid| {
                let _operation = custody::operation_lock(root, uid)?;
                custody::owner_at(root, uid, &custody)?;
                custody::resolve(root, uid, &custody.custody)?;
                if read(root, &Self::file(run), uid, LIMIT)? != original {
                    return Err(Refused);
                }
                if !retain(
                    root,
                    &format!("launch-group-{run}-{}-attempt.json", object.name()),
                    &original,
                    uid,
                )? {
                    return Err(Refused);
                }
                Ok(())
            })
            .await
    }

    async fn retain_response(&self, object: Object, bytes: &[u8]) -> Result<(), Refused> {
        let run = self.run;
        let original = self.original.clone();
        let custody = self.owner.clone();
        let bytes = bytes.to_vec();
        self.store
            .filesystem(move |root, uid| {
                let _operation = custody::operation_lock(root, uid)?;
                custody::owner_at(root, uid, &custody)?;
                custody::resolve(root, uid, &custody.custody)?;
                if read(
                    root,
                    &format!("launch-group-{run}-{}-attempt.json", object.name()),
                    uid,
                    LIMIT,
                )? != original
                {
                    return Err(Refused);
                }
                retain(
                    root,
                    &format!("launch-group-{run}-{}-response.private", object.name()),
                    &bytes,
                    uid,
                )?;
                Ok(())
            })
            .await
    }

    async fn response(&self, object: Object) -> Result<Option<Vec<u8>>, Refused> {
        let run = self.run;
        let original = self.original.clone();
        let custody = self.owner.clone();
        self.store
            .filesystem(move |root, uid| {
                custody::owner_at(root, uid, &custody)?;
                custody::resolve(root, uid, &custody.custody)?;
                if read(
                    root,
                    &format!("launch-group-{run}-{}-attempt.json", object.name()),
                    uid,
                    LIMIT,
                )? != original
                {
                    return Err(Refused);
                }
                let name = format!("launch-group-{run}-{}-response.private", object.name());
                match open(root, &name, OFlags::RDONLY) {
                    Err(error) if error == rustix::io::Errno::NOENT => Ok(None),
                    Err(_) => Err(Refused),
                    Ok(_) => Ok(Some(read(root, &name, uid, LIMIT)?)),
                }
            })
            .await
    }
}

#[cfg(test)]
#[path = "launch_group/tests.rs"]
mod tests;
