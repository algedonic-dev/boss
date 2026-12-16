// Assignment fixtures answer the same canonical viewer/page witnesses
// as list_assignments, including filtering the own-only read before paging.
type Assignment = Readonly<{
  recovery_window?: unknown;
  owned_wait?: Readonly<{ owner: string; release?: unknown }>;
  step: Readonly<{ id: string; assignee_id?: string | null; spec_slug?: string | null; status?: string }>;
}>;

export function assignmentPage<T extends Assignment>(
  request: string,
  rows: readonly T[],
  viewer: Readonly<{ id: string; role: string; ids?: readonly string[] }> = { id: 'emp-david', role: 'platform-admin' },
) {
  const query = new URL(request).searchParams;
  // The current server always qualifies ordinary absence with null;
  // missing-field compatibility is an explicitly older-server fixture.
  const projected: readonly T[] = rows.map(row => ({ ...row, recovery_window: row.recovery_window ?? null }));
  if (query.get('for') !== 'me') return { data: projected, total: rows.length, truncated: false };
  const own = query.get('held') === 'own';
  const ids = viewer.ids ?? [viewer.id];
  // Mirror owned_wait_queue::route before the held/role selector's
  // final page: ready proofs belong to the wait's owner, even when
  // their actual assignee is another actor or nobody.
  const selected = projected.filter(row => {
    const routed = row.step.spec_slug === 'proven' && row.step.status === 'ready' && row.owned_wait;
    // A release reserved for the viewer adds the review to their queue
    // and takes it off nobody else's (boss-jobs reserved_for_assignee).
    if (row.owned_wait?.release && ids.includes(row.owned_wait.owner)) return true;
    if (routed) return ids.includes(routed.owner);
    return !own || ids.includes(row.step.assignee_id ?? '');
  });
  const offset = Number(query.get('offset'));
  const limit = Number(query.get('limit'));
  const more = offset + limit < selected.length;
  return {
    data: selected.slice(offset, offset + limit), total: selected.length,
    offset, limit, has_more: more, truncated: more || offset > 0,
    snapshot: 'a'.repeat(64),
    for: { ids, roles: own ? [] : [viewer.role], ...(own ? { held: 'own' } : {}) },
  };
}
