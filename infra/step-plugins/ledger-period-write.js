// The write surface runs on a packet step. The ledger returns the
// receipt; the tenant's event rule advances the packet from that record.
(function () {
  // What each declared operation acts on, sends and leaves behind. A year
  // is closed, never locked by itself or reopened (design c2820008 D5).
  const ACTS = {
    lock: { verb: 'Lock', kind: 'month', path: 'lock', leaves: 'locked' },
    reopen: { verb: 'Reopen', kind: 'month', path: 'unlock', leaves: 'open' },
    close: { verb: 'Close', kind: 'year', path: 'close', leaves: 'locked' },
  };
  function mount(container, { step, jobId, onUpdate }) {
    let disposed = false;
    const status = document.createElement('p');
    status.textContent = 'Reading the period and its approval…';
    container.replaceChildren(status);
    async function read(path) {
      const response = await fetch(path);
      if (!response.ok) throw new Error(`${path}: HTTP ${response.status}: ${await response.text()}`);
      return response.json();
    }
    async function load() {
      const [job, periods] = await Promise.all([read(`/api/jobs/${encodeURIComponent(jobId)}`), read('/api/ledger/periods')]);
      if (disposed) return;
      if (job.id !== jobId || !Array.isArray(job.steps) || !Array.isArray(periods)) throw new Error('The packet or periods could not be read');
      const own = job.steps.find(row => row.id === step.id);
      if (!own || own.kind !== 'ledger-period-write') throw new Error('This write step is no longer on the packet');
      const operation = own.metadata?.operation;
      const act = ACTS[operation];
      if (!act) throw new Error('The step declares no supported period operation');
      const approval = job.steps.find(row => row.spec_slug === own.metadata.approval_step);
      if (!approval || approval.status !== 'completed' || approval.metadata?.decision !== 'approved') throw new Error('The approving decision is not completed and approved');
      const args = operation !== 'lock' ? approval.metadata : job.steps.find(row => row.spec_slug === own.metadata.period_step)?.metadata;
      const period = periods.find(row => row.id === args?.period_id);
      if (!period || period.kind !== act.kind) throw new Error(`The packet does not name an existing ${act.kind}`);
      status.textContent = `${act.verb} ${period.starts_on} through this packet.`;
      const evidence = document.createElement('pre');
      evidence.textContent = operation === 'reopen'
        ? `Reason: ${args.reason}\nLock: ${args.locked_at}\nChecksum: ${args.locked_checksum}`
        : `Approved close: ${approval.title}\nPeriod: ${period.starts_on} to ${period.ends_on}${operation === 'close' ? `\nEntries signed: ${args.preview_digest}` : ''}`;
      container.append(evidence);
      if (own.status !== 'ready' && own.status !== 'active') {
        status.textContent += ' This step is not ready for a write.';
        return;
      }
      // A ledger period's state (open, locked, closed) is the ledger's
      // word, not a step's: named apart so the pin that every plugin
      // status literal is a StepStatus (a_step_plugin_writes_only_step_statuses)
      // reads only step statuses.
      const periodState = period.status;
      if (operation === 'reopen' && (periodState !== 'locked' || !args.reason?.trim()
        || args.locked_checksum !== period.locked_checksum
        || Date.parse(args.locked_at) !== Date.parse(period.locked_at))) throw new Error('The approved lock no longer matches this month');
      if (operation === 'close' && !args.preview_digest?.trim()) throw new Error('The approval names no preview of the closing entries');
      if (operation !== 'reopen' && periodState !== 'open') throw new Error(`The ${act.kind} is already locked; wait for its ledger event rather than writing a receipt by hand`);
      const button = document.createElement('button');
      button.type = 'button';
      button.textContent = `${act.verb} reviewed ${act.kind}`;
      container.append(button);
      button.addEventListener('click', async () => {
        button.disabled = true;
        try {
          const signed = { approval_job: job.id, approval_step: approval.id };
          const body = operation === 'lock' ? {} : operation === 'close' ? signed : {
            ...signed, reason: args.reason, locked_at: args.locked_at, locked_checksum: args.locked_checksum,
          };
          const response = await fetch(`/api/ledger/periods/${encodeURIComponent(period.id)}/${act.path}`, {
            method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body),
          });
          if (!response.ok) throw new Error(`HTTP ${response.status}: ${await response.text()}`);
          const receipt = await response.json();
          if (receipt.status !== act.leaves
            || (operation !== 'reopen' && typeof receipt.checksum !== 'string')) throw new Error('The ledger returned no matching receipt; read the period before retrying');
          // A year already closed answers 200 as well and writes nothing: no
          // fact, no event, so this click moves no packet. Only the fact and
          // the signed digest say that this write closed it.
          if (operation === 'close' && receipt.note === 'already closed' && !receipt.fact_id) {
            if (!disposed) status.textContent = `Nothing was written: this year was already closed, with checksum ${receipt.checksum}. Read the year in the ledger, and reload this packet to see whether its own close is on the record.`;
            return;
          }
          if (operation === 'close' && (!receipt.fact_id || receipt.preview_digest !== args.preview_digest)) throw new Error('The ledger returned no matching receipt; read the period before retrying');
          if (disposed) return;
          status.textContent = 'The ledger accepted the write. This packet advances from its recorded ledger event.';
          try {
            await onUpdate?.();
          } catch (error) {
            if (!disposed) status.textContent += ` Packet refresh failed: ${String(error)}`;
          }
        } catch (error) {
          if (!disposed) status.textContent = `The period write was not confirmed: ${String(error)}. Reload this step to read the ledger before retrying.`;
          // A lost response may follow a successful write: reload the
          // period instead of offering a blind duplicate click.
        }
      });
    }
    load().catch(error => { if (!disposed) status.textContent = `Period write unavailable: ${String(error)}`; });
    return () => { disposed = true; };
  }
  window.__boss_register_step_plugin('ledger-period-write', mount);
})();
