def text: type == "string" and length > 0;
def summary:
    {apiVersion,kind,name:.metadata.name,namespace:.metadata.namespace,
        uid:.metadata.uid,resourceVersion:.metadata.resourceVersion};
def identity($api; $kind; $name; $namespace):
    type == "object" and .apiVersion == $api and .kind == $kind
    and .metadata.name == $name and .metadata.namespace == $namespace
    and (.metadata.uid | text) and (.metadata.resourceVersion | text);
def namespaced_orphan:
    identity("longhorn.io/v1beta2"; "Orphan"; .metadata.name; "longhorn-system")
    and (.metadata.name | text);
if all([$node_doc,$namespace,$manager,$crd,$orphans,$lhnode][]; length == 1)
then . else error("one document per fixed read required") end
| $node_doc[0] as $n | $namespace[0] as $ns | $manager[0] as $m
| $crd[0] as $c | $orphans[0] as $o | $lhnode[0] as $l
| if ($n | identity("v1"; "Node"; $node; null)
        and ([.status.addresses[]? | select(.type == "InternalIP") | .address] == [$address]))
    and ($ns | identity("v1"; "Namespace"; "longhorn-system"; null))
    and ($m | identity("apps/v1"; "DaemonSet"; "longhorn-manager"; "longhorn-system")
        and (.spec.template.spec.containers | type == "array")
        and any(.spec.template.spec.containers[]; .name == "longhorn-manager" and (.image | text)))
    and ($c | identity("apiextensions.k8s.io/v1"; "CustomResourceDefinition"; "orphans.longhorn.io"; null)
        and .spec.group == "longhorn.io" and .spec.scope == "Namespaced"
        and .spec.names.plural == "orphans" and .spec.names.kind == "Orphan"
        and .spec.names.listKind == "OrphanList" and (.spec.versions | type == "array")
        and ([.spec.versions[] | select(.name == "v1beta2" and .served == true
            and (.schema.openAPIV3Schema | type == "object"))] | length == 1))
    and ($o | type == "object" and .apiVersion == "longhorn.io/v1beta2"
        and (.kind == "OrphanList" or .kind == "List")
        and (.metadata.resourceVersion | text)
        and (.metadata.continue == null or .metadata.continue == "")
        and (.metadata.remainingItemCount == null or .metadata.remainingItemCount == 0)
        and (.items | type == "array") and all(.items[]; namespaced_orphan)
        and ([.items[].metadata.uid] | unique | length) == (.items | length)
        and ([.items[].metadata.name] | unique | length) == (.items | length))
    and ($l | identity("longhorn.io/v1beta2"; "Node"; $node; "longhorn-system"))
  then {
    state:"observed", collection_started_at:$started, collection_finished_at:$finished,
    scope:{node:$node,registry_address:$address,orphans:"complete longhorn-system namespace, all nodes"},
    coverage:"Sequential native documents, not an atomic snapshot. Node nodeInfo is reported metadata. Manager DaemonSet is desired specification, not executing image/version. No Talos or APIserver version handshake.",
    attribution:{allocated_bytes:"UNKNOWN",remainder_bytes:"UNAVAILABLE",
        reason:"No compatible disjoint actual-allocation measurements or common filesystem/time proof; orphan counts and volume sizes are not allocated bytes."},
    raw_document_semantics:"Base64 retains exact command stdout and stderr, not HTTP wire bytes. The orphan list uses fixed get --raw; other documents are kubectl re-serializations. Identity summaries are parsed views; allocation fields are not decoded or summed. Complete command output is stored once, without jq numeric or lexical normalization.",
    raw_documents_base64:{node:$node_b64,namespace:$namespace_b64,manager_desired:$manager_b64,
        orphan_crd:$crd_b64,orphans:$orphans_b64,longhorn_node:$lhnode_b64},
    raw_stderr_base64:{node:$node_err,namespace:$namespace_err,manager_desired:$manager_err,
        orphan_crd:$crd_err,orphans:$orphans_err,longhorn_node:$lhnode_err},
    identities:{node:($n|summary),namespace:($ns|summary),manager_desired:($m|summary),
        orphan_crd:($c|summary),orphans:($o|summary),longhorn_node:($l|summary)}
  }
  else error("named native identities, address, served v1beta2 schema or complete orphan collection mismatch") end
