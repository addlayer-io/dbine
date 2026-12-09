// One read-modify-write at a time over a shared store: two tabs changing the
// same list (the saved configuration snapshots) each read the other's change
// instead of writing over it from their own copy.

/** `change` gets what `load` reads now and returns what `save` writes.
 *  Resolves to the written value, or `null` when `load` or `save` say the
 *  store isn't there. */
export function serialUpdate<T>(load: () => Promise<T | null>, save: (v: T) => Promise<boolean>) {
  let chain: Promise<unknown> = Promise.resolve();
  return (change: (current: T) => T): Promise<T | null> => {
    const run = chain.then(async () => {
      const current = await load();
      if (current === null) return null;
      const next = change(current);
      return (await save(next)) ? next : null;
    });
    chain = run.catch(() => undefined);
    return run;
  };
}
