/** Format Tauri updater errors into concise UI labels with full diagnostics. */
export function formatUpdateError(error: unknown): { label: string; detail: string } {
  const detail = (error instanceof Error ? error.message : String(error)).trim() || "Unknown error";
  const lower = detail.toLowerCase();

  if (lower.includes("platform") && lower.includes("was not found")) {
    return { label: "No build for this platform yet", detail };
  }
  if (lower.includes("404") || lower.includes("not found") || lower.includes("valid release json")) {
    return { label: "No release feed yet", detail };
  }
  if (lower.includes("signature")) {
    return { label: "Update signature mismatch", detail };
  }
  return { label: "Update check failed", detail };
}
