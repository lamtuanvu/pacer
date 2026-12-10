/** Desktop bundle and code-signing identifiers (copied from src/update/desktop/bundle-identity.ts; scripts name the fixture or release set explicitly). */

export type DesktopIdentifiers = {
  readonly desktop: string;
  readonly cli: string;
  readonly nativeShim: string;
  readonly helper: string;
};
export const RELEASE_IDENTIFIERS: DesktopIdentifiers = Object.freeze({
  desktop: "dev.pacer.desktop",
  cli: "dev.pacer.cli",
  nativeShim: "dev.pacer.desktop.native-shim",
  helper: "dev.pacer.desktop.update-helper",
});
/** Fixture builds run beside the user's app and never satisfy a release check. */
export const FIXTURE_IDENTIFIERS: DesktopIdentifiers = Object.freeze({
  desktop: "dev.pacer.desktop.fixture",
  cli: "dev.pacer.desktop.fixture.cli",
  nativeShim: "dev.pacer.desktop.fixture.native-shim",
  helper: "dev.pacer.desktop.fixture.update-helper",
});
export function desktopIdentifiers(fixture: boolean): DesktopIdentifiers {
  return fixture ? FIXTURE_IDENTIFIERS : RELEASE_IDENTIFIERS;
}
