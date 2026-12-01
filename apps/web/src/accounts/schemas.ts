// Runtime schema for the accounts API read the churn watchlist makes.
//
// See `apps/web/src/data/parseResponse.ts` for the helper.

import { z } from '../data/parseResponse';

/// The watchlist's risk scores (`GET /api/accounts/risk-scores`).
///
/// WHY THIS EXISTS. WatchlistPage cast the payload —
/// `(await r.json()) as { accounts: RiskScore[] }` — and then read
/// `.length` off the result. A response without an `accounts` key made
/// `scores` undefined and the page died with "Cannot read properties of
/// undefined (reading 'length')", which is precisely the failure
/// parseResponse.ts was written about (feedback 2fe1c8c1). The page's
/// own old comment had predicted it.
///
/// `factors` is REQUIRED, with the four keys the page reads. It was
/// `optional()` and a bag of unknowns, on the claim that the page
/// tolerates absent keys — it does not: WatchlistPage sorts and renders
/// `s.factors.*` unguarded, so a row without factors parsed clean and
/// then threw a TypeError in render, past the try that sets the error
/// state (backlog 4b981df2; page audit 08b0c4f8 GAP 10, 2026-09-23).
/// The server always sends all four (boss-accounts `RiskFactors`; a
/// prediction without factors is a 500 there), so a row missing one is
/// a wrong shape and the page says so. Keys the page does not read are
/// still stripped, not refused — a backend adding a signal must not
/// become a hard parse failure.
export const RiskFactorsSchema = z.object({
  days_since_last_invoice: z.number().nullable(),
  open_ticket_count: z.number(),
  has_active_contract: z.boolean(),
  days_since_last_note: z.number().nullable(),
});

export const RiskScoreSchema = z.object({
  account_id: z.string(),
  account_name: z.string(),
  score: z.number(),
  top_factor: z.string(),
  factors: RiskFactorsSchema,
  /// The prediction's own `created_at`, and whether it is older than
  /// the list's `stale_after_hours` — judged by the server, so every
  /// reader agrees on which scores are stale (backlog 8ddaefcd).
  scored_at: z.string(),
  stale: z.boolean(),
});

/// `total_scored` is REQUIRED: every score at or above the cutoff,
/// counted before the server's limit. The schema dropped it and the page
/// counted the rows it got, so a 200-row cap read as "200 accounts
/// scored" (backlog 9269d612; page audit 08b0c4f8 GAP 8). The server
/// always sends it (boss-accounts `RiskScoreList`).
///
/// `scored_as_of` and `stale_after_hours` are REQUIRED for the same
/// reason: the read carried no time, so scores from a batch that
/// stopped weeks ago painted exactly like last night's (backlog
/// 8ddaefcd; page audit 08b0c4f8 GAP 12). `scored_as_of` is the newest
/// prediction across every scored account, null only when there is none.
export const RiskScoreListSchema = z.object({
  accounts: z.array(RiskScoreSchema),
  total_scored: z.number().int().nonnegative(),
  scored_as_of: z.string().nullable(),
  stale_after_hours: z.number().int().positive(),
});
