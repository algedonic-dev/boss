// The account shape `GET /api/people/accounts` answers. A server type.

export type Account = {
  id: string;
  // Identity-first: only `id` is guaranteed. Every descriptive field is
  // enriched after the account exists, so each is nullable until set.
  name: string | null;
  director: string | null;
  city: string | null;
  state: string | null;
  // An (account, tier) Class code — a tenant adds a tier as one Class
  // row, so no closed union can name them (backlog d2c9e79f). `null`
  // is untiered, until classified.
  tier: string | null;
  customer_since: string | null;
  territory_rep_id: string | null;
};
