// Starts the page. A file of its own rather than inline, so the page's
// Content-Security-Policy needs no exception for inline scripts. Arko asks
// for it with the build's version (?v=…), and it asks for the page's other
// files with the same, so a browser never mixes two builds. A theme chosen
// in this browser applies before the page draws.
const version = new URL(import.meta.url).search;
const asset = (name) => new URL(name + version, import.meta.url);
document.documentElement.dataset.version = version;

/** Says that the page couldn't start, or stopped, with a way to reload it. */
globalThis.arkoFailed = (message, detail) => {
  if (document.getElementById("failed")) return;
  const box = document.createElement("section");
  box.id = "failed";
  box.className = "failed";
  const said = document.createElement("p");
  said.textContent = message;
  const reload = document.createElement("button");
  reload.type = "button";
  reload.className = "btn primary";
  reload.textContent = "Reload";
  reload.addEventListener("click", () => location.reload());
  box.append(said, reload);
  if (detail) {
    const why = document.createElement("p");
    why.className = "conn-detail";
    why.textContent = detail;
    box.append(why);
  }
  document.body.replaceChildren(box);
};

// One tooltip serves the whole page, including controls in streamed text.
function tooltips() {
  const tip = document.createElement("div");
  const text = document.createElement("span");
  tip.append(text);
  tip.className = tip.id = "tooltip";
  tip.setAttribute("role", "tooltip");
  let trigger, timer, previous;
  let left = -Infinity;

  function blocked() {
    return !trigger.isConnected || !trigger.dataset.tooltip ||
      trigger.closest('[aria-haspopup][aria-expanded="true"]') ||
      document.querySelector('[role="menu"], .select-pop, .slash-list') ||
      (document.querySelector("dialog[open]") && !trigger.closest("dialog[open]"));
  }

  const changes = new MutationObserver(() => {
    if (blocked() || trigger.dataset.tooltip !== text.textContent) hide();
  });

  function hide() {
    clearTimeout(timer);
    changes.disconnect();
    if (tip.isConnected) {
      previous = tip.getBoundingClientRect();
      left = performance.now();
      tip.remove();
      if (trigger.getAttribute("aria-describedby") === tip.id) trigger.removeAttribute("aria-describedby");
    }
    trigger = null;
  }

  function show() {
    if (blocked() || !trigger.getClientRects().length) return hide();
    const at = trigger.getBoundingClientRect();
    text.textContent = trigger.dataset.tooltip;
    tip.classList.remove("switching");
    (trigger.closest("dialog[open]") || document.body).append(tip);
    if (!trigger.hasAttribute("aria-describedby") && trigger.getAttribute("aria-label") !== text.textContent) {
      trigger.setAttribute("aria-describedby", tip.id);
    }
    const { width, height } = tip.getBoundingClientRect();
    const clamp = (pos, limit) => Math.max(4, Math.min(pos, limit - 4));
    const x = clamp(at.left + (at.width - width) / 2, innerWidth - width);
    const above = at.top - height - 4;
    const y = clamp(above >= 4 ? above : at.bottom + 4, innerHeight - height);
    tip.style.left = `${x}px`;
    tip.style.top = `${y}px`;
    if (performance.now() - left < 400) {
      tip.style.setProperty("--from", `translate(${previous.left - x}px, ${previous.top - y}px) scale(${previous.width / width}, ${previous.height / height})`);
      tip.classList.add("switching");
    }
    changes.observe(document.body, { childList: true, subtree: true, attributeFilter: ["open", "aria-expanded", "data-tooltip"] });
  }

  function enter(event) {
    if (event.pointerType === "touch" || (event.type === "focusin" && !event.target.matches(":focus-visible"))) return;
    const next = event.target.closest("[data-tooltip]");
    if (next === trigger) return;
    hide();
    trigger = next;
    if (trigger && !blocked()) timer = setTimeout(show, performance.now() - left < 400 ? 100 : 500);
  }

  function leave(event) {
    if (trigger?.contains(event.target) && !trigger.contains(event.relatedTarget)) hide();
  }

  document.addEventListener("pointerover", enter);
  document.addEventListener("pointerout", leave);
  document.addEventListener("focusin", enter);
  document.addEventListener("focusout", leave);
  document.addEventListener("pointerdown", hide, true);
  document.addEventListener("click", hide, true);
  document.addEventListener("scroll", hide, true);
  window.addEventListener("blur", hide);
  window.addEventListener("resize", hide);
  window.addEventListener("keydown", event => {
    if (event.key !== "Escape") return;
    if (tip.isConnected) {
      event.preventDefault();
      event.stopImmediatePropagation();
    }
    hide();
  }, true);
}

tooltips();

let theme = null;
try {
  theme = localStorage.getItem("arko.theme");
} catch {
  // Storage may be refused, and the system's theme shows.
}
if (theme) {
  document.documentElement.dataset.theme = theme;
  const link = document.createElement("link");
  link.rel = "stylesheet";
  link.href = asset("all-themes.css");
  link.id = "all-themes";
  document.head.append(link);
}

try {
  const { default: init } = await import(asset("arko-web.js"));
  await init({ module_or_path: asset("arko-web_bg.wasm") });
} catch (error) {
  arkoFailed("Couldn’t start the page.", String(error));
}
