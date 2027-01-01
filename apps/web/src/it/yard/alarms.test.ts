import { describe, expect, it } from 'bun:test';
import { parseRegions, REGION_NAMES, regionHref, type AlarmPlan, type Region, type Regions } from './regions';
import { alarmsOf, planText } from './alarms';

// The alarms board's rule, moved out of transit.ts when the transit map
// retired (R3, backlog 23a4b4d7). The order is the declared regions'
// (REGION_NAMES), never a hand-placed station list.

const region = (name: string, over: Partial<Region> = {}): Region => ({
  name,
  count: 2,
  bound: null,
  bound_kind: null,
  unit: 'cars parked',
  state: 'clear',
  why: 'fine',
  band: null,
  trend: { metric: 'm', unit: 'u', current: null, previous: null, samples: 0, previous_samples: 0 },
  kpi: [],
  machines: [],
  places: [],
  ...over,
});

const read = (regions: ReadonlyArray<Region>): Regions => ({
  window_hours: 24,
  regions,
  now: '2026-09-24T22:15:00Z',
  thirds: [],
  machines: null,
  plant: [],
});

const OVER: Readonly<Record<string, Partial<Region>>> = {
  shed: { state: 'troubled', why: '9 of 10 open past 24h' },
  receiving: { state: 'attention', why: '80 packets standing' },
  publish: { state: 'troubled', why: 'a pull request open 26 hours' },
  'shop-floor': { state: 'troubled', why: '1 run finished and not reported' },
};

describe('the alarms board', () => {
  it("lists every non-clear station with the server's why — troubled first, then attention, in declared order", () => {
    const alarms = alarmsOf(read(REGION_NAMES.map((n) => region(n, OVER[n]))));
    expect(alarms.map((a) => [a.name, a.state])).toEqual([
      ['shed', 'troubled'],
      ['shop-floor', 'troubled'],
      ['publish', 'troubled'],
      ['receiving', 'attention'],
    ]);
    expect(alarms[0]!.why).toBe('9 of 10 open past 24h');
    expect(alarms[1]!.label).toBe('shop floor');
  });

  it('a declared station the read did not carry is an alarm, never a quiet station', () => {
    const alarms = alarmsOf(read(REGION_NAMES.filter((n) => n !== 'dock').map((n) => region(n))));
    expect(alarms.map((a) => [a.name, a.state])).toEqual([['dock', 'troubled']]);
    expect(alarms[0]!.why).toContain('no reading');
  });

  it('labels the yard aggregate as station waits and keeps its existing alarm link', () => {
    const regions = REGION_NAMES.map((name) =>
      name === 'marshalling' ? region(name, { state: 'attention' }) : region(name),
    );
    const [alarm] = alarmsOf(read(regions));
    expect(alarm?.label).toBe('station waits');
    expect(alarm && regionHref(alarm.name)).toBe('/alarms?at=marshalling');
  });

  it('a region the read carries beyond the declared ones still raises its alarm', () => {
    const alarms = alarmsOf(read([...REGION_NAMES.map((n) => region(n)), region('new-room', { state: 'attention', why: 'new' })]));
    expect(alarms.map((a) => a.name)).toEqual(['new-room']);
  });

  it('a full station is no alarm — at capacity and moving is the good state (design e765b3fc §4a)', () => {
    const alarms = alarmsOf(read(REGION_NAMES.map((n) => (n === 'gates' ? region('gates', { state: 'full', why: 'at its capacity, and moving' }) : region(n)))));
    expect(alarms).toEqual([]);
  });

  it('is empty when every station is clear', () => {
    expect(alarmsOf(read(REGION_NAMES.map((n) => region(n))))).toEqual([]);
  });
});

// WHO HAS LOOKED INTO IT, AND BY WHEN (feedback 67ad35e5, design 1ef7c771).
describe('the plan on an alarm', () => {
  const NOW = Date.parse('2026-10-23T12:00:00Z');
  const plan = (over: Partial<AlarmPlan> = {}): AlarmPlan => ({
    plans: 1, packet: 'p1', owner: 'agent-claude', eta_utc: '2026-10-23T14:00:00Z', eta_ok: true, ...over,
  });

  it('says the ETA, a passed ETA, an unreadable one, and an ETA nobody gave', () => {
    expect(planText(plan(), NOW)).toEqual({ tone: 'ok', text: 'ETA 23 Oct 14:00Z · agent-claude' });
    expect(planText(plan({ eta_utc: '2026-10-23T09:00:00Z' }), NOW)).toEqual({ tone: 'err', text: 'ETA passed 3h ago · agent-claude' });
    expect(planText(plan({ eta_utc: 'tomorrow', eta_ok: false }), NOW)).toEqual({ tone: 'err', text: 'ETA unreadable: “tomorrow” · agent-claude' });
    expect(planText(plan({ eta_utc: null, eta_ok: false }), NOW)).toEqual({ tone: 'err', text: 'no ETA given · agent-claude' });
  });

  // A date the browser reads and the server did not: the flag decides.
  it("takes the server's word that an ETA is unreadable", () => {
    expect(planText(plan({ eta_ok: false }), NOW)).toEqual({ tone: 'err', text: 'ETA unreadable: “2026-10-23T14:00:00Z” · agent-claude' });
  });

  it('counts the other plans, and says when no owner is named', () => {
    expect(planText(plan({ plans: 2 }), NOW).text).toBe('ETA 23 Oct 14:00Z · agent-claude · +1 plan');
    expect(planText(plan({ plans: 3, owner: null }), NOW).text).toBe('ETA 23 Oct 14:00Z · no owner named · +2 plans');
  });

  // A zero is only over the kinds the server reads: an ops-request can
  // carry the one plan (review 668efddc F2), so it never says that nobody
  // looked. A plan that was not read is a third answer, not that zero.
  it('says a plan found, none found in what was read, and a plan not read, each apart', () => {
    const none = plan({ plans: 0, packet: null, owner: null, eta_utc: null, eta_ok: false });
    expect(planText(plan(), NOW).text).toBe('ETA 23 Oct 14:00Z · agent-claude');
    expect(planText(none, NOW)).toEqual({ tone: 'muted', text: 'no plan found in the work this page reads' });
    expect(planText(null, NOW)).toEqual({ tone: 'muted', text: 'plan not read' });
  });

  it('is parsed once and carried to the board, for attention as for troubled', () => {
    const wire = (name: string, state: string, p?: unknown) => ({ ...region(name), state, ...(p === undefined ? {} : { plan: p }) });
    const alarms = alarmsOf(parseRegions({
      ...read([]),
      regions: REGION_NAMES.map((n) =>
        n === 'gates' ? wire(n, 'troubled', plan()) : n === 'dock' ? wire(n, 'attention', { plans: 0 }) : n === 'shed' ? wire(n, 'attention') : wire(n, 'clear')),
    }));
    expect(alarms.map((a) => [a.name, a.plan])).toEqual([
      ['gates', plan()],
      ['dock', { plans: 0, packet: null, owner: null, eta_utc: null, eta_ok: false }],
      ['shed', null],
    ]);
  });
});
