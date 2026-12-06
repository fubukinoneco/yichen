/** Visible chat surfaces share one history reader, regardless of their host. */
export function createConversationVisibilityRegistry(
  onChange: (scopes: ReadonlySet<string>) => void,
): Readonly<{ acquire: (scope: string) => () => void }> {
  const leases = new Map<string, Set<symbol>>();
  const publish = () => onChange(new Set(leases.keys()));
  return {
    acquire(scope) {
      const token = Symbol(scope);
      const existing = leases.get(scope);
      const owners = existing ?? new Set<symbol>();
      owners.add(token);
      leases.set(scope, owners);
      if (existing === undefined) publish();
      return () => {
        if (!owners.delete(token) || owners.size !== 0) return;
        // A delayed cleanup must not release a newer surface for this scope.
        if (leases.get(scope) !== owners) return;
        leases.delete(scope);
        publish();
      };
    },
  };
}
