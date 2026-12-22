/** The outcome of a machine toggle: did it work, and what state is it in now? */
export interface MachineToggleResult {
  success: boolean;
  error?: string;
  /**
   * The state the device reports, not necessarily the inverse of the previous one.
   * `undefined` when it did not say: refetch instead of guessing.
   */
  value?: boolean;
}

/**
 * `valueKey` names the body field carrying the new state (`pidEnabled`, `steamMode`).
 */
export async function parseToggleResponse(
  response: Response,
  valueKey?: string,
): Promise<MachineToggleResult> {
  if (!response.ok) {
    const data = (await response.json().catch(() => ({}))) as {
      error?: string;
    };
    return { success: false, error: data.error };
  }
  if (valueKey === undefined) {
    return { success: true };
  }
  const data = (await response.json().catch(() => null)) as Record<
    string,
    unknown
  > | null;
  const raw = data?.[valueKey];
  if (typeof raw === "boolean") {
    return { success: true, value: raw };
  }
  if (typeof raw === "number") {
    return { success: true, value: raw !== 0 };
  }
  return { success: true };
}
