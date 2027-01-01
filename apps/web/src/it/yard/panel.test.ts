import { describe, expect, it } from 'bun:test';
import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { ADDRESSES_LOADING, type StationAddresses } from '../../shell/page-address';
import { ONWARD, STATION_BOARDS, boardsOf, onwardHref, onwardOf, type StationBoard } from './panel';
import { REGION_NAMES } from './regions';

// THE BOARDS THAT STAY on the alarms board at /it (design 01fa5bdf step
// 1): only the two that carry a write no other page offers — cancel on
// the track's deck, release on the yard status board's dock and garage
// lanes. The station page takes both in that design's step 4.
describe('boardsOf — the boards each station panel still carries', () => {
  it('names, per station, the boards that hold the release and cancel controls', () => {
    expect(boardsOf('track')).toEqual(['deck', 'yard-status']);
    expect(boardsOf('dock')).toEqual(['yard-status']);
    expect(boardsOf('garage')).toEqual(['yard-status']);
  });

  it('carries every board somewhere — a board no station draws is unreachable', () => {
    const ALL: ReadonlyArray<StationBoard> = ['deck', 'yard-status'];
    const carried = new Set(Object.values(STATION_BOARDS).flat());
    expect(ALL.filter((b) => !carried.has(b))).toEqual([]);
  });

  it('the stations whose boards went with the map carry none, nor does a name that is no station', () => {
    for (const gone of ['gates', 'arrivals', 'shed', 'receiving', 'marshalling', 'sensors', 'plant', '']) {
      expect({ gone, boards: boardsOf(gone) }).toEqual({ gone, boards: [] });
    }
  });
});

// An alarm whose region had no board ended at a sentence, with no route
// to the work (backlog 368eccee).
describe('onwardOf — the way on from a region with no board here', () => {
  const STATIONS = join(import.meta.dir, '../../../../../infra/platform/stations');
  const rows = readdirSync(STATIONS).filter((f) => f.endsWith('.toml')).map((f) => {
    const text = readFileSync(join(STATIONS, f), 'utf8');
    return { id: /^id = "([^"]+)"/m.exec(text)?.[1], title: /^title = "([^"]+)"/m.exec(text)?.[1] };
  });

  it('every region either has a board or a row, never both', () => {
    for (const name of REGION_NAMES) {
      expect([name, boardsOf(name).length > 0]).toEqual([name, ONWARD[name] === undefined]);
    }
  });

  it('each station named is a row of the tree, called what its page is called', () => {
    for (const on of Object.values(ONWARD)) {
      if (on.kind !== 'station') continue;
      const row = rows.find((r) => r.id === on.id);
      expect([on.label, row?.title?.split(' — ')[0]]).toEqual([on.label, on.label]);
    }
  });

  it('opens the station page, or the tree at that station until the addresses are read', () => {
    const gates = onwardOf('gates');
    if (gates.kind !== 'station') throw new Error('the gates have a station');
    const read: StationAddresses = {
      kind: 'ready',
      stations: [{ id: gates.id, name: 'gates', title: 'Gates', parent: null, prefix: '/engineering/gates' }],
    };
    expect(onwardHref(gates, ADDRESSES_LOADING)).toBe(`/tree?under=${gates.id}`);
    expect(onwardHref(gates, read)).toBe('/engineering/gates');
    expect(onwardHref({ kind: 'tree', label: 'x' }, read)).toBe('/tree');
  });

  it('says so for a name it does not know, and never borrows another region', () => {
    for (const name of ['plant', '', 'toString']) expect(onwardOf(name).kind).toBe('none');
  });
});
