import { afterEach, describe, expect, test } from 'bun:test';
import {
  answerBody,
  answerFlag,
  fetchFlagDesk,
  flagAge,
  flagDeskFromResponse,
  outcomeText,
  unreadableText,
} from './flagDesk';

// The desk read's body as `GET /api/flags/desk/{person}` answers it
// (crates/core/boss-jobs/src/http/flags.rs `desk_flags`, design 59728673
// car 2), oldest flag first.
function deskBody(rows: unknown[], over: Record<string, unknown> = {}) {
  return {
    person: 'emp-david',
    read_at: '2026-12-14T06:00:00+00:00',
    count: rows.length,
    fallback_role: 'platform-admin',
    flags: rows,
    unreadable_jobs: [],
    ...over,
  };
}

function row(over: Record<string, unknown> = {}, flag: Record<string, unknown> = {}) {
  return {
    job_id: 'job-1',
    job_kind: 'backlog-item',
    job_title: 'No door launches a robot',
    job_status: 'open',
    age_seconds: 7200,
    routed: { by: 'fallback', seated_at: null, walked_from: 'engineering' },
    flag: {
      id: 'f1',
      question: 'Which issuer holds the account?',
      context_md: 'Issuer 68e53553 and parent 3869107c are parked.',
      proposal: 'Release the issuer hold first.',
      why: 'the build waits on it',
      flagged_by: 'agent-claude',
      at: '2026-12-14T04:00:00Z',
      station: 'engineering',
      ...flag,
    },
    ...over,
  };
}

describe('flagDeskFromResponse', () => {
  test('a desk lists each open flag with its question, proposal, age and route, in the order the server gave', () => {
    const older = row({ job_id: 'job-0', age_seconds: 90000 }, { id: 'f0', at: '2026-12-13T05:00:00Z' });
    const state = flagDeskFromResponse(200, deskBody([older, row()]));
    expect(state.kind).toBe('ready');
    if (state.kind !== 'ready') return;
    expect(state.rows.map(r => r.flag.id)).toEqual(['f0', 'f1']);
    const r = state.rows[1]!;
    expect(r.jobId).toBe('job-1');
    expect(r.jobTitle).toBe('No door launches a robot');
    expect(r.flag.question).toBe('Which issuer holds the account?');
    expect(r.flag.proposal).toBe('Release the issuer hold first.');
    expect(r.flag.contextMd).toBe('Issuer 68e53553 and parent 3869107c are parked.');
    expect(r.flag.flaggedBy).toBe('agent-claude');
    expect(r.ageSeconds).toBe(7200);
    expect(r.routedBy).toBe('fallback');
    expect(state.readAt).toBe('2026-12-14T06:00:00+00:00');
  });

  test('a desk the service cannot compute is said, with its reason, never shown as an empty desk', () => {
    const state = flagDeskFromResponse(503, {
      error: 'the flag desk cannot be computed: the station tree: timeout',
    });
    expect(state.kind).toBe('error');
    if (state.kind !== 'error') return;
    expect(state.reason).toContain('the station tree: timeout');
  });

  test('a deployment without the desk read is unavailable, not empty', () => {
    expect(flagDeskFromResponse(404, null).kind).toBe('unavailable');
  });

  test('a body that is not a desk is an error', () => {
    expect(flagDeskFromResponse(200, { flags: 'none' }).kind).toBe('error');
    expect(flagDeskFromResponse(200, null).kind).toBe('error');
  });

  test('a row whose flag cannot be read is named as unreadable, never dropped in silence', () => {
    const broken = row({ job_id: 'job-9' }, { id: undefined, question: undefined });
    const state = flagDeskFromResponse(200, deskBody([broken, row()], { unreadable_jobs: ['job-7'] }));
    expect(state.kind).toBe('ready');
    if (state.kind !== 'ready') return;
    expect(state.rows.map(r => r.flag.id)).toEqual(['f1']);
    expect(state.unreadableJobs).toEqual(['job-7', 'job-9']);
  });

  test('a flag with no context is unreadable, as one with no question is', () => {
    for (const context_md of [undefined, null, '']) {
      const state = flagDeskFromResponse(200, deskBody([row({ job_id: 'job-9' }, { context_md })]));
      if (state.kind !== 'ready') throw new Error(state.kind);
      expect(state.rows).toEqual([]);
      expect(state.unreadableJobs).toEqual(['job-9']);
    }
  });

  test('a job with several unreadable flags is named once', () => {
    const broken = (id: string) => row({ job_id: 'job-9' }, { id, question: undefined });
    const state = flagDeskFromResponse(
      200,
      deskBody([broken('a'), broken('b')], { unreadable_jobs: ['job-7', 'job-9'] }),
    );
    if (state.kind !== 'ready') throw new Error(state.kind);
    expect(state.unreadableJobs).toEqual(['job-7', 'job-9']);
  });

  test('an age the server could not read stays unknown', () => {
    const state = flagDeskFromResponse(200, deskBody([row({ age_seconds: null })]));
    if (state.kind !== 'ready') throw new Error(state.kind);
    expect(state.rows[0]!.ageSeconds).toBeNull();
  });
});

describe('unreadableText', () => {
  test('a desk with a hole in it says what is unknown, beside rows or alone', () => {
    expect(unreadableText(['job-1'], 0)).toBe(
      "1 job carries flags that couldn't be read: job-1. Whether a flag waits on you is unknown.",
    );
    expect(unreadableText(['job-1', 'job-2'], 3)).toBe(
      "2 jobs carry flags that couldn't be read: job-1, job-2. Whether another flag waits on you is unknown.",
    );
  });
});

describe('outcomeText', () => {
  test('a recorded answer names its decision', () => {
    expect(outcomeText({ kind: 'answered', decisionKey: 'decision_x' }, 'left')).toBe(
      'Recorded as decision_x.',
    );
  });

  test('a refusal keeps the server words, and does not say nothing is recorded', () => {
    const said = outcomeText({ kind: 'refused', status: 409, reason: 'this flag was answered already' }, 'left');
    expect(said).toBe('Refused (HTTP 409): this flag was answered already');
  });

  test('a lost reply is unknown, with what the desk showed when it was read again', () => {
    const lost = { kind: 'unknown', reason: 'network error' } as const;
    const unread = outcomeText(lost, 'unread');
    expect(unread).toContain('unknown');
    expect(unread).not.toMatch(/not recorded/i);
    expect(outcomeText(lost, 'open')).toBe(`${unread} The flag is still on your desk, so you can answer it again.`);
    expect(outcomeText(lost, 'left')).toBe(`${unread} The flag has left your desk: the job shows what was recorded.`);
  });
});

describe('flagAge', () => {
  test('an age reads in the largest whole unit, and an unknown one says so', () => {
    expect(flagAge(null)).toBe('age unknown');
    expect(flagAge(40)).toBe('under 1 min');
    expect(flagAge(600)).toBe('10 min');
    expect(flagAge(7200)).toBe('2 h');
    expect(flagAge(90000)).toBe('1 d');
    expect(flagAge(6 * 86400 + 5)).toBe('6 d');
  });
});

describe('answerBody', () => {
  test('an approval takes the proposal as written and carries no text', () => {
    expect(answerBody('approve', '')).toEqual({ ok: true, body: { kind: 'approve' } });
    expect(answerBody('approve', ' \n ')).toEqual({ ok: true, body: { kind: 'approve' } });
  });

  // Until 0b17b211 the words were dropped here and the approval sent, so
  // "yes, but only after the backup" stood on the job as a plain yes.
  test('an approval with words in the box is not sent, and says to choose or reply', () => {
    const refused = answerBody('approve', 'yes, but only after the backup is verified');
    expect(refused.ok).toBe(false);
    if (refused.ok) return;
    expect(refused.reason).toContain('Nothing was sent');
    expect(refused.reason).toContain('Choose this instead');
    expect(refused.reason).toContain('Reply');
  });

  test('a choice or a reply carries its text, and is refused without it', () => {
    expect(answerBody('choose', '  Hold both  ')).toEqual({
      ok: true,
      body: { kind: 'choose', text: 'Hold both' },
    });
    expect(answerBody('reply', 'Ask me Monday')).toEqual({
      ok: true,
      body: { kind: 'reply', text: 'Ask me Monday' },
    });
    const refused = answerBody('choose', '   ');
    expect(refused.ok).toBe(false);
  });
});

describe('the I/O edge', () => {
  const realFetch = globalThis.fetch;
  afterEach(() => {
    globalThis.fetch = realFetch;
  });

  test('the desk is read for the signed-in person by id', async () => {
    const urls: string[] = [];
    globalThis.fetch = (async (input: RequestInfo | URL) => {
      urls.push(String(input));
      return new Response(JSON.stringify(deskBody([row()])), { status: 200 });
    }) as typeof fetch;
    const state = await fetchFlagDesk('emp-david');
    expect(urls).toEqual(['/api/flags/desk/emp-david']);
    expect(state.kind).toBe('ready');
  });

  test('an answer is one POST to the flag answer door, and a refusal keeps the server words', async () => {
    const calls: { url: string; method: string; body: string | null }[] = [];
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      calls.push({
        url: String(input),
        method: init?.method ?? 'GET',
        body: typeof init?.body === 'string' ? init.body : null,
      });
      return new Response(
        JSON.stringify({ error: 'a flag is answered only through the person own sign-in', why: 'agent' }),
        { status: 403 },
      );
    }) as typeof fetch;
    const res = await answerFlag('job-1', 'f1', { kind: 'approve' });
    expect(calls).toEqual([
      { url: '/api/jobs/job-1/flags/f1/answer', method: 'POST', body: '{"kind":"approve"}' },
    ]);
    expect(res.kind).toBe('refused');
    if (res.kind !== 'refused') return;
    expect(res.status).toBe(403);
    expect(res.reason).toContain('own sign-in');
  });

  test('an accepted answer names the decision it recorded', async () => {
    globalThis.fetch = (async () =>
      new Response(
        JSON.stringify({ job_id: 'job-1', decision_key: 'decision_20261214T060000Z_emp-david' }),
        { status: 200 },
      )) as unknown as typeof fetch;
    const res = await answerFlag('job-1', 'f1', { kind: 'reply', text: 'Monday' });
    expect(res).toEqual({ kind: 'answered', decisionKey: 'decision_20261214T060000Z_emp-david' });
  });

  // The door writes before it replies, and the gateway answers 502 for a
  // door that was slow as well as for one that was down (23349af5).
  test('an answer whose reply never said what happened is unknown, not refused', async () => {
    const replies: [string, () => Promise<Response>][] = [
      ['a dropped connection', () => Promise.reject(new TypeError('Failed to fetch'))],
      ['a gateway error', async () => new Response('upstream error', { status: 502 })],
      ['a 200 that names no decision', async () => new Response('<!doctype html>', { status: 200 })],
    ];
    for (const [name, reply] of replies) {
      globalThis.fetch = reply as unknown as typeof fetch;
      const res = await answerFlag('job-1', 'f1', { kind: 'approve' });
      expect([name, res.kind]).toEqual([name, 'unknown']);
    }
  });
});
