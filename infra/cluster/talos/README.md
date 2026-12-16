# infra/cluster/talos — the machine-config entries the pipeline depends on

`patches/<node>.yaml` is the **declaration** of every non-secret Talos
machine-config entry a BOSS node carries that the pipeline relies on.
`check-declared.sh` reads a node's LIVE config against it. Nothing here
holds a credential, and nothing here runs `talosctl` — the forge's
`node-converge` verb applies a declaration (below).

## Why this directory exists

CLAUDE.md's rule: *an imperative cluster change has an expiry*, and
substrate the pipeline relies on is declared where the pipeline can
read it. Until 2026-09-15 (backlog `08430090`) the entries below lived
only in `~/talos-homelab/v2` on a laptop, applied by hand with
`talosctl patch machineconfig`:

- **w-1** — `machine.files` creating `/var/local/gate-seed` and
  `machine.kubelet.extraMounts` binding it into the kubelet's mount
  namespace. The gate's warm seed is a `local` PersistentVolume on that
  directory (`infra/cluster/manifests/gate-seed-local.yaml`); without
  the bind a pod mounting it sat nine hours at ContainerCreating
  (`d42d4967`). A rebuilt or re-imaged w-1 without these entries hangs
  every gate, and nothing would have said why. (The gate left that
  seed for the gate volume below on 2026-09-30, and the PV was retired
  on 2026-10-10, `1f13b894`; the directory stays as the daily trim
  pod's handle on EPHEMERAL.)
- **w-1, since 2026-09-30** — a second document, a `UserVolumeConfig`
  named `gate`: w-1's second NVMe as one xfs volume Talos mounts at
  `/var/mnt/gate`, chosen by the selector `!system_disk &&
  disk.transport == "nvme" && disk.size > 500u * GB && disk.model !=
  "KINGSTON SNV3S1000G"` and never by a serial or device name (the
  model term, since 2026-11-07, keeps the Kingston out so a volume
  provisioned anew lands on a Micron; design 121f44a1). ALL the gate's disk I/O moves there — seed and
  workspaces on one filesystem, because a reflink cannot cross two
  (backlog `52ea56ac`, design `8457c07b`). Declared before it was
  applied: the check reads it `ABSENT` until David applies it. There is
  deliberately NO `extraMounts` entry for `/var/mnt/gate`: the kubelet
  MkdirAll's every extraMounts source when it starts, which would put
  the path on EPHEMERAL whenever the volume is absent and send the gate
  to the install disk silently (review `a79746c6`). Talos already binds
  `/var/mnt` into the kubelet as `rbind, rslave, ro` — read-only at the
  top, so a proof that fails with EROFS or a chown error points there
  (review `635317c5`); the proof pod decides whether that is enough. A
  missing disk is made loud by the gate runner, not by this
  declaration: `infra/gate-runner/run.sh` refuses to run off the gate
  disk.
- **cp-1, cp-2, cp-3** — `machine.kubelet.extraConfig` image-GC
  thresholds, one of the levers behind the 2026-09-11 outage of the
  system of record (design `16115a17`).
- **w-2, since 2026-10-09** — the same image-GC pair, 50/40
  (backlog `666e0570`). Declared to be APPLIED, not as found: w-2
  had no declaration, and its disk filled with old boss-ci images to
  Longhorn's 25% floor while the kubelet's default 85% line had never
  fired. The forge mirror is live there and left undeclared on purpose
  (it reads `UNDECLARED`): a patch carrying a live entry is refused
  unless it is idempotent, and whether Talos appends mirror endpoints is
  unmeasured. The file's own header has the measurement.
- **w-1, since 2026-10-19** — the same image-GC pair, 50/40, for the
  same reason at nine times the size (backlog `67e98635`): 231.2 GiB
  available of 928.9 against Longhorn's 25% floor of 232.2, imagefs
  535.2 GiB, so every dev-build worker volume provisioned and never got
  a replica. Declared to be applied; its other entries are live, so it
  reaches the node as a NARROWED patch (below).
- **w-1 and w-2, since 2026-10-29** — the
  `machine.nodeAnnotations` key `node.longhorn.io/default-node-tags`,
  whose string value is the JSON list `["dev-build"]` (backlog
  `e14a472d`, option C). Longhorn copies this default only when the
  node's tag list is empty; the annotation readback is therefore not a
  substitute for reading Longhorn's `spec.tags`. No control plane
  declares this tag, and neither does the data node w-3 (below).
- **w-3, since 2026-11-11** — the data node joined that day (backlog
  `9323f4bf`), declared with the image-GC pair and the forge mirror.
  They are the entries to apply. Its live config had not been read when
  they were written. It declares **no** dev-build tag: design
  `3c475a19` gives its Microns to PostgreSQL and durable Longhorn and
  makes it never a build node, and a tagged node's disks take a
  disposable dev-build replica whatever node its pod runs on (backlog
  `1011f72f`). `dev_build_volume_class.rs` holds a worker whose estate
  row declares `boss.dev/purpose=database` to that.
- **w-1, since 2026-11-12** — a third document, the `UserVolumeConfig`
  `scratch`: the KINGSTON SNV3S1000G the gate selector keeps out,
  selected by `!system_disk && disk.transport == "nvme" && disk.model ==
  "KINGSTON SNV3S1000G"`, one xfs volume at `/var/mnt/scratch` that
  becomes Longhorn disk `u-scratch` for dev-build worker volumes only
  (backlog `46328c3a`, design `3c475a19` car 2). Declared before it was
  applied; the order it goes live in is the last section below.
- **w-3, since 2026-11-11** — two `UserVolumeConfig` documents, one per
  Micron 7400 PRO 960 GB (design `3c475a19` section 2, backlog
  `4d1caddb`): `postgres` (Longhorn disk `u-postgres`, the system of
  record's data) on the drive window `ba305b66` records blank, and
  `data` (`u-data`, durable replicas) on the one that was w-1's gate
  volume and still carries its `u-gate` partition, so `data` provisions
  only after that partition is wiped (the sequence is under the
  Longhorn disk door below); each xfs at `/var/mnt/<name>`. Chosen by
  `!system_disk && disk.serial == "<serial>"`, the one place in this
  directory a serial
  selects a disk: the two drives are the same model and size, so a
  selector of what the disk is matches both and Talos picks between
  them in unsorted arrival order. A replaced drive matches nothing and
  the volume reads `waiting` until the file names its serial — never a
  new disk taking the system of record's volume. The file's comment has
  why serial and not wwid.
- **w-1 and w-3, since 2026-11-25** — `machine.install.diskSelector`
  with one field, the system disk's exact `model` (backlog `25d682bd`,
  design `ae40927c`): `Samsung SSD 980 PRO 1TB` on w-1, whose two 1 TB
  NVMe disks are exactly one size, and `SSDSC2BB480G7R` on w-3. A live
  install section that names a kernel device installs onto whatever
  disk enumerates there, so a reinstall after a flip would wipe the
  other disk. The model matches one disk, and a model matching none
  makes the install refuse. It is the one install key the check reads
  and a converge may write (`model` alone, no glob character); the
  kernel name, wipe and image stay outside every class. Every node the
  estate registry lists with more than one drive declares it, and
  `talos_check_declared_sh.rs` holds that pin. Declared before it was
  applied: each reads `ABSENT` until node-converge applies it, narrowed
  to the selector alone.
- **w-4, since 2026-12-04** — the second build node joined that day
  (backlog `a4f981e4`, join-a-node `780e99f4`), declared with what the
  join APPLIED that a converge reads: the image-GC pair, the forge
  mirror, the dev-build tag and Longhorn's `/var/lib/longhorn` kubelet
  bind. All of them are expected `MATCH`, save the bind if
  `base-worker.yaml` already carries it: the apply then appended a second
  copy, the first read says `DOUBLED`, and node-converge leaves it as
  found and applies nothing (review 974824e5); step 1 of w-4's sequence,
  the last section below, says what that read must show before the
  sequence goes on. It declares no user volume (its one NVMe
  is EPHEMERAL whole, and Longhorn's default disk on it is its scratch
  disk, David's decision; the sequence is the last section below) and no
  install selector: the join selected the disk by wwid, and a declared
  model beside a live wwid reads `DRIFT` and refuses every converge of
  the node, while the model rule above is for nodes with a second drive.
- **w-1, since 2026-12-06** — Longhorn's `/var/lib/longhorn` kubelet
  bind (backlog `1d3d97f6`). It was live and load-bearing (w-1's
  Longhorn default disk is there) but read `UNDECLARED` on every plan
  since 2026-11-12, so a node rebuilt from the tree would have lost it.
  The plan prints no live value, so the tuple declared is w-4's, and
  `plan-a-node-converge w-1 <commit>` proves it: `MATCH`, or `DRIFT`,
  which is a stop and never a converge. Being live, it is never in the
  narrowed patch. w-2 read the bind `UNDECLARED` too on 2026-11-12
  (plan `0d9c2572`) and does not declare it yet; w-3 did not carry it.
- **every node but w-2** — `machine.registries.mirrors` for
  `10.20.0.15:3000`, the forge's registry every image in the cluster is
  pulled through.

The values are each node's live config as David read it on 2026-09-15
(`talosctl -n <ip> get machineconfig -o yaml`), declared **as found,
per node**. Two things are worth knowing about what was found:

- w-1's gate-seed `files` entry is present **twice** live — two
  identical hand patches on 2026-09-12. It is declared once; the check
  reports the double as `DOUBLED` until it is removed live.
- The image-GC pair is **40/30 on cp-2 and 50/40 on cp-1 and cp-3**.
  Which pair is intended is an open question on `08430090`; the
  declaration records each node as it is, so the check reads `MATCH`
  today and the decision, when made, is one edit per node here.

PKI, tokens, the cluster secret, and anything else `talosctl gen
secrets` produces **never live here**. A patch is a fragment; the
secrets stay under `/etc/boss-ops` on the cluster-operator host
(design `1bc4b4ed`) and in the operator's own config until then.

## The image a blank node network-boots: `netboot.toml`

`netboot.toml` declares ONE Talos schematic and version, with the
sha256 of its netboot kernel and initramfs and the Image Factory's metal
kernel args (backlog `ee31ab73`, 2026-10-19). The forge serves it ONLY to
the NICs authorized by completed, verified platform-admin sign-offs on
open `join-a-node` packets. The one-minute refresh reads the packet-backed
allowlist for both DHCP and iPXE; an empty list or a source refusal answers
nobody. Claim `apply`, then retain the actual served script showing the
MAC retired before configuring or rebooting the node. Every other PXE
client gets no answer, so an installed node that tries
the network first still boots its disk (review `bcff47dd` N1, backlog
`8cf6faf7`) — proxy-DHCP (no leases, no DNS), TFTP for iPXE,
HTTP for the script and the pair — through `infra/forge/netboot.sh`,
which the forge converge runs, and serves nothing that does not hash to
this file. The node lands in maintenance mode and joins nothing; the
config is applied by hand as before. Changing the version is an edit to
this file, measured as its header says. The schematic is spelled there
and nowhere else in the tree (`netboot_sh.rs` holds it to that).

## Reading a node against its declaration

The check takes the live config as **input** — a file, or stdin — so it
needs no talosconfig and runs anywhere python3 does (the pod, the gate
image, a Mac; no PyYAML needed):

```
talosctl -n 10.20.0.14 get machineconfig -o yaml | infra/cluster/talos/check-declared.sh w-1
infra/cluster/talos/check-declared.sh cp-2 cp-2.live.yaml
```

Node addresses come from the estate registry (`boss-api GET
/api/estate/nodes`, field `address`), not from a table here — the
registry is the one place that answers hardware questions. The check
itself needs no address: the live document names its own hostname, and
the check **refuses** to compare a document whose hostname is not the
node asked for (a wrong target answers instead of erroring).

One line per declared entry, in the vocabulary design `16115a17`
decided, then a summary:

| verdict | meaning | exit |
|---|---|---|
| `MATCH` | present live with the declared value | 0 |
| `DRIFT` | present live with a different value — both printed | 1 |
| `ABSENT` | declared, not live | 1 |
| `DOUBLED` | a declared `files`/`extraMounts` entry appears more than once live | 1 |
| `UNDECLARED` | live, in a class the check reads, named by no declaration | 0 (reported) |

Exit 2 is a usage refusal (no such node, unreadable input, wrong
hostname); 78 is no python3. The classes read for `UNDECLARED` are
`machine.files` under `/var/local`, every `extraMounts` entry, every
`imageGC*` key of `extraConfig`, every registry mirror, and every
`nodeAnnotations` key, plus every `UserVolumeConfig` — so the
first run on a control plane will most likely list a mount the grep of
2026-09-15 showed but did not name. That is the check working: declare
it here, or leave it listed.

A declaration is one `machine:` fragment plus any number of
`UserVolumeConfig` documents after `---`, compared by `name`; any other
document kind is refused (exit 2) rather than skipped. A user volume
lives live as a second document of the same config, so feed the check
the config the node STORES, every document included:

```
talosctl -n 10.20.0.14 read /system/state/config.yaml | infra/cluster/talos/check-declared.sh w-1
```

(`get machineconfig -o yaml` is read too: a multi-document config
prints there as a block-string `spec:`.)

The check is a pure comparator. On the forge, `node-converge` feeds it
through the talosconfig in `/etc/boss-ops` — its plan reads the node
before, its write reads the node after; the comparison does not
change. (`talos-get` never reads `machineconfig`: its bytes carry the
cluster's keys.)

## Applying a declaration

A patch is a Talos strategic-merge fragment, exactly the shape
`talosctl patch machineconfig --patch @file` accepts:

```
talosctl -n <address> patch machineconfig --mode=no-reboot --dry-run --patch @<fragment>.yaml
talosctl -n <address> patch machineconfig --mode=no-reboot --patch @<fragment>.yaml
```

These classes apply live: `extraMounts`, `extraConfig`, `registries`,
`nodeAnnotations` and `UserVolumeConfig`. **`files` does not**: Talos
v1.13.8 refuses to create a new `machine.files` entry in `no-reboot`
mode ("this config change can't be applied in immediate mode", w-4's
gate marker, ops-request `52d0e9f9`; this list named `files` until then).
A narrowed patch Talos refuses so is applied **staged** instead
(backlog `61934727`): `--mode=staged` stores it as the config the node
boots next, the running node does not change, and the entry is live
only after `reboot-node`, its own signed plan. And
`install.diskSelector` is read only when Talos installs or upgrades,
so applying it changes nothing running; that Talos takes it in
`no-reboot` mode beside a live `install.disk` is unmeasured until the
first plan's dry run says so (backlog `25d682bd`). A kubelet
configuration change restarts the kubelet; running pods survive;
**no reboot**. `--mode=no-reboot` makes that a constraint rather than an
expectation: the default `auto` REBOOTS the node if Talos judges the
change needs it, and a surprise reboot of w-1 takes the dev pod, the
gates in flight and its Longhorn replicas with it (review `a79746c6`);
`no-reboot` refuses instead. Read the dry-run's diff first: it must be
additions only. Then
read the node back through the check — verify is always the next
comparison, never the applier's exit code.

Two things the merge will not do for you:

- It **appends** list entries it cannot key — that is how w-1's seed
  file entry came to be doubled. Re-applying `w-1.yaml` does not repair
  a `DOUBLED` finding; remove the duplicate with `talosctl -n <address>
  edit machineconfig` and run the check again.
- It does not remove an entry you delete from a declaration. A removed
  entry reads as `UNDECLARED` live until it is removed live too.

So a node that already carries part of its declaration is patched with
a fragment of ONLY what it lacks, never the whole file again — the whole
of `w-1.yaml` re-applied would add a third copy of the seed file entry.
`node-converge` builds that fragment itself (`check-declared.sh --absent`,
below). The check afterwards is what proves the fragment equalled the
declaration. For w-1's gate disk the fragment is the `UserVolumeConfig`
document ALONE. A `UserVolumeConfig` (Talos v1.10 and later) is
provisioned by the node's volume controller when the config lands —
read `talosctl get volumestatus u-<name> -o yaml` for its phase and
the device it landed on rather than assuming either; a document
fragment is accepted by `talosctl patch machineconfig`, which matches
documents by kind and name and appends a new one.

## The door: `node-converge`

The bounded act design `1bc4b4ed` decided is built (backlog
`9d56c616`): the ops verbs `plan-a-node-converge <node> <tree_sha>` and
`node-converge <node> <tree_sha> <plan_sha256>`
(`infra/forge/node-converge.sh`), on the forge, through the talosconfig
in `/etc/boss-ops`. File the plan as an ops-request; David's passkey
signs the rendered plan; the runner then runs the write, which re-renders
and applies nothing unless the plan still hashes to what was signed. What
it does and refuses, in order:

- the node is one the estate registry declares with a Talos role, and
  the cluster agrees on its address and whether it is a control plane;
- the patch is `patches/<node>.yaml` read out of git at `tree_sha`, a
  full commit on the history the forge's checkout converged to, and the
  very blob its HEAD carries — never a path or patch text from a packet;
- every entry it declares is in a class `check-declared.sh` reads
  (`check-declared.sh --only-read-classes <node>`), because the effect
  is read back through it. A `UserVolumeConfig` document is read back by
  name, so it may be applied, but only when its `diskSelector` match is
  in an ALLOWLIST grammar: `term (&& term)*`, each term exactly
  `!system_disk` or `disk.<field> <op> <literal>` (`<op>` one of `==`
  `!=` `<` `<=` `>` `>=`; a literal a number with an optional `u` and
  `* GB|MB|TB`, or a double-quoted string without a quote, backslash or
  `&`), exactly one `!system_disk`, and no `(`, `)`, `[`, `]`, `//`,
  `/*` or newline anywhere. A volume Talos provisioned on the install
  disk would take EPHEMERAL, and w-1's Longhorn replicas, with it. Any
  other document
  kind is refused. Under `extraConfig`, only the kubelet keys the tree
  declares today are admitted (the image-GC pair, `EXTRA_CONFIG_KEYS` in
  the check), because `extraConfig` passes any kubelet
  setting straight through, anonymous auth and authorization mode
  among them. Under `nodeAnnotations`, only
  `node.longhorn.io/default-node-tags` is admitted; the check reads
  other keys but does not authorize applying them. In particular,
  Longhorn's default-disks annotation can create disks and is not
  admitted by this door. Under `install`, only `diskSelector.model` is
  admitted (`INSTALL_SELECTOR_KEYS`), an exact string with no glob
  character, because Talos matches `model` as a glob and a size, type
  or bus path matches both of w-1's 1 TB disks or moves with a slot; the
  kernel name, `wipe` and `image` are never written by this door;
- a declared install model is the model of the disk Talos is INSTALLED ON,
  and of no other disk on the node (backlog `665d807b`): before any dry
  run the plan reads `systemdisk` and the whole `disks` inventory and
  judges them with `infra/forge/install-disk-observation.py`. Another
  drive's model, a model two drives share, and an observation unread or
  malformed are each refused, whether the selector is ABSENT or already
  live, because the next install or upgrade wipes the disk it names. The
  disk and model are printed in the plan, so the passkey signs them. A
  declaration without an install selector reads no disk;
- `talosctl patch machineconfig --mode=no-reboot --dry-run`, whose
  summary must read "Applied configuration without a reboot" and whose
  diff must change something — so an applied plan is never run twice;
- the same dry run with the patch applied TWICE: when it differs, the
  patch appends (the doubling above). If ANY entry it declares, in any
  class, is already live, the whole declaration is neither dry-run nor
  applied: the plan NARROWS it FIRST to the entries that read ABSENT
  live (`check-declared.sh --absent <node>`, which re-emits them from the
  DECLARED values in canonical form; backlog `9cf1673d`, built for
  `67e98635`), prints that patch beside the declaration, judges it as a
  declaration of its own (read classes, its own two dry runs) and
  applies exactly it. First, because the copy Talos's merge would append
  can be a change it refuses outright in no-reboot mode: the first live
  plan dry-ran w-1's whole declaration, Talos answered "this config
  change can't be applied in immediate mode" over a second seed files
  entry, and the narrowed patch was never built (backlog `a3b1084f`). It
  refuses instead, before any dry run, when a declared entry DRIFTs
  live — adding entries cannot correct a drift, and narrowing past one
  would read back as converged with the drift still there — or when no
  entry is absent, since the patch could then only add a second copy.
  When only a `UserVolumeConfig` is absent — every machine entry live,
  as after `retire-a-user-volume` — the narrowed patch is that volume
  document ALONE, read back with `check-declared.sh --narrowed` (a
  narrowed patch may hold no machine fragment; a declaration here still
  holds exactly one), and the plan names the documents it carries
  (backlog `a93010a1`: ops-request `797b0d0d` refused exactly this
  patch, and the volume was applied by hand).
  Only a node with every entry ABSENT has its whole declaration dry-run;
- Talos's diff is rendered with each context line reduced to its key,
  a changed line shaped like a credential refuses the plan unprinted,
  and the check's findings appear as a verdict and a key each, never a
  live value;
- the apply (`--mode=no-reboot`), then the live config read through
  `check-declared.sh` until every declared entry is `MATCH` — for a
  narrowed patch, every entry IT carries `MATCH` and every declared
  entry it did not carry reading exactly as it did before the apply, so
  a DOUBLED entry left as found is no failure and a patch that disturbed
  an entry it never named is no effect — and the
  Node read until it is `Ready=True` with its kubelet lease renewed
  after the apply, and read again at the end of the bound (every
  successful run takes the whole 120 s) — the verb's effect line, or
  exit 1 saying the node is NOT proven. A check that could not read the
  live config says `UNREADABLE` (exit 2), and its exit 0 or 1 counts
  only beside its own summary line.
- a declaration is in CANONICAL FORM: less its comments and blank lines,
  it must be byte-identical to the one block form `check-declared.sh`
  re-emits from what it parsed — two-space indent, `key: value`, `- `
  items with a mapping item's first key on the dash line, `|` for a
  multi-line string, `---` alone between documents, and a value plain
  when plain text can only be read as itself, single-quoted otherwise.
  No flow collections, tags, anchors, directives or `...`. Three times
  this reader and Talos's YAML read different structure from one text
  (reviews `be5ba8f7`, `5ed37182`, `a7fa61ec`); canonical form closes
  the class, since anything the reader might misread is refused unless
  it appears in the form it provably parsed. Every declaration here is
  canonical, and a test holds each node `infra/estate/estate.toml`
  names with a Talos role to having one. In the live config, which Talos emits, content on a
  `---` line, a non-empty flow collection and lines left after a
  document's root are refused;
- the check reads a line where Talos does: a declaration or live config
  carrying NEL, LS or PS (which Talos's YAML breaks lines at and a
  `\n`-only reader would fold into a comment, hiding a whole document or
  a `cluster` key), CR, TAB, a byte-order mark past byte 0, or any other
  control character is refused before it is parsed, naming the line and
  the codepoint. Ordinary non-ASCII, such as the em dashes in these
  files' comments, is text. The check prints every value as JSON, so no
  live value can start a line of its own.

Reboot, upgrade, reset and etcd membership are never THIS verb. Design
`1bc4b4ed` said they never become verbs at all; David reopened that on
2026-10-18 for reboot and upgrade (backlog `1695feb6`), and a reboot is
now `reboot-node` under a signed `plan-a-node-reboot`
(`infra/forge/reboot-node.sh`), which refuses a control plane whose
reboot would break etcd's quorum.

**When the append rule bites, the live entries are not the problem.**
Applying a whole declaration file is not idempotent for a list Talos's
merge cannot key, so a declaration whose entries are already live cannot
be re-applied — w-1 (its seed file entry DOUBLED as last read, its
mount, mirror and gate volume live), and every control plane if Talos
appends mirror endpoints. **Never remove a working live entry to unblock
the verb:** the seed mount, the forge mirror and the image-GC thresholds
are what the node runs on. The verb narrows instead: since 2026-10-19
(backlog `9cf1673d`'s first half, built for `67e98635`, when w-1's
image-GC pair could not reach the node and its Longhorn disk sat under
the scheduling floor) a plan for such a node applies the entries that
read ABSENT and nothing else. A DOUBLED entry is left as found; a verb
that removes one copy, signed by passkey, is the half of `9cf1673d`
still open.

A plan that exits 1 saying Talos's dry run "did not read as a summary
and a config diff" is about the output format, not the node: the
parser reads talosctl's `Dry run summary:` / `Config diff:` shape,
optionally opened with the node's address or name, and fails closed on
anything else. The first live render is its measurement.

## A user volume becomes Longhorn capacity: `add-longhorn-disk`

A `UserVolumeConfig` applied by `node-converge` is a mounted
filesystem at `/var/mnt/<name>` and nothing more: Longhorn knows a disk
only when its node's `nodes.longhorn.io` object lists it under
`spec.disks`. Until backlog `493a02b6` (2026-10-19) no door wrote that
list, so a node maintenance window that fitted a disk ended at a
mounted volume nothing used. The second door is the ops pair
`plan-a-longhorn-disk <node> <volume>` and `add-longhorn-disk <node>
<volume> <plan_sha256>` (`infra/forge/longhorn-disk.sh`), in the same
plan-and-passkey shape. It reads the mount from the declaration here,
never from the packet, and refuses:

- a volume `patches/<node>.yaml` does not name as a `UserVolumeConfig`,
  or a declaration `check-declared.sh --only-read-classes` refuses (the
  `!system_disk` allowlist above);
- a volume Talos does not read `ready` at `/var/mnt/<name>`, or one on
  the disk `EPHEMERAL` lives on;
- a path any PersistentVolume or pod on the node already mounts — which
  is how w-1's gate volume (`/var/mnt/gate`, the local PV `gate-w-1` and
  the trim pod's hostPath) is refused;
- a path that is, is under, or holds an existing Longhorn disk.

The write is one compare-and-set patch adding the disk `u-<name>`,
untagged and schedulable, and its read-back is Longhorn's own: the disk
`Ready` and `Schedulable` with a `diskUUID` of its own, every other disk
unchanged. The order for a worker's second disk is: declare its
`UserVolumeConfig` in `patches/<node>.yaml` and land it, fit the disk,
`node-converge <node>`, then `plan-a-longhorn-disk <node> <volume>` and
`add-longhorn-disk` under the passkey, then `node-disk-usage <node>`
lists the new disk. The first declarations it is for are w-3's
`postgres` and `data` (2026-11-11), and `data`'s drive is not empty:
it was w-1's gate volume and still carries the `u-gate` partition,
which fills it (window `ba305b66`), and Talos makes a user volume only
in free space. So the sequence is: `talos-get w-3 disks` names the disk
with serial `220133DDBEDB`; `plan-a-partition-wipe w-3 <its partition>`
renders a plan naming that serial and the label `u-gate`;
`wipe-a-partition w-3 <partition> <plan_sha256>` under David's passkey
drops it; then `plan-a-node-converge w-3` / `node-converge`, after
which `talos-get w-3 volumestatus` reads `u-postgres` and `u-data`
`ready`; then `add-longhorn-disk w-3 postgres` and `add-longhorn-disk
w-3 data`. A converge run before the wipe leaves `data` `waiting` and
`add-longhorn-disk w-3 data` refuses it; `postgres`, on the blank
drive, is unaffected. w-1's `scratch` (2026-11-12) is the next, with
its own sequence in the last section below. A node whose ONLY disk is
replaced needs none of this door — but it may need the next pair down:
Longhorn can keep the OLD disk's record for the reinstalled system disk
(join-a-node `829f75a8`, 2026-10-19: a one-bay worker reinstalled on its
larger disk, and on 2026-10-21 w-2's default disk still read
`DiskFilesystemChanged` under the old `diskUUID`, placing nothing).

The inverse is the pair `plan-a-longhorn-disk-removal <node> <volume>`
and `remove-longhorn-disk <node> <volume> <plan_sha256>`
(`infra/forge/remove-longhorn-disk.sh`, backlog `b791c5b4`): it takes
`u-<name>` at `/var/mnt/<name>` back out of `spec.disks` — the disk the
add door places and no other, so a default disk cannot be named — and
it is the way out for a disk Longhorn never read `Ready` after the add.
It refuses while the disk holds anything: a replica on its `diskUUID`
or on its node and path, a scheduled replica or backing image in
Longhorn's `diskStatus`, a nonzero `storageScheduled`, or a backing
image file, orphaned replica data naming its UUID or its node and
disk name/path, or a backing-image manager naming its UUID or node and
mount path. The manager read also protects a disk with no recorded UUID.
A standing manager counts even when its image maps are empty; this
verb does not infer file absence from a manager's changing status.
An orphan or manager list that cannot be read or interpreted is
not an empty disk. Deleting orphan objects still count until gone;
the removal verb deletes neither those objects nor their files.
It does not evict; move a replica off first with
`move-volume-replica` or `retire-volume-replica`. The write makes the
disk unschedulable, reads what is on it again, and only then removes
it, each a compare-and-set; if a replica landed in between, the disk
is left unschedulable and nothing is removed. Its read-back is the disk
gone from `spec.disks` and from Longhorn's `diskStatus`, every other
disk unchanged. The Talos volume stays mounted; un-declaring it is a
separate change to `patches/<node>.yaml` and a `node-converge`.

The approved run records measured whole-second durations for disabling
scheduling, the configured settle wait, the holdings recheck, removing
the record, and waiting for Longhorn to release `diskStatus`. The last
measurement includes its poll count and configured bounds, including
on a timeout. These observations are outside the deterministic signed
plan. The 15-second settle and 180-second read-back defaults remain
uncalibrated bounds until the first approved live run records them;
a fixture run does not establish Longhorn's production timing.

The third pair repairs a node's DEFAULT disk whose record drifted from
the disk under it: `plan-a-longhorn-disk-reregistration <node>` and
`reregister-longhorn-disk <node> <plan_sha256>`
(`infra/forge/reregister-longhorn-disk.sh`, backlog `36d2c484`). The
packet names only the node; the disk is the one at `/var/lib/longhorn`
named `default-disk-<hex>`. It refuses unless Longhorn reads that disk
`Ready=False` with reason `DiskFilesystemChanged` and the disk's own
`longhorn-disk.cfg`, read from the node through `talosctl read`, names a
`diskUUID` other than the record's — and, as the removal does, while
anything names the record on either UUID. The write makes the record
unschedulable and reads its holdings again, removes it, waits for
Longhorn to drop the stale status, and adds the same record back
schedulable, each a compare-and-set; Longhorn then records the UUID the
file names. Its read-back is the disk `Ready` and `Schedulable` under
that UUID with a `storageMaximum` above zero, every other disk
unchanged.

The fourth pair sets a disk's TAGS, which the add writes empty:
`plan-a-longhorn-disk-tags <node> <disk> <tags>` and
`set-longhorn-disk-tags <node> <disk> <tags> <plan_sha256>`
(`infra/forge/longhorn-disk-tags.sh`, backlog `aa650aaf`). Design
`3c475a19` needs it: w-3's `u-postgres` tagged `durable,postgres`, its
`u-data` `durable`, and every default disk `durable`, before PostgreSQL
selects with `diskSelector: [postgres]`. The disk is one the node
already has — `u-<name>` at `/var/mnt/<name>`, or the node's one
`default-disk-<hex>` at `/var/lib/longhorn` — and the tags are one of the
script's fixed spellings (`durable`, `durable,postgres`, `scratch`, or
`none` for the untagged disk the add writes). It refuses a disk Longhorn
does not read `Ready` and `Schedulable`, tags the disk already carries,
and a retag that would strand a placed replica whose volume's
`diskSelector` the new tags no longer hold (Longhorn moves nothing when
tags change) — or, for a volume with no `diskSelector`, any tags at all
while Longhorn's `allow-empty-disk-selector-volume` reads `false`. That
setting is read with the plan and carried in its signed bytes, never
assumed from Longhorn's default. The write is one compare-and-set patch of that disk's
`tags`; its read-back is the tags as planned, every other field and disk
unchanged, and the disk still `Ready` and `Schedulable` under the same
`diskUUID`. For the design: `add-longhorn-disk w-3 postgres` and
`add-longhorn-disk w-3 data`, then `set-longhorn-disk-tags w-3
u-postgres durable,postgres` and `set-longhorn-disk-tags w-3 u-data
durable`, each read back with `read-longhorn-node-tags w-3`.

A replica already on the right NODE but the wrong disk moves one disk
over through a fifth pair: `plan-a-volume-replica-disk-move <volume>
<replica> <disk>` and `move-volume-replica-to-disk <volume> <replica>
<disk> <plan_sha256>` (`infra/forge/move-volume-replica.sh --plan-to-disk`
/ `--to-disk`, backlog `b9789705`). It exists because the system of
record's w-3 replica was rebuilt on w-3's default disk, not `u-postgres`,
and `move-volume-replica` only ever lands on a node holding none.
Longhorn places by tag, not by disk name, so for the move only the volume
carries `diskSelector` = the named disk's tags and
`replicaSoftAntiAffinity: enabled`; the plan refuses unless that selector
leaves the named disk the one place Longhorn could build, zone
anti-affinity is soft, and the selector the volume had (put back by the
lower) admits the disk. Raise, wait for the new replica healthy on the
named disk's UUID, lower and restore, settle, delete, read back — the
count never below what it declared, and no pod or engine touched. A run
that fails after the raise and before the lower puts the two fields back
in one more compare-and-set (the count stays one higher) and says what
the volume reads, or loudly that the put-back was refused. For
`boss/pgdata-postgres-0`: `plan-a-volume-replica-disk-move
pvc-93e11a6e-6999-41a8-9df3-622f36b7ff56
pvc-93e11a6e-6999-41a8-9df3-622f36b7ff56-r-b407252b u-postgres`.

A disk move that stops after the raise leaves the count one higher and
both replicas on the node: a rebuild slower than the 1200 s wait (move
`02035ff0`, 2026-11-17, a ~95 GiB volume), or a run killed outright,
which also leaves the move's selector and anti-affinity on the volume.
Neither the move's plan nor `plan-a-volume-replica-retirement` admits
two replicas on one node, so the delete half has its own pair:
`plan-a-volume-replica-move-finish <volume> <replica>` and
`finish-volume-replica-move <volume> <replica> <plan_sha256>`
(`--plan-finish` / `--finish`, backlog `6d0b3c96`). Name the old replica
to finish the move, the new one to undo it. One compare-and-set lowers
the count (and, only from the move's held state, puts the selector to
`[]` and the anti-affinity to `ignored`), then settle, delete by name and
read back. For `boss/pgdata-postgres-0` after `02035ff0`:
`plan-a-volume-replica-move-finish
pvc-93e11a6e-6999-41a8-9df3-622f36b7ff56
pvc-93e11a6e-6999-41a8-9df3-622f36b7ff56-r-b407252b`.

## A user volume moves disks: `retire-a-user-volume` first

Talos does not move a provisioned user volume when its declared
`diskSelector` changes, and `node-converge` only adds — it refuses a
`DRIFT`. So moving a volume to another disk without a reboot (backlog
`412d504c`, door 1 of the move David ordered on 2026-11-07 for w-1's
gate volume: Kingston SNV3S1000G to a Micron 7400 PRO) starts by
deleting the live document: the pair `plan-a-user-volume-retirement
<node> <volume>` and `retire-a-user-volume <node> <volume>
<plan_sha256>` (`infra/forge/retire-user-volume.sh`), plan and passkey
as above. The write applies one patch in `--mode=no-reboot`:

```yaml
apiVersion: v1alpha1
kind: UserVolumeConfig
name: <volume>
$patch: delete
```

Talos unmounts `/var/mnt/<volume>` and keeps the partition. The bound
is that the TREE has stated the move: the declaration here must still
name the volume (and pass `--only-read-classes`, since `node-converge`
provisions it again from it next), and the live document must `DRIFT`
from it in its `diskSelector` — a `MATCH` is refused, because retiring
it would only provision it again on the same disk. The plan records
both selectors. It also refuses a volume Talos does not read `ready`,
a partition not labelled `u-<volume>`, and any running pod on the node
that mounts the path, anything under it, or a path that holds it —
judged by each container's effective host path (the hostPath, or the
PersistentVolume its claim is bound to, plus its `subPath`, compared
canonical with `.` components cleaned), so a parent hostPath `/var/mnt`
with `subPath: gate` or `./gate` counts (a gate run in flight: hold the
gates first). It also refuses when the node's `nodes.longhorn.io`
registers a disk that is the path, sits under it, or holds it, because
Longhorn writes only its registered disks — and, with that read, one
mount is exempt: Longhorn's instance-manager (in `longhorn-system`,
labelled `longhorn.io/component=instance-manager`, named
`instance-manager-*`) mounting host `/` whole, which it does on every
node (backlog `76c8b647`; the first live plan refused on it). The plan
prints each exempt mount.
Its read-back is the live config reading `UserVolumeConfig[<volume>]`
`ABSENT`, Talos holding no `u-<volume>`, and the partition still
labelled `u-<volume>`. The rest of the move is its own doors: free the
old partition, `node-converge` the declaration (the volume now
`ABSENT` live, provisioned by the new selector), and prove the new
volume.

## w-1's Kingston becomes the scratch disk: the sequence

Design `3c475a19` section 4 car 2, backlog `46328c3a` (urgent, David
2026-11-12: "let's get that hardware online with priority"). On
2026-11-12 at 15:29Z two builder runs were refused by the worker door
for want of room on w-1's 980 PRO default disk (229 GiB placeable under
Longhorn's 25% floor), which every dev-build worker volume shares with
every durable replica on the node, while w-1's KINGSTON SNV3S1000G sat
fitted and idle once the gate volume had moved to the Micron 9300 PRO.

**What the tree declares** (this car): the `scratch` `UserVolumeConfig`
in `patches/w-1.yaml`, which takes the Kingston by model, the same
string the `gate` selector refuses; the StorageClass
`longhorn-dev-scratch` in `../manifests/boss-dev.yaml` (the build-node
tag AND `diskSelector: scratch`); the StorageClass `longhorn-durable` in
`../manifests/longhorn-durable.yaml` (three replicas, `diskSelector:
durable`); and `read-longhorn-setting allow-empty-disk-selector-volume`.
None of these changes a running thing: a declared volume is `ABSENT`
until `node-converge` applies it, and no claim names either class yet.

**The order is changed from design D2, and why.** D2 tags every default
disk `durable` and gives the durable volumes `diskSelector: durable`
BEFORE the scratch disk exists. That cannot run today: the disk-tag door
of backlog `aa650aaf` (`plan-a-longhorn-disk-tags` /
`set-longhorn-disk-tags`, car `1f52c57b`, not on main when this was
written) is bounded to the registry's talos-WORKERS, so it refuses the
control planes' default disks; and it refuses a retag that would strand
a replica whose volume's selector the new tags stop holding, so no
durable volume can take `[durable]` while one of its replicas sits on an
untaggable control-plane disk — every durable volume has one (design
section 1.2). The durable half of D2 therefore waits for design car 5,
which empties the control planes; the scratch half goes now. Nothing is
lost by it: with Longhorn's `allow-empty-disk-selector-volume` at its
default `true`, a `durable` tag on a default disk turns no volume away
and protects nothing until volumes carry the selector.

**How the scratch disk is protected meanwhile, and what that costs.** A
durable volume has no disk selector, so Longhorn may place one of its
replicas on `u-scratch` when it builds a new one on w-1 (a rebuild, or
a new volume). That is a placement defect, not a durability one: a
durable volume keeps three replicas on three distinct nodes, so a
replica on `u-scratch` is w-1's one replica of it, and losing the
Kingston costs that volume one rebuild, exactly as losing w-1 would.
The single-replica volumes on w-1 (the dev pod's `/work`, the
dev-build workers) are disposable by class. So the protection is
detection plus the existing door: `read-volume-replica-history` names
any durable replica on `u-scratch`, and `move-volume-replica` takes it
off. Closing it by placement uses `plan-a-longhorn-selector-policy false`
and `set-longhorn-selector-policy false <plan_sha256>` with David's
passkey, then `read-longhorn-setting allow-empty-disk-selector-volume`.
The plan signs all disk specs and refuses any tagged default disk. With every
default disk left UNTAGGED, as this order leaves them, that keeps every
volume without a selector off every tagged disk, `u-scratch` included,
and changes nothing else. It must be set back to `true`, or every
durable volume must already carry its selector, before car 5's sequence
tags any default disk `durable`.

**What David runs, in order** — each mutating step is a plan and its
passkey, and each read says whether the next step may run:

0. `read-longhorn-setting allow-empty-disk-selector-volume` records
   whether a volume with no selector may use a tagged disk (`true` is
   Longhorn's default: the detection above is the protection; `false`:
   `u-scratch` is already closed to them). Once this door has landed,
   plan and approve `set-longhorn-selector-policy false` to close tagged
   disks to volumes without a disk selector; read the setting back before
   proceeding. It moves no existing replicas. To undo, plan and approve
   `true`; restore it before tagging any default disk durable.
   `read-longhorn-node-tags`
   for every node records the tags before anything is written. No
   default disk is tagged in this sequence.
1. Wait for `aa650aaf` to land and converge: step 5 needs its verb.
   Steps 2-4 do not, and may run before it.
2. Read the Kingston's partitions: `talos-get w-1 disks` names its device
   (model `KINGSTON SNV3S1000G`), and `plan-a-partition-wipe w-1
   <its partition, e.g. nvme2n1p1>` says whether Talos still reads the
   `u-gate` partition it held from 2026-09-30 to 2026-11-07. If it does,
   `wipe-a-partition` with that plan (passkey). If the plan refuses
   because no partition labelled `u-*` is there, there is nothing to
   wipe. The wipe comes BEFORE the converge: Talos finds a volume by its
   partition label first, and a disk still filled by `u-gate` has no
   room to provision `scratch`.
3. `plan-a-node-converge w-1 <the commit this car merged as>` /
   `node-converge` (passkey). The plan's narrowed patch is the `scratch`
   document alone (every other entry is live); `talos-get w-1
   volumestatus u-scratch` then reads `ready`, xfs, mounted at
   `/var/mnt/scratch`, on the Kingston.
4. `plan-a-longhorn-disk w-1 scratch` / `add-longhorn-disk` (passkey):
   Longhorn disk `u-scratch` at `/var/mnt/scratch`, read back `Ready` and
   `Schedulable`. It is written UNTAGGED, so run step 5 straight after.
5. Tag it: `plan-a-longhorn-disk-tags` / `set-longhorn-disk-tags` on w-1's
   `u-scratch` with `scratch` (passkey; `aa650aaf`'s verb, which admits
   exactly that tag on a worker's disk; its argument spelling is the one
   it lands with). `read-longhorn-node-tags w-1` reads `u-scratch
   [scratch]` and the default disk untagged; `read-volume-replica-history`
   shows no durable replica on `u-scratch` (if one landed, the
   `move-volume-replica` pair takes it off).
6. The car after this one moves `WORKER_VOLUME_CLASS` in
   `infra/dev/dev-build.py` to `longhorn-dev-scratch` and makes the
   worker door's budget count only disks tagged `scratch`. It waits for
   step 5 on purpose: landed earlier, every builder would be refused,
   because the class could place nowhere.

**Measured by**: `node-disk-usage w-1` lists `u-scratch`; after step 6
the next worker volume's replica is on `u-scratch`
(`read-volume-replica-history`), and the worker door's budget line names
`w-1/u-scratch` with about 700 GiB placeable; no durable replica is on
`u-scratch` a week later.

**What waits for design car 5**: tagging the worker default disks (and
w-3's data disks) `durable`, giving the existing durable volumes
`diskSelector: durable` on the Longhorn volume itself (no door does
that yet either), and pointing new durable claims at `longhorn-durable`
(except `boss-backups-2`, which plan A gives `longhorn-durable-pair`)
— in that order, after the control planes hold no replica, because the
disk-tag door refuses the control planes and refuses to strand a
replica.

## w-4's default disk becomes a scratch disk: the sequence

Backlog `a4f981e4` (urgent). w-4, the Dell Precision 3660, joined on
2026-12-04 as the second build node (join-a-node `780e99f4`,
`boss.dev/purpose=build`), and by 14:46Z it had carried no build: no
estate row, so no `host:w-4` for a building claim to book, and its one
Longhorn disk untagged, so the scratch class could not place a worker
volume there. David decided the same day (14:52Z, recorded on the item):
ALL of w-4's one 1 TB NVMe is build scratch, and durable data stays off
the build node.

**What the tree declares** (this car): w-4's estate row; `patches/w-4.yaml`
(the entries the join applied that a converge reads, all expected live);
the pool `host:w-4`. NOT engineering's reservation of it: a building claim
books only a host pool engineering reserves, so reserving `host:w-4`
would send the next builder there at the converge, its test database
writing to the NVMe that still holds a synchronous replica of the
system-of-record database (review 974824e5 of car ebb82025). That is
step 6, its own car, held at the dock until steps 1-5 read clean; until
it boards, `BUILD_NODES_AWAITING_SCRATCH` in `station_tree.rs` on main
names w-4 as the one build node engineering does not reserve. No user volume: Talos
gives the disk past its boot partitions to EPHEMERAL, and Longhorn's
default disk at `/var/lib/longhorn` is on it, so the scratch disk is that
default disk, `default-disk-<hex>` (14:46Z: `default-disk-1030400000000`,
1021 GB max). The disk-tag door admits a default disk and the `scratch`
spelling (`infra/forge/longhorn-disk-tags.sh`). Nothing below changes
while the tree converges; each step is a door.

**What runs, in order** — each mutating step is a plan and David's
passkey, and each read says whether the next may run:

1. The join finishes first (`780e99f4`): with the row published,
   `registry-probe w-4`, `node-labels w-4` (AGREES on `build`) and
   `node-pods w-4` stop being refused. `check-declared.sh w-4` (through
   `plan-a-node-converge w-4 <commit>`) should read every declared entry
   `MATCH`; anything else is a finding, never a converge to make it so.
   ONE finding is already known to be possible, the bind (the w-4 entry
   above): if `base-worker.yaml` already carried it, the read says
   `DOUBLED` for `machine.kubelet.extraMounts[/var/lib/longhorn]`, 2
   copies, the check exits 1 and the plan refuses. That is a stop, not a
   pass, and never a converge or an apply to clear it: node-converge
   leaves it as found, and the double is removed live only as w-1's seed
   file is, by a decision of its own. Step 2 follows it only on this
   evidence, recorded on the join packet: the check's whole output, in
   which that DOUBLED line is the only hard finding (0 drift, 0 absent,
   and no `DRIFT` line for the bind, so both copies are the declared
   value). Any other finding stops the sequence until it is explained
   (review c7b397e6; `w4s_doubled_longhorn_bind_is_a_stop_its_sequence_names`
   in `talos_check_declared_sh.rs` measures that read and holds this
   step to it).
2. Read before writing: `read-longhorn-setting
   allow-empty-disk-selector-volume`, `read-longhorn-node-tags w-4` (the
   default disk's exact name, untagged) and `read-volume-replica-history`.
   That read prints only a summary; the per-replica inventory is the
   attached manifest it names (`replica-history-manifest.json` and its
   parts), and only a SUCCESSFUL read (exit 0, `state: observed`) is
   evidence: an unavailable or partial read naming no w-4 replica says
   nothing about w-4. At 14:46Z and again at 21:25Z it named one durable
   replica there, `boss/pgdata-postgres-0`'s
   (`pvc-93e11a6e-6999-41a8-9df3-622f36b7ff56`, no disk selector).
3. Keep durable volumes off a tagged disk. DONE 2026-12-04 under David's
   passkey: `set-longhorn-selector-policy false` (41d1082e, read back
   `false`). Before it, the volume's leftover fourth replica on w-3 was
   retired (`finish-volume-replica-move` 0ffc4ccc), and David chose two
   copies (`lower-volume-replicas` 417e2430 retired the one on w-1's
   u-scratch; it reported FAILED/UNKNOWN after landing, backlog
   243ae5ec, and a fresh read confirmed two healthy copies, w-3 u-postgres
   and w-4).
4. Move the durable replica off w-4. **PENDING: the direct move is
   refused.** `plan-a-volume-replica-move` (6066eeab, again 600c9c72)
   lets Longhorn choose among untagged disks, and cp-1 and cp-2 lack the
   headroom for the volume's next growth; `move-volume-replica-to-disk`
   moves only within one node. David's plan A (2026-12-04, recorded as
   `decision_20261204` on backlog `e24e0dfb`) is the route: w-3 is the
   data node, every durable volume keeps both copies on w-3's two Micron
   drives (u-postgres, u-data). It waits on the `set-volume-placement`
   door (`e24e0dfb`): give the volume `[durable]` with same-node copies
   allowed and same-disk copies refused, tag u-data `durable` once nothing
   without a rule is on it, raise to three copies (the new one can land
   only on w-3), then lower to two, retiring w-4's. Until a fresh,
   successful step-2 read shows no durable replica on w-4, steps 5 and 6
   wait.
5. Tag the disk: `plan-a-longhorn-disk-tags w-4 default-disk-<hex>
   scratch` / `set-longhorn-disk-tags`. With the setting `false`, the plan
   refuses while any replica without a disk selector is still on it —
   step 4 again. `read-longhorn-node-tags w-4` then reads the default
   disk `[scratch]` and the node `[dev-build]`.
6. Then builders: a car reserves `host:w-4` in engineering's row (a float
   of four worker claims at agent-run's 2.5, w-1's float) and removes w-4
   from `BUILD_NODES_AWAITING_SCRATCH`; the pin refuses one without the
   other. It also raises dev-build's `WORKER_VOLUME_LIMIT` 6 -> 8: two
   build nodes float eight worker claims, and at 6 the seventh and eighth
   builders would be claimed and then refused at the worker door rather
   than wait in the host pool's line (review 974824e5, finding 3), now
   pinned by `the_worker_volume_limit_admits_every_worker_claim_engineering_floats`.
   David approved building it ahead (2026-12-05T21:38Z): it is parked
   HELD, and boards only once steps 2 and 5 read clean.

**Measured by**: the worker door's budget line names `w-4/default-disk-…`
beside `w-1/u-scratch`; a building claim reads `host:w-4` (`boss orient`,
`GET /api/claims`) and its dev-build worker's Pod runs on w-4;
`read-volume-replica-history` shows no durable replica on w-4 a week
later.

**Not in this car**: w-4's gate volume and the gates station's fourth
bay (design `121f44a1`): a later declared car once w-4 has proven work.
Once its one disk is scratch (step 5), that car is also where the gate's
disk comes from.

## w-4's gate directory: the sequence

Design `f0a10a23` D2 (backlog `739d417d`; David's option A, 2026-12-09
~01:05Z): w-4's gate bay keeps its seed and workspaces in
`/var/local/gate` on w-4's EPHEMERAL, shared with builds. Car 3 declares
it: `patches/w-4.yaml` gains the `machine.files` marker
`/var/local/gate/.declared-by-talos` and the kubelet bind of
`/var/local/gate`, and `infra/cluster/manifests/gate-seed-local.yaml`
gains PV `gate-w-4` and claim `boss-dev/gate-w-4` on that path, on w-4
only. Both halves are inert until a pod mounts the claim, and no gate
does until cars 2 and 5 land.

1. `plan-a-node-converge w-4 <the commit car 3 merged as>`. Read against
   w-4 now, the two entries are the only findings (`ABSENT`), so the plan
   narrows to them and never re-sends the live Longhorn bind
   (`w4_declares_its_gate_directory_and_its_converge_narrows_to_it`). A
   `DOUBLED` Longhorn bind (step 1 of the sequence above) still stops it.
   Talos v1.13.8 refused that narrowed patch in `--mode=no-reboot` ("this
   config change can't be applied in immediate mode", over the new
   `files` entry; ops-request `52d0e9f9`), so the plan renders it
   **staged** (car 3b, backlog `61934727`, David's option A on approval
   `26da759c`): two `--mode=staged` dry runs, additions only, and bytes
   saying it takes effect at w-4's next reboot.
2. `node-converge w-4 <commit> <plan_sha256>`, signed by David's passkey.
   It stores the two entries as the config w-4 boots next and reads them
   back there (`get machineconfig persistent`, each `MATCH`), with the
   running config unchanged. Nothing restarts and nothing reboots.
3. `plan-a-node-reboot w-4`, then `reboot-node w-4 <plan_sha256>`, signed
   by David's passkey: w-4 boots the staged config. Then
   `plan-a-node-converge w-4 <commit>` reads every declared entry live; it
   refuses with nothing to converge, every entry `MATCH`.
4. The proof, as the seed directory's: a pod in boss-dev on claim
   `gate-w-4`, as the gate's identity, writes a file, `cp --reflink=always`
   succeeds, and the device it reads is w-4's EPHEMERAL. No verb runs this
   yet: `prove-gate-volume` proves claim `gate` and refuses EPHEMERAL by
   design. The `shared-scratch` disk kind (car 4) is the runner's own
   assertion of the same device.
