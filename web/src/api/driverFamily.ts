import type { DriverInfo, Family } from './types';

/** Every family this build knows; the compiler keeps the list complete. */
const KNOWN: Record<Family, true> = {
  relational: true,
  analytical: true,
  document: true,
  key_value: true,
  wide_column: true,
  search: true,
  vector: true,
  time_series: true,
  streaming: true,
  graph: true,
};

/** A driver with `family_exact` folded into `family`. A manifest says the
 *  family older apps know in `family` and, when that isn't the real one, the
 *  real one in `family_exact` (crates/dbine-driver/src/info.rs,
 *  `family_wire`). A name this build doesn't know (a newer driver's) keeps
 *  `family`. */
export function withExactFamily<T extends Pick<DriverInfo, 'family' | 'family_exact'>>(d: T): T {
  const exact = d.family_exact;
  return exact && Object.hasOwn(KNOWN, exact) ? { ...d, family: exact } : d;
}
