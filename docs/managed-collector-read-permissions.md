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
rule grants a read of the one named object.

The existing credential broker runs inside the BOSS Deployment as
`system:serviceaccount:boss:boss`. The [Deployment manifest](../infra/cluster/manifests/boss.yaml)
sets that identity for the whole pod, and the [existing broker bindings](../infra/cluster/manifests/boss-credential-broker.yaml)
target it. Before binding this Role, a separate review must identify
the dedicated broker ServiceAccount and the workload that runs as it.
Live authorization, broker caller wiring, and the issuer and credential
authorization steps are separate work.
