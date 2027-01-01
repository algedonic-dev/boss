// THE ALARMS BOARD — every station that is neither clear nor full, with
// the server's own why (design e765b3fc §4a). It was the transit map's
// board (transit.ts) and rode onto the tree floor as R2.5a (c1996aae);
// R3 of the transit-map retirement (backlog 23a4b4d7) deleted the map and
// kept the board, so its rule lives here, ordered by the regions the
// server declares (`REGION_NAMES`, pinned to `boss_jobs::regions::REGIONS`
// by regions.test.ts) rather than by transit.ts's hand-placed stations.
//
// CURRENT STATE ONLY (David, 2026-11-08 00:50Z): the board reads each
// region's state and why from GET /api/yard/regions, never its trend.

import { REGION_NAMES, type AlarmPlan, type RegionState, type Regions } from './regions';
import { journeyText } from './yard-status';

/** The states that raise an alarm: not clear, and not full — a station
 *  at its capacity and moving is the good state (design e765b3fc §4a). */
type Alarming = Exclude<RegionState, 'clear' | 'full'>;

export type Alarm = Readonly<{ name: string; label: string; state: Alarming; why: string; plan: AlarmPlan | null }>;

const SEVERITY: Readonly<Record<Alarming, number>> = { troubled: 0, attention: 1 };

const NO_READING = 'the server answered no reading for this region';

/** The yard aggregate keeps its delivery-region key while the station
 *  protocol takes the Marshalling name (00fa31bf). */
export const alarmLabel = (name: string): string =>
  name === 'marshalling' ? 'station waits' : name.replace(/-/g, ' ');

/** Every region that is neither clear nor full, with the server's own
 *  why — troubled first, then attention, each in the declared order,
 *  then any region the payload carries that is not declared. A declared
 *  region the read did not carry is an alarm: an unread station is not a
 *  quiet one. */
export function alarmsOf(read: Regions): ReadonlyArray<Alarm> {
  const names = [...new Set<string>([...REGION_NAMES, ...read.regions.map((r) => r.name)])];
  return names
    .flatMap((name): Alarm[] => {
      const r = read.regions.find((x) => x.name === name);
      const state: RegionState = r?.state ?? 'troubled';
      if (state === 'clear' || state === 'full') return [];
      return [{ name, label: alarmLabel(name), state, why: r?.why ?? NO_READING, plan: r?.plan ?? null }];
    })
    .map((a, i) => ({ a, i }))
    .sort((x, y) => SEVERITY[x.a.state] - SEVERITY[y.a.state] || x.i - y.i)
    .map(({ a }) => a);
}

export type PlanLine = Readonly<{ tone: 'ok' | 'err' | 'muted'; text: string }>;

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'] as const;
const two = (n: number): string => String(n).padStart(2, '0');

/** WHO HAS LOOKED INTO IT, AND BY WHEN (feedback 67ad35e5, design
 *  1ef7c771): one line under each alarm. The ETA is a promise somebody
 *  wrote on a packet, not a prediction, so a passed one is red and
 *  leaves the station's state alone. A zero is over the kinds the server
 *  reads and no more: a plan can stand on another kind, so the line never
 *  says that nobody looked (review 668efddc F2). `null` is a plan the
 *  server did not read. */
export function planText(plan: AlarmPlan | null, nowMs: number): PlanLine {
  if (plan === null) return { tone: 'muted', text: 'plan not read' };
  if (plan.plans === 0) return { tone: 'muted', text: 'no plan found in the work this page reads' };
  const others = plan.plans - 1;
  const rest = ` · ${plan.owner ?? 'no owner named'}${others > 0 ? ` · +${others} plan${others === 1 ? '' : 's'}` : ''}`;
  if (plan.eta_utc === null) return { tone: 'err', text: `no ETA given${rest}` };
  const at = plan.eta_ok ? Date.parse(plan.eta_utc) : Number.NaN;
  if (Number.isNaN(at)) return { tone: 'err', text: `ETA unreadable: “${plan.eta_utc}”${rest}` };
  if (at < nowMs) return { tone: 'err', text: `ETA passed ${journeyText((nowMs - at) / 1000)} ago${rest}` };
  const d = new Date(at);
  return { tone: 'ok', text: `ETA ${d.getUTCDate()} ${MONTHS[d.getUTCMonth()]} ${two(d.getUTCHours())}:${two(d.getUTCMinutes())}Z${rest}` };
}
