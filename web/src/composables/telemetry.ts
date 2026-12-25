import { invoke } from '@tauri-apps/api/core';
import { locale } from '../i18n';
import { useSettingsStore } from '../stores/settings';

// How many installations are used each day, on by default: TelemetryConsent
// tells what's sent once, and Configuración › General turns it off. The
// backend decides what can leave (src-tauri/src/commands/telemetry.rs); what's
// sent is listed in docs/telemetry.md. Nothing but the daily count: no
// engines, modules or features.
//
// Each day of use counts like a launch: an app left open for days (a laptop
// that sleeps) sends `app_started` again on the first click or key of each
// new day.

/** `false` turns it off; `true` or unset (the default) shares. */
export const TELEMETRY_CONSENT = 'telemetry.consent';
/** The notice was shown (once). */
export const TELEMETRY_NOTICE = 'telemetry.noticeSeen';

export function telemetryAllowed(): boolean {
  return useSettingsStore().get<boolean | null>(TELEMETRY_CONSENT, null) !== false;
}

let started = false;

/** When the day the count is for ends: the next local midnight, in ms. */
let dayEnds = 0;
function startDay() {
  const now = new Date();
  dayEnds = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1).getTime();
  started = false;
}
startDay();

/** On the user's clicks and keys: true on the first one of a new day, when
 *  `app_started` goes again. One comparison per event the rest of the day. */
export function newDayOfUse(): boolean {
  if (Date.now() < dayEnds) return false;
  startDay();
  trackAppStarted();
  return true;
}

/** Once per day of use: how many people use DBine, on which OS and version.
 *  `firstRun` marks the first launch after installing. Every window asks;
 *  the backend sends one a day for all of them. */
export function trackAppStarted(firstRun = false) {
  if (started || !telemetryAllowed()) return;
  started = true;
  invoke('track_event', {
    args: { event: 'app_started', firstRun: firstRun || null, locale: locale() },
  }).catch(() => {});
}
