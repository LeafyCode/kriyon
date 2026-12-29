/**
 * The app's name on the phone. A staging build (`KRIYON_STAGING`, set by the
 * `staging` profile in eas.json) says so, so that a tester can't take it for
 * the real one.
 */
export function appName(name: string, staging: string | undefined): string {
  return staging ? `${name} Staging` : name;
}
