import { support } from "./support";

function browser(options: { secure?: boolean; picker?: boolean; permission?: boolean; userAgentData?: { mobile: boolean; platform: string }; userAgent?: string }) {
  Object.defineProperty(window, "isSecureContext", { value: options.secure ?? true, configurable: true });
  Object.defineProperty(window, "showDirectoryPicker", { value: options.picker === false ? undefined : async () => ({}), configurable: true });
  Object.defineProperty(navigator, "userAgentData", { value: options.userAgentData, configurable: true });
  Object.defineProperty(navigator, "userAgent", { value: options.userAgent ?? "Mozilla/5.0 (X11; Linux x86_64) Chrome/143.0", configurable: true });
  class Handle {
    queryPermission() {}
  }
  (globalThis as any).FileSystemHandle = options.permission === false ? class {} : Handle;
}

afterEach(() => {
  delete (globalThis as any).FileSystemHandle;
  for (const key of ["isSecureContext", "showDirectoryPicker"]) delete (window as any)[key];
  for (const key of ["userAgentData", "userAgent"]) delete (navigator as any)[key];
});

test("support_is_read_each_time_from_what_the_page_has", () => {
  browser({});
  expect(support()).toBe("ok");
  browser({ secure: false });
  expect(support()).toBe("insecure");
  browser({ userAgentData: { mobile: true, platform: "Android" } });
  expect(support()).toBe("mobile");
  browser({ userAgent: "Mozilla/5.0 (iPad; CPU OS 18_0 like Mac OS X)" });
  expect(support()).toBe("mobile");
  browser({ userAgentData: { mobile: false, platform: "Linux" }, userAgent: "Android" });
  expect(support()).toBe("ok");
  browser({ picker: false });
  expect(support()).toBe("missing");
  browser({ permission: false });
  expect(support()).toBe("missing");
});
