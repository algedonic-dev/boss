// The refusals a step page is showing, each kept under the id of the
// step its gesture was aimed at (backlogs 59b3de0b, 14f4a98c, b80ea815).
//
// A surface used to hold its one refusal itself, and the job page reuses
// or destroys a surface as the rail selects steps: a refusal was drawn
// under the step then on screen, cleared by the effect that hid it there,
// or lost with the instance that held it — and a step whose decision had
// landed without its signature showed no reason why. So the HOST of the
// surfaces holds them (StepSurface, which outlives a switch), and a
// refusal stands until its own step's next gesture clears it.

export type StepRefusals = Readonly<{
  /// What the step shows, or null when its last gesture was not refused.
  of: (stepId: string) => string | null;
  /// What the step's gesture came to: a refusal, or null as one begins.
  set: (stepId: string, message: string | null) => void;
}>;

export function stepRefusals(): StepRefusals {
  let byStep = $state<Readonly<Record<string, string | null>>>({});
  return {
    of: (stepId) => byStep[stepId] ?? null,
    set: (stepId, message) => {
      byStep = { ...byStep, [stepId]: message };
    },
  };
}
