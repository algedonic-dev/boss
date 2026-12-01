// Account API reads — plain async functions (not Svelte-specific).

import type { Account } from './types';
import { fetchPaged, type PagedResult } from '../data/paginated';

/// The account directory, one bounded page. `GET /api/people/accounts`
/// answered an unbounded bare array until backlog 2d1d298e
/// (2026-09-23), so seven pages each special-cased its shape and none
/// could tell a capped list from a complete one. It now answers the
/// `{data, total, limit, offset}` envelope; read it here, and render an
/// OverflowBanner on `isCapped(page)`. 1000 is the service's
/// MAX_LIST_LIMIT — a larger ask is clamped, and the envelope's own
/// `limit` and `total` stay truthful either way, so the banner does
/// not depend on this number matching the server's.
export const ACCOUNTS_LIST_URL = '/api/people/accounts?limit=1000';

export function fetchAccountsPage(): Promise<PagedResult<Account>> {
  return fetchPaged<Account>(ACCOUNTS_LIST_URL);
}
