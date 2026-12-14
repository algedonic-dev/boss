# Cluster manifests — BOSS on the dev cluster (namespace `boss`)

The Kubernetes manifests that configure the cluster BOSS — the
system of record. This directory is the single source of truth for
cluster config, and it converges the same way code does:

**The rule**

- Cluster config changes land as cars through the train, like any
  other change. Edit a manifest here, ship it, done.
- On every converge, the runner on the forge host
  (`infra/forge/cluster-deploy-runner.sh`) runs
  `kubectl apply -f` on this directory from the freshly fetched
  tree — idempotently, before rolling the image, so the tag it just
  built supersedes the placeholder tag committed in `boss.yaml`.
- **Hand-applied changes are drift.** They survive only until the
  next converge, and the next converge is at most ten minutes after
  the next merge to forge main. If it matters, it goes through the
  train.
- **The apply is additive — there is no `--prune`.** Deleting a file
  here removes the *declaration* and leaves the *object* running.
  Removing it is a named human step (`kubectl -n <ns> delete
  <kind> <name>`), and
  `infra/lint/a-deleted-manifest-leaves-no-object.sh` is what makes
  sure you are told: the converge runs it after the apply, it names
  every object the tree deleted that is still live and every live
  object in `boss`/`boss-dev` that no manifest declares, and its
  header carries the argument for why `--prune` is refused rather
  than configured. So: a deletion lands as a car like any other
  change, and the converge hands whoever reads it the one command to
  finish the job.
- **Secrets never live here.** Every manifest references its
  secrets by name only (`boss-secrets`, `boss-oidc`, `resend`,
  `boss-gcs-offsite`, `forgejo-registry`,
  `cloudflare-tunnel-credentials`); the Secret objects
  themselves are created out-of-band and stay out-of-tree.
- **One namespace admits a node capability, and it holds one
  workload.** Every namespace here enforces PodSecurity `baseline`
  except the node-maintenance one (backlog 17f6170c), labelled
  `privileged` for a daily `fstrim` of the build node's two
  filesystems. `privileged` admits anything, so the bound is not the
  label. **It is at admission**: `boss-node-maintenance-admission.yaml`
  declares the namespace, its label, and a ValidatingAdmissionPolicy
  (Deny) that admits into it only the trim CronJob, a Job and a Pod
  whose pod spec is exactly the trim pod, and the deny-all
  NetworkPolicy — whoever sends the object and however a file spells
  it (backlog 8eac4893, landed first, on train #987). The workload
  itself is `boss-node-maintenance.yaml`, which declares no Namespace,
  so the converge always writes the policy before the CronJob.
  `the_node_maintenance_namespace_is_bounded_at_admission.rs` evaluates
  the policy against that file's CronJob; the two change together or
  the gate is red. Beside it, a line-based net:
  `the_privileged_namespace_holds_one_workload.rs` holds every
  non-comment line of the workload file — two documents and the inline
  script — and the Namespace document to its own copy, and refuses the
  namespace's name, `hostPath`, `privileged`, a host namespace or
  `SYS_ADMIN` as text on a line of every other yaml under `infra/`
  (the admission file excepted, by name), together with the spellings
  found so far that hide such a word from a line (a line break that is
  not LF, a tag, a backslash-continued or unclosed quoted scalar, an
  explicit key, a flow collection open across lines). That net is a
  line-based reading of YAML plus review, not a YAML reader, which is
  why it is not the bound. That pod's image and script are root on
  w-1: CAP_SYS_ADMIN lets hostile code in either remount its mounts or
  reach the host, and nothing in the pod's settings bounds that. The
  controls are the digest, the pinned script and review of any change
  to either; the narrower seccomp profile is owed (item fb2f849f). A
  second thing that needs the node is its own car and its own review,
  never a line added there.

**One source, rendered per instance.** This directory is written for
ONE instance — prod, namespace `boss` — and every instance in
`infra/cluster/instances.toml` (today: prod and the playground,
namespace `boss-playground`, brewery tenant, sim on) is this directory
rendered by `infra/cluster/render-instance.sh` with its namespace,
tenant directory (`BOSS_TENANT_DIR` — a directory the image ships, or
`/opt/boss/tenant` where the converge delivers a `tenant_repo` instance's
tenant as the generated `boss-tenant` ConfigMap; backlog f4f5c387),
`BOSS_SIM_ENABLED` and public hostname (`BOSS_PUBLIC_URL`) substituted,
plus the `.boss.svc.cluster.local` names and the LoadBalancer IP pins
(commented out: only prod's copy may hold an address). The converge
renders and applies every instance on every train (design ffc83387,
David 2026-09-16); prod's render is byte-identical to these files, and
a test holds it so. Which manifests are per-instance and which exist
once for the pipeline is `infra/cluster/instance-manifests.txt`, with
the reason on each line — a new file here must be classified there, or
the render refuses by name. Secrets are still per namespace and still
out of tree — and PROVISIONING MINTS an instance's own (backlog
dc1bc724, David 2026-09-16: no hand work unless absolutely required):
on the converge that finds one absent, the runner creates the
instance's Namespace and then mints the internal ones (`boss-secrets`,
`boss-session-key` — random values nobody needs to know), copies the
shared ones (`forgejo-registry`, `resend`) from the instance named as
`shares_with` in `instances.toml`, and creates `boss-oidc` with an
empty `client-secret` so the gateway boots guest-only until the Kanidm
client is registered. Values ride kubectl's stdin, never a journal;
the packet records names as `instance_secrets_minted`. Anything else
the manifests reference is still a person's, and the instance is
skipped by name until it exists (`infra/forge/cluster-deploy-lib.sh`,
`provision_instance_secrets`). Today nothing is: `boss-tls`, the
lego-issued certificate the Caddy front mounted, was the one, and it
kept the playground skipped on every converge (`instances_skipped:
boss-playground (secrets absent: boss-tls)`, measured 2026-09-17) until
Let's Encrypt left the cluster with backlog 21c17ebc — see "What's
deliberately not here". After that a fresh instance comes up on its
first converge and needs only its Kanidm client secret to leave
guest-only.

**The deposit's deployment inputs stay with its deployment.** The
break-glass deposit manifest is a generic template. Before image
staging or any apply, the existing cluster-operator read adapter reads
only ConfigMap `break-glass-deposit-known-hosts` and CronJob
`boss-break-glass-deposit` in the source namespace. On the first pass,
the CronJob's two literal inputs become `api_server` and `target`
beside the ConfigMap's unchanged `known_hosts`; later passes require
the CronJob's exact references to those keys. There is no public
endpoint, account or host-key default, network key scan, Secret read,
new RBAC or receiver authorization. A fresh deployment must supply its
own complete configuration; missing or ambiguous reads abort before
apply. The converge sends explicit JSON-patch tests of each read UID and
resourceVersion; ordinary client-side apply cannot promise those tests.
The returned nondeleting identity must match, and confirmation compares
the complete reviewed CronJob spec and every source-owned label. Only
named Kubernetes defaults for omitted fields are accepted; an unknown
admission mutation stops convergence with an unconfirmed receipt.
Only the first pass writes the ConfigMap data, and an interrupted
migration retries only if its data and the old CronJob literals still
agree exactly. The CronJob receives the reviewed, image-pinned source
spec through its own conditional patch. Both documents are then removed
from ordinary apply. A conflict stops with a retained, resumable phase;
the two writes are not a transaction across two Kubernetes objects.
The existing converge record retains `deposit_config` as a typed
object: migration/replay mode, exact nonsecret data, read identities
and complete-input/render hashes. The source template alone must
never be applied as an initialized deployment. Runtime Secret names,
nonroot memory scratch, strict host checking, fixed forced receiver
and admission probes retain their existing contracts (877ad378).

**The tunnel's credentials — one Secret, created empty by the converge,
filled by the broker.** The connector (`cloudflared.yaml`; backlog
5a2bb0ce, design 4c565f8c) mounts cloudflared's `credentials.json` from
a Secret it names and never carries. No hand mints it (backlog
51c98681, David 2026-09-16: no hand work unless absolutely required):

- **The object.** A Secret the credential broker fills is declared by
  its rule under `infra/dispatcher/rules/` (`secret_namespace` /
  `secret_name` on a `credential.rotate.*` handler — the args the
  broker itself PATCHes). The converge reads those declarations and
  creates each absent Secret EMPTY, never a value, never touching one
  that exists (`infra/forge/cluster-deploy-lib.sh`
  `ensure_declared_secrets`); the converge packet records
  `secrets_declared: created … | present …`. The broker is deliberately
  not granted `create` (`boss-credential-broker.yaml`: it cannot be
  name-scoped), which is why the converge, which holds the admin
  credential, does this half.
- **The value.** A rotate-a-credential packet opened on
  `cloudflare-tunnel-credentials` fires the
  `broker-rotates-the-cloudflare-tunnel` rule (04e5f833): a new tunnel
  is minted, its file PATCHed into the Secret, the connector
  rollout-restarted.

Until the object exists the connector's pods wait in
`ContainerCreating` (the volume is deliberately not `optional`) and
every converge packet records
`cloudflared: skipped (secret absent: cloudflare-tunnel-credentials)`;
between the create and the first rotation the pods start without a
file and the packet records `not-ready` — the designed order. Neither
holds the converge: the connector is not what a train delivers.
(`connector_status` derives the Secret's name from the rendered
manifest exactly as the instance secret gate does.) Once filled, the
field flips to `connected` — the readinessProbe is cloudflared's own
`/ready`, which answers 200 only with a live edge connection — or stays
`not-ready`, which is then a fault to read from the pods. The
credential is a registry row (`boss credential list`: id
`cloudflare-tunnel-credentials`, consumer `cloudflared`).

**Code, config and schema all converge from the tree, every deploy**

Config converges here, code converges in the image — and the database
schema converges the same way. The `boss-init` initContainer runs
`infra/postgres/migrate.sh` in manifest order on *every* pod start,
against a fresh database and an existing one alike; the runner applies
only manifest entries missing from `schema_migrations`, prints each file
it applied plus an `applied N, already recorded M, of K manifest
entries` summary, and fails the container — and so the rollout — if any
migration errors. It used to skip a database that already had a schema,
which is how four migrations (112, 113, 114, 116) accumulated unapplied
on 2026-08-13 while the image and the manifests rolled forward: the
station registry shipped, the deploy reported success, and
`GET /api/stations` answered 500 `relation "stations" does not exist`.
**Hand-applied schema is drift**, exactly like a hand-applied manifest —
it stabilises the box for an hour and hides the fact that the tree and
the cluster disagree. A schema change is a new file appended to
`infra/postgres/schema/`, shipped through the train, never
an edit to a file that has already been applied (the runner refuses
those by name).

**What's here**

| file | what it is |
|---|---|
| `boss.yaml` | The single-pod BOSS topology: namespace, Postgres, NATS, the boss deployment, gateway Service on LB 10.20.0.30 |
| `boss-jobs-internal.yaml` | Machine door for the SoR jobs API — LB 10.20.0.34:7900 for the conductor and operator tooling |
| `cloudflared.yaml` | The Cloudflare Tunnel connector (2 replicas, namespace `boss`): every public hostname's way in, plain HTTP to each instance's gateway Service; TLS is the edge's |
| `cloudflared-config.yaml` | Its config — GENERATED by `infra/cluster/render-tunnel-config.sh` from `infra/cluster/instances.toml` (one ingress rule per instance, then the 404 catch-all); a test holds the file equal to the render |
| `boss-backup.yaml` | Nightly pg_dump CronJob, two dumps kept on the PVC — the verified one and tonight's (three from estate alarm 3be7e44e, 2026-10-09, until design 4432148f measured each at 24 GiB, 2026-12-07; 14 days before that), offsite upload to the GCS bucket (the only offsite copy since 2026-10-01, backlog 4bf7bdd1) |
| `boss-dev.yaml` | Namespace `boss-dev`: a development pod on cluster hardware, with its own Postgres sidecar and a single-replica workspace volume |
| `boss-dev-standby.yaml` | The standby shell (design 0491591b): a small pod beside the dev pod, never on its node, with sshd, kubectl and boss-api and no volume, for when the dev pod cannot schedule; its login banner prints why the dev pod is not serving |

`boss-dev.yaml` is the one file here that does not configure the
system of record. It is in this directory because it converges the
same way and by the same runner, and splitting it out would mean a
second convergence path to keep honest. Note that it declares its own
namespace: the dev pod is deliberately NOT in `boss`, so a shell in it
does not reach production secrets and services by default. Its Postgres
sidecar is the load-bearing part — `boss_testing::TestDb` defaults to
`127.0.0.1`, which in that pod can only be the sidecar, so the
"port-forward turned my test suite on production" incident of
2026-08-14 is removed by construction rather than by discipline.

**Pod security — a workload declares the uid it runs as**

A manifest here states its uid rather than inheriting it from its
image. The gate never builds or applies this directory, so a green
pre-flight says nothing about it; the thing that holds the invariant is
`infra/lint/a-workload-declares-the-user-it-runs-as.sh`, which also
carries the exemption list and the reason for each entry. That lint is
the authority — this paragraph deliberately does not repeat the list
(CLAUDE.md §9a).

Why it is the *declaration* that matters and not the behaviour: most
workloads here run the BOSS image, which is already uid 1500, so
declaring it changes nothing at runtime. But the pod-security cliff is
cluster-wide rather than per-namespace — `boss.yaml` enforces the
baseline profile on the `boss` namespace only, `boss-dev` declares no
labels at all, and `restricted:latest` is the Talos machine-config
default, outside this repo. A workload that states `runAsNonRoot` +
`runAsUser` survives that default being tightened; one that inherits
its uid from an image is admitted or refused on a property no file in
this tree records.

**Measure the uid, never infer it from the image name.** The two halves
are separate answers: `fsGroup` is what makes a *volume* writable, and
`runAsUser` is who the process is — a manifest can carry one and still
be missing the other, as `boss.yaml` and `boss-conductor.yaml` both
were. For a running pod, read it from the live cluster; for a CronJob
that is not running, read what the image actually does (the BOSS image
ends on `USER boss` over `useradd --uid 1500` in
`infra/oss-quickstart/Dockerfile`, the Dockerfile
`infra/forge/cluster-deploy-runner.sh` builds these tags from). Where
the uid a workload's *data or credentials* require has not been
established — Postgres, NATS, cloud-sdk, and the backup
pod whose GCS key is read as root (as its retired ship-key was) — guessing
breaks the service rather than one check. That is an exemption with a
reason and its own car, not a declaration.

**What's deliberately not here**

- **Let's Encrypt, lego, a Caddy TLS front, a `boss-tls` Secret, a
  Cloudflare API token** — gone since 2026-09-17 (backlog 21c17ebc;
  design 4c565f8c, decided by David 2026-09-16). From 2026-08-12 the
  cluster minted its own certificate: `boss-tls.yaml` ran two one-shot
  Jobs in `cert-manager` (a grey-cloud A record `boss.algedonic.dev ->
  10.20.0.33` and a lego DNS-01 issue, both with an in-cluster
  Cloudflare token), and `boss-tls-front.yaml` was a Caddy Deployment
  on LB 10.20.0.33 terminating that hostname with the `boss-tls`
  Secret the Job published. The tunnel made every piece dead weight:
  both public hostnames are proxied CNAMEs behind Cloudflare Access
  (`infra/cluster/dns/algedonic.dev.toml`; measured 2026-09-17, zone
  observation f0f2767f: 3 match), the edge holds the certificate, and
  the connector proxies each hostname to
  `http://boss-gateway.<ns>.svc.cluster.local:80` — the front was never
  in that path. What it still cost was the playground: the front's
  `boss-tls` mount was a required Secret nothing mints, so the
  converge skipped `boss-playground` every train. The objects the
  deleted files declared (`Deployment`, `Service` and `ConfigMap
  boss-caddy-config` in `boss`; the two completed Jobs in
  `cert-manager`) are named by `a-deleted-manifest-leaves-no-object`
  on the next converge, and their deletion is the named step it
  prints; the out-of-tree `boss-tls` and `cloudflare-api-token`
  Secrets and lego's `lego-data` PVC are a person's to remove.

- Talos machine configs, kubeconfig, talosconfig — they embed
  cluster PKI and credentials; they stay in the operator's
  out-of-tree home (`~/talos-homelab/v2/`).

  **But the addresses are not secret, and their absence cost two
  hours on 2026-08-13.** When the jobs door went dark, nothing in
  this repo could answer "where is the cluster?" — so the question
  was answered from `~/talos-homelab/`, which holds TWO generations
  with nothing marking which is live. The v1 configs (`192.168.1.x`)
  were read as current, the nodes appeared dead, and a healthy
  cluster was power-cycled while the actual fault — a crash-looping
  init container — sat unexamined. The inventory below is the fix:
  the facts you need at 2am, none of which are credentials.

### Node inventory — the live cluster (v2)

Verified against the running cluster 2026-08-13 (`kubectl get nodes`,
`talosctl etcd members`), not copied from a config file.

| node | address | role |
|---|---|---|
| cp-1 | `10.20.0.11` | control plane, etcd member |
| cp-2 | `10.20.0.12` | control plane, etcd member |
| cp-3 | `10.20.0.13` | control plane, etcd member |
| — | `10.20.0.10` | control-plane VIP (shared, not a machine) |

There are **three** machines, not four or five: `10.20.0.10` is a
virtual IP. Workloads run on the control-plane nodes; there is no
separate worker in the cluster today.

Reaching them, with the v2 credentials and an explicit endpoint —
`talosctl` takes its endpoint from the config context, so a stale
`talosconfig` will dial the old addresses no matter what `-n` says:

```
talosctl --talosconfig ~/talos-homelab/v2/talosconfig -e 10.20.0.11 -n 10.20.0.11 version
KUBECONFIG=~/talos-homelab/v2/kubeconfig kubectl get nodes -o wide
```

`~/talos-homelab/*.yaml` (no `v2/`) is the **retired v1 generation**
on `192.168.1.x`. It is not the cluster. If you are reading addresses
out of `final-cp-*.yaml` at the top level, you are reading the wrong
cluster — that is exactly the trap that was fallen into.

Talos has no SSH. There is no shell on these machines; `talosctl`
over gRPC on `:50000` is the only interface, so "can we ssh in" is
always no, healthy or not.
- Non-BOSS cluster infrastructure (Kanidm, cert-manager installs,
  Longhorn, Cilium/MetalLB pools, the `cert-manager` namespace and the
  lego/Origin CA issuers in it) — owned by the cluster, not by BOSS.
- `step-plugins.yaml` — a generated ConfigMap (72KB of JS built
  from `infra/step-plugins/*.js` via the `kubectl create configmap`
  command documented in its header). The sources are already in
  tree; committing the derived artifact would be a second copy that
  drifts (CLAUDE.md §9a).
