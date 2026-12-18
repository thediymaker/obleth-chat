// The preview's console for Chat: what the app logs, the errors it throws and the
// files it fails to load, passed to Chat's page so the person sees them in the
// Console tab and the model can read them. It runs on the preview's own origin,
// added by Chat's preview proxy at the very start of pages opened in Chat's frame, so
// it is there before the app's own scripts. It talks to Chat's page only, does
// nothing outside Chat's frame, and never changes what the app does: every console
// call still reaches the original, and nothing here throws.
(() => {
  if (window.parent === window || window.__oblethConsole) return;
  window.__oblethConsole = true;
  const CHAT = "__CHAT_ORIGIN__";
  // Characters per entry, entries per page load, and how often entries are sent.
  const CLIP = 2000;
  const MOST = 300;
  const EVERY = 250;
  const page = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
  const parent = window.parent;
  const stringify = JSON.stringify;
  let queue = [];
  let count = 0;
  let timer = 0;
  // Set while an entry is being made, so a getter or toString that logs does not loop.
  let busy = false;

  const clip = (text) => (text.length > CLIP ? `${text.slice(0, CLIP - 1)}…` : text);

  function send() {
    timer = 0;
    if (!queue.length) return;
    const entries = queue;
    queue = [];
    try {
      parent.postMessage({ source: "obleth-preview", type: "console", page, entries }, CHAT);
    } catch {
      // Chat's page is gone or another page took the frame: nothing to tell.
    }
  }

  function add(level, text) {
    if (count > MOST) return;
    count++;
    if (count > MOST) queue.push({ level: "warning", text: `Further messages from this page load were dropped after ${MOST}.`, at: Date.now() });
    else queue.push({ level, text: clip(String(text)), at: Date.now() });
    if (!timer) timer = setTimeout(send, EVERY);
  }

  const errorText = (error) => {
    let name = "Error";
    let message = "";
    let stack = "";
    try {
      name = String(error.name || "Error");
      message = String(error.message || "");
      stack = typeof error.stack === "string" ? error.stack : "";
    } catch {
      return "Error";
    }
    const head = message ? `${name}: ${message}` : name;
    // Chromium's stack starts with the message; other engines' do not.
    if (!stack) return head;
    return stack.startsWith(head) || stack.startsWith(name) ? stack : `${head}\n${stack}`;
  };

  const isError = (value) => {
    try {
      return value instanceof Error || (typeof value === "object" && value !== null && typeof value.stack === "string" && "message" in value);
    } catch {
      return false;
    }
  };

  // A short, safe picture of any value: depth, keys and length are bounded, cycles
  // are named, and anything that throws while being read shows as such.
  function show(value, depth, seen, budget) {
    if (budget.left <= 0) return "…";
    let out;
    try {
      const type = typeof value;
      if (type === "string") out = depth === 0 ? value : stringify(value);
      else if (type === "number" || type === "boolean" || type === "undefined" || type === "bigint") out = String(value) + (type === "bigint" ? "n" : "");
      else if (type === "symbol") out = value.toString();
      else if (type === "function") out = `ƒ ${value.name || "anonymous"}()`;
      else if (value === null) out = "null";
      else if (isError(value)) out = errorText(value);
      else if (typeof Node !== "undefined" && value instanceof Node) {
        const el = value;
        out = el.nodeType === 1 ? `<${el.tagName.toLowerCase()}${el.id ? `#${el.id}` : ""}${typeof el.className === "string" && el.className.trim() ? `.${el.className.trim().split(/\s+/).slice(0, 3).join(".")}` : ""}>` : `#${el.nodeName.toLowerCase()}`;
      } else if (seen.includes(value)) out = "[Circular]";
      else if (depth >= 3) out = Array.isArray(value) ? `Array(${value.length})` : "{…}";
      else {
        seen.push(value);
        const parts = [];
        if (Array.isArray(value)) {
          for (let i = 0; i < value.length && i < 20 && budget.left > 0; i++) parts.push(show(value[i], depth + 1, seen, budget));
          if (value.length > 20) parts.push(`… ${value.length - 20} more`);
          out = `[${parts.join(", ")}]`;
        } else {
          const keys = Object.keys(value);
          for (const key of keys.slice(0, 20)) {
            if (budget.left <= 0) break;
            let item;
            try {
              item = show(value[key], depth + 1, seen, budget);
            } catch {
              item = "(unreadable)";
            }
            parts.push(`${/^[A-Za-z_$][\w$]*$/.test(key) ? key : stringify(key)}: ${item}`);
          }
          if (keys.length > 20) parts.push(`… ${keys.length - 20} more`);
          const name = value.constructor && value.constructor !== Object && typeof value.constructor.name === "string" ? `${value.constructor.name} ` : "";
          out = `${name}{${parts.join(", ")}}`;
        }
        seen.pop();
      }
    } catch {
      out = "(unreadable)";
    }
    out = String(out);
    budget.left -= out.length;
    return out;
  }

  // Console arguments as the browser's own console would put them: format specifiers
  // in a first string are filled in, and %c styling is left out.
  function line(args) {
    const budget = { left: CLIP * 2 };
    const rest = [...args];
    let first = "";
    if (typeof rest[0] === "string" && rest[0].includes("%")) {
      const format = rest.shift();
      first = format.replace(/%[sdifoOc%]/g, (spec) => {
        if (spec === "%%") return "%";
        if (!rest.length) return spec;
        const value = rest.shift();
        if (spec === "%c") return "";
        if (spec === "%d" || spec === "%i") return String(parseInt(value, 10));
        if (spec === "%f") return String(parseFloat(value));
        if (spec === "%s") return typeof value === "string" ? value : show(value, 1, [], budget);
        return show(value, 1, [], budget);
      });
    }
    const shown = rest.map((value) => show(value, 0, [], budget));
    return (first ? [first, ...shown] : shown).join(" ");
  }

  const LEVELS = { log: "log", info: "info", warn: "warning", error: "error", debug: "debug" };
  for (const [method, level] of Object.entries(LEVELS)) {
    const original = console[method];
    if (typeof original !== "function") continue;
    console[method] = function (...args) {
      if (!busy) {
        busy = true;
        try {
          add(level, line(args));
        } catch {
          // Never in the app's way.
        } finally {
          busy = false;
        }
      }
      return original.apply(this, args);
    };
  }

  const where = (file, row, column) => {
    if (!file) return "";
    let shown = String(file);
    try {
      const url = new URL(shown, location.href);
      if (url.origin === location.origin) shown = url.pathname + url.search;
    } catch {
      // Keep it as it is.
    }
    return ` (${shown}${row ? `:${row}${column ? `:${column}` : ""}` : ""})`;
  };

  window.addEventListener(
    "error",
    (event) => {
      if (busy) return;
      busy = true;
      try {
        const target = event.target;
        if (target && target !== window && target.nodeType === 1) {
          // A script, stylesheet, image or other file that did not load.
          const tag = target.tagName.toLowerCase();
          const url = target.currentSrc || target.src || target.href || "";
          add("error", `Failed to load ${tag}: ${url ? String(url) : "(no address)"}`);
        } else {
          const error = event.error;
          const head = event.message || (error ? errorText(error).split("\n")[0] : "Script error");
          let text = `Uncaught ${String(head).replace(/^Uncaught /, "")}${where(event.filename, event.lineno, event.colno)}`;
          if (error && isError(error)) {
            const frames = errorText(error)
              .split("\n")
              .filter((l) => /^\s+at /.test(l) || /@/.test(l))
              .slice(0, 8);
            if (frames.length) text += `\n${frames.join("\n")}`;
          }
          add("error", text);
        }
      } catch {
        // Never in the app's way.
      } finally {
        busy = false;
      }
    },
    true,
  );

  window.addEventListener("unhandledrejection", (event) => {
    if (busy) return;
    busy = true;
    try {
      const reason = event.reason;
      add("error", `Uncaught (in promise) ${isError(reason) ? errorText(reason) : show(reason, 0, [], { left: CLIP })}`);
    } catch {
      // Never in the app's way.
    } finally {
      busy = false;
    }
  });

  // What is waiting goes before the page goes, as when the app navigates or reloads.
  window.addEventListener("pagehide", () => {
    clearTimeout(timer);
    send();
  });
})();
