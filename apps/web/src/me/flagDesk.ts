// The flags that reach this person's desk, and their answer (design
// 59728673 D5-D7, backlog 274148b2 ask 4: "Orient, My Day and the desk
// show open flags with their age").
//
// A flag is a decision a job owes a person, raised with its question,
// context and proposal (car 1). The server walks each flagged job's
// station line to the first seated person, else every holder of the
// root's authority role, on every read (car 2): this module renders
// that read, `GET /api/flags/desk/{person}`, and never re-routes or
// re-sorts it. Oldest first is the server's order.
//
// Answering is the person's own act (D6, car 3): `POST
// /api/jobs/{id}/flags/{flag}/answer` refuses an agent or a machine
// door, so the web app's signed-in session is where a person answers
// until native sign-in exists. The answer clears the flag and touches
// no step; whoever raised the flag reads it off the job and acts.
//
// Beside, not inside, the step queues above it on My Day: a flag has no
// step by construction (D5), so it is not a verdict row.

/// A flag as the desk carries it. Only the fields this surface reads.
export type DeskFlag = Readonly<{
  id: string;
  question: string;
  contextMd: string;
  proposal: string;
  why: string | null;
  flaggedBy: string | null;
  at: string | null;
}>;

export type DeskRow = Readonly<{
  jobId: string;
  jobKind: string;
  jobTitle: string;
  /// Whole seconds since the flag was raised, as the server read it; null
  /// when the server could not read the flag's stamp.
  ageSeconds: number | null;
  /// `seat` (the person is seated up the job's line) or `fallback` (no one
  /// is, and the person holds the root's authority role), as sent.
  routedBy: string | null;
  flag: DeskFlag;
}>;

export type FlagDeskState =
  | { kind: 'loading' }
  /// The desk read is not on this deployment (404).
  | { kind: 'unavailable' }
  /// The read failed or the server could not compute the desk (503 names
  /// the roster, station tree or protocol registry that did not answer).
  /// Unknown, never shown as an empty desk.
  | { kind: 'error'; status: number; reason: string }
  | {
      kind: 'ready';
      rows: readonly DeskRow[];
      readAt: string | null;
      /// Jobs whose flags the server or this page could not read: named,
      /// each once, so a desk with a hole in it does not read as complete.
      unreadableJobs: readonly string[];
    };

function text(v: unknown): string | null {
  return typeof v === 'string' && v.length > 0 ? v : null;
}

function reasonOf(status: number, body: unknown): string {
  if (body && typeof body === 'object' && !Array.isArray(body)) {
    const b = body as { why?: unknown; error?: unknown };
    const said = [text(b.error), text(b.why)].filter((s): s is string => s !== null);
    if (said.length > 0) return said.join(': ');
  }
  if (typeof body === 'string' && body.length > 0) return body;
  return status === 0 ? 'network error' : `HTTP ${status}`;
}

function deskRow(raw: unknown): DeskRow | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  const f = (r.flag ?? null) as Record<string, unknown> | null;
  const jobId = text(r.job_id);
  if (!jobId || !f || typeof f !== 'object') return null;
  const id = text(f.id);
  const question = text(f.question);
  const contextMd = text(f.context_md);
  const proposal = text(f.proposal);
  // Car 1 refuses a flag without its question, context and proposal, so
  // one missing here is a record this page cannot read, not a blank row.
  if (!id || !question || !contextMd || !proposal) return null;
  const routed = (r.routed ?? {}) as Record<string, unknown>;
  return {
    jobId,
    jobKind: text(r.job_kind) ?? '',
    jobTitle: text(r.job_title) ?? jobId,
    ageSeconds: typeof r.age_seconds === 'number' ? r.age_seconds : null,
    routedBy: text(routed.by),
    flag: {
      id,
      question,
      contextMd,
      proposal,
      why: text(f.why),
      flaggedBy: text(f.flagged_by),
      at: text(f.at),
    },
  };
}

/// Pure classification of the desk read's answer.
export function flagDeskFromResponse(status: number, body: unknown): FlagDeskState {
  if (status === 404) return { kind: 'unavailable' };
  if (status < 200 || status >= 300) return { kind: 'error', status, reason: reasonOf(status, body) };
  if (!body || typeof body !== 'object' || Array.isArray(body)) {
    return { kind: 'error', status, reason: 'the desk read answered no desk' };
  }
  const b = body as { flags?: unknown; read_at?: unknown; unreadable_jobs?: unknown };
  if (!Array.isArray(b.flags)) {
    return { kind: 'error', status, reason: 'the desk read answered no list of flags' };
  }
  const unreadable: string[] = Array.isArray(b.unreadable_jobs)
    ? b.unreadable_jobs.filter((j): j is string => typeof j === 'string')
    : [];
  const rows: DeskRow[] = [];
  for (const raw of b.flags) {
    const row = deskRow(raw);
    if (row) {
      rows.push(row);
    } else {
      const id = raw && typeof raw === 'object' ? text((raw as { job_id?: unknown }).job_id) : null;
      unreadable.push(id ?? '(a row with no job id)');
    }
  }
  return { kind: 'ready', rows, readAt: text(b.read_at), unreadableJobs: [...new Set(unreadable)] };
}

/// What a desk with a hole in it says. A flag this page could not read may
/// be one that waits on the reader, so the desk is unknown there, never
/// "none" (33a6d535).
export function unreadableText(jobs: readonly string[], rowCount: number): string {
  const n = jobs.length;
  const which = rowCount > 0 ? 'another flag' : 'a flag';
  return (
    `${n} ${n === 1 ? 'job carries' : 'jobs carry'} flags that couldn't be read: ${jobs.join(', ')}. ` +
    `Whether ${which} waits on you is unknown.`
  );
}

/// A flag's age in its largest whole unit. The units are the clock's
/// own, not a tunable threshold.
export function flagAge(seconds: number | null): string {
  if (seconds === null) return 'age unknown';
  if (seconds < 60) return 'under 1 min';
  if (seconds < 3600) return `${Math.floor(seconds / 60)} min`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)} h`;
  return `${Math.floor(seconds / 86400)} d`;
}

export type AnswerKind = 'approve' | 'choose' | 'reply';

export type AnswerBody = Readonly<{ kind: AnswerKind; text?: string }>;

/// The body the answer door takes. An approval takes the proposal as
/// written and carries no text (the door refuses text beside it), so one
/// pressed with words in the box is refused here: sent without them, a
/// conditional yes would stand on the job as a plain one, and a flag is
/// answered once (0b17b211). A choice or a reply carries the person's
/// words, and is refused here before the round trip when it has none.
export function answerBody(
  kind: AnswerKind,
  words: string,
): { ok: true; body: AnswerBody } | { ok: false; reason: string } {
  const t = words.trim();
  if (kind === 'approve') {
    if (t.length === 0) return { ok: true, body: { kind } };
    return {
      ok: false,
      reason:
        'Nothing was sent. An approval carries no words. To send yours, press Choose this instead ' +
        'or Reply. To approve as proposed, clear the box first.',
    };
  }
  if (t.length === 0) {
    return {
      ok: false,
      reason: kind === 'choose' ? 'Say what you choose instead.' : 'Write the reply first.',
    };
  }
  return { ok: true, body: { kind, text: t } };
}

// ---------------------------------------------------------------------------
// I/O edge — a thin fetch over the pure mappers above.
// ---------------------------------------------------------------------------

export async function fetchFlagDesk(personId: string): Promise<FlagDeskState> {
  try {
    const r = await fetch(`/api/flags/desk/${encodeURIComponent(personId)}`);
    const raw = await r.text();
    let body: unknown = raw;
    try {
      body = JSON.parse(raw);
    } catch {
      // A plain-text refusal (403 scope) keeps its words.
    }
    return flagDeskFromResponse(r.status, body);
  } catch {
    return { kind: 'error', status: 0, reason: 'network error' };
  }
}

export type AnswerResult =
  | { kind: 'answered'; decisionKey: string }
  | { kind: 'refused'; status: number; reason: string }
  /// No reply said whether the answer was recorded: the connection
  /// dropped, a server error came back, or a success named no decision.
  | { kind: 'unknown'; reason: string };

/// Where an answered flag stands on the desk: not read again yet (or its
/// job could not be read), still `open`, or `left`.
export type FlagStanding = 'unread' | 'open' | 'left';

/// What the person reads about an answer they sent.
export function outcomeText(outcome: AnswerResult, standing: FlagStanding): string {
  if (outcome.kind === 'answered') return `Recorded as ${outcome.decisionKey}.`;
  // "Refused", not "not recorded": an "answered already" may be about this
  // person's own earlier answer, whose reply was lost.
  if (outcome.kind === 'refused') return `Refused (HTTP ${outcome.status}): ${outcome.reason}`;
  const unknown = `No clear reply came back (${outcome.reason}), so whether your answer was recorded is unknown.`;
  if (standing === 'open') return `${unknown} The flag is still on your desk, so you can answer it again.`;
  if (standing === 'left') return `${unknown} The flag has left your desk: the job shows what was recorded.`;
  return unknown;
}

/// One POST to the answer door, as the signed-in person. A refusal keeps
/// the server's words: "answered already" and "only through the person's
/// own sign-in" are each something the person should read as said. The
/// door writes before it replies and the gateway answers 502 for a slow
/// door too, so a 5xx or a lost reply is unknown, never "not recorded"
/// (23349af5).
export async function answerFlag(jobId: string, flagId: string, body: AnswerBody): Promise<AnswerResult> {
  try {
    const r = await fetch(
      `/api/jobs/${encodeURIComponent(jobId)}/flags/${encodeURIComponent(flagId)}/answer`,
      {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(body),
      },
    );
    const raw = await r.text();
    let parsed: unknown = raw;
    try {
      parsed = JSON.parse(raw);
    } catch {
      // keep the text
    }
    if (r.status >= 500) return { kind: 'unknown', reason: reasonOf(r.status, parsed) };
    if (!r.ok) return { kind: 'refused', status: r.status, reason: reasonOf(r.status, parsed) };
    const key =
      parsed && typeof parsed === 'object' ? text((parsed as { decision_key?: unknown }).decision_key) : null;
    if (key === null) return { kind: 'unknown', reason: 'the reply named no decision' };
    return { kind: 'answered', decisionKey: key };
  } catch {
    return { kind: 'unknown', reason: 'network error' };
  }
}
