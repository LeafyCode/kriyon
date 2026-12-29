import { expect, test } from "@jest/globals";
import { steel } from "../../../src/theme/themes/steel.ts";
import appJson from "../app.json" with { type: "json" };
import easJson from "../eas.json" with { type: "json" };
import { appName } from "./appName.ts";
import { storeVersion } from "./storeVersion.ts";

test("the Android icon tile is the app's own window colour", () => {
  expect(appJson.expo.android.adaptiveIcon.backgroundColor).toBe(
    steel.colors.chromeWindow
  );
});

test("nothing of the app's is backed up: the phone's keys never leave it", () => {
  expect(appJson.expo.android.allowBackup).toBe(false);
});

test("the stores get the release's plain x.y.z, even from a pre-release", () => {
  expect(storeVersion("0.17.0")).toBe("0.17.0");
  expect(storeVersion("0.17.0-beta.2")).toBe("0.17.0");
  expect(storeVersion("0.17.0-nightly.20261114.3")).toBe("0.17.0");
  expect(storeVersion("0.17.0+ci.5")).toBe("0.17.0");
  expect(storeVersion("0.17.0-beta.1+abc")).toBe("0.17.0");
});

test("a staging build says so in its name, and no other build does", () => {
  const { KRIYON_STAGING } = easJson.build.staging.env;
  expect(appName(appJson.expo.name, KRIYON_STAGING)).toBe("Kriyon Staging");
  expect(appName(appJson.expo.name, undefined)).toBe("Kriyon");
  for (const profile of ["production", "preview", "development"] as const) {
    expect(easJson.build[profile]).not.toHaveProperty("env");
  }
});

test("a staging build never reads production's addresses", () => {
  expect(easJson.build.staging.environment).toBe("preview");
  expect(easJson.build.production.environment).toBe("production");
});

test("a staging build only goes to Google's internal testing", () => {
  expect(easJson.submit.staging.android.track).toBe("internal");
});
