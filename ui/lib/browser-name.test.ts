import { expect, test } from "vitest";
import { browserName } from "./browser-name";

test("browserName names common browsers and keeps an unknown one whole", () => {
  const phone = (part: string) => `Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) ${part} Mobile/15E148 Safari/604.1`;
  expect([phone("CriOS/159.0"), phone("FxiOS/140.0"), phone("EdgiOS/159.0"), phone("Version/18.0")].map(browserName)).toEqual(["Chrome on iOS", "Firefox on iOS", "Edge on iOS", "Safari on iOS"]);
  expect(browserName("Mozilla/5.0 (Linux; Android 15) Chrome/159.0 Mobile Safari/537.36 EdgA/159.0")).toBe("Edge on Android");
  expect(browserName("Mozilla/5.0 (Linux; Android 15) SamsungBrowser/28.0 Chrome/130.0 Mobile Safari/537.36")).toBe("Samsung Internet on Android");
  expect(browserName("Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0")).toBe("Firefox on Linux");
  expect(browserName("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/140.0 Safari/537.36 Edg/140.0")).toBe("Edge on Windows");
  expect(browserName("curl/8.0")).toBe("curl/8.0");
});
