import { describe, expect, test } from "bun:test";
import { formatUpdateError } from "../updater";

describe("formatUpdateError", () => {
  test("distinguishes missing platform from missing release feed", () => {
    const res = formatUpdateError(
      new Error("the platform `darwin-aarch64` was not found on the response `platforms` object"),
    );
    expect(res.label).toBe("No build for this platform yet");
    expect(res.detail).toContain("darwin-aarch64");
  });

  test("identifies missing release feed 404 errors", () => {
    const res = formatUpdateError("Could not fetch a valid release JSON from the remote (404)");
    expect(res.label).toBe("No release feed yet");
  });

  test("identifies signature errors", () => {
    const res = formatUpdateError(new Error("Invalid minisign signature"));
    expect(res.label).toBe("Update signature mismatch");
  });

  test("falls back cleanly for other network errors", () => {
    const res = formatUpdateError(new Error("connection timed out"));
    expect(res.label).toBe("Update check failed");
    expect(res.detail).toBe("connection timed out");
  });
});
