# Managed collector identity reads

David's decision `decision_20261227T165725Z_emp-david` on item
`68e53553` approves preparing these two broker reads for review. The
Role is staged here as documentation, outside the manifest directory
and roster that the cluster converge renders and applies.

```json
{
  "apiVersion": "rbac.authorization.k8s.io/v1",
  "kind": "Role",
  "metadata": {
    "name": "credential-broker-collector-identity-read",
    "namespace": "boss-dev"
  },
  "rules": [
    {
      "apiGroups": [""],
      "resources": ["pods"],
      "verbs": ["list"]
    },
    {
      "apiGroups": [""],
      "resources": ["serviceaccounts"],
      "resourceNames": ["boss-managed-cache-collector"],
      "verbs": ["get"]
    }
  ]
}
```

The controller selects the collector's Pods by the owning Job's UID.
Kubernetes authorizes the list across `boss-dev`. The ServiceAccount
rule limits `get` to the one named object.

## Dedicated broker identity

David's decision `decision_20261227T184832Z_emp-david` on item
`68e53553` calls for separate reviews of the identity and the binding
before either approved read is activated. The proposed ServiceAccount
is shown here for identity review.

```json serviceaccount
{
  "apiVersion": "v1",
  "kind": "ServiceAccount",
  "metadata": {
    "name": "boss-managed-collector-broker",
    "namespace": "boss"
  },
  "automountServiceAccountToken": false
}
```

A dedicated broker workload in `boss` would use its own Pod template.
The template would set `serviceAccountName: boss-managed-collector-broker`.
The proposal reserves this account for that broker workload alone and
keeps automatic token mounting disabled in its Pod template. The
collector workload in `boss-dev` has a separate ServiceAccount,
`boss-managed-cache-collector`.

The existing credential broker runs inside the BOSS Deployment as
`system:serviceaccount:boss:boss`. The [Deployment manifest](../infra/cluster/manifests/boss.yaml)
sets that identity for the whole Pod, and the [existing broker bindings](../infra/cluster/manifests/boss-credential-broker.yaml)
target it. Identity review covers the proposed ServiceAccount and the
broker workload that would use it. The Role stays unbound pending a
separate binding review. Live authorization, broker caller wiring, and
the issuer and credential authorization steps are separate work.

## Proposed binding for separate review

The identity review landed in car `b376f36e`. This proposal links the
staged Role in `boss-dev` to the reviewed ServiceAccount in `boss`.

```json rolebinding
{
  "apiVersion": "rbac.authorization.k8s.io/v1",
  "kind": "RoleBinding",
  "metadata": {
    "name": "credential-broker-collector-identity-read",
    "namespace": "boss-dev"
  },
  "roleRef": {
    "apiGroup": "rbac.authorization.k8s.io",
    "kind": "Role",
    "name": "credential-broker-collector-identity-read"
  },
  "subjects": [
    {
      "kind": "ServiceAccount",
      "name": "boss-managed-collector-broker",
      "namespace": "boss"
    }
  ]
}
```

If separately approved and activated, the binding would grant the
Role's two reads in `boss-dev` solely to
`system:serviceaccount:boss:boss-managed-collector-broker`. The proposal
lives in this document, outside the manifests and roster used by cluster
converge. Binding review precedes a separate activation step.
