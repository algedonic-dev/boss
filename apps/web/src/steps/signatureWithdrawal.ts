import { isHumanActor } from '../data/actor';

export type SignatureWithdrawalStep = Readonly<{
  status: string;
  sign_off_shape?: string;
  sign_offs?: readonly {
    authority_id: string;
    role: string;
    shape_hash: string;
    voided_at?: string | null;
  }[];
}>;

export function rolesToWithdraw(step: SignatureWithdrawalStep, viewer: string | null): string[] {
  if (!isHumanActor(viewer) || !step.sign_off_shape ||
      step.status === 'completed' || step.status === 'skipped') {
    return [];
  }
  const roles = new Set<string>();
  for (const stamp of step.sign_offs ?? []) {
    if (stamp.authority_id === viewer && stamp.voided_at == null &&
        stamp.shape_hash === step.sign_off_shape) {
      roles.add(stamp.role);
    }
  }
  return [...roles];
}
