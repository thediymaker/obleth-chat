// Whether this browser can open folders: Chrome and Edge on a computer, over https.

export type Support = "ok" | "missing" | "insecure" | "mobile";

/**
 * Platforms (navigator.userAgentData.platform) whose browsers open folders but are
 * not used for them, such as one found to follow links out of a picked folder.
 */
export const EXCLUDED_PLATFORMS: string[] = [];

export const UNSUPPORTED: Record<Exclude<Support, "ok">, string> = {
  missing: "This browser cannot open folders. Open Chat in Chrome or Edge to add and use folders.",
  insecure: "Folders need Chat on an https address.",
  mobile: "This browser cannot open folders. Open Chat in Chrome or Edge on a computer to add and use folders.",
};

/** Read each time it is asked, never kept: a test or an extension may change what the page has. */
export function support(): Support {
  if (typeof window === "undefined" || typeof navigator === "undefined") return "missing";
  if (!window.isSecureContext) return "insecure";
  const ua = navigator.userAgentData;
  if (ua ? ua.mobile === true : /Android|iPhone|iPad/.test(navigator.userAgent)) return "mobile";
  if (typeof window.showDirectoryPicker !== "function") return "missing";
  if (typeof FileSystemHandle === "undefined" || typeof FileSystemHandle.prototype.queryPermission !== "function") return "missing";
  if (ua && EXCLUDED_PLATFORMS.includes(ua.platform)) return "missing";
  return "ok";
}
