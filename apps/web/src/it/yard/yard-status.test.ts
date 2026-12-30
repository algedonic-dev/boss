import { describe, expect, test } from 'bun:test';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import {
  bayTimes,
  gateStanding,
  settledGateTimes,
  blockLabel,
  boardHold,
  clockText,
  conductorReading,
  elapsedText,
  foldNow,
  gateSlots,
  heldCarFold,
  heldCarReasonCell,
  heldCarOwed,
  heldCarOwedSummary,
  journeyText,
  lastVerbReading,
  parseYardStatus,
  phaseLabel,
  queueLabel,
  gateSupervisionLabel,
  redsCell,
  releasableHeld,
  releaseBody,
  safeSaysNo,
  shortSha,
  etaDetail,
  etaReading,
  trainTone,
  unfoldAsk,
  unfoldSaid,
  type BoardingPredicate,
  type ConductorHealth,
  type TrainEta,
  type TrainStatus,
} from './yard-status';

describe('parseYardStatus', () => {
  test('deserializes a full payload once, shaping each section', () => {
    const raw = {
      trains: [
        {
          id: 't1',
          title: 'train #200',
          phase: 'deploying',
          at_step: 'Deployed to the playground',
          block: {
            kind: 'deploy-blocked',
            reason: 'deploy tree busy — will retry',
            since: '2026-09-03T06:46:00Z',
          },
          ci_result: 'green',
          pr_url: 'https://forge/pr/1',
          car_count: 3,
          boarded_at: '2026-09-03T06:30:00Z',
        },
      ],
      dock: [{ id: 'c1', title: 'A fix', branch: 'feat/a', parked_since: '2026-09-03' }],
      boarding: {
        dock_threshold: 4,
        cooldown_minutes: 120,
        at_times: ['06:00', '18:00'],
        dock_depth: 2,
        threshold_met: false,
        summary: 'Boards at 4 parked cars or 06:00 / 18:00 UTC; 2 car(s) parked now.',
      },
      recent: [{ id: 'r1', title: 'train #199', outcome: 'arrived', journey_seconds: 1800 }],
      stranded: [{ branch: 'feat/stranded' }],
      held: [
        {
          branch: 'fix/the-pod-installs-claude-with-a-retry',
          reason: 'rolls the dev pod — lands at a David-timed restart',
          since: '2026-09-08T18:00:00Z',
        },
      ],
      gates: {
        capacity: 4,
        active: [{ branch: 'feat/gating', packet_id: 'p1', since: '2026-09-03' }], queued: [], typical_seconds: null },
      garage: [{ branch: 'feat/broken', failed_check: 'test', since: '2026-09-03' }],
      policy: { stall_hours: 6, max_red_trains: 2 },
      now: '2026-09-03T12:00:00Z',
    };
    const s = parseYardStatus(raw);
    expect(s.trains).toHaveLength(1);
    expect(s.trains[0]!.block).toEqual({
      kind: 'deploy-blocked',
      reason: 'deploy tree busy — will retry',
      since: '2026-09-03T06:46:00Z',
    });
    expect(s.trains[0]!.boarded_at).toBe('2026-09-03T06:30:00Z');
    expect(s.boarding.dock_threshold).toBe(4);
    expect(s.boarding.at_times).toEqual(['06:00', '18:00']);
    expect(s.dock).toHaveLength(1);
    expect(s.recent[0]!.outcome).toBe('arrived');
    expect(s.stranded[0]!.branch).toBe('feat/stranded');
    expect(s.held).toEqual([
      {
        branch: 'fix/the-pod-installs-claude-with-a-retry',
        reason: 'rolls the dev pod — lands at a David-timed restart',
        since: '2026-09-08T18:00:00Z',
        // This payload predates the packet fields the approach lane
        // draws with: '' opens nothing, null draws no head.
        packet_id: '',
        sha: null,
      },
    ]);
    expect(s.gates.capacity).toBe(4);
    expect(s.gates.active[0]!.branch).toBe('feat/gating');
    expect(s.garage[0]!.failed_check).toBe('test');
    expect(s.policy.stall_hours).toBe(6);
  });

  test('an absent gates/garage section degrades — never a throw', () => {
    // A build talking to a backend without the sections must still render.
    const s = parseYardStatus({ boarding: { dock_depth: 0, at_times: [], summary: 'x' } });
    expect(s.gates.capacity).toBe(0);
    expect(s.gates.active).toEqual([]);
    expect(s.garage).toEqual([]);
    expect(s.held).toEqual([]);
  });

  // HELD is the other half of stranded (69daaba2): a green the operator
  // gated and deliberately kept off the dock must not read as a green
  // someone forgot. The list is separate from `stranded`, and a hold
  // recorded without a reason still says so rather than reading blank.
  test('a held green is its own list, never a stranded one, and a blank reason is named as such', () => {
    const s = parseYardStatus({
      stranded: [],
      held: [{ branch: 'fix/held', reason: '', since: '2026-09-08' }],
    });
    expect(s.stranded).toEqual([]);
    expect(s.held).toEqual([
      { branch: 'fix/held', reason: 'no reason recorded', since: '2026-09-08', packet_id: '', sha: null },
    ]);
  });

  // The recency lanes (slots, garage, limbo, stranded) read the newest N
  // gate-runs and the server says when the record held more (2fa96d34:
  // a held green fell off that window and the lane said none held). The
  // held lane is read from the record by its hold, so the notice is
  // about the OTHER lanes — and an older server that says nothing is no
  // reading, never "not truncated".
  test('the gate-run window and whether it was cut are read as stated, or as no reading', () => {
    const cut = parseYardStatus({ gate_runs_truncated: true, gate_run_window: 60 });
    expect(cut.gate_runs).toEqual({ truncated: true, window: 60 });
    const whole = parseYardStatus({ gate_runs_truncated: false, gate_run_window: 60 });
    expect(whole.gate_runs).toEqual({ truncated: false, window: 60 });
    expect(parseYardStatus({}).gate_runs).toBeNull();
  });

  // A held CAR is a different answer from a held GREEN: the green has no
  // car yet (release = file one), the car is standing on the dock
  // (release = clear the marker). Two lanes, so a surface never has to
  // guess which one a row is — and a server that predates the lane sends
  // nothing, which reads as nothing held, never as a missing reading.
  test('held cars are their own lane, shaped like dock rows, and absent means empty', () => {
    const s = parseYardStatus({
      dock: [{ id: 'c1', title: 'A free car', branch: 'fix/free', parked_since: '2026-09-09' }],
      held: [{ branch: 'fix/green', reason: 'lands at the restart', since: '2026-09-08' }],
      held_cars: [
        { id: 'c2', title: 'A held car', branch: 'fix/held', parked_since: '2026-09-08', reason: '' },
      ],
    });
    expect(s.dock.map(d => d.branch)).toEqual(['fix/free']);
    expect(s.held.map(h => h.branch)).toEqual(['fix/green']);
    expect(s.held_cars).toEqual([
      {
        id: 'c2',
        title: 'A held car',
        branch: 'fix/held',
        parked_since: '2026-09-08',
        // A hold written with no text still says so rather than reading
        // blank — the same words the held-green lane uses.
        reason: 'no reason recorded',
        // An older server states no release decision: none, not "no".
        release: null,
        // ...and no release-rule record: nobody tried, not "it failed".
        auto_release: null,
        // ...and no carrier: an unfolded car (review b639b5cf F1).
        folded_into: null,
        // ...so no spent carrier either (design 2f75d67d D2).
        carrier_spent: null,
        // ...and no car its work landed in (backlog 36845335).
        landed_in: null,
      },
    ]);
    expect(parseYardStatus({}).held_cars).toEqual([]);
  });

  test('the dock shows the server’s Release-step evidence beside the boarding rows', () => {
    const car = {
      id: 'c1', title: 'A phased car', branch: 'fix/phased', parked_since: '2026-12-16',
    };
    const reasons = ['Release step held: wait for release'];
    const yard = parseYardStatus({ release_phase: [{ ...car, reasons }] });
    expect(yard.release_phase).toEqual([{ ...car, reasons }]);
    expect(yard.dock).toEqual([]);
    expect(parseYardStatus({}).release_phase).toBeUndefined();
  });

  test('the held lane names and counts the work owed at each CHANGES head', () => {
    const refusal = 'The reviewer returned changes';
    const { held_cars: held } = parseYardStatus({
      held_cars: [
        { id: 'moved', owed: 're-review', release: { head_matches: false, refusal } },
        { id: 'same', owed: 'repair', release: { head_matches: true, refusal } },
        { id: 'same-2', owed: 'repair', release: { head_matches: true, refusal } },
        { id: 'legacy', release: { head_matches: false, refusal } },
        { id: 'unknown', owed: 'a-later-class' },
        { id: 'inherited', owed: 'toString' },
      ],
    });

    expect(held.map(row => row.owed)).toEqual([
      're-review', 'repair', 'repair', undefined, undefined, undefined,
    ]);
    expect(held.map(heldCarOwed)).toEqual([
      'awaiting re-review', 'awaiting repair', 'awaiting repair', null, null, null,
    ]);
    expect(heldCarOwedSummary(held)).toBe('2 awaiting repair, 1 awaiting re-review');
    expect(heldCarOwedSummary(held.slice(3))).toBe('');
    expect(held[0]?.release?.refusal).toBe(refusal);
    expect(releasableHeld(held)).toEqual([]);
  });

  test('the held lane names every class a held car can be owed (backlog 8493ca22)', () => {
    const { held_cars: held } = parseYardStatus({
      held_cars: [
        { id: 'never', owed: 'first-review' },
        { id: 'released', owed: 'release' },
        { id: 'named', owed: 'reserved' },
        { id: 'named-2', owed: 'reserved' },
      ],
    });

    expect(held.map(heldCarOwed)).toEqual([
      'awaiting a first review', 'awaiting release',
      'reserved for a named releaser', 'reserved for a named releaser',
    ]);
    expect(heldCarOwedSummary(held)).toBe(
      '1 awaiting a first review, 1 awaiting release, 2 reserved for a named releaser',
    );
  });

  // WHAT A HELD CAR'S RELEASE RESTS ON (backlog ed8e5c85). The server
  // states the decision, judged by the release door's own rule; the
  // page reads it and judges nothing. Only an explicit `releasable:
  // true` offers the button, and the "release every reviewed car" list
  // is exactly the rows the server says it would release.
  test('a held row carries the server’s release decision, and only true offers release', () => {
    const row = { id: 'c', title: 'T', branch: 'fix/x', parked_since: '2026-10-09', reason: 'trust' };
    const ready = {
      review: '5eed5eed-0000-4000-8000-000000000001',
      verdict: 'release',
      reviewed_sha: '1111111111111111111111111111111111111111',
      head: '1111111111111111111111111111111111111111',
      head_matches: true,
      safe_line: 'SAFE TO RELEASE WITHOUT DAVID: yes. Narrow.',
      reviewer_model: { says: 'declared opus-5[1m], observed opus-5-5 — they DIFFER', matches: false },
      releasable: true,
      refusal: null,
    };
    const s = parseYardStatus({
      held_cars: [
        { ...row, id: 'a', release: ready },
        { ...row, id: 'b', release: { ...ready, releasable: false, head_matches: false, refusal: 'boss release: REFUSED — another head' } },
        { ...row, id: 'c', release: { ...ready, releasable: 'yes' } },
        { ...row, id: 'd' },
      ],
    });
    const a = s.held_cars[0]!.release!;
    expect(a.releasable).toBe(true);
    expect(a.head_matches).toBe(true);
    expect(a.safe_line).toBe('SAFE TO RELEASE WITHOUT DAVID: yes. Narrow.');
    expect(a.model).toBe('declared opus-5[1m], observed opus-5-5 — they DIFFER');
    expect(a.model_differs).toBe(true);
    expect(s.held_cars[1]!.release!.refusal).toBe('boss release: REFUSED — another head');
    expect(s.held_cars[2]!.release!.releasable).toBe(false);
    expect(s.held_cars[3]!.release).toBeNull();
    expect(releasableHeld(s.held_cars).map(h => h.id)).toEqual(['a']);
    // The body names the review and the hold the row SHOWED, its reason
    // and the head it was placed at (review 792b871a N1: the door lifts
    // that hold or refuses); no head to judge at, no actor.
    const shown = s.held_cars[0]!;
    expect(releaseBody(shown)).toEqual({
      review: '5eed5eed-0000-4000-8000-000000000001',
      hold: { reason: 'trust', sha: '1111111111111111111111111111111111111111' },
    });
    expect(releaseBody({ ...shown, release: { ...a, review: null } })).toBeNull();
    expect(releaseBody(s.held_cars[3]!)).toBeNull();
    expect(shortSha(a.reviewed_sha)).toBe('11111111');
    expect(shortSha(null)).toBe('—');
  });

  // THE RULE TRIED (backlog 60993cda). The release rule's record of a
  // door refusal rides on the held row as the server states it, so a car
  // the rule tried and failed to release does not read like one nobody
  // tried. A record with no readable `why` is still shown, said as
  // unreadable; no record is `null`.
  test('a held row carries the release rule’s refusal record when it has one', () => {
    const row = { id: 'c', title: 'T', branch: 'fix/x', parked_since: '2026-10-09', reason: 'trust' };
    const rec = {
      review: '5eed5eed-0000-4000-8000-000000000001',
      outcome: 'refused',
      why: 'boss release: REFUSED — run 5eed5eed’s verdict is "changes", not "release"',
      by: 'automation:rule:release-a-held-car-on-its-reviewer-verdict',
      at: '2026-10-18T15:59:53.395667+00:00',
    };
    const s = parseYardStatus({
      held_cars: [
        { ...row, id: 'a', auto_release: rec },
        { ...row, id: 'b', auto_release: { outcome: 'refused' } },
        { ...row, id: 'c' },
      ],
    });
    expect(s.held_cars[0]!.auto_release).toEqual(rec);
    expect(s.held_cars[1]!.auto_release!.why).toBe('an unreadable release-rule record');
    expect(s.held_cars[2]!.auto_release).toBeNull();
  });

  // A FOLDED CAR'S CARRIER SURVIVES THE PARSE (review b639b5cf F1, design
  // 2f75d67d Q1). The panel reads held rows only through parseYardStatus,
  // and parseHeldCar builds each row from a fixed key list — so a field it
  // does not copy never reaches heldCarFold, and the fold line could not
  // render whatever the server sent. Blank and non-string read unfolded.
  test('a held row carries the carrier it is folded into through the parse', () => {
    const row = { id: 'c', title: 'T', branch: 'fix/folded', parked_since: '2026-12-08', reason: 'waiting on a node' };
    const carrier = 'a4d3f84e-0000-4000-8000-000000000000';
    const s = parseYardStatus({
      held_cars: [
        { ...row, id: 'a', folded_into: carrier },
        { ...row, id: 'b', folded_into: '  ' },
        { ...row, id: 'c', folded_into: 7 },
        { ...row, id: 'd' },
      ],
    });
    expect(s.held_cars[0]!.folded_into).toBe(carrier);
    expect(heldCarFold(s.held_cars[0]!)).toContain('folded into car a4d3f84e');
    expect(s.held_cars.slice(1).map((h) => h.folded_into)).toEqual([null, null, null]);
    expect(s.held_cars.slice(1).map((h) => heldCarFold(h))).toEqual([null, null, null]);
  });

  // Review 4822764d N1: the Release-all confirmation lists every car's
  // SAFE line, and a car whose reviewer answered "no" is marked there.
  // The line is the reviewer's own words, shown and never judged by the
  // door, so the page only reads the answer after the colon.
  test('a SAFE line that answers no is told apart from yes and from none', () => {
    expect(safeSaysNo('SAFE TO RELEASE WITHOUT DAVID: no — Release-all lifts a red-train hold.')).toBe(true);
    expect(safeSaysNo('SAFE TO RELEASE WITHOUT DAVID: No.')).toBe(true);
    expect(safeSaysNo('SAFE TO RELEASE WITHOUT DAVID: yes. Narrow.')).toBe(false);
    expect(safeSaysNo('SAFE TO RELEASE WITHOUT DAVID: not without a second look')).toBe(false);
    expect(safeSaysNo(null)).toBe(false);
  });

  // The strike count rides the dock row (the Rust `DockCar`, which the
  // held row flattens), so both lanes carry it: a stated integer is kept
  // as stated — 0 included, since a stated 0 is "clean" and not "unknown"
  // — and a row without it (an older server) leaves it undefined so the
  // floor can fall back to the client's own reading rather than fabricate
  // a count (ac80357b). Anything that is not a non-negative integer is
  // not a count.
  test('a dock or held row carries its red_trains as stated, or not at all', () => {
    const row = { id: 'c', title: 'T', branch: 'fix/x', parked_since: '2026-09-08' };
    const s = parseYardStatus({
      dock: [{ ...row, red_trains: 1 }, row],
      held_cars: [
        { ...row, reason: 'why', red_trains: 2 },
        { ...row, reason: 'why', red_trains: 0 },
        { ...row, reason: 'why' },
        { ...row, reason: 'why', red_trains: '2' },
        { ...row, reason: 'why', red_trains: -1 },
      ],
    });
    expect(s.dock.map(d => d.red_trains)).toEqual([1, undefined]);
    expect(s.held_cars.map(h => h.red_trains)).toEqual([2, 0, undefined, undefined, undefined]);
  });

  // Every lane row names the gate-run packet behind it and the head it
  // gated, because the approach lane DRAWS these rows — a wagon with a
  // packet to open and a head to label. Recovering them client-side from
  // a window of gate-runs is what grew a second, weaker copy of "is this
  // green spent?" and drew a phantom wagon for a re-railed branch all
  // day on 2026-09-10 (CLAUDE.md §9a).
  test('each lane row carries its packet and head; a server that sends neither degrades', () => {
    const s = parseYardStatus({
      stranded: [{ branch: 'feat/x', packet_id: 'f802558d', sha: 'abc123', since: '2026-09-09T18:00:00Z' }],
      garage: [{ branch: 'fix/r', failed_check: 'test', since: '2026-09-09', packet_id: 'g-r', sha: 'def456' }],
      limbo: [{ branch: 'fix/l', verdict: 'lost', since: '2026-09-09', packet_id: 'g-l', sha: '' }],
    });
    expect(s.stranded).toEqual([
      { branch: 'feat/x', packet_id: 'f802558d', sha: 'abc123', since: '2026-09-09T18:00:00Z' },
    ]);
    expect(s.garage[0]!.packet_id).toBe('g-r');
    expect(s.garage[0]!.sha).toBe('def456');
    // A blank sha is no sha — never a head drawn from an empty string.
    expect(s.limbo[0]).toEqual({
      branch: 'fix/l', verdict: 'lost', since: '2026-09-09', packet_id: 'g-l', sha: null,
    });
    // An older server sends no limbo lane at all: an empty lane, never a
    // throw, and never a fabricated row.
    expect(parseYardStatus({ stranded: [] }).limbo).toEqual([]);
  });

  test('a garaged car with no named check keeps failed_check null', () => {
    const s = parseYardStatus({
      garage: [{ branch: 'feat/x', failed_check: null, since: '2026-09-03' }],
    });
    expect(s.garage[0]!.failed_check).toBeNull();
  });

  test('a garaged car carries the line its check failed on; a server without one reads null', () => {
    // 6730dccb: the receipt has carried WHY since #372 and the garage
    // said only WHICH. The server now picks the failure's first line;
    // an older server (or an older receipt) omits the key, and the
    // absence must not read as a line.
    const s = parseYardStatus({
      garage: [
        { branch: 'fix/why', failed_check: 'test', failed_line: "thread 'x' panicked at yard.rs:9:5:", since: '2026-09-15' },
        { branch: 'fix/old', failed_check: 'test', since: '2026-09-03' },
        { branch: 'fix/odd', failed_check: 'test', failed_line: 7, since: '2026-09-03' },
      ],
    });
    expect(s.garage.map(g => g.failed_line)).toEqual(["thread 'x' panicked at yard.rs:9:5:", null, null]);
  });

  test('a missing block is null, not an error', () => {
    const s = parseYardStatus({
      trains: [{ id: 't', title: 'x', phase: 'boarding', car_count: 0 }],
      boarding: { dock_depth: 0, at_times: [], summary: 'x' },
    });
    expect(s.trains[0]!.block).toBeNull();
  });

  test('an unknown block kind renders as no-known-block, never a throw', () => {
    const s = parseYardStatus({
      trains: [{ id: 't', title: 'x', phase: 'deploying', block: { kind: 'from-the-future' }, car_count: 0 }],
      boarding: { dock_depth: 0, at_times: [], summary: 'x' },
    });
    expect(s.trains[0]!.block).toBeNull();
  });

  // The conductor stamps the train's `delivery_channel` — the heaviest
  // of its cars' — at board, and the server row carries it as
  // `channel` (cffef553, 2026-09-15). The page names it ('data train');
  // a train boarded before the stamp, or one whose stamp names no
  // channel the sidings know, is null and drawn as nothing — an old
  // train has no default worth asserting.
  test('a train carries its channel when the server sends one', () => {
    const boarding = { dock_depth: 0, at_times: [], summary: 'x' };
    for (const ch of ['data', 'config', 'software', 'infra'] as const) {
      const s = parseYardStatus({
        trains: [{ id: 't', title: 'x', phase: 'boarding', car_count: 1, channel: ch }],
        boarding,
      });
      expect(s.trains[0]!.channel).toBe(ch);
    }
    const old = parseYardStatus({
      trains: [{ id: 't', title: 'x', phase: 'boarding', car_count: 1 }],
      boarding,
    });
    expect(old.trains[0]!.channel).toBeNull();
    const odd = parseYardStatus({
      trains: [{ id: 't', title: 'x', phase: 'boarding', car_count: 1, channel: 'firmware' }],
      boarding,
    });
    expect(odd.trains[0]!.channel).toBeNull();
  });

  // EACH SIDING LANDS ON ITS OWN EVIDENCE (design c6bd173e, car 3 —
  // edae6e8b). The server judges every car of a merged train on its
  // channel's live evidence and sends the rows as `sidings`, each
  // landing tagged by `kind`. A server that predates the lane sends
  // none, and the floor then reads "landed" the way it did before.
  test('the sidings lane parses each landing by its kind, and an old server sends none', () => {
    const boarding = { dock_depth: 0, at_times: [], summary: 'x' };
    const s = parseYardStatus({
      boarding,
      sidings: [
        {
          id: 'c1',
          branch: 'fix/manifest',
          train: 't1',
          channel: 'config',
          landing: { kind: 'landed', evidence: 'manifests applied and verified at 34db709', at: '2026-09-15T16:14:46Z' },
        },
        { id: 'c2', train: 't1', channel: 'infra', landing: { kind: 'converging', awaiting: 'host converge on 34db709: boss-gcp' } },
        { id: 'c3', train: 't1', channel: 'software', landing: { kind: 'unread', why: 'the window begins after this merge' } },
        // A landing kind this reader does not know is no reading at all.
        { id: 'c4', train: 't1', channel: 'data', landing: { kind: 'teleported' } },
        // A channel the sidings do not know stands on software, as a car does.
        { id: 'c5', train: 't1', channel: 'firmware', landing: { kind: 'landed', evidence: 'x' } },
      ],
    });
    expect(s.sidings).toEqual([
      {
        id: 'c1',
        branch: 'fix/manifest',
        train: 't1',
        channel: 'config',
        landing: { kind: 'landed', evidence: 'manifests applied and verified at 34db709', at: '2026-09-15T16:14:46Z' },
      },
      { id: 'c2', branch: null, train: 't1', channel: 'infra', landing: { kind: 'converging', awaiting: 'host converge on 34db709: boss-gcp' } },
      { id: 'c3', branch: null, train: 't1', channel: 'software', landing: { kind: 'unread', why: 'the window begins after this merge' } },
      { id: 'c4', branch: null, train: 't1', channel: 'data', landing: null },
      { id: 'c5', branch: null, train: 't1', channel: 'software', landing: { kind: 'landed', evidence: 'x', at: null } },
    ]);
    expect(parseYardStatus({ boarding }).sidings).toEqual([]);
  });

  test('a null boarding block still parses to a well-formed predicate', () => {
    const s = parseYardStatus({ boarding: null });
    expect(s.boarding.dock_threshold).toBeNull();
    expect(s.boarding.at_times).toEqual([]);
  });

  // The reader-side half of efe6ef10. The server now sends `dock_depth:
  // null` when the `loading-dock` row could not be read; a parser that
  // coerced it (`Number(o.dock_depth ?? 0)`, which this used to do) hands
  // every downstream reader a count nobody took.
  test('an unread dock depth parses as null — never coerced to 0', () => {
    const s = parseYardStatus({
      boarding: { dock_threshold: 4, dock_depth: null, threshold_met: null, at_times: [], summary: 'x' },
    });
    expect(s.boarding.dock_depth).toBeNull();
    expect(s.boarding.dock_depth).not.toBe(0);
    expect(s.boarding.threshold_met).toBeNull();
    expect(s.boarding.threshold_met).not.toBe(false);
    // A read dock of zero is still a count, and must stay one.
    const empty = parseYardStatus({ boarding: { dock_depth: 0, at_times: [], summary: 'x' } });
    expect(empty.boarding.dock_depth).toBe(0);
  });

  test('an unread depth reads muted, not ok — a non-reading is not health', () => {
    const unread = boardHold({
      dock_threshold: 4,
      cooldown_minutes: null,
      at_times: [],
      cadence_reading: 'read',
      dock_depth: null,
      threshold_met: null,
      summary: 'x',
      held_because: null,
      board_in_progress: false,
      cooldown_remaining_minutes: null,
      last_board_at: null,
      last_board_reading: 'read',
      next_board: 'cannot say — the dock depth could not be read',
    });
    expect(unread?.primary.tone).toBe('muted');
  });

  test('a non-object throws so an outage renders failed, not empty', () => {
    expect(() => parseYardStatus('not the payload')).toThrow();
  });

  test('null policy fields stay null — never a fabricated default', () => {
    const s = parseYardStatus({ policy: {} });
    expect(s.policy.stall_hours).toBeNull();
    expect(s.policy.max_red_trains).toBeNull();
  });

  test('deserializes the conductor block — liveness, last rule and its exit code', () => {
    // The server has sent this since the-board-does-not-lie; the page
    // dropped it on the floor, so a dead conductor drew a healthy yard.
    const s = parseYardStatus({
      conductor: {
        last_seen: '2026-09-07T17:50:00Z',
        silent_for_minutes: 47,
        expected_every_minutes: 10,
        silent: true,
        last_verb: 'reconcile',
        last_rc: 3,
      },
    });
    expect(s.conductor).toEqual({
      last_seen: '2026-09-07T17:50:00Z',
      silent_for_minutes: 47,
      expected_every_minutes: 10,
      silent: true,
      last_verb: 'reconcile',
      last_rc: 3,
      withheld: null,
    });
  });

  test('a payload without a conductor block parses with conductor null — an older server', () => {
    const s = parseYardStatus({ boarding: { dock_depth: 0, at_times: [], summary: 'x' } });
    expect(s.conductor).toBeNull();
    expect(parseYardStatus({ conductor: null }).conductor).toBeNull();
  });

  test('a conductor block with unknowns keeps them null — never a fabricated reading', () => {
    // No firing, no clock: the server sends nulls and silent:false
    // ("I cannot tell" must not be dressed up as health or alarm).
    const s = parseYardStatus({ conductor: { silent: false } });
    expect(s.conductor).toEqual({
      last_seen: null,
      silent_for_minutes: null,
      expected_every_minutes: null,
      silent: false,
      last_verb: null,
      last_rc: null,
      withheld: null,
    });
  });

  // Backlog bd506215: the server withholds the heartbeat from a caller
  // whose scope does not read every packet (d0058c92) and says why. The
  // page used to drop the reason and draw the nulls as "no firing".
  test('a withheld conductor block keeps the refusal, so it is never read as no firing', () => {
    const s = parseYardStatus({
      conductor: {
        last_seen: null,
        silent_for_minutes: null,
        expected_every_minutes: 10,
        silent: false,
        last_verb: null,
        last_rc: null,
        withheld: "this caller's policy scope does not read every packet",
      },
    });
    expect(s.conductor?.withheld).toBe("this caller's policy scope does not read every packet");
  });

  test('the boarding predicate carries every field the conductor block renders', () => {
    const s = parseYardStatus({
      boarding: {
        dock_threshold: 4,
        cooldown_minutes: 120,
        at_times: ['06:00'],
        dock_depth: 5,
        threshold_met: true,
        summary: 'Boards at 4 parked cars; 5 car(s) parked now.',
      },
    });
    expect(s.boarding).toEqual({
      dock_threshold: 4,
      cooldown_minutes: 120,
      at_times: ['06:00'],
      // The payload above states neither reading, so neither is claimed.
      cadence_reading: null,
      dock_depth: 5,
      threshold_met: true,
      summary: 'Boards at 4 parked cars; 5 car(s) parked now.',
      held_because: null,
      board_in_progress: false,
      cooldown_remaining_minutes: null,
      last_board_at: null,
      last_board_reading: null,
      next_board: null,
    });
  });

  test('the boarding hold parses when the server sends it', () => {
    const b = parseYardStatus({
      boarding: {
        dock_threshold: 4,
        dock_depth: 5,
        at_times: [],
        summary: 'x',
        held_because: 'cooldown — 12 min left',
        cooldown_remaining_minutes: 12,
        last_board_at: '2026-09-07T20:41:00Z',
        next_board: 'boards on the next tick once the cooldown clears (12 min)',
      },
    }).boarding;
    expect(b.held_because).toBe('cooldown — 12 min left');
    expect(b.cooldown_remaining_minutes).toBe(12);
    expect(b.last_board_at).toBe('2026-09-07T20:41:00Z');
    expect(b.next_board).toBe('boards on the next tick once the cooldown clears (12 min)');
  });

  test('an absent hold is null in every field — never a hold that is not there', () => {
    // An older server sends no hold; a clear dock sends held_because
    // null WITH a next_board. The two must stay distinguishable.
    const older = parseYardStatus({ boarding: { dock_depth: 5, at_times: [], summary: 'x' } })
      .boarding;
    expect(older.held_because).toBeNull();
    expect(older.cooldown_remaining_minutes).toBeNull();
    expect(older.last_board_at).toBeNull();
    expect(older.next_board).toBeNull();
    const clear = parseYardStatus({
      boarding: {
        dock_depth: 5,
        at_times: [],
        summary: 'x',
        held_because: null,
        next_board: 'boards on the next tick',
      },
    }).boarding;
    expect(clear.held_because).toBeNull();
    expect(clear.next_board).toBe('boards on the next tick');
  });
});

// The CONDUCTOR block's readings — pure, so "what does a silent
// conductor look like" is a test, not a screenshot.
const health = (over: Partial<ConductorHealth> = {}): ConductorHealth => ({
  last_seen: '2026-09-07T17:50:00Z',
  silent_for_minutes: 3,
  expected_every_minutes: 10,
  silent: false,
  last_verb: 'reconcile',
  last_rc: 0,
  withheld: null,
  ...over,
});

describe('conductorReading', () => {
  test('an alive conductor reads last-seen against its own declared heartbeat', () => {
    expect(conductorReading(health())).toEqual({
      tone: 'ok',
      text: 'last seen 3m ago · expects every 10m',
    });
  });

  test('a silent conductor is an ERROR reading that names the silence', () => {
    const r = conductorReading(health({ silent: true, silent_for_minutes: 47 }));
    expect(r.tone).toBe('err');
    expect(r.text).toBe('SILENT — 47m since it last fired · expects every 10m');
  });

  test('no firing on record is unknown, spelled as unknown — not health, not alarm', () => {
    const r = conductorReading(
      health({ last_seen: null, silent_for_minutes: null, last_verb: null, last_rc: null }),
    );
    expect(r.tone).toBe('warn');
    expect(r.text).toBe('no firing on record — liveness unknown');
  });

  test('an older server with no conductor block says so, muted', () => {
    const r = conductorReading(null);
    expect(r.tone).toBe('muted');
    expect(r.text).toBe('no liveness reading — this server does not report the conductor');
  });

  // Backlog bd506215: a refusal by scope in an alarm's colour was the
  // defect. Withheld is neutral, says so, and never says "unknown".
  test('a withheld heartbeat reads muted, not in your policy scope — never warn, never unknown', () => {
    const r = conductorReading(
      health({
        last_seen: null,
        silent_for_minutes: null,
        last_verb: null,
        last_rc: null,
        withheld: "this caller's policy scope does not read every packet",
      }),
    );
    expect(r.tone).toBe('muted');
    expect(r.text).toBe('not in your policy scope · expects every 10m');
    expect(r.text).not.toContain('unknown');
  });

  test('a heartbeat with no declared interval still reads last-seen', () => {
    expect(conductorReading(health({ expected_every_minutes: null })).text).toBe(
      'last seen 3m ago',
    );
  });
});

describe('lastVerbReading', () => {
  // `last_verb` is the heartbeat rule's VERB (reconcile), read from its
  // registry row — it used to carry the rule's name under a "rule" label.
  test('a clean last pass reads ok with its verb and rc', () => {
    expect(lastVerbReading(health())).toEqual({ tone: 'ok', text: 'reconcile · rc 0' });
  });

  test('a failing last pass is an error the rc names', () => {
    expect(lastVerbReading(health({ last_rc: 3 }))).toEqual({
      tone: 'err',
      text: 'reconcile · rc 3 — the last pass failed',
    });
  });

  test('a verb with no recorded rc reads muted, rc unknown', () => {
    expect(lastVerbReading(health({ last_rc: null }))).toEqual({
      tone: 'muted',
      text: 'reconcile · rc unknown',
    });
  });

  test('no verb on record, and no block at all, both read muted', () => {
    expect(lastVerbReading(health({ last_verb: null })).text).toBe('no verb on record');
    expect(lastVerbReading(null).text).toBe('no verb on record');
  });

  test('a withheld verb says not in your policy scope, muted — not "no verb on record"', () => {
    expect(lastVerbReading(health({ last_verb: null, last_rc: null, withheld: 'x' }))).toEqual({
      tone: 'muted',
      text: 'not in your policy scope',
    });
  });
});

// The boarding RULE line is the server's sentence, verbatim. Until
// dec9c9df the page composed its own — `boardsWhen()` rebuilt "boards
// when the cooldown (45m) clears · or by the clock…" in the browser
// from cooldown_minutes / at_times — while the server already published
// the sentence (`summary`, `next_board`) from the same rule rows. Two
// derivations of one sentence: the server's cooldown wording changed on
// 2026-09-14 (#371, the cooldown is the depth rule's) and the client's
// text did not move, and the next rule change would have split them
// again (a-surface-may-answer-differently-than-its-server). Pinned on
// the source, in the yard-page-order idiom.
describe('the boarding rule line is the server sentence', () => {
  const here = (f: string): string => readFileSync(join(import.meta.dir, f), 'utf8');
  const lens = here('yard-status.ts');
  const yard = here('FloorDeck.svelte');
  const statusPage = here('YardStatusPanel.svelte');

  test('the lens composes no boarding sentence of its own', () => {
    expect(lens).not.toContain('function boardsWhen');
    expect(lens).not.toContain('boards when the dock reaches');
    expect(lens).not.toContain('or by the clock at');
    expect(lens).toContain('composes no boarding sentence of its own');
  });

  test("the yard board's rule line renders boarding.summary, and calls nothing to build it", () => {
    expect(yard).not.toContain('boardsWhen');
    expect(yard).toContain('status.data.boarding.summary');
    const rule = yard.indexOf('<dt>rule</dt>');
    expect(rule).toBeGreaterThan(-1);
    expect(yard.slice(rule, rule + 200)).toContain('{boardingRule}');
  });

  test("the yard status panel renders boarding.summary as the dock's sentence", () => {
    expect(statusPage).toContain('{s.boarding.summary}');
    expect(statusPage).not.toContain('boardsWhen');
  });

  test('the parser passes the server sentence through untouched', () => {
    const sentence =
      'Boards at 4 parked cars (min 45 min between depth-rule boards) or 06:00 / 18:00 UTC; 2 car(s) parked now — below the dock threshold.';
    const b = parseYardStatus({
      boarding: { dock_threshold: 4, cooldown_minutes: 45, dock_depth: 2, at_times: ['06:00', '18:00'], summary: sentence },
    }).boarding;
    expect(b.summary).toBe(sentence);
  });
});

// The "boards" row: why the dock is not boarding, from the server's
// hold. Twice on 2026-09-07 the operator watched a full dock not board
// and asked why; the answer was in the conductor's journal.
describe('boardHold', () => {
  const predicate = (over: Partial<BoardingPredicate> = {}): BoardingPredicate => ({
    dock_threshold: 4,
    cooldown_minutes: 45,
    at_times: [],
    cadence_reading: 'read',
    dock_depth: 5,
    threshold_met: true,
    summary: 'x',
    held_because: null,
    board_in_progress: false,
    cooldown_remaining_minutes: null,
    last_board_at: null,
    last_board_reading: 'read',
    next_board: 'boards on the next tick',
    ...over,
  });

  test('a hold is the primary line, the next sentence beneath, the last board as a clock time', () => {
    const v = boardHold(
      predicate({
        held_because: 'cooldown — 12 min left',
        cooldown_remaining_minutes: 12,
        last_board_at: '2026-09-07T20:41:00Z',
        next_board: 'boards on the next tick once the cooldown clears (12 min)',
      }),
    );
    expect(v).toEqual({
      primary: { tone: null, text: 'held: cooldown — 12 min left' },
      next: 'boards on the next tick once the cooldown clears (12 min)',
      lastBoard: '20:41 UTC',
    });
  });

  // 5b392fd4: for the minute a board assembles its train, the row read
  // "held: cooldown — 30 min left" beside no train — a board that left
  // nothing. The server names the board instead, and it is not a hold.
  test('a board in progress is the primary line, without the held word', () => {
    const { boarding } = parseYardStatus({
      boarding: {
        ...predicate(),
        board_in_progress: true,
        held_because: 'boarding in progress since 19:42Z (no outcome recorded yet)',
        cooldown_remaining_minutes: 30,
        last_board_at: '2026-09-26T19:42:02Z',
        next_board: 'when the board in progress records its outcome',
      },
    });
    expect(boarding.board_in_progress).toBe(true);
    expect(boardHold(boarding)).toEqual({
      primary: { tone: null, text: 'boarding in progress since 19:42Z (no outcome recorded yet)' },
      next: 'when the board in progress records its outcome',
      lastBoard: '19:42 UTC',
    });
  });

  test("a clear dock boards on the next tick — the server's sentence, in ok, never a time", () => {
    const v = boardHold(predicate());
    expect(v).toEqual({
      primary: { tone: 'ok', text: 'boards on the next tick' },
      next: null,
      lastBoard: null,
    });
    expect(v!.primary.text).not.toMatch(/\d\d:\d\d|next at|in \d+m/);
  });

  test('no depth rule reads muted — nothing boards on depth, so nothing is promised', () => {
    const v = boardHold(
      predicate({
        dock_threshold: null,
        threshold_met: null,
        next_board: 'no depth rule is configured — nothing boards on dock depth',
      }),
    );
    expect(v!.primary).toEqual({
      tone: 'muted',
      text: 'no depth rule is configured — nothing boards on dock depth',
    });
  });

  test('an older server that sends no hold gets none — the page states the rule instead', () => {
    expect(boardHold(predicate({ held_because: null, next_board: null }))).toBeNull();
  });

  // 31783deb, the reader-side half. A failed cadence or firing read is
  // not a working hold, so it must not wear the colour of one — and a
  // `last board` slot left blank reads as "it has never boarded", which
  // is the permissive answer the server stopped giving.
  test('an unread cadence is muted, not the plain colour of a working hold', () => {
    const v = boardHold(
      predicate({
        cadence_reading: 'unread',
        dock_threshold: null,
        threshold_met: null,
        held_because: 'the boarding cadence could not be read — no boarding rule can be evaluated',
        next_board: 'cannot say — the boarding cadence could not be read',
      }),
    );
    expect(v!.primary.tone).toBe('muted');
  });

  test('an unread firing says the last board was not read, never a blank', () => {
    const v = boardHold(
      predicate({
        last_board_reading: 'unread',
        last_board_at: null,
        held_because:
          "the board rule's last firing could not be read — the cooldown cannot be evaluated",
      }),
    );
    expect(v!.lastBoard).toBe('not read');
    expect(v!.primary.tone).toBe('muted');
  });

  // Backlog bd506215: the board rule's firing withheld by scope (d0058c92)
  // is neither "not read" (a failure) nor a blank (never boarded).
  test('a withheld firing says not in your policy scope, muted', () => {
    const v = boardHold(
      predicate({
        last_board_reading: 'withheld',
        last_board_at: null,
        held_because:
          "the board rule's last firing is withheld from this caller, whose policy scope does not read every packet — the cooldown cannot be evaluated",
      }),
    );
    expect(v!.lastBoard).toBe('not in your policy scope');
    expect(v!.primary.tone).toBe('muted');
  });

  test('a board that never happened is still a reading — blank, and ok', () => {
    // The honest negative: `Ok(None)` from the registry. The page must
    // keep telling this apart from the unread case above.
    const v = boardHold(predicate({ last_board_reading: 'read', last_board_at: null }));
    expect(v!.lastBoard).toBeNull();
    expect(v!.primary.tone).toBe('ok');
  });
});

describe('the readings on the wire', () => {
  test('a stated reading parses; anything else is not stated, never read', () => {
    const stated = parseYardStatus({
      boarding: { dock_depth: 0, at_times: [], summary: 'x', cadence_reading: 'unread', last_board_reading: 'read' },
    }).boarding;
    expect(stated.cadence_reading).toBe('unread');
    expect(stated.last_board_reading).toBe('read');
    // An older server states neither, and a junk value is not a reading.
    const older = parseYardStatus({ boarding: { dock_depth: 0, at_times: [], summary: 'x' } }).boarding;
    expect(older.cadence_reading).toBeNull();
    expect(older.last_board_reading).toBeNull();
    // Nor does it say a board is running (5b392fd4): absent is false,
    // and so is anything but a literal true.
    expect(older.board_in_progress).toBe(false);
    const truthy = parseYardStatus({ boarding: { dock_depth: 0, at_times: [], summary: 'x', board_in_progress: 'yes' } }).boarding;
    expect(truthy.board_in_progress).toBe(false);
    const junk = parseYardStatus({
      boarding: { dock_depth: 0, at_times: [], summary: 'x', cadence_reading: 'yes' },
    }).boarding;
    expect(junk.cadence_reading).toBeNull();
    // Withheld is a stated reading of its own (d0058c92), not dropped.
    const withheld = parseYardStatus({
      boarding: { dock_depth: 0, at_times: [], summary: 'x', last_board_reading: 'withheld' },
    }).boarding;
    expect(withheld.last_board_reading).toBe('withheld');
  });

  test("an unread cadence keeps the server's sentence, not a rule the lens invented", () => {
    const b = parseYardStatus({
      boarding: {
        dock_threshold: null,
        dock_depth: 2,
        at_times: [],
        cadence_reading: 'unread',
        summary: 'Cannot say when a train boards — the boarding cadence could not be read; 2 car(s) parked now.',
      },
    }).boarding;
    expect(b.cadence_reading).toBe('unread');
    expect(b.summary).toContain('the boarding cadence could not be read');
    expect(b.summary).not.toContain('no boarding rule configured');
  });
});

describe('clockText', () => {
  test('a stamp reads as the UTC clock time it names, in the at_times idiom', () => {
    expect(clockText('2026-09-07T20:41:00Z')).toBe('20:41 UTC');
    expect(clockText('2026-09-07T20:41:00+00:00')).toBe('20:41 UTC');
    expect(clockText('2026-09-07T03:05:09.123Z')).toBe('03:05 UTC');
  });
  test('absent or unparseable is null — never a fabricated time', () => {
    expect(clockText(null)).toBeNull();
    expect(clockText('')).toBeNull();
    expect(clockText('not a stamp')).toBeNull();
  });
});

// The template renders the hold through `boardHold` and nothing else —
// no time of day of its own. Pinned on the source, in the
// yard-page-order idiom, so the W1 hook cannot quietly reopen.
describe('the conductor block renders the server hold', () => {
  const src = readFileSync(join(import.meta.dir, 'FloorDeck.svelte'), 'utf8');

  test('the boards row is the hold — primary line, next beneath, last board as a clock time', () => {
    expect(src).toContain('boardHold(status.data.boarding)');
    expect(src).toContain('{hold.primary.text}');
    expect(src).toContain('{hold.next}');
    expect(src).toContain('last board {hold.lastBoard}');
  });

  test('the hook that waited on the Rust change is closed', () => {
    expect(src).not.toContain('HOOK (needs a Rust change');
  });

  test('the last-verb row is labelled by the fact it shows', () => {
    expect(src).toContain('lastVerbReading(conductor)');
    expect(src).not.toContain('lastRuleReading');
  });
});

describe('elapsedText', () => {
  const now = Date.parse('2026-09-07T18:00:00Z');
  test('minutes under an hour, hours above — the journeyText idiom', () => {
    expect(elapsedText('2026-09-07T17:48:00Z', now)).toBe('12m');
    expect(elapsedText('2026-09-07T15:30:00Z', now)).toBe('2.5h');
  });
  test('an absent or unparseable stamp is null — never a fabricated zero', () => {
    expect(elapsedText(null, now)).toBeNull();
    expect(elapsedText(undefined, now)).toBeNull();
    expect(elapsedText('not a stamp', now)).toBeNull();
    expect(elapsedText('', now)).toBeNull();
  });
});

describe('phaseLabel', () => {
  test('spells every phase for a human', () => {
    expect(phaseLabel('awaiting-ci')).toBe('awaiting CI');
    expect(phaseLabel('converging')).toBe('awaiting cluster convergence');
    expect(phaseLabel('deploying')).toBe('deploying');
  });
});

test('a boarding stall survives the yard wire format and names the PR', () => {
  const since = '2026-10-09T09:21:24.500Z';
  const { trains } = parseYardStatus({
    trains: [{ id: 'train', phase: 'boarding', block: { kind: 'pre-pr-stalled', since } }],
  });
  expect(trains[0]?.block).toEqual({ kind: 'pre-pr-stalled', since });
  expect(blockLabel(trains[0]?.block ?? null)).toContain('STALLED BEFORE PR');
});

describe('blockLabel', () => {
  test('a deploy block leads with its reason — the buried fact, surfaced', () => {
    expect(
      blockLabel({ kind: 'deploy-blocked', reason: 'tree busy', since: null }),
    ).toBe('DEPLOY BLOCKED — tree busy');
  });
  test('a red CI names the failing check when known', () => {
    expect(blockLabel({ kind: 'ci-red', checks: 'test:FAILURE' })).toBe('CI RED — test:FAILURE');
    expect(blockLabel({ kind: 'ci-red', checks: null })).toBe('CI RED');
  });
  test('converge-overdue and stalled read plainly', () => {
    expect(blockLabel({ kind: 'converge-overdue' })).toContain('CONVERGE OVERDUE');
    expect(blockLabel({ kind: 'stalled', since: 'x' })).toContain('STALLED');
  });
  test('no block is null', () => {
    expect(blockLabel(null)).toBeNull();
  });
});

describe('trainTone', () => {
  const base: TrainStatus = {
    id: 't',
    title: 'x',
    phase: 'deploying',
    at_step: null,
    block: null,
    ci_result: null,
    pr_url: null,
    car_count: 0,
    channel: null,
    boarded_at: null,
    eta: { kind: 'unknown', reason: 'not under test' },
  };
  test('a blocked train is an error tone', () => {
    expect(trainTone({ ...base, block: { kind: 'converge-overdue' } })).toBe('err');
  });
  test('an in-flight train is active', () => {
    expect(trainTone(base)).toBe('active');
  });
  test('an arrived train is muted', () => {
    expect(trainTone({ ...base, phase: 'arrived' })).toBe('muted');
  });
});

describe('redsCell', () => {
  test('blank for a clean car — the clean row is unchanged', () => {
    expect(redsCell(0)).toBe('');
  });
  test('an older server that states no count reads blank, not zero', () => {
    expect(redsCell(undefined)).toBe('');
  });
  test('one red is singular, more are plural', () => {
    expect(redsCell(1)).toBe('1 red');
    expect(redsCell(2)).toBe('2 reds');
    expect(redsCell(5)).toBe('5 reds');
  });
});

describe('journeyText', () => {
  test('minutes under an hour, hours above, dash when unknown', () => {
    expect(journeyText(1800)).toBe('30m');
    expect(journeyText(5400)).toBe('1.5h');
    expect(journeyText(null)).toBe('—');
  });
});

describe('gateSlots', () => {
  const gate = (branch: string) => ({ branch, packet_id: `p-${branch}`, since: '2026-09-03', stale: false });

  test('fills the first slots and leaves the rest empty', () => {
    const slots = gateSlots({ capacity: 3, active: [gate('feat/a')] });
    expect(slots).toHaveLength(3);
    expect(slots[0]).toEqual({ kind: 'occupied', gate: gate('feat/a') });
    expect(slots[1]).toEqual({ kind: 'empty' });
    expect(slots[2]).toEqual({ kind: 'empty' });
  });

  test('an empty pipeline is all-free slots at capacity', () => {
    const slots = gateSlots({ capacity: 4, active: [] });
    expect(slots).toHaveLength(4);
    expect(slots.every((s) => s.kind === 'empty')).toBe(true);
  });

  test('over-admission (a count race) widens rather than hiding a running gate', () => {
    // More active than capacity: every running gate stays visible — a
    // slot the operator cannot see is worse than one past the bound.
    const slots = gateSlots({ capacity: 2, active: [gate('a'), gate('b'), gate('c')] });
    expect(slots).toHaveLength(3);
    expect(slots.every((s) => s.kind === 'occupied')).toBe(true);
  });

  test('zero capacity with no gates is no slots', () => {
    expect(gateSlots({ capacity: 0, active: [] })).toEqual([]);
  });
});

describe('an active gate carries the server\'s stale flag', () => {
  test('stale is read as sent; absent reads false, never a fabricated alarm', () => {
    const s = parseYardStatus({
      gates: { capacity: 3, active: [
        { branch: 'feat/a', packet_id: 'p1', since: '2026-09-07', stale: true },
        { branch: 'feat/b', packet_id: 'p2', since: '2026-09-07' },
      ], queued: [], typical_seconds: null },
    });
    expect(s.gates.active.map(g => g.stale)).toEqual([true, false]);
  });
});

// A GATE-RUN'S AGE IS TWO AGES (backlog 4d088a7e). Gate-run 6d5d85fb
// waited 46 minutes in line and ran 14, and every surface read "open 60
// min" — David asked what the gate going for an hour was doing, and the
// answer took kubectl. The server now carries both ages and its own
// word for the bay running past twice the median; the page says them.
describe('an active gate reads its queued and running ages apart', () => {
  test('the server\'s launch, both ages and its troubled word are read as sent', () => {
    const s = parseYardStatus({
      gates: { capacity: 4, typical_seconds: 1080, queued: [], active: [
        { branch: 'fix/drift', packet_id: 'p1', since: '2026-09-28T01:44:10Z',
          launched_at: '2026-09-28T02:30:00Z', queued_seconds: 2760, running_seconds: 840, troubled: false },
        { branch: 'fix/slow', packet_id: 'p2', since: '2026-09-28T01:00:00Z',
          launched_at: '2026-09-28T01:00:00Z', queued_seconds: 0, running_seconds: 2460, troubled: true },
      ] },
    });
    const [drift, slow] = s.gates.active;
    expect(drift!.launched_at).toBe('2026-09-28T02:30:00Z');
    expect(drift!.queued_seconds).toBe(2760);
    expect(drift!.running_seconds).toBe(840);
    expect(drift!.troubled).toBe(false);
    expect(slow!.troubled).toBe(true);
    expect(bayTimes(drift!, s.gates.typical_seconds)).toBe('queued 46m · running 14m · median 18m');
    expect(bayTimes(slow!, s.gates.typical_seconds)).toBe('queued 0m · running 41m · median 18m');
  });

  test('an older server, or an unstamped run: the wait is unknown, never zero, and no alarm is invented', () => {
    const s = parseYardStatus({
      gates: { capacity: 3, typical_seconds: null, queued: [], active: [
        { branch: 'feat/a', packet_id: 'p1', since: '2026-09-07T23:00:00Z' },
      ] },
    });
    const g = s.gates.active[0]!;
    expect(g.launched_at).toBeNull();
    expect(g.queued_seconds).toBeNull();
    expect(g.running_seconds).toBeNull();
    expect(g.troubled).toBe(false);
    expect(bayTimes(g, null)).toBe('wait unrecorded · running — · no median measured');
  });

  test('the packet page finds its packet in a bay, in the line, or nowhere', () => {
    const s = parseYardStatus({
      gates: { capacity: 1, typical_seconds: 1080, active: [
        { branch: 'fix/drift', packet_id: 'p1', since: '2026-09-28T01:44:10Z',
          launched_at: '2026-09-28T02:30:00Z', queued_seconds: 2760, running_seconds: 840, troubled: true },
      ], queued: [
        { branch: 'fix/next', packet_id: 'q1', queued_at: '2026-09-28T02:40:00Z', position: 1,
          waiting_seconds: 240, estimated_wait_seconds: 240 },
      ] },
    });
    expect(gateStanding(s.gates, 'p1')).toEqual({
      kind: 'running',
      text: 'queued 46m · running 14m · median 18m',
      troubled: true,
    });
    expect(gateStanding(s.gates, 'q1')).toEqual({
      kind: 'queued',
      text: '#1 in line · waiting 4m · est. ~4m',
      troubled: false,
    });
    expect(gateStanding(s.gates, 'elsewhere')).toBeNull();
  });

  test('a settled run reads its two ages off its own stamps, and nothing it cannot', () => {
    expect(settledGateTimes({
      opened_at: '2026-09-28T01:44:10Z',
      launched_at: '2026-09-28T02:30:10Z',
      closed_at: '2026-09-28T02:54:32Z',
    })).toBe('queued 46m · ran 24m');
    expect(settledGateTimes({ opened_at: '2026-09-28T01:44:10Z', closed_at: '2026-09-28T02:54:32Z' })).toBeNull();
    expect(settledGateTimes({ opened_at: '2026-09-28T01:44:10Z', launched_at: '2026-09-28T02:30:10Z' })).toBeNull();
    expect(settledGateTimes(undefined)).toBeNull();
  });
});

describe('the gate QUEUE — runs waiting for a slot', () => {
  // A queued run is correctly kept out of the bays, and until this
  // landed nothing else showed it: three busy bays with two waiting read
  // exactly like three busy bays, so an operator could not tell a queued
  // gate from one that never launched.
  test('the queue is parsed in the order the server set, with its estimate', () => {
    const s = parseYardStatus({
      gates: {
        capacity: 3,
        active: [{ branch: 'feat/gating', packet_id: 'p1', since: '2026-09-07T23:00:00Z' }],
        typical_seconds: 900,
        queued: [
          {
            branch: 'feat/first',
            packet_id: 'q1',
            queued_at: '2026-09-07T23:05:00Z',
            position: 1,
            waiting_seconds: 600,
            estimated_wait_seconds: 300,
          },
          {
            branch: 'feat/second',
            packet_id: 'q2',
            queued_at: '2026-09-07T23:07:00Z',
            position: 2,
            waiting_seconds: 480,
            estimated_wait_seconds: 1200,
          },
        ],
      },
    });
    expect(s.gates.queued.map(q => q.branch)).toEqual(['feat/first', 'feat/second']);
    expect(s.gates.queued.map(q => q.position)).toEqual([1, 2]);
    expect(s.gates.queued[0]!.waiting_seconds).toBe(600);
    expect(s.gates.queued[0]!.estimated_wait_seconds).toBe(300);
    expect(s.gates.typical_seconds).toBe(900);
  });

  test('an older server sends no queue — empty lane, no measurement, never a fabricated wait', () => {
    const s = parseYardStatus({ gates: { capacity: 3, active: [], queued: [], typical_seconds: null } });
    expect(s.gates.queued).toEqual([]);
    expect(s.gates.typical_seconds).toBeNull();
  });

  test('a wait the server could not derive stays unknown', () => {
    const s = parseYardStatus({
      gates: {
        capacity: 3,
        active: [],
        queued: [{ branch: 'feat/x', packet_id: 'q1', queued_at: '2026-09-07T23:05:00Z', position: 1 }],
      },
    });
    expect(s.gates.queued[0]!.waiting_seconds).toBeNull();
    expect(s.gates.queued[0]!.estimated_wait_seconds).toBeNull();
  });

  test('the lane line states the place, the wait and the measured estimate', () => {
    const q = {
      branch: 'feat/x',
      packet_id: 'q1',
      queued_at: '2026-09-07T23:05:00Z',
      position: 2,
      waiting_seconds: 720,
      estimated_wait_seconds: 1080,
    } as const;
    expect(queueLabel(q)).toBe('#2 in line · waiting 12m · est. ~18m');
    expect(queueLabel({ ...q, position: 0, waiting_seconds: null, estimated_wait_seconds: null })).toBe('position unknown');
    expect(queueLabel({ ...q, estimated_wait_seconds: 0 })).toBe('#2 in line · waiting 12m · a slot is free now');
    expect(queueLabel({ ...q, estimated_wait_seconds: null })).toBe('#2 in line · waiting 12m');
    expect(queueLabel({ ...q, waiting_seconds: null, estimated_wait_seconds: null })).toBe('#2 in line');
  });
});

// The ETA on a train in flight. The gates panel beside it has carried a
// measured `typical_seconds` for months; trains never got the
// equivalent, and the cost landed on the operator, who had to ask a
// human whether a 20-minute transit was normal — twice.
//
// MEASURED 2026-09-10 against the live record (1,014 pr-trains): 696
// cancelled, 254 arrived, 143 with a readable board→merge leg, 105 with
// a readable merge→arrival leg. board→merge p10/median/p90 = 890 / 1206
// / 1709s; merge→arrival = 589 / 1183 / 4799s.
describe('the ETA on a train in flight', () => {
  const estimate = (over: Partial<Extract<TrainEta, { kind: 'estimate' }>> = {}) =>
    ({
      kind: 'estimate',
      leg: 'boarding → arrival',
      remaining_seconds: 2100,
      remaining_low_seconds: 1200,
      remaining_high_seconds: 4500,
      sample_size: 105,
      basis: 'median of recent arrivals — boarding→merge from 143, merge→arrival from 105',
      overdue: false,
      ...over,
    }) as TrainEta;

  test('parses the estimate off the train row', () => {
    const s = parseYardStatus({
      trains: [
        {
          id: 't1',
          title: 'train #200',
          phase: 'awaiting-ci',
          eta: {
            kind: 'estimate',
            leg: 'boarding → arrival',
            remaining_seconds: 2100,
            remaining_low_seconds: 1200,
            remaining_high_seconds: 4500,
            sample_size: 105,
            basis: 'median of recent arrivals',
            overdue: false,
          },
        },
      ],
    });
    const eta = s.trains[0]!.eta;
    expect(eta.kind).toBe('estimate');
    if (eta.kind !== 'estimate') throw new Error('unreachable');
    expect(eta.remaining_seconds).toBe(2100);
    expect(eta.leg).toBe('boarding → arrival');
    expect(eta.sample_size).toBe(105);
  });

  // A server that does not send one, and a kind this build does not
  // model, both read as "no estimate" with a reason — never as a
  // fabricated zero, and never by failing the whole page.
  test('an absent or unknown eta reads as no estimate, with a reason', () => {
    const missing = parseYardStatus({ trains: [{ id: 't1', title: 'x', phase: 'boarding' }] });
    const eta = missing.trains[0]!.eta;
    expect(eta.kind).toBe('unknown');
    if (eta.kind !== 'unknown') throw new Error('unreachable');
    expect(eta.reason.length).toBeGreaterThan(0);

    const weird = parseYardStatus({
      trains: [{ id: 't1', title: 'x', phase: 'boarding', eta: { kind: 'from-the-future' } }],
    });
    expect(weird.trains[0]!.eta.kind).toBe('unknown');
  });

  // The SPREAD is published, not flattened. A single number would
  // over-claim: within one car count the measured arrivals ranged 770s
  // to 4,274s, so the label carries the 10th–90th band beside the median.
  test('the reading states the median AND the spread', () => {
    const r = etaReading(estimate());
    expect(r.text).toBe('~35m left (20m–1.3h)');
    expect(r.tone).toBe('ok');
  });

  // "A troubled packet must look troubled" (CLAUDE.md §Diagnosis): past
  // the 90th percentile of everything measured, the chip stops counting
  // down and says so.
  test('a train past the measured spread reads overdue, in an alarm tone', () => {
    const r = etaReading(estimate({ overdue: true, remaining_seconds: 0 }));
    expect(r.text).toContain('overdue');
    expect(r.tone).toBe('err');
    expect(r.text).not.toContain('~0m left');
  });

  // No estimate is a stated refusal, never a blank or a zero.
  test('no estimate says so, and the reason is readable', () => {
    const r = etaReading({
      kind: 'unknown',
      reason: 'too little history to measure — 3 arrived train(s) in the window, 3 with a readable leg, 10 needed',
    });
    expect(r.text).toBe('no ETA');
    expect(r.tone).toBe('muted');
    expect(etaDetail({ kind: 'unknown', reason: 'too little history — 3 of 10' })).toBe(
      'too little history — 3 of 10',
    );
  });

  // The LEG is on the tooltip, because board→arrival and merge→arrival
  // are materially different lengths (a median of 2,389s against 1,183s)
  // and a reader who has to guess which one has no estimate.
  test('the detail names the leg and the basis', () => {
    const d = etaDetail(estimate());
    expect(d).toContain('boarding → arrival');
    expect(d).toContain('median of recent arrivals');
    expect(d).toContain('105');
  });

  test('the detail of a merged train names the merge leg', () => {
    const d = etaDetail(estimate({ leg: 'merge → arrival', basis: 'median of 105 legs' }));
    expect(d).toContain('merge → arrival');
  });
});


test('resident supervision absence never borrows an earlier healthy word', () => {
  expect(gateSupervisionLabel(undefined)).toBe('supervision unknown');
  expect(gateSupervisionLabel({ state: 'unknown', reason: 'latest firing has no observation' }))
    .toBe('supervision unknown: latest firing has no observation');
  expect(gateSupervisionLabel({ state: 'completed', reason: null })).toBe('supervision observed');
});

test('a queued packet shows its own latest resident refusal and never another packet reason', () => {
  const reading = parseYardStatus({ gate_queue_supervision: {
    contract_version: 1, state: 'completed', reason: null,
    observation: { report: { retained: [
      { packet: 'first', reason: 'original source step is no longer active' },
      { packet: 'other', reason: 'other source' },
    ] } },
  } }).gate_queue_supervision;
  expect(gateSupervisionLabel(reading, 'first')).toBe('retained: original source step is no longer active');
  expect(gateSupervisionLabel(reading, 'missing')).toBe('supervision observed');
  expect(gateSupervisionLabel({ ...reading!, state: 'unknown', reason: 'latest firing failed' }, 'first'))
    .toBe('supervision unknown: latest firing failed');
});

test('historical successful supervision stays visibly historical during an outage', () => {
  const reading = parseYardStatus({ gate_queue_supervision: {
    contract_version: 1, state: 'unknown', reason: 'latest firing failed',
    last_successful: { state: 'observed', record: { firing_id: 'original',
      detail: { observations: { gate_queue: { observed_at: '2026-10-16T00:00:01Z' } } } } },
  } }).gate_queue_supervision;
  expect(gateSupervisionLabel(reading)).toBe('supervision unknown: latest firing failed · last observed 2026-10-16T00:00:01Z');
});

// A FOLDED CAR SAYS SO (design 2f75d67d Q1, backlog 6e6ab9ac): a held
// car folded into its carrier names that carrier, says no Release lifts
// it, and names the road back; every other held car says nothing.
describe('heldCarFold', () => {
  const row = {
    id: 'c0ffee00-0000-4000-8000-000000000000',
    title: 't',
    branch: 'fix/folded',
    parked_since: '2026-12-08',
    reason: 'waiting on a node',
  };

  test('names the carrier, the missing Release and the undo', () => {
    const said = heldCarFold({ ...row, folded_into: 'a4d3f84e-0000-4000-8000-000000000000' });
    expect(said).toContain('folded into car a4d3f84e');
    expect(said).toContain('lands when that car lands');
    expect(said).toContain('boss car fold c0ffee00-0000-4000-8000-000000000000 --undo --why');
  });

  // Review b639b5cf F2: a car that was UNHELD when it was folded gets
  // the fold's own hold reason ('folded into car X (branch) — it lands
  // when that car lands', car_fold.rs), so the line does not name the
  // carrier a second time; it keeps only what the reason does not say.
  test('does not repeat the carrier when the hold reason already names the fold', () => {
    const said = heldCarFold({
      ...row,
      reason: 'folded into car a4d3f84e (fix/carrier) — it lands when that car lands',
      folded_into: 'a4d3f84e-0000-4000-8000-000000000000',
    });
    expect(said).not.toContain('folded into car');
    expect(said).toContain('no Release lifts it');
    expect(said).toContain('boss car fold c0ffee00-0000-4000-8000-000000000000 --undo --why');
  });

  // Review 1fd1b257 F1: the fold door keeps a hold reason that was already
  // there, so a preserved note may begin with the same words and name no
  // carrier, or name a carrier the car is no longer folded into. The
  // structured folded_into is the truth: only a reason naming THAT car
  // lets the line skip it.
  test('names the carrier when a preserved note begins the same way but names no car', () => {
    const s = parseYardStatus({
      held_cars: [
        {
          ...row,
          reason: 'folded into the backlog plan earlier, awaiting the next carrier',
          folded_into: 'a4d3f84e-0000-4000-8000-000000000000',
        },
      ],
    });
    const said = heldCarFold(s.held_cars[0]!);
    expect(s.held_cars[0]!.release ?? null).toBeNull();
    expect(said).toContain('folded into car a4d3f84e');
    expect(said).toContain('lands when that car lands');
    expect(said).toContain('no Release lifts it');
  });

  // Design 2f75d67d D2: "an abandoned carrier leaves the folded car closed
  // by nothing and drawn as orphaned". The server carries how the carrier
  // was spent; the line must then never say it lands when that car lands,
  // not even when the hold reason is the fold door's own sentence saying so.
  test('says a carrier spent without landing will not carry the car', () => {
    const s = parseYardStatus({
      held_cars: [
        {
          ...row,
          reason: 'folded into car a4d3f84e (fix/carrier) — it lands when that car lands',
          folded_into: 'a4d3f84e-0000-4000-8000-000000000000',
          carrier_spent: "closed, outcome 'abandoned'",
        },
        { ...row, folded_into: 'a4d3f84e-0000-4000-8000-000000000000', carrier_spent: 7 },
      ],
    });
    expect(s.held_cars[0]!.carrier_spent).toBe("closed, outcome 'abandoned'");
    const said = heldCarFold(s.held_cars[0]!);
    expect(said).toContain('folded into car a4d3f84e');
    expect(said).toContain("closed, outcome 'abandoned'");
    expect(said).toContain('will not land with it');
    expect(said).not.toContain('lands when that car lands');
    expect(said).toContain('boss car fold c0ffee00-0000-4000-8000-000000000000 --undo --why');
    expect(s.held_cars[1]!.carrier_spent).toBeNull();
    expect(heldCarFold(s.held_cars[1]!)).toContain('lands when that car lands');
  });

  // Backlog 36845335: a car whose work landed inside another says which,
  // and whether this viewer may close it; anything else is no landing.
  test('reads the car a held car’s work landed in, and why it may not be closed here', () => {
    const at = (landed_in: unknown) =>
      parseYardStatus({ held_cars: [{ ...row, landed_in }] }).held_cars[0]!.landed_in;
    expect(at({ carrier: 'a4d3f84e', refusal: null })).toEqual({ carrier: 'a4d3f84e', refusal: null });
    expect(at({ carrier: 'a4d3f84e', refusal: 'reserved' })).toEqual({ carrier: 'a4d3f84e', refusal: 'reserved' });
    for (const none of [undefined, null, 'a4d3f84e', { carrier: ' ' }, { refusal: null }]) {
      expect(at(none)).toBeNull();
    }
  });

  // Review 0ff9804f F1: the REASON CELL printed the stored hold reason
  // above the fold line, so a car the fold door held carried both "it
  // lands when that car lands" and "this car will not land with it". The
  // cell is what the operator reads, so it is asserted whole: the fold
  // door's own sentence gives way to the orphaned-carrier line, while an
  // operator's own reason stays beside it and nothing is rewritten on the
  // record (the cell is a view of the row, never a write).
  test('the reason cell replaces the fold door sentence when the carrier is spent', () => {
    const canonical = 'folded into car a4d3f84e (fix/carrier) — it lands when that car lands';
    const s = parseYardStatus({
      held_cars: [
        {
          ...row,
          reason: canonical,
          folded_into: 'a4d3f84e-0000-4000-8000-000000000000',
          carrier_spent: "closed, outcome 'abandoned'",
        },
        {
          ...row,
          reason: 'waiting on a node',
          folded_into: 'a4d3f84e-0000-4000-8000-000000000000',
          carrier_spent: "closed, outcome 'abandoned'",
        },
        { ...row, reason: canonical, folded_into: 'a4d3f84e-0000-4000-8000-000000000000' },
      ],
    });
    const cellText = (c: ReturnType<typeof heldCarReasonCell>) => [c.reason, c.fold].filter((x) => x !== null).join(' ');

    const orphan = heldCarReasonCell(s.held_cars[0]!);
    expect(orphan.reason).toBeNull();
    expect(cellText(orphan)).not.toContain('lands when that car lands');
    expect(cellText(orphan)).toContain('folded into car a4d3f84e');
    expect(cellText(orphan)).toContain('will not land with it');
    // The record keeps the fold door's sentence; only the cell drops it.
    expect(s.held_cars[0]!.reason).toBe(canonical);

    const operator = heldCarReasonCell(s.held_cars[1]!);
    expect(operator.reason).toBe('waiting on a node');
    expect(operator.fold).toContain('will not land with it');

    const live = heldCarReasonCell(s.held_cars[2]!);
    expect(live.reason).toBe(canonical);
    expect(live.fold).toContain('no Release lifts it');

    const unfolded = heldCarReasonCell({ ...row });
    expect(unfolded).toEqual({ reason: 'waiting on a node', fold: null });
  });

  // Review 6537c8a9 F1: the fold door prints the carrier's branch verbatim
  // inside the parentheses (car_fold.rs), and Git accepts a branch such as
  // feat/carrier(v2) (git check-ref-format exits 0). The matcher refused
  // any parenthesis in the target, so for such a spent carrier the cell
  // kept the door's promise beside the line saying the car will not land.
  // Every Git-valid branch is the door's own sentence; an operator's
  // reason, and a target no Git branch could be, still are not.
  test('the reason cell drops the fold door sentence for a parenthesized carrier branch', () => {
    const into = 'a4d3f84e-0000-4000-8000-000000000000';
    const spent = "closed, outcome 'abandoned'";
    const door = (branch: string) => `folded into car a4d3f84e (${branch}) — it lands when that car lands`;
    const cell = (reason: string, carrier_spent?: string) =>
      heldCarReasonCell({ ...row, reason, folded_into: into, ...(carrier_spent ? { carrier_spent } : {}) });

    // Review c75b2bff F1: `@` alone is a branch too (git check-ref-format
    // --branch '@' and refs/heads/@ both exit 0); only `@{` is refused.
    for (const branch of ['feat/carrier(v2)', 'fix/carrier', 'a4d3f84e', 'feat/(x)', 'feat/x)(y', '@', 'x@y', '@/a']) {
      const c = cell(door(branch), spent);
      expect(c.reason).toBeNull();
      expect(c.fold).toContain('will not land with it');
    }
    // A live carrier: the door's sentence stays, and the fold line does
    // not name the carrier a second time.
    const live = cell(door('feat/carrier(v2)'));
    expect(live.reason).toBe(door('feat/carrier(v2)'));
    expect(live.fold).not.toContain('folded into car');

    // An operator's own reason is never read as the door's sentence.
    expect(cell('waiting on a node', spent).reason).toBe('waiting on a node');
    // Nor is a target no Git branch can be: whitespace, `..`, `@{`, or the
    // two names git check-ref-format --branch refuses though refs/heads/
    // would take them, HEAD and a leading `-` (each verdict measured with
    // git 2.39.5).
    for (const target of ['feat/x) (y', 'feat/a..b', 'feat/x lock', '@{', 'feat/a@{b', 'HEAD', '-foo']) {
      expect(cell(door(target), spent).reason).toBe(door(target));
    }
  });

  // Review 0c449202 F1: the fold door writes ONLY the carrier's
  // eight-character id in its sentence (car_fold.rs, fold_writes:
  // short(carrier)), and it keeps a hold reason already on the review
  // step. A note spelling the carrier's FULL UUID in the door's shape was
  // therefore written by a person, never by the door, and the cell hid it
  // for a spent carrier. It stays, beside the spent-carrier line.
  test('the reason cell keeps a full-UUID note beside the spent-carrier line', () => {
    const into = 'a4d3f84e-0000-4000-8000-000000000000';
    const note = `folded into car ${into} (fix/carrier) — it lands when that car lands`;
    const c = heldCarReasonCell({ ...row, reason: note, folded_into: into, carrier_spent: 'closed, no landing recorded' });
    expect(c.reason).toBe(note);
    expect(c.fold).toContain('which was spent without landing');
    expect(c.fold).toContain('will not land with it');
    // The door's own sentence for the same carrier is still replaced.
    const door = 'folded into car a4d3f84e (fix/carrier) — it lands when that car lands';
    expect(heldCarReasonCell({ ...row, reason: door, folded_into: into, carrier_spent: 'closed, no landing recorded' }).reason).toBeNull();
    // A live carrier: the full-UUID note is not the door's sentence either,
    // so the fold line states the landing dependency from the structured
    // field itself.
    const live = heldCarReasonCell({ ...row, reason: note, folded_into: into });
    expect(live.reason).toBe(note);
    expect(live.fold).toContain('folded into car a4d3f84e — it lands when that car lands');
  });

  test('names the carrier when the hold reason names a different car', () => {
    const said = heldCarFold({
      ...row,
      reason: 'folded into car 11111111 (fix/old-carrier) — it lands when that car lands',
      folded_into: 'a4d3f84e-0000-4000-8000-000000000000',
    });
    expect(said).toContain('folded into car a4d3f84e');
    expect(said).toContain('lands when that car lands');
  });

  // Review e1460c8d F1: a preserved note can OPEN with this very carrier
  // and go on to deny the fold, and one that only names the car states no
  // landing dependency at all. Only the fold door's own sentence states
  // it, so only that sentence lets the line leave the dependency out.
  test('states the landing dependency when a preserved note names the carrier but denies the fold', () => {
    const s = parseYardStatus({
      held_cars: [
        {
          ...row,
          reason: 'folded into car a4d3f84e was ruled out at the earlier review',
          folded_into: 'a4d3f84e-0000-4000-8000-000000000000',
        },
      ],
    });
    const said = heldCarFold(s.held_cars[0]!);
    expect(said).toContain('folded into car a4d3f84e');
    expect(said).toContain('lands when that car lands');
    expect(said).toContain('no Release lifts it');
  });

  test('states the landing dependency when the note names the carrier and nothing more', () => {
    for (const reason of ['folded into car a4d3f84e', 'folded into car a4d3f84e (fix/carrier) — awaiting a node']) {
      const said = heldCarFold({ ...row, reason, folded_into: 'a4d3f84e-0000-4000-8000-000000000000' });
      expect(said).toContain('lands when that car lands');
    }
  });

  // Review e0b47ac9 F1: a legal Git branch such as feat/example(v2) is
  // not a legal bare shell word, so the copied undo broke the shell before
  // the door could read it. The undo names the folded packet's UUID, which
  // the door resolves (rerail::select_car) and which is always one word.
  test('names the folded packet UUID in the undo, never the branch', () => {
    const s = parseYardStatus({
      held_cars: [
        { ...row, branch: 'feat/example(v2)', folded_into: 'a4d3f84e-0000-4000-8000-000000000000' },
      ],
    });
    const said = heldCarFold(s.held_cars[0]!);
    expect(said).toContain('`boss car fold c0ffee00-0000-4000-8000-000000000000 --undo --why <reason>`');
    expect(said).not.toContain('feat/example(v2)');
  });

  test('says nothing for a car that is not folded', () => {
    expect(heldCarFold(row)).toBeNull();
    expect(heldCarFold({ ...row, folded_into: null })).toBeNull();
    expect(heldCarFold({ ...row, folded_into: '  ' })).toBeNull();
  });
});

// THE YARD'S UNDO CONTROL (design 2f75d67d Q1, backlog 6e6ab9ac): what it
// posts to POST /api/jobs/{car}/unfold, how the door's answer is said, and
// what the yard reads of the car afterwards.
describe('undoing a fold from the yard', () => {
  const into = 'a4d3f84e-0000-4000-8000-000000000000';
  const id = 'c0ffee00-0000-4000-8000-000000000000';
  const held = { id, title: 't', branch: 'fix/folded', parked_since: '2026-12-08', reason: 'waiting on a node' };
  const ready = (...held_cars: readonly unknown[]) =>
    ({ kind: 'ready', data: parseYardStatus({ held_cars }) }) as const;

  test('asks with the reason and the FULL id of the carrier the row showed', () => {
    expect(unfoldAsk(into, '  they no longer pair  ')).toEqual({ why: 'they no longer pair', folded_into: into });
  });

  test('a blank reason asks nothing', () => {
    expect(unfoldAsk(into, '')).toBeNull();
    expect(unfoldAsk(into, ' \n ')).toBeNull();
  });

  // The door answers {car, branch, carrier, unfolded, claim, hold}: what
  // became of the claim is part of the answer, because a claim can be left
  // standing on a finished carrier (http/unfold.rs `withdraw`).
  test('an answered undo says what became of the claim on the carrier', () => {
    const said = unfoldSaid(true, 200, JSON.stringify({ car: id, carrier: into, claim: 'withdrawn', hold: 'x' }));
    expect(said).toBe('fold into car a4d3f84e undone; its claim on that car: withdrawn');
    const spent = 'left standing: car a4d3f84e is closed, so it bars nothing and cannot be written';
    expect(unfoldSaid(true, 200, JSON.stringify({ carrier: into, claim: spent }))).toContain(spent);
  });

  test('an OK whose body is not the door’s is shown as it came, never as an undo', () => {
    for (const body of ['<html>', '', '[]', 'null', '{"carrier":7}']) {
      const said = unfoldSaid(true, 200, body);
      expect(said).not.toContain('undone;');
      expect(said).toContain('HTTP 200');
      expect(said).toContain(body);
    }
  });

  test('a refusal and a part-way stop are the door’s own words, whole', () => {
    const partial =
      'boss car fold --undo: car c0ffee00 is unfolded and still held — read back — but its claim on carrier car a4d3f84e STILL STANDS (no grant)';
    expect(unfoldSaid(false, 403, `${partial}\n`)).toBe(`HTTP 403 — ${partial}`);
    expect(unfoldSaid(false, 502, '')).toBe('HTTP 502');
  });

  // Backlog d2940c88: the door can answer 409 'Nothing was written' after
  // it cleared the mark. So what the car says now is READ, never taken
  // from the answer — and a read that failed or does not list the car is
  // not a car whose fold is gone.
  test('what the car says now comes from the yard read, not from the answer', () => {
    expect(foldNow(ready({ ...held, folded_into: into }), id)).toBe('the car now reads: folded into car a4d3f84e');
    expect(foldNow(ready(held), id)).toBe('the car now reads: not folded, and held (waiting on a node)');
    const gone = foldNow(ready({ ...held, id: 'other' }), id);
    expect(gone).toContain('not among the held cars');
    expect(gone).not.toContain('not folded');
    const unread = foldNow({ kind: 'failed', error: '/api/yard/status: HTTP 503' }, id);
    expect(unread).toContain('HTTP 503');
    expect(unread).toContain('not known');
  });
});
