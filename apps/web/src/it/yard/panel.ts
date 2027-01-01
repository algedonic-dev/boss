// THE BOARDS A STATION'S PANEL CARRIES on the alarms board at /it — the
// one table the page draws from.
//
// Since step 1 of design 01fa5bdf (David, 2026-11-17: "IT disappears,
// the old map is pulled out") the panel carries only the boards that
// hold a WRITE no other page offers yet: the track's deck, where a
// troubled train is cancelled (FloorDeck.svelte, backlog 7a24caf3), and
// the yard status board, where a held car is released (YardStatusPanel,
// backlog ed8e5c85). The station page takes both in that design's step
// 4; this table, and the page, go then. Every other board went with the
// map: the gates', arrivals' and shed's decks, the receiving and
// marshalling queue boards, the sensors panel, the conductor's feed and
// the feedback and backlog boards.
import { stationPrefix, type StationAddresses } from '../../shell/page-address';
import { treeHref } from '../tree/station-tree';
import type { RegionName } from './regions';

/** A board a station's panel carries: `deck` is the station's floor
 *  deck, `yard-status` the yard status board's lanes for that station
 *  (YardStatusPanel.svelte `part`). */
export type StationBoard = 'deck' | 'yard-status';

/** Where the release and cancel controls live until the station page
 *  takes them: cancel on the track's deck, release on the dock's and
 *  the garage's lanes of the yard status board (the track's lanes carry
 *  the train's block and the recent trains beside its deck). */
export const STATION_BOARDS: Readonly<Partial<Record<RegionName, ReadonlyArray<StationBoard>>>> = {
  track: ['deck', 'yard-status'],
  dock: ['yard-status'],
  garage: ['yard-status'],
};

/** The boards `station`'s panel carries, in the order it draws them —
 *  none for a station the table does not name, or a name that is not a
 *  station at all. */
export function boardsOf(station: string): ReadonlyArray<StationBoard> {
  return (STATION_BOARDS as Readonly<Record<string, ReadonlyArray<StationBoard> | undefined>>)[station] ?? [];
}

/** Where the work of a region with no board here is opened: its station's
 *  own page by the station row's `id`, the whole station tree, or
 *  nowhere, with the reason a reader is told. */
export type Onward =
  | Readonly<{ kind: 'station'; id: string; label: string }>
  | Readonly<{ kind: 'tree'; label: string }>
  | Readonly<{ kind: 'none'; why: string }>;

/** THE WAY ON from a region whose boards went with the map (backlog
 *  368eccee): its panel ended at a sentence, with no route to the work
 *  the alarm was about. Every region without a board has a row, and the
 *  ids are held to infra/platform/stations/ by panel.test.ts, because
 *  the id is the one field of a station row that never changes. */
export const ONWARD: Readonly<Partial<Record<RegionName, Onward>>> = {
  gates: { kind: 'station', id: 'a426acd5-4c77-4ec9-9686-c96cd59b53d7', label: 'Gates' },
  shed: { kind: 'station', id: 'e24e53d8-62f9-4014-961f-dea0e428a3bb', label: 'Probe shed' },
  arrivals: { kind: 'station', id: '9f95281d-40eb-4f97-9ba6-8e8f239bbe87', label: 'Converge' },
  receiving: { kind: 'station', id: 'f337ece7-8cb3-46b2-830b-14f9c0e079e9', label: 'Admission' },
  marshalling: { kind: 'tree', label: 'Company station tree' },
  'shop-floor': { kind: 'station', id: '0409a62b-1022-4b1a-8507-a1522171d71b', label: 'Build' },
  publish: { kind: 'station', id: '394ceb21-1329-4f79-a87c-cb76d95843af', label: 'Public mirror reviews' },
  sensors: { kind: 'none', why: 'No station page shows the sensors’ readings yet, so there is nothing further to open.' },
};

/** The way on from `region`; for a name the table does not hold, said as
 *  such rather than sent to another region's work. */
export function onwardOf(region: string): Onward {
  const known = Object.hasOwn(ONWARD, region) ? ONWARD[region as RegionName] : undefined;
  return known ?? { kind: 'none', why: 'This page does not know this region, so it has nothing to open for it.' };
}

/** The link itself: the station's own page, or the tree opened at the
 *  station while the tree's addresses are not read. Both show the same
 *  station, so neither is a guess. */
export const onwardHref = (on: Exclude<Onward, { kind: 'none' }>, at: StationAddresses): string =>
  on.kind === 'tree' ? treeHref(null) : (stationPrefix(at, on.id) ?? treeHref(on.id));
