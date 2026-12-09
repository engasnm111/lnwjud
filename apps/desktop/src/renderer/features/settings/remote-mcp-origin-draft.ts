/**
 * Reconciles the editable Remote MCP public-origin field with the origin the
 * host reports.
 *
 * The field was initialized once, so a portable profile import or an external
 * change left the stale origin in the box. Adopting the new host value must not
 * overwrite something the operator is still typing, so a draft that no longer
 * matches the value last received from the host is left untouched.
 */
export function adoptRemoteMcpOrigin(draft: string, syncedFrom: string, hostOrigin: string | null): string {
  const next = hostOrigin ?? '';
  return draft === syncedFrom ? next : draft;
}
