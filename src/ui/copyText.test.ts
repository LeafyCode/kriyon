import { beforeEach, expect, test, vi } from "vitest";
import { copyText } from "./copyText.ts";
import { showToast } from "./Toast.tsx";

vi.mock("./Toast.tsx", () => ({ showToast: vi.fn() }));

beforeEach(() => {
  vi.clearAllMocks();
});

test("a copy says it worked, in the caller's words when it has some", async () => {
  const writeText = vi.fn(() => Promise.resolve());
  Object.assign(navigator, { clipboard: { writeText } });
  copyText("abc");
  await vi.waitFor(() => expect(showToast).toHaveBeenCalledWith("Copied"));
  copyText("abc", "pairing code", "Pairing code copied.");
  await vi.waitFor(() =>
    expect(showToast).toHaveBeenLastCalledWith("Pairing code copied.")
  );
  expect(writeText).toHaveBeenCalledWith("abc");
});

test("a copy that fails says so, never that it worked", async () => {
  const writeText = vi.fn(() => Promise.reject(new Error("denied")));
  Object.assign(navigator, { clipboard: { writeText } });
  copyText("abc", "pairing code", "Pairing code copied.");
  await vi.waitFor(() =>
    expect(showToast).toHaveBeenCalledWith(
      "Could not copy the pairing code",
      "error"
    )
  );
  expect(showToast).toHaveBeenCalledTimes(1);
});

test("with no clipboard at all, it says so instead of throwing", () => {
  Object.assign(navigator, { clipboard: undefined });
  copyText("abc", "code");
  expect(showToast).toHaveBeenCalledWith("Could not copy the code", "error");
});
