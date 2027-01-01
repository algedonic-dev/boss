// Generic adversarial backend mock for the route-crawl smoke spec
// (route-smoke.mocked.spec.ts). Every `/api/**` call is intercepted in
// the browser, so no backend is needed and the crawl is deterministic +
// CI-gateable.
//
// The fixtures are deliberately ADVERSARIAL: each data-bearing endpoint
// returns exactly one item with every OPTIONAL field OMITTED — mirroring
// serde `skip_serializing_if`, which sends `undefined`, not `null`. That
// is the shape that slipped past the happy-path fixtures and crashed
// StepDagEditor (omitted `terminal`) and would have caught the carrier
// type-lie. Unknown endpoints fall through to `[]` so every page still
// mounts.

import type { Page, Route } from '@playwright/test';
import { CRAWL_VENDOR } from '../fixtures/vendor';
import { assignmentPage } from './_assignmentPage';

// The crawl's product rows (50ab513c) went with /ux/products in step 1
// of design 01fa5bdf.
// The declared regions, so the empty leg below cannot list a region the
// alarms board does not expect (backlog 94c6ffd0: the list was typed out
// here and went stale the day a ninth region landed). REGION_NAMES is
// pinned to the server's REGIONS by regions.test.ts, so this is one
// definition deep.
// The map draws no edge list of its own since car R3 of design e765b3fc,
// so the borders and routes the empty leg answers are the shared test
// fixture's — the borders pinned equal to the server's by borders.test.ts.
import { REGION_NAMES } from '../../src/it/yard/regions';
import { BORDERS, routesPayload } from '../fixtures/yard';
import { claimsRead, nameOf, stationList, treeRead } from '../fixtures/station-tree';
import LIVE_RECORDING from './live-tenant-manifest.json' with { type: 'json' };

const json = (r: Route, body: unknown, status = 200): Promise<void> =>
  r.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

/// Every module id the SPA gates on (nav-catalog `module`, which since
/// backlog f9b43965 also answers for the route gate through
/// `moduleForRoute`, plus the Simulator tab and DebugGear), all on —
/// the playground tenant's manifest, in the shape the tenant contract
/// documents.
export const MODULES_ON: Readonly<Record<string, boolean>> = {
  calendar: true, equipment: true, exec: true, finance: true, 'marketing-assets': true,
  parts: true, qa: true, shipping: true, support: true, warehouse: true, shop: true, sim: true,
  // /finance's commerce sections (backlog 801b6a7a; finance/sections.ts).
  commerce: true,
};

/// The LIVE tenant's modules: the `modules` of the manifest the live
/// gateway served, read out of live-tenant-manifest.json — a RECORDING,
/// with the time it was taken and the read that took it, never a shape
/// typed here. MODULES_ON above is shaped so a module gate cannot be
/// seen at all — every gate answers "on" — which is how /ux/support
/// stayed gated on 'shipping' and labelled "Shipments" with no mocked
/// spec able to notice (backlog 5b2f3240, gap 10 of the /ux/support
/// audit). A spec that pins a gate "as live" installs this shape through
/// installTenantManifest, after installSmokeMocks.
///
/// This was a literal `{}` documented as the live manifest of
/// 2026-09-19, and it went on saying so after the instance began serving
/// eleven keys with exec, finance and support true — so every spec that
/// rendered "the live instance" rendered those three off, and the
/// products spec kept a second, correct copy beside it (41454ce1). A
/// mocked run cannot read the instance, so the recording cannot refresh
/// itself; what it can do is carry its date into every test title that
/// renders it, and be one file to overwrite — the body verbatim from the
/// read it names — after which every "as live" leg re-judges the page
/// against the new shape and fails by name where the page changed.
export const MODULES_LIVE: Readonly<Record<string, boolean>> = LIVE_RECORDING.body.modules;

/// When the recording above was taken (UTC, as `date -u` read it). Specs
/// put it in the titles of their live legs, so a reader of a run sees
/// how old "live" is.
export const LIVE_MANIFEST_RECORDED_AT: string = LIVE_RECORDING.recorded_at;

/// A manifest listing no modules: what the gateway answers when it finds
/// no tenant.toml (api.rs `tenant_manifest_now`), and what the live one
/// served until it did not. Every module is off. This is its own shape,
/// not "live", so a leg that means "nothing listed" keeps meaning it
/// whatever the recording says.
export const MODULES_NONE: Readonly<Record<string, boolean>> = {};

/// The manifest body a spec serves: the recording's body verbatim —
/// its display_name, tenant_id and labels, whatever the live gateway
/// sent — with only `modules` replaced by the shape the leg is about.
/// The name was typed five more times until backlog af138621: here as
/// 'Algedonic Ales'/'brewery', a tenant the instance stopped being, and
/// in four specs' own inline helpers as the live name. A recording that
/// changes now changes every one of them. `labels` defaults to empty
/// because the live body omits it when the tenant sets none.
export function tenantManifest(
  modules: Readonly<Record<string, boolean>>,
): Readonly<Record<string, unknown>> {
  return { labels: {}, ...LIVE_RECORDING.body, modules };
}

/// `GET /api/tenant/manifest` with the given modules — the one place a
/// spec says which tenant it is rendering for. Registered routes win in
/// reverse order, so calling this after installSmokeMocks replaces the
/// all-on manifest the crawl needs.
///
/// `inline: true` also carries it the way a SERVED page does: the
/// gateway inlines the manifest into index.html as
/// `window.__BOSS_TENANT_MANIFEST__` (5578e42d), so the shell is `ready`
/// before its first paint. The mocked dev-server does not inline, so a
/// leg that pins a gated page's first paint needs this; a leg that pins
/// the fetch fallback leaves it off.
export async function installTenantManifest(
  page: Page,
  modules: Readonly<Record<string, boolean>>,
  opts: Readonly<{ inline?: boolean }> = {},
): Promise<void> {
  const body = tenantManifest(modules);
  await page.route(/\/api\/tenant\/manifest$/, (r) => json(r, body));
  if (opts.inline) {
    await page.addInitScript((b) => {
      (globalThis as { __BOSS_TENANT_MANIFEST__?: unknown }).__BOSS_TENANT_MANIFEST__ = b;
    }, body);
  }
}

/// The department Classes 01-registries.sql seeds, as `/api/classes`
/// rows — the EMPLOYEE DRAWER's old department axis. NOTHING in the SPA
/// reads them any longer: the chrome bar stopped deriving its tabs from
/// them in dc5788ba, and the roster, the employee page, HR and the
/// policy flyout's scope picker in c87e3d6d, when the department
/// Classes retired and an employee's department became a row of
/// `DEPARTMENTS` below. Kept as the code list `DEPARTMENTS` is built
/// from, and as drawer rows a spec may still serve without effect.
export const DEPARTMENT_CLASSES: ReadonlyArray<Record<string, unknown>> = [
  ['it', 'IT'], ['executive', 'Executive'], ['sales', 'Sales'], ['service', 'Service'],
  ['refurb', 'Refurb'], ['qa', 'QA'], ['warehouse', 'Warehouse'], ['finance', 'Finance'],
  ['people', 'People'], ['support', 'Support'], ['marketing', 'Marketing'],
].map(([code, display_name], i) => ({
  subject_kind: 'employee', code, display_name, parent_code: null, member_attribute: 'department',
  metadata: {}, sort_order: (i + 1) * 10, retired_at: null,
}));

/// The departments registry as `GET /api/departments` serves it — the
/// chrome bar derives its tabs from these since dc5788ba, so a mock
/// with no departments is a bar with no department tabs. The codes of
/// the drawer above, derived rather than listed a second time, PLUS the
/// three demo departments the drawer does not carry and a crawled page
/// is owned by — production (Products), distribution (Shipments) and
/// maintenance (Equipment, Assets). Since car 2 of design 8c3e9599 a
/// page whose owning department is not a row renders not found, so a
/// mock roster without them would crawl three departments' pages as
/// not-found pages. The endpoint has already dropped retired rows and
/// sorted, so the wire carries neither field. Shared with the chrome
/// specs that mock no other backend.
export const DEPARTMENTS: ReadonlyArray<Record<string, unknown>> = [
  ...DEPARTMENT_CLASSES.map((c) => ({ code: c.code, display_name: c.display_name })),
  { code: 'production', display_name: 'Production' },
  { code: 'distribution', display_name: 'Distribution' },
  { code: 'maintenance', display_name: 'Maintenance' },
].map((d) => ({ ...d, function: 'operations' }));

/// `GET /api/departments` — the bare list, not the per-department
/// readiness read, which the SPA does not make.
export const DEPARTMENTS_ENDPOINT = /\/api\/departments(\?|$)/;

// Persona: one employee, role ceo ⇒ every route is visible.
const EMP = {
  id: 'emp-001', name: 'Demo CEO', email: 'ceo@demo', role: 'ceo',
  department: 'exec', hire_date: '2020-01-01', status: 'active',
  location: 'HQ', employment_type: 'full-time', skills: [], certifications: [],
};

// A Workflow whose first step OMITS `terminal` (the adversarial serde
// shape) and whose second carries one. Renders on the hub, atlas,
// workflows list, and the detail page.
const WORKFLOW = {
  kind: 'seasonal-release', version: 1, status: 'active', label: 'Seasonal Release',
  description: null, category: 'production', subject_kinds: ['asset'],
  steps: [
    { title: 'start', kind: 'generic', ready_when: 'true', title_template: '', sign_offs_required: [], authority_role: null, metadata_defaults: {} },
    { title: 'finish', kind: 'generic', ready_when: 'steps.start.done', terminal: { outcome: 'completed' }, title_template: '', sign_offs_required: [], authority_role: null, metadata_defaults: {} },
  ],
  metadata_schema: {}, metadata: {}, entitlements: {},
  owning_team: 'platform', authoring_job_id: null, created_at: '2026-01-01T00:00:00.000Z',
};

// A marketing asset with every OPTIONAL field omitted (kind, description,
// file_url, owner_id, *_at-by, supersedes_id). Required arrays present.
const MARKETING_ASSET = {
  id: 'ma-1', title: 'Brand deck', tags: [], linked_skus: [],
  linked_account_ids: [], linked_campaign_ids: [],
  created_at: '2026-01-01T00:00:00Z', updated_at: '2026-01-01T00:00:00Z',
};

// A shipment with `carrier` OMITTED — identity-first, no label yet.
const SHIPMENT = {
  id: 'sh-1', direction: 'outbound', status: 'in-transit', tracking_number: null,
  origin: 'HQ', destination: 'Depot', asset_ids: [], line_items: [],
  po_id: null, order_id: null, account_id: null,
  created_on: '2026-01-01', shipped_on: null, estimated_delivery: null, delivered_on: null,
};

/// The endpoints the app SHELL needs to paint at all: identity, the
/// tenant manifest and the taxonomy registries the nav resolves
/// visibility from. A crawl that breaks or empties every read still
/// keeps these up, because a crawl where nothing renders measures
/// nothing. Read by outage-crawl (every other read 500s) and
/// interaction-crawl's empty leg (every other read is `[]`); it lives
/// here, beside the fixtures it names, so the two legs cannot disagree
/// about what "the shell" is.
export const SHELL_ENDPOINTS: ReadonlyArray<RegExp> = [
  /\/api\/session$/,
  /\/api\/auth\/me$/,
  /\/api\/people$/,
  /\/api\/tenant\/manifest$/,
  /\/api\/classes(\?|$)/,
  /\/api\/subject-kinds$/,
  // The org chart the chrome bar's tabs come from (dc5788ba). A shell
  // read like the manifest and the Class registries beside it: a crawl
  // whose bar has lost its department tabs is measuring a different
  // page.
  DEPARTMENTS_ENDPOINT,
  // The station rows and the tree read under the root: the router places
  // every hosted page at its host station's address in that tree (backlog
  // 0bc2eb68), so a crawl whose tree is dark measures a not-found page,
  // not the page it asked for. Spelled here, not by STATIONS_TREE below,
  // which this array is evaluated before.
  /\/api\/stations(\?|$)/,
];

// Navigation records one shell observation. Every other API write belongs
// to the page, including another method or a child of this exact path.
export const SHELL_WRITES = [
  { method: 'POST', path: '/api/surface-opens' },
] as const;

export function isShellWrite(method: string, path: string): boolean {
  return SHELL_WRITES.some((write) => write.method === method && write.path === path);
}

export function isPageWrite(method: string, path: string): boolean {
  return method !== 'GET' && path.startsWith('/api/') && !isShellWrite(method, path);
}

export function pageWrites<T extends Readonly<{ method: string; path: string }>>(
  requests: ReadonlyArray<T>,
): ReadonlyArray<T> {
  return requests.filter((request) => isPageWrite(request.method, request.path));
}

/// The endpoints whose fixture is an OBJECT, not a list. Named once,
/// used below to route them and exported for interaction-crawl's empty
/// leg, which answers `[]` to every collection read and must let these
/// fall through to their (already empty, or seeded-detail) fixture: a
/// list where an object is due is a malformed read, not an empty one.
export const JOBS_LIVE = /\/api\/jobs\/live$/;
export const JOBS_SUMMARY = /\/api\/jobs\/summary(\?|$)/;
/// The queue read (`{data, total}`, boss-jobs list_assignments). My Day
/// tolerated a `[]` here; /ux/exec's "Waiting on you" parses the shape
/// and paints a list as a failed read, so the empty leg answers the
/// empty queue the server gives (page audit a1d62870, 2026-09-27).
export const JOBS_ASSIGNMENTS = /\/api\/jobs\/assignments(\?|$)/;
/// The per-kind ledger (`{ kinds }`, backlog 112c0535): /engineering/registry
/// reads a bare `[]` as a failed read, not as no packets ever.
export const JOBS_KINDS = /\/api\/jobs\/kinds$/;
/// The ops allowlist (`{ verbs }`, backlog 7aef2405): the Estate page's
/// "File an ops request" form reads a bare `[]` as a list it cannot read.
export const OPS_VERBS = /\/api\/jobs\/ops-verbs$/;
export const YARD_STATUS = /\/api\/yard\/status$/;
export const YARD_REGIONS = /\/api\/yard\/regions(\?|$)/;
export const YARD_FLOW = /\/api\/yard\/flow(\?|$)/;
export const YARD_BORDERS = /\/api\/yard\/borders(\?|$)/;
export const YARD_ROUTES = /\/api\/yard\/routes(\?|$)/;
export const YARD_MOVES = /\/api\/yard\/moves(\?|$)/;
export const YARD_MOVES_STREAM = /\/api\/yard\/moves\/stream(\?|$)/;
export const WORKFLOW_DETAIL = /\/api\/workflows\/[^/]+$/;
const WORKFLOW_SPEND = /\/api\/agent-runs\/cost(?:\?|$)/;
export const DISPATCHER_RULES = /\/api\/dispatcher\/rules$/;
export const GATEWAY_PERF = /\/api\/gateway\/perf$/;
export const MARKETING_ASSET_DETAIL = /\/api\/catalog\/marketing-assets\/[^/]+$/;
export const VIEW_RESULTS = /\/api\/views\/[^/]+\/results/;
/// What each View source offers (backlog 4a8939b5): one object the
/// composer reads its column picker, pushdown hint and scan ceiling
/// from. Under the `[]` catch-all the page reports a malformed read on
/// the failure marker — right for a broken backend, wrong for a floor.
export const VIEW_SOURCES = /\/api\/views\/sources$/;
/// The shape boss-views serves there, abridged to the fields the specs
/// read (query.rs `view_sources`; its own test pins the real one).
export const VIEW_SOURCES_FIXTURE = {
  scan_ceiling: 5000,
  sources: [
    {
      source: 'jobs',
      fields: ['id', 'kind', 'subject_kind', 'subject_id', 'title', 'owner_id', 'status', 'priority',
        'opened_on', 'closed_on', 'tags', 'created_at', 'partition', 'metadata'],
      pushable: [
        { field: 'kind', type: 'text' }, { field: 'status', type: 'text' },
        { field: 'owner_id', type: 'text' }, { field: 'created_at', type: 'timestamp' },
        { field: 'partition', type: 'text' }, { field: 'metadata', type: 'json' },
      ],
    },
    {
      source: 'steps',
      fields: ['id', 'job_id', 'kind', 'title', 'assignee_id', 'status', 'sort_order', 'blocked_by',
        'completed_on', 'notes', 'created_at', 'updated_at', 'metadata'],
      pushable: [
        { field: 'status', type: 'text' }, { field: 'kind', type: 'text' },
        { field: 'assignee_id', type: 'text' }, { field: 'metadata', type: 'json' },
      ],
    },
    {
      source: 'subjects',
      fields: ['kind', 'id', 'label', 'created_at', 'retired_at'],
      pushable: [
        { field: 'kind', type: 'text' }, { field: 'id', type: 'text' },
        { field: 'label', type: 'text' }, { field: 'created_at', type: 'timestamp' },
      ],
    },
    {
      source: 'events',
      fields: ['id', 'event_id', 'kind', 'source', 'timestamp', 'subject_kind', 'subject_id', 'payload'],
      pushable: [
        { field: 'kind', type: 'text' }, { field: 'source', type: 'text' },
        { field: 'subject_kind', type: 'text' }, { field: 'subject_id', type: 'text' },
        { field: 'timestamp', type: 'timestamp' }, { field: 'payload', type: 'json' },
      ],
    },
  ],
} as const;
export const SHIPMENT_DETAIL = /\/api\/shipping\/shipments\/[^/]+$/;
/// The persona's own employee record, the one detail row the crawls open
/// at /ux/people/emp-001 (backlog 1a83fe98). Spelled with the id rather
/// than `[^/]+`, because /api/people/accounts is a list, not a person.
export const EMPLOYEE_DETAIL = /\/api\/people\/emp-001$/;
/// ANY one person, for the floor's 404 (backlog d50e5828): one path
/// segment under /api/people. `accounts` is excluded because it is the
/// names and accounts are lists at that depth; every other single segment the
/// SPA asks for there is a person id (ownerNames.ts, EmployeePage.svelte).
/// A future read of a list at that depth 404s under the floor — loud, and
/// fixed by mocking it — where a person read used to get 200 [] quietly.
export const PERSON_DETAIL = /\/api\/people\/(?!(?:accounts|names)(\?|$))[^/?]+(\?|$)/;
/// The viewer's own people row, answered for each employee a spec signs
/// in as. The shell's session resolves the gateway probe's employee_id
/// by reading `/api/people/{id}` — one row, not the roster it used to
/// read and search (backlog b4f68a65) — so a spec that mocks a persona
/// answers that read beside its `/api/session`. Each route is spelled
/// with its id, like EMPLOYEE_DETAIL, so no list under /api/people/ is
/// answered with a person.
export async function servePeopleRows(
  page: Page,
  rows: ReadonlyArray<Readonly<{ id: string }>>,
): Promise<void> {
  for (const row of rows) {
    const id = encodeURIComponent(row.id).replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    await page.route(new RegExp(`/api/people/${id}$`), (r) => json(r, row));
  }
}

/// Answer the check a step page makes before it asks for a passkey
/// (backlog 4aac7fa7): `refused` is what the step's completion contract
/// says, null when nothing refuses it. The floor's `[]` is no judgement,
/// so a spec that completes a step on a passkey says which.
export async function serveCompletionCheck(
  page: Page,
  refused: string | null = null,
): Promise<{ asked: number }> {
  const seen = { asked: 0 };
  await page.route(/\/api\/jobs\/[^/]+\/steps\/[^/]+\/completion-check$/, (r) => {
    seen.asked += 1;
    return json(r, { contract: refused === null ? null : 'ledger-accepts-v1', refused });
  });
  return seen;
}

/// A policy answer as a spec states it: a decision, or a status the
/// check refuses with.
export type PolicyAnswer = 'allow' | 'deny' | number;

/// Sign the page in as EMP — the gateway's probe with its `policy_user`,
/// and EMP's people row — and answer every `POST /api/policy/check` with
/// `decide(action, resource)` (backlog 9dad102c: a write the web gates
/// on policy is hidden until the check allows it). Returns the checks the
/// page asked, as `action resource` strings. The floor answers an
/// unmocked check with `[]`, which is no decision, so a spec that signs
/// in without this sees every policy-gated write hidden.
export async function signInWithPolicy(
  page: Page,
  decide: (action: string, resource: string) => PolicyAnswer = () => 'allow',
): Promise<string[]> {
  await page.route(/\/api\/session$/, (r) => json(r, {
    username: EMP.email, employee_id: EMP.id, role: EMP.role, policy_user: { id: EMP.id, role: EMP.role },
  }));
  await page.route(EMPLOYEE_DETAIL, (r) => json(r, EMP));
  const asked: string[] = [];
  await page.route(/\/api\/policy\/check$/, (r) => {
    const body = JSON.parse(r.request().postData() ?? '{}') as { action: string; resource: string };
    asked.push(`${body.action} ${body.resource}`);
    const answer = decide(body.action, body.resource);
    if (typeof answer === 'number') return json(r, 'refused', answer);
    return json(r, answer === 'allow' ? { decision: 'allow', scope: 'all' } : { decision: 'deny', reason: 'no rule' });
  });
  return asked;
}
/// The audit log's size-and-growth read (boss-events AuditStats). The
/// fixture /operations/audit sat in DEFERRED waiting for ("snapshot .length
/// needs a faithful fixture"; page audit 65a273d5, gap 0398c4d0): a `[]`
/// here paints `undefined.toLocaleString()` and the page throws.
export const EVENTS_STATS = /\/api\/events\/stats$/;
/// The churn watchlist's scores, `{ accounts }` (RiskScoreListSchema):
/// a `[]` is a wrong shape the page reports on the failure marker.
export const RISK_SCORES = /\/api\/people\/accounts\/risk-scores(\?|$)/;
/// The audit log's live stream. Not an object, but not a list either: a
/// JSON `[]` is not an event stream, so the EventSource fails and the
/// page says the stream is down, on the failure marker (sweep c3e4edcc).
export const EVENTS_STREAM = /\/api\/events\/stream(\?|$)/;
/// The /finance statements (page audit 3f964c57, backlog e0732f75):
/// the fixtures the route sat in DEFERRED waiting for ("statements
/// .reduce needs object-shaped fixtures"). Each is a single object the
/// page reads fields off — under the `[]` catch-all the commerce
/// summary's `ar_aging.reduce`, AP aging's `total_invoice_count
/// .toLocaleString()` and every statement's `revenue.length` throw.
export const COMMERCE_SUMMARY = /\/api\/commerce\/summary$/;
export const AP_AGING = /\/api\/inventory\/ap-aging$/;
/// The `{ data: [...] }` envelopes the marshalling board and /engineering/architecture
/// read through the shared envelope reader (src/data/shape.ts,
/// backlog 67825067): a bare `[]` there is a malformed read the page
/// paints as its failure line, which is right for a broken backend and
/// wrong for the empty leg.
export const STATIONS_LOAD = /\/api\/stations\/load$/;
/// The station rows and the tree read under one (GET /api/stations[?under=]).
export const STATIONS_TREE = /\/api\/stations(\?|$)/;
/// The open claims (GET /api/claims), an object read.
export const CLAIMS_READ = /\/api\/claims(\?|$)/;
export const STATIONS_FLOW = /\/api\/stations\/flow(\?|$)/;
export const QUEUE_AGE = /\/api\/jobs\/queue-age$/;
/// Any one station's queue — the company station's page on /it reads
/// its root's (R3b, backlog 23a4b4d7). The design pair below is more
/// specific and is routed after it, so it wins for those two.
export const STATION_QUEUE = /\/api\/stations\/[^/]+\/queue$/;
/// And its summary, which a station's floor reads (backlog c66a9009).
export const STATION_QUEUE_SUMMARY = /\/api\/stations\/[^/]+\/queue\/summary(\?|$)/;
export const DESIGN_STATION_QUEUES = /\/api\/stations\/design-(review|decided)\/queue$/;
export const LEDGER_STATEMENTS =
  /\/api\/ledger\/(income-statement|balance-sheet|cash-flow|trial-balance|deferred-revenue-runoff|tax-liability)(\?|$)/;
/// The Financial accounts tab's one read (design 02894662): an object,
/// `{ as_of, data }`, never a bare list — under the `[]` catch-all the
/// tab would paint its failure line, which is right for a broken ledger
/// and wrong for the empty leg.
export const LEDGER_FINANCIAL_ACCOUNTS = /\/api\/ledger\/financial-accounts$/;
export const EMPTY_FINANCIAL_ACCOUNTS = { as_of: '2026-09-03T12:00:00Z', data: [] } as const;
export const EMPTY_COMMERCE_SUMMARY = {
  revenue_ttm: [], total_revenue_ttm_cents: 0, total_cogs_ttm_cents: 0,
  total_gross_margin_ttm_cents: 0, ar_aging: [], total_outstanding_cents: 0,
  total_invoice_count: 0, revenue_by_month: [], currency: 'USD',
} as const;
/// The /ux/assets counts (boss-assets' AssetsSummary). The page checks
/// its shape since backlog e1cb1ef3 and paints a `[]` as a failed read,
/// which is right for a broken backend and wrong for the empty leg — so
/// the floor answers the empty summary a registry with no assets gives:
/// every active phase counted, each at 0.
export const ASSETS_SUMMARY = /\/api\/assets\/summary$/;
export const EMPTY_ASSETS_SUMMARY = {
  phase_counts: ['registered', 'received', 'shipped', 'installed', 'out-for-service', 'decommissioned']
    .map((phase) => ({ phase, count: 0 })),
  total_systems: 0, in_field_count: 0, open_tickets_total: 0, sku_counts: [], warranty_expiring_30d: 0,
} as const;
export const EMPTY_AP_AGING = {
  buckets: [], total_outstanding_cents: 0, total_invoice_count: 0, currency: 'USD',
} as const;
/// The list reads the SPA takes through `fetchPaged`, which answer the
/// `{data, total, limit, offset}` envelope. Since backlog 0ef5e008 a 200
/// that is not the envelope is a FAILED read there — `normalise` used to
/// turn the catch-all's `[]` into an empty page, and a page painted that
/// as its empty source — so the floor and the empty leg answer these the
/// empty page a server with no rows gives. Each pattern stops at the
/// collection: `/api/assets/summary` and a detail path are other reads.
export const PAGED_ENDPOINTS: ReadonlyArray<RegExp> = [
  /\/api\/people\/accounts(\?|$)/,
  /\/api\/assets(\?|$)/,
  /\/api\/shipping\/shipments(\?|$)/,
  /\/api\/commerce\/invoices(\?|$)/,
  /\/api\/commerce\/open-ar(\?|$)/,
  // Every native Jobs listing is counted, including the generic list
  // and the department views. A bare [] is malformed, not empty.
  /\/api\/jobs\?/,
];
export const EMPTY_PAGE = { data: [], total: 0, limit: 0, offset: 0 } as const;
/// The inbox read (boss-messages `GET /api/messages/inbox/{id}`), which
/// is paged and narrowed by the server since backlog 74da899d.
export const INBOX_READ = /\/api\/messages\/inbox\/[^/?]+(\?.*)?$/;
type InboxRow = Readonly<{ kind: string; read_at: string | null }>;
/// What the server answers a read of `url` over `rows` (already in its
/// order, newest first): the rows `kind` and `unread=true` narrow to,
/// `limit` of them after `offset`, the narrowing's total, and every row
/// counted per kind in byte order of kind — the store's own rules, so a
/// spec's backend pages and filters as production does.
export function inboxPage<T extends InboxRow>(rows: ReadonlyArray<T>, url: string) {
  const q = new URL(url).searchParams;
  const kind = q.get('kind');
  const unread = q.get('unread') === 'true';
  const limit = Math.min(Math.max(Number(q.get('limit') ?? 100) || 1, 1), 1000);
  const offset = Number(q.get('offset') ?? 0) || 0;
  const narrowed = rows.filter((m) => (!kind || m.kind === kind) && (!unread || m.read_at === null));
  const kinds = [...new Set(rows.map((m) => m.kind))].sort().map((k) => ({
    kind: k,
    all: rows.filter((m) => m.kind === k).length,
    unread: rows.filter((m) => m.kind === k && m.read_at === null).length,
  }));
  return { data: narrowed.slice(offset, offset + limit), total: narrowed.length, limit, offset, kinds };
}
/// An inbox with nothing in it, as the server answers its first page.
export const EMPTY_INBOX = { data: [], total: 0, limit: 100, offset: 0, kinds: [] } as const;
/// The empty-but-valid body of each ledger statement (apps/web/src/finance
/// ledger.ts's types), keyed by the path LEDGER_STATEMENTS matched. The
/// cash-flow path answers two shapes, told apart by `?method=direct`.
export function emptyLedgerStatement(url: string): unknown {
  const u = new URL(url);
  const period = { from: '2026-01-01', to: '2026-09-03' };
  switch (u.pathname.split('/').pop()) {
    case 'income-statement':
      return { ...period, revenue: [], total_revenue_cents: 0, cogs: [], total_cogs_cents: 0,
        gross_profit_cents: 0, operating_expenses: [], total_operating_expenses_cents: 0,
        net_income_cents: 0, currency: 'USD' };
    case 'balance-sheet':
      return { as_of: '2026-09-03', assets: [], total_assets_cents: 0, liabilities: [],
        total_liabilities_cents: 0, equity: [], total_equity_cents: 0, imbalance_cents: 0,
        balanced: true, currency: 'USD' };
    case 'cash-flow':
      return u.searchParams.get('method') === 'direct'
        ? { ...period, method: 'direct', cash_in_from_customers_cents: 0, cash_out_to_vendors_cents: 0,
            cash_out_to_employees_cents: 0, cash_out_to_authorities_cents: 0, net_change_in_cash_cents: 0,
            gl_cash_pool_delta_cents: 0, gl_cash_1000_delta_cents: 0, reconciliation_gap_cents: 0,
            reconciled: true, currency: 'USD' }
        : { ...period, net_income_cents: 0, operating_activities: [], working_capital_adjustments: [],
            non_cash_adjustments: [], cash_from_operations_cents: 0, investing_activities: [],
            cash_from_investing_cents: 0, financing_activities: [], cash_from_financing_cents: 0,
            net_change_in_cash_cents: 0, cash_start_cents: 0, cash_end_cents: 0,
            reconciliation_gap_cents: 0, reconciled: true, currency: 'USD' };
    case 'trial-balance':
      return { as_of: '2026-09-03', rows: [], total_debits_cents: 0, total_credits_cents: 0,
        balanced: true, currency: 'USD' };
    case 'deferred-revenue-runoff':
      return { as_of: '2026-09-03', horizon_months: 12, deferred_account_balance_cents: 0,
        schedules_remaining_cents: 0, drift_cents: 0, months: [], beyond_horizon_cents: 0, currency: 'USD' };
    default:
      return { as_of: '2026-09-03', liabilities: [], accrued_filings: [], next_due: null, currency: 'USD' };
  }
}
/// The live read's figures on 2026-09-23 21:44Z (the audit's controls_md,
/// read 1), trimmed to two days and three kinds.
export const AUDIT_STATS = {
  total_rows: 384521,
  table_bytes: 515522560,
  oldest_at: '2026-09-16T23:54:00Z',
  newest_at: '2026-09-23T21:44:00Z',
  rows_last_24h: 78516,
  rows_last_7d: 420000,
  per_day: [
    { day: '2026-09-22', rows: 71000 },
    { day: '2026-09-23', rows: 73907 },
  ],
  top_kinds: [
    { kind: 'jobs.step.updated', rows: 120000 },
    { kind: 'dispatcher.rule.fired', rows: 60000 },
    { kind: 'credential.rotate.verified', rows: 3 },
  ],
} as const;
export const OBJECT_ENDPOINTS: ReadonlyArray<RegExp> = [
  JOBS_LIVE, JOBS_SUMMARY, JOBS_ASSIGNMENTS, YARD_STATUS, YARD_REGIONS, YARD_FLOW, YARD_BORDERS, YARD_ROUTES, YARD_MOVES, YARD_MOVES_STREAM, WORKFLOW_DETAIL, DISPATCHER_RULES, GATEWAY_PERF,
  WORKFLOW_SPEND,
  MARKETING_ASSET_DETAIL, VIEW_RESULTS, VIEW_SOURCES, SHIPMENT_DETAIL, EMPLOYEE_DETAIL, EVENTS_STATS, RISK_SCORES, EVENTS_STREAM,
  COMMERCE_SUMMARY, AP_AGING, LEDGER_STATEMENTS, LEDGER_FINANCIAL_ACCOUNTS, ASSETS_SUMMARY,
  STATIONS_LOAD, STATIONS_FLOW, QUEUE_AGE, DESIGN_STATION_QUEUES,
  // The tree floor /it draws (R3, backlog 23a4b4d7): `{ data }` and the
  // claims object, never a bare list.
  STATIONS_TREE, CLAIMS_READ, STATION_QUEUE, STATION_QUEUE_SUMMARY,
  // `{data, total}`, not a list: a bare `[]` here is the shape a wrong
  // endpoint answers, and the bar reads it as a failed roster rather
  // than an empty one — deliberately, so the org chart cannot go
  // missing quietly (libs/web-kit/src/nav.ts).
  DEPARTMENTS_ENDPOINT,
  // `{ kinds }`, the per-kind ledger /engineering/registry reads (112c0535).
  JOBS_KINDS,
  // `{ verbs }`, the ops allowlist the Estate page's form reads (7aef2405).
  OPS_VERBS,
];

/// The floor under every mocked spec's backend (backlog f88e7908,
/// 2026-09-19). Installed FIRST, so everything a spec registers after
/// it wins (routes match last-registered-first), it answers whatever
/// the spec did not: `[]` to any /api/** read, and the empty-but-valid
/// shape of its own endpoint where that shape is not a list. Without
/// it a spec that mocked only what it tested let the shell's reads
/// reach the dev-server — 403 misses across 16 paths per full run,
/// from five specs — and eight of those paths never showed in the old
/// connect noise because the proxy had no port for them.
///
/// What it does NOT do: mock an identity. `/api/session` stays with
/// the dev-server's own audit-readonly demo session, and `/api/auth/me`
/// answers 401 — the gateway's answer for that session, and what
/// SignInControl reads as "Sign in". A spec that needs a persona mocks
/// `/api/people` + `/api/session` itself (installSmokeMocks does). A
/// detail read for an id nothing seeded answers 404 — the server's own
/// answer for an id it does not hold — but ONLY for the detail paths
/// named in the loop at the end (a workflow, a marketing asset, a
/// shipment, a view's results, a person); every other single-resource
/// path still falls to the `[]` catch-all. People joined the loop on
/// 2026-09-26 (backlog d50e5828): until then an unseeded
/// /api/people/{id} answered 200 [] while this comment said 404. There
/// is no general "unknown id" 404, because a path's shape does not say
/// whether it is a detail or a list (/api/people/accounts is a list at
/// the depth a person sits). A spec that relies on a 404 for its
/// error-state rendering gets it from here rather than from the
/// dev-server's miss.
export async function installApiFloor(page: Page): Promise<void> {
  await page.route('**/api/**', (r) => json(r, []));

  // Identity probes: nobody. The SPA's 401 interceptor exempts
  // `/api/auth/*`, so this is the answer, not a redirect.
  await page.route(/\/api\/auth\/me$/, (r) => json(r, 'no session', 401));
  // The two /login availability probes (`.enabled === true` is the
  // read): neither door is offered.
  await page.route(/\/api\/auth\/(guest|oidc\/available)$/, (r) => json(r, { enabled: false }));

  // What the chrome asks on every mount.
  // The departments registry — the bar's tabs (dc5788ba). An object,
  // so the `[]` catch-all above would read as a failed roster.
  await page.route(DEPARTMENTS_ENDPOINT, (r) => json(r, { data: DEPARTMENTS, total: DEPARTMENTS.length }));
  // The unread badge: `{ count }` (boss-messages' UnreadResponse).
  await page.route(/\/api\/messages\/unread\/[^/]+(\?|$)/, (r) => json(r, { count: 0 }));
  // The inbox: an empty page of the `{data, total, …, kinds}` envelope.
  // A bare `[]` is the shape the read answered before it was paged
  // (74da899d), and the page reads it as a failed read.
  await page.route(INBOX_READ, (r) => json(r, inboxPage([], r.request().url())));
  // The route-open record: a fire-and-forget POST the API answers 204.
  await page.route(/\/api\/surface-opens$/, (r) => r.fulfill({ status: 204 }));
  // Server-sent streams (the sim clock, a job's, the event pulse's): a
  // 204 fails the EventSource cleanly — no reconnect — so the client
  // falls back to its poll, which the objects below answer.
  await page.route(/\/api\/.+\/stream(\?|$)/, (r) => r.fulfill({ status: 204 }));
  // Except the audit log's, the one stream whose refusal a page reports
  // as a failed read: its "Live stream down" line wears the failure
  // marker since sweep c3e4edcc, so under the 204 the empty leg found a
  // marker on a healthy backend. A well-formed empty stream that ends
  // instead — the browser waits `retry` to reconnect, and the page says
  // it is reconnecting, which is no failure.
  await page.route(EVENTS_STREAM, (r) =>
    r.fulfill({
      status: 200,
      headers: { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' },
      body: 'retry: 3600000\n\n',
    }),
  );

  // Live job state (objects, not lists — `[]` would break these).
  await page.route(JOBS_LIVE, (r) => json(r, { counts: {}, open_total: 0, recent: [], sim_clock: {} }));
  await page.route(JOBS_SUMMARY, (r) => json(r, { counts: {}, total: 0 }));
  // The per-kind ledger (112c0535): `{ kinds }`, because the registry
  // reads a bare `[]` as a failed read rather than as no packets ever.
  await page.route(JOBS_KINDS, (r) => json(r, { kinds: [] }));
  // The ops allowlist the Estate page's "File an ops request" form reads
  // (backlog 7aef2405): `{ verbs }`, because the form reads a bare `[]`
  // as a list it cannot read and says so on the failure marker.
  await page.route(OPS_VERBS, (r) => json(r, { verbs: [] }));
  // The churn watchlist's scores: `{ accounts }` (RiskScoreListSchema).
  // Under the `[]` catch-all the page parses a wrong shape and says so on
  // the failure marker (sweep c3e4edcc) — right for a broken backend,
  // wrong for the empty leg.
  await page.route(RISK_SCORES, (r) =>
    json(r, { accounts: [], total_scored: 0, scored_as_of: null, stale_after_hours: 26 }));
  // The yard status read-model (object, not a list). An empty-but-well-
  // formed payload so the page renders its "no trains / no cars" states.
  await page.route(YARD_STATUS, (r) =>
    json(r, {
      trains: [], dock: [], recent: [], stranded: [],
      boarding: { dock_threshold: null, cooldown_minutes: null, at_times: [], dock_depth: 0, threshold_met: null, summary: 'No boarding cadence is configured.' },
      gates: { capacity: 3, active: [] },
      garage: [],
      policy: { stall_hours: null, max_red_trains: null },
      now: '2026-09-03T12:00:00Z',
    }),
  );

  // The station tree floor /it draws since R3 of the transit-map
  // retirement (backlog 23a4b4d7): the station rows, the tree read under
  // the root, and the open claims — the shared fixture's, so the empty
  // leg draws every card rather than a failed read.
  await page.route(STATIONS_TREE, (r) => {
    const under = new URL(r.request().url()).searchParams.get('under');
    return json(r, under === null ? stationList() : treeRead(nameOf(under)));
  });
  await page.route(CLAIMS_READ, (r) => json(r, claimsRead([])));
  // The IT system map's regions (design 0524fc95, car 2): the /it
  // landing reads this ONE endpoint. An empty-but-well-formed map —
  // one region per declared territory, each clear with a count of 0 and
  // a trend with no samples — so the page draws every card and the
  // crawl walks every door. Under the `[]` catch-all the page would
  // render a failure line (a list where the map is due is a malformed
  // read), which is right for an outage and wrong for the empty leg.
  await page.route(YARD_FLOW, (r) => json(r, { state: 'ready', as_of: '2026-09-03T12:00:00Z', window_hours: 24, why: null }));
  await page.route(YARD_REGIONS, (r) =>
    json(r, {
      window_hours: 24,
      now: '2026-09-03T12:00:00Z',
      regions: REGION_NAMES.map((name) => ({
        name, count: 0, state: 'clear', why: 'nothing here',
        trend: { metric: 'nothing measured', unit: 'per day', current: null, previous: null, samples: 0, previous_samples: 0 },
      })),
    }),
  );
  // The map's RAILS (design d2154293, car 2), for the same reason: the
  // empty leg is a quiet border per hop the server answers, not a failed
  // read.
  await page.route(YARD_BORDERS, (r) =>
    json(r, {
      window_hours: 24,
      now: '2026-09-03T12:00:00Z',
      borders: BORDERS.map(({ from, to }) => ({
        from, to, crossing: 'nothing measured', state: 'clear', why: 'nothing waiting',
        rate: { metric: 'crossings', unit: 'per day', current: 0, previous: 0, samples: 0, previous_samples: 0 },
        last_crossed: null, waiting: 0, holds: [],
        machine: { name: 'nothing', kind: 'actors', last_fired: null, silent_for_minutes: null,
          expected_every_minutes: null, silent: null, why: 'no firing recorded' },
      })),
    }),
  );

  // The map's ROUTES (design e765b3fc, car R3): the transit map draws
  // exactly what this read serves, so the empty leg answers the shared
  // fixture's — the live shape of 2026-09-26 — rather than a failed read.
  await page.route(YARD_ROUTES, (r) => json(r, routesPayload()));
  // Live motion is the default after graduation. Its empty leg has a
  // real baseline, not the catch-all's malformed bare array.
  await page.route(YARD_MOVES, (r) => json(r, { moves: [], latest_seq: 0 }));
  await page.route(YARD_MOVES_STREAM, (r) => r.fulfill({
    contentType: 'text/event-stream',
    body: 'retry: 3600000\nevent: resync\ndata: {"frame":"resync","seq":0,"reason":"empty fixture baseline"}\n\n',
  }));

  // The other object reads, empty; the detail reads, absent.
  await page.route(DISPATCHER_RULES, (r) => json(r, { rules: [], handler_emits: {}, system_edges: [] }));
  await page.route(GATEWAY_PERF, (r) => json(r, { endpoints: [], window_started_at: '2026-01-01T00:00:00Z' }));
  await page.route(EVENTS_STATS, (r) => json(r, {
    total_rows: 0, table_bytes: 0, oldest_at: null, newest_at: null,
    rows_last_24h: 0, rows_last_7d: 0, per_day: [], top_kinds: [],
  }));
  await page.route(JOBS_ASSIGNMENTS, (r) => json(r, assignmentPage(r.request().url(), [], EMP)));
  await page.route(COMMERCE_SUMMARY, (r) => json(r, EMPTY_COMMERCE_SUMMARY));
  await page.route(AP_AGING, (r) => json(r, EMPTY_AP_AGING));
  await page.route(LEDGER_STATEMENTS, (r) => json(r, emptyLedgerStatement(r.request().url())));
  await page.route(LEDGER_FINANCIAL_ACCOUNTS, (r) => json(r, EMPTY_FINANCIAL_ACCOUNTS));
  await page.route(ASSETS_SUMMARY, (r) => json(r, EMPTY_ASSETS_SUMMARY));
  // The paged list reads, an empty page each (see PAGED_ENDPOINTS). GET
  // only: a POST to a collection path (an invoice create) is a write the
  // floor has no answer for beyond the catch-all's.
  for (const paged of PAGED_ENDPOINTS) {
    await page.route(paged, (r) =>
      r.request().method() === 'GET' ? json(r, EMPTY_PAGE) : r.fallback());
  }
  // The envelope reads, well-formed and empty: every station answered
  // and nothing stands, so the board paints its clear state and the
  // design page its two empty lines (backlog 67825067).
  await page.route(STATIONS_LOAD, (r) => json(r, { data: [], total: 0, distinct_packets: 0 }));
  await page.route(STATIONS_FLOW, (r) => json(r, { window_hours: 24, as_of: '2026-09-03T12:00:00Z', data: [] }));
  await page.route(QUEUE_AGE, (r) => json(r, { data: [], total: 0, now: '2026-09-03T12:00:00Z' }));
  await page.route(STATION_QUEUE, (r) => {
    const station = decodeURIComponent(/\/api\/stations\/([^/]+)\/queue$/.exec(new URL(r.request().url()).pathname)?.[1] ?? '');
    return json(r, { station, kind: 'group', discipline: [], total: 0, data: [], steps: {} });
  });
  await page.route(STATION_QUEUE_SUMMARY, (r) => {
    const station = decodeURIComponent(new URL(r.request().url()).pathname.split('/')[3] ?? '');
    return json(r, {
      station, as_of: '2026-09-03T12:00:00Z', total: 0, moved_at: null, rows: [], by_priority: {},
      age_bands: ['under a day', '1 to 7 days', '8 to 30 days', 'over 30 days'].map((label) => ({ label, count: 0, ids: [] })),
    });
  });
  await page.route(DESIGN_STATION_QUEUES, (r) => {
    const station = /design-(review|decided)/.exec(r.request().url())?.[0] ?? 'design-review';
    return json(r, { station, kind: 'group', discipline: [], total: 0, data: [], steps: {} });
  });
  for (const detail of [WORKFLOW_DETAIL, MARKETING_ASSET_DETAIL, SHIPMENT_DETAIL, VIEW_RESULTS, PERSON_DETAIL]) {
    await page.route(detail, (r) => json(r, 'not found', 404));
  }
  await page.route(WORKFLOW_SPEND, (r) => {
    const query = new URL(r.request().url()).searchParams;
    return json(r, {
      workflow_kind: query.get('workflow_kind'),
      since: query.get('since'),
      summary: { runs: 0 },
      protocols: { by_protocol: [] },
    });
  });
  // The Views composer's sources (an object; see VIEW_SOURCES).
  await page.route(VIEW_SOURCES, (r) => json(r, VIEW_SOURCES_FIXTURE));
}

export async function installSmokeMocks(page: Page): Promise<void> {
  // Strip the bun dev-server HMR overlay. Identity comes from the
  // mocked `/api/session` below, not from anything stored client-side.
  await page.addInitScript(() => {
    setInterval(() => document.querySelector('bun-hmr')?.remove(), 200);
  });

  // The floor FIRST (lowest priority): every read the fixtures below
  // do not name still resolves, so the page mounts. Routes registered
  // later take precedence.
  await installApiFloor(page);

  await page.route(/\/api\/inventory\/vendors(\?|$)/, (r) =>
    r.request().method() === 'GET' ? json(r, [CRAWL_VENDOR]) : r.fallback());

  // Identity / session: a persona, so `/api/auth/me` is someone.
  await page.route(/\/api\/people$/, (r) => json(r, [EMP]));
  await page.route(/\/api\/people\/names$/, (r) => json(r, [{ id: EMP.id, name: EMP.name, role: EMP.role }]));
  await page.route(EMPLOYEE_DETAIL, (r) => json(r, EMP));
  await page.route(/\/api\/session$/, (r) => json(r, {}));
  await page.route(/\/api\/auth\/me$/, (r) => json(r, {}));

  // Workflow registry + the adversarial kind (omitted-terminal step).
  await page.route(/\/api\/workflows$/, (r) => json(r, [WORKFLOW]));
  await page.route(WORKFLOW_DETAIL, (r) => json(r, WORKFLOW));
  await page.route(/\/api\/workflows\/[^/]+\/versions$/, (r) => json(r, [WORKFLOW]));
  await page.route(/\/api\/jobs\/step-types$/, (r) => json(r, [
    { kind: 'generic', label: 'Generic', category: 'generic', ux: 'inline', description: '' },
    { kind: 'task', label: 'Task', category: 'generic', ux: 'inline', description: '' },
  ]));
  await page.route(/\/api\/jobs\/step-plugins$/, (r) => json(r, [
    { kind: 'demo', label: 'Demo', category: 'generic', version: 1, frontend_url: '/plugins/demo.js', owning_team: 'platform' },
  ]));

  // Dispatcher cascade.
  // Two rows: an event-triggered rule, and a SCHEDULED one shaped like
  // the real registry's — `schedule` and NO `on_event` (the registry is
  // on_event XOR schedule), with a tenant `source`. The first nightly
  // playground crawl (car 01180167, 2026-09-18) found the cascade page
  // throwing on that shape while this mock, then one row that always
  // carried on_event, rendered it green (backlog ee86a789).
  await page.route(DISPATCHER_RULES, (r) => json(r, {
    rules: [
      { name: 'r1', on_event: 'step.done.task', when: null, do: [{ handler: 'h1', args: {} }], version: 1, source: 'product' },
      { name: 'sweep-daily', schedule: { cadence: 'daily', anchor_date: '2026-09-09' }, when: null, do: [{ handler: 'h1', args: {} }], version: 1, source: 'tenant:brewery', authored: false, why: null },
    ],
    handler_emits: { h1: ['x.y'] }, system_edges: [],
  }));

  // Taxonomy registries (Subjects & Classes + System Model hub).
  await page.route(/\/api\/subject-kinds$/, (r) => json(r, [
    { kind: 'person', label: 'Person', parent_kind: null, description: null, owning_team: 'platform', metadata: {}, sort_order: 1, retired_at: null },
    { kind: 'employee', label: 'Employee', parent_kind: 'person', description: null, owning_team: 'platform', metadata: {}, sort_order: 1, retired_at: null },
  ]));
  // Class row with `retired_at` OMITTED (adversarial), plus the
  // platform's own department rows (the chrome bar's tabs).
  await page.route(/\/api\/classes(\?|$)/, (r) => json(r, [
    { subject_kind: 'employee', code: 'ceo', display_name: 'CEO', parent_code: null, member_attribute: 'role', metadata: {}, sort_order: 1 },
    ...DEPARTMENT_CLASSES,
  ]));

  // Gateway perf histogram (PerfPage iterates `.endpoints`).
  await page.route(GATEWAY_PERF, (r) => json(r, { endpoints: [], window_started_at: '2026-01-01T00:00:00Z' }));

  // Audit tail (the event pulse).
  await page.route(/\/api\/events\/tail(\?|$)/, (r) => json(r, [
    { event_id: 'e1', timestamp: '2026-01-01T00:00:00Z', source: 'jobs', kind: 'jobs.step.updated', payload: {} },
  ]));

  // Marketing assets (optionals omitted).
  await page.route(/\/api\/catalog\/marketing-assets(\?|$)/, (r) => json(r, [MARKETING_ASSET]));
  await page.route(/\/api\/catalog\/marketing-assets\/[^/]+\/history$/, (r) => json(r, []));
  await page.route(MARKETING_ASSET_DETAIL, (r) => json(r, MARKETING_ASSET));

  // Shipments (carrier omitted).
  // Views — the Home composer surface. Two rows so the crawler renders
  // both visibility badges, and a results payload with `truncated` set
  // so the ceiling warning is exercised rather than only the happy path.
  // The tenant manifest now carries the tenant's own name, which the
  // chrome bar renders. Mocked so the brand assertions below have
  // something deterministic to read. A module is on only when listed
  // true (ce68f137), so the playground persona lists every module the
  // SPA gates — the crawl has to reach the pages behind them.
  await installTenantManifest(page, MODULES_ON);
  await page.route(/\/api\/views(\?|$)/, (r) =>
    json(r, [
      {
        id: 'view-1', owner_id: 'emp-1', title: 'Open jobs', source: 'jobs',
        filter: 'status = "open"', columns: ['id', 'status'], layout: 'table',
        visibility: 'private', created_at: '2026-08-01T00:00:00Z',
        updated_at: '2026-08-01T00:00:00Z',
      },
      {
        id: 'view-2', owner_id: 'emp-other', title: 'Recent events', source: 'events',
        filter: '', columns: [], layout: 'count', visibility: 'shared',
        created_at: '2026-08-01T00:00:00Z', updated_at: '2026-08-01T00:00:00Z',
      },
    ]),
  );
  await page.route(VIEW_RESULTS, (r) =>
    json(r, {
      view_id: 'view-1', source: 'jobs', layout: 'table',
      rows: [{ id: 'j-1', status: 'open' }],
      matched: 1, truncated: false, scope: 'all',
    }),
  );
  // The envelope the server answers: a bare list here is a failed read
  // to `fetchPaged` since backlog 0ef5e008 (see PAGED_ENDPOINTS).
  await page.route(/\/api\/shipping\/shipments(\?|$)/, (r) =>
    json(r, { data: [SHIPMENT], total: 1, limit: 1000, offset: 0 }));
  await page.route(SHIPMENT_DETAIL, (r) => json(r, SHIPMENT));
}
